//! Blob ingest, publication and reads.
//!
//! Upload protocol (see `docs/storage.md`):
//!
//! 1. Admit: check the size limit and reserve capacity (RAII reservation).
//! 2. Stage: stream the body into a private temp file under `tmp/`, hashing
//!    and counting as bytes arrive; reject as soon as the declared length is
//!    exceeded. The temp file is deleted on drop, so an aborted or cancelled
//!    upload leaves nothing behind.
//! 3. Verify: length and SHA-256 must match the declared digest exactly.
//! 4. Sync the temp file, then — holding the blob's stripe lock — publish it
//!    with an atomic no-clobber rename into `cas/`, and only then insert the
//!    metadata row. A crash between rename and commit leaves an orphan file
//!    (invisible, adopted or cleaned later), never a row without bytes.

use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, PoisonError};
use std::task::{Context, Poll};

use cache_core::{Digest, DigestHasher, Namespace};
use rusqlite::OptionalExtension;
use tempfile::TempPath;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, ReadBuf};

use crate::error::{Result, StorageError, io_err};
use crate::sync::PinGuard;
use crate::{Inner, PutOutcome, Store, fault};

const CHUNK: usize = 64 * 1024;

/// Capacity reserved for an admitted upload; released on drop.
#[derive(Debug)]
pub(crate) struct Reservation {
    inner: Arc<Inner>,
    ns_id: i64,
    size: u64,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut a = self
            .inner
            .accounting
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        a.reserved = a.reserved.saturating_sub(self.size);
        if let Some(v) = a.ns_reserved.get_mut(&self.ns_id) {
            *v = v.saturating_sub(self.size);
        }
    }
}

/// An open, pinned blob ready to stream. The pin keeps GC from deleting the
/// file while it is being read; it is released when the reader is dropped.
#[derive(Debug)]
pub struct BlobReader {
    file: tokio::fs::File,
    digest: Digest,
    _pin: PinGuard,
}

impl BlobReader {
    pub fn digest(&self) -> Digest {
        self.digest
    }
}

impl AsyncRead for BlobReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.file).poll_read(cx, buf)
    }
}

impl Store {
    /// Try to reserve `size` bytes of capacity for namespace `ns_id`.
    pub(crate) fn try_reserve(&self, ns_id: i64, size: u64) -> Result<Reservation> {
        let cfg = &self.inner.cfg;
        let mut a = self
            .inner
            .accounting
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let committed = a.used.saturating_add(a.reserved);
        if committed.saturating_add(size) > cfg.capacity_bytes {
            return Err(StorageError::InsufficientStorage {
                needed: size,
                available: cfg.capacity_bytes.saturating_sub(committed),
            });
        }
        if let Some(quota) = cfg.namespace_quota_bytes {
            let ns_committed = a.ns_used.get(&ns_id).copied().unwrap_or(0)
                + a.ns_reserved.get(&ns_id).copied().unwrap_or(0);
            if ns_committed.saturating_add(size) > quota {
                return Err(StorageError::NamespaceQuotaExceeded {
                    needed: size,
                    available: quota.saturating_sub(ns_committed),
                });
            }
        }
        a.reserved += size;
        *a.ns_reserved.entry(ns_id).or_insert(0) += size;
        Ok(Reservation {
            inner: Arc::clone(&self.inner),
            ns_id,
            size,
        })
    }

    /// Reserve capacity for an upload. If the global capacity is exhausted,
    /// run one garbage-collection pass that tries to free enough space, then
    /// retry once. Namespace quotas are hard limits and do not trigger GC.
    pub(crate) async fn reserve_with_gc(&self, ns_id: i64, size: u64) -> Result<Reservation> {
        match self.try_reserve(ns_id, size) {
            Err(StorageError::InsufficientStorage { .. }) => {
                let opts = crate::gc::GcOptions {
                    dry_run: false,
                    max_deletions: 10_000,
                    reserve_bytes: size,
                };
                let report = self.gc(opts).await?;
                tracing::info!(
                    deleted_bytes = report.deleted_bytes,
                    evicted = report.evicted_actions,
                    "capacity-triggered garbage collection"
                );
                self.try_reserve(ns_id, size)
            }
            other => other,
        }
    }

    /// Stream a blob from `reader`, verify it against `digest`, and publish it
    /// durably. Identical content that is already stored is still read and
    /// verified (the response never vouches for bytes the server did not see).
    pub async fn put_blob<R>(
        &self,
        ns: &Namespace,
        digest: Digest,
        mut reader: R,
    ) -> Result<PutOutcome>
    where
        R: AsyncRead + Unpin,
    {
        let max = self.inner.cfg.max_blob_bytes;
        if digest.size_bytes > max {
            return Err(StorageError::TooLarge {
                size: digest.size_bytes,
                max,
            });
        }
        let ns_id = self.ns_id_or_create(ns).await?;
        let reservation = self.reserve_with_gc(ns_id, digest.size_bytes).await?;

        let tmp_dir = self.inner.paths.tmp.clone();
        let (file, temp_path) = self
            .blocking(move |_| {
                let named = tempfile::Builder::new()
                    .prefix("up-")
                    .suffix(".part")
                    .tempfile_in(&tmp_dir)
                    .map_err(io_err("create staging file"))?;
                Ok(named.into_parts())
            })
            .await?;
        let mut file = tokio::fs::File::from_std(file);

        let mut hasher = DigestHasher::new();
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = reader.read(&mut buf).await.map_err(StorageError::Source)?;
            if n == 0 {
                break;
            }
            let received = hasher.len() + n as u64;
            if received > digest.size_bytes {
                return Err(StorageError::LengthMismatch {
                    expected: digest.size_bytes,
                    received,
                });
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n])
                .await
                .map_err(io_err("write staging file"))?;
        }
        if hasher.len() != digest.size_bytes {
            return Err(StorageError::LengthMismatch {
                expected: digest.size_bytes,
                received: hasher.len(),
            });
        }
        let actual = hasher.finish();
        if actual != digest {
            return Err(StorageError::DigestMismatch {
                expected: digest,
                actual,
            });
        }
        file.flush().await.map_err(io_err("flush staging file"))?;
        fault::hit("upload.after_temp_write");
        file.sync_all().await.map_err(io_err("sync staging file"))?;
        fault::hit("upload.after_temp_sync");
        // Close the handle before renaming (required on Windows).
        drop(file.into_std().await);

        self.blocking(move |inner| {
            let outcome = inner.publish_blob(ns_id, digest, temp_path)?;
            drop(reservation);
            Ok(outcome)
        })
        .await
    }

    /// Existence check: the blob is visible in `ns` and its file is intact
    /// in length. Returns the stored size.
    pub async fn stat_blob(&self, ns: &Namespace, digest: Digest) -> Result<Option<u64>> {
        let Some(ns_id) = self.ns_id(ns).await? else {
            return Ok(None);
        };
        self.blocking(move |inner| {
            let ok = inner.blob_is_intact(ns_id, &digest)?;
            if ok {
                inner.touch_blob(ns_id, digest.hash);
            }
            Ok(ok.then_some(digest.size_bytes))
        })
        .await
    }

    /// Open a visible blob for streaming. Returns `None` (a miss) if the row
    /// is absent, being deleted, or its file is missing or the wrong length.
    pub async fn open_blob(&self, ns: &Namespace, digest: Digest) -> Result<Option<BlobReader>> {
        let Some(ns_id) = self.ns_id(ns).await? else {
            return Ok(None);
        };
        // Pin before checking state so GC cannot claim the blob in between.
        let pin = self.inner.pins.pin(ns_id, digest.hash);
        let file = self
            .blocking(move |inner| {
                let row: Option<u64> = inner.db.read(|c| {
                    Ok(c.query_row(
                        "SELECT size FROM blobs WHERE ns_id = ?1 AND hash = ?2 AND state = 0",
                        rusqlite::params![ns_id, digest.hash.as_bytes().as_slice()],
                        |r| r.get(0),
                    )
                    .optional()?)
                })?;
                if row != Some(digest.size_bytes) {
                    return Ok(None);
                }
                let path = inner.paths.blob(ns_id, &digest.hash);
                let f = match fs::File::open(&path) {
                    Ok(f) => f,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        tracing::warn!(digest = %digest, "blob row present but file missing; treating as miss");
                        inner.counters.corruption_events.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        return Ok(None);
                    }
                    Err(e) => return Err(io_err("open blob")(e)),
                };
                let len = f.metadata().map_err(io_err("stat blob"))?.len();
                if len != digest.size_bytes {
                    tracing::warn!(digest = %digest, len, "blob file has wrong length; treating as miss");
                    inner.counters.corruption_events.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return Ok(None);
                }
                inner.touch_blob(ns_id, digest.hash);
                Ok(Some(f))
            })
            .await?;
        Ok(file.map(|f| BlobReader {
            file: tokio::fs::File::from_std(f),
            digest,
            _pin: pin,
        }))
    }
}

impl Inner {
    /// Publish a verified, synced staging file. Runs on the blocking pool.
    fn publish_blob(&self, ns_id: i64, digest: Digest, temp: TempPath) -> Result<PutOutcome> {
        let hash = digest.hash;
        let _g = self.stripes.lock(ns_id, &hash);
        let final_path = self.paths.blob(ns_id, &hash);

        let row: Option<(u64, i64)> = self.db.read(|c| {
            Ok(c.query_row(
                "SELECT size, state FROM blobs WHERE ns_id = ?1 AND hash = ?2",
                rusqlite::params![ns_id, hash.as_bytes().as_slice()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })?;
        let file_len = file_len(&final_path)?;

        if let Some((size, 0)) = row
            && size == digest.size_bytes
            && file_len == Some(size)
        {
            // Verify the stored copy rather than trusting its length: a
            // same-length corruption is repaired from the verified upload.
            if hash_file(&final_path)? == digest {
                self.touch_blob(ns_id, hash);
                return Ok(PutOutcome::AlreadyPresent); // temp is deleted on drop
            }
            tracing::warn!(digest = %digest, "stored blob failed verification; repairing from upload");
            self.counters
                .corruption_events
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }

        // Remaining cases: no row (possibly an orphan file from a crash), a row
        // claimed by GC (resurrect it), or a visible row whose file is missing
        // or damaged (repair it from the verified upload).
        let mut adopted = false;
        if let Some(len) = file_len {
            // Keep an existing file only if its content verifies.
            adopted = len == digest.size_bytes && hash_file(&final_path)? == digest;
            if !adopted {
                tracing::warn!(digest = %digest, "replacing unverifiable blob file");
                fs::remove_file(&final_path).map_err(io_err("remove damaged blob"))?;
            }
        }
        if !adopted {
            if let Some(parent) = final_path.parent() {
                fs::create_dir_all(parent).map_err(io_err("create blob directory"))?;
            }
            temp.persist_noclobber(&final_path)
                .map_err(|e| io_err("publish blob")(e.error))?;
            sync_parent_dir(&final_path)?;
        }
        fault::hit("upload.after_publish");

        let now = self.now();
        self.db.write(|c| {
            c.execute(
                "INSERT INTO blobs(ns_id, hash, size, state, created_at, last_access)
                 VALUES (?1, ?2, ?3, 0, ?4, ?4)
                 ON CONFLICT(ns_id, hash) DO UPDATE SET state = 0, last_access = excluded.last_access",
                rusqlite::params![ns_id, hash.as_bytes().as_slice(), digest.size_bytes, now],
            )?;
            Ok(())
        })?;
        fault::hit("upload.after_db_commit");
        if row.is_none() {
            self.account_added(ns_id, digest.size_bytes);
        }
        Ok(PutOutcome::Created)
    }

    /// Row is visible and the file exists with the right length.
    pub(crate) fn blob_is_intact(&self, ns_id: i64, digest: &Digest) -> Result<bool> {
        let row: Option<u64> = self.db.read(|c| {
            Ok(c.query_row(
                "SELECT size FROM blobs WHERE ns_id = ?1 AND hash = ?2 AND state = 0",
                rusqlite::params![ns_id, digest.hash.as_bytes().as_slice()],
                |r| r.get(0),
            )
            .optional()?)
        })?;
        if row != Some(digest.size_bytes) {
            return Ok(false);
        }
        Ok(file_len(&self.paths.blob(ns_id, &digest.hash))? == Some(digest.size_bytes))
    }
}

pub(crate) fn file_len(path: &Path) -> Result<Option<u64>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(Some(m.len())),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err("stat blob")(e)),
    }
}

/// Re-hash a file with bounded memory.
pub(crate) fn hash_file(path: &Path) -> Result<Digest> {
    let mut f = fs::File::open(path).map_err(io_err("open blob for hashing"))?;
    let mut h = DigestHasher::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = f.read(&mut buf).map_err(io_err("read blob for hashing"))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finish())
}

/// Make a rename durable on POSIX by syncing the containing directory.
/// Windows offers no portable directory fsync; NTFS journals the rename as a
/// metadata operation. See `docs/storage.md` for the durability statement.
fn sync_parent_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        fs::File::open(parent)
            .and_then(|d| d.sync_all())
            .map_err(io_err("sync blob directory"))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
