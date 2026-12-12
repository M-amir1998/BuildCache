//! Garbage collection, eviction, reconciliation and scrubbing.
//!
//! # Policy
//!
//! 1. **Expire** action entries whose TTL has passed.
//! 2. **Evict** least-recently-used action entries while usage is above the
//!    high-water mark (or an upload needs room), until the unreferenced bytes
//!    (collectable now or after their grace period) bring usage down to the
//!    low-water mark.
//! 3. **Collect** blobs that no action references and that have not been
//!    accessed within the grace period. A referenced blob is never deleted,
//!    however old (the database enforces this with a foreign key).
//!
//! # Race safety
//!
//! Steps 1–3 select and *mark* candidates (`state = deleting`) in one SQLite
//! write transaction, excluding blobs pinned by active readers. A marked blob
//! is invisible: reads miss and `put_action` cannot reference it. Each marked
//! blob is then deleted under its stripe lock after re-checking that it is
//! still marked and unpinned, so a concurrent upload of the same content
//! (which resurrects the row under the same stripe) or a reader that pinned it
//! after marking wins and the deletion is skipped. A crash after marking
//! leaves `deleting` rows that the next startup finishes. Dry runs execute the
//! same selection inside a transaction that is rolled back.

use std::fs;
use std::path::Path;
use std::sync::PoisonError;
use std::sync::atomic::Ordering;

use cache_core::{Digest, Hash, Namespace};
use rusqlite::{OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::blobs::hash_file;
use crate::error::{Result, io_err};
use crate::{Inner, Store, fault, hash_from_db};

#[derive(Debug, Clone, Copy)]
pub struct GcOptions {
    pub dry_run: bool,
    /// Upper bound on blobs deleted (and actions evicted) in one pass.
    pub max_deletions: usize,
    /// Extra room an upload is waiting for; forces eviction below capacity.
    pub reserve_bytes: u64,
}

impl Default for GcOptions {
    fn default() -> Self {
        GcOptions {
            dry_run: false,
            max_deletions: 10_000,
            reserve_bytes: 0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcReport {
    pub dry_run: bool,
    pub expired_actions: u64,
    pub evicted_actions: u64,
    pub candidate_blobs: u64,
    pub candidate_bytes: u64,
    pub deleted_blobs: u64,
    pub deleted_bytes: u64,
    pub skipped_pinned: u64,
    pub used_bytes_before: u64,
    pub used_bytes_after: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrubReport {
    pub dry_run: bool,
    pub scanned: u64,
    pub corrupt: u64,
    pub missing: u64,
    pub quarantined: u64,
    pub actions_invalidated: u64,
    /// True when this pass reached the end of the blob table.
    pub completed_cycle: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileReport {
    pub dry_run: bool,
    pub files_scanned: u64,
    pub orphan_files: u64,
    pub orphan_files_removed: u64,
    pub unknown_files: u64,
    pub missing_files: u64,
    pub rows_removed: u64,
    pub actions_invalidated: u64,
}

pub use cache_core::protocol::VerifyOutcome;

/// A selected deletion candidate.
struct Candidate {
    ns_id: i64,
    hash: Hash,
    size: u64,
}

impl Store {
    /// One garbage-collection pass. Concurrent calls are serialized.
    pub async fn gc(&self, opts: GcOptions) -> Result<GcReport> {
        let _guard = self.inner.gc_lock.lock().await;
        self.blocking(move |inner| inner.gc(opts)).await
    }

    /// Like [`Store::gc`] but returns `None` immediately if a pass is running.
    pub async fn try_gc(&self, opts: GcOptions) -> Result<Option<GcReport>> {
        let Ok(_guard) = self.inner.gc_lock.try_lock() else {
            return Ok(None);
        };
        self.blocking(move |inner| inner.gc(opts)).await.map(Some)
    }

    /// Re-hash up to `max_blobs` blobs (resuming where the last pass ended),
    /// quarantining corrupt ones and invalidating actions that reference them.
    pub async fn scrub(&self, dry_run: bool, max_blobs: usize) -> Result<ScrubReport> {
        self.blocking(move |inner| inner.scrub(dry_run, max_blobs))
            .await
    }

    /// Re-hash one blob (e.g. after a client reported a digest mismatch).
    pub async fn verify_blob(&self, ns: &Namespace, digest: Digest) -> Result<VerifyOutcome> {
        let Some(ns_id) = self.ns_id(ns).await? else {
            return Ok(VerifyOutcome::Missing);
        };
        self.blocking(move |inner| {
            let size: Option<u64> = inner.db.read(|c| {
                Ok(c.query_row(
                    "SELECT size FROM blobs WHERE ns_id = ?1 AND hash = ?2 AND state = 0",
                    rusqlite::params![ns_id, digest.hash.as_bytes().as_slice()],
                    |r| r.get(0),
                )
                .optional()?)
            })?;
            match size {
                Some(s) if s == digest.size_bytes => {
                    inner.check_and_quarantine(ns_id, &digest.hash, s, false)
                }
                _ => Ok(VerifyOutcome::Missing),
            }
        })
        .await
    }

    /// Compare the blob directory with the metadata: remove orphan files and
    /// rows whose file is missing. Only touches files under `cas/`.
    pub async fn reconcile(&self, dry_run: bool) -> Result<ReconcileReport> {
        self.blocking(move |inner| inner.reconcile(dry_run)).await
    }
}

impl Inner {
    fn gc(&self, opts: GcOptions) -> Result<GcReport> {
        self.flush_access_for_gc()?;
        let now = self.now();
        let cutoff = now.saturating_sub(self.cfg.unreferenced_grace_secs as i64);
        let (used_before, reserved) = {
            let a = self
                .accounting
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            (a.used, a.reserved)
        };
        let cap = self.cfg.capacity_bytes as f64;
        let high = (cap * self.cfg.high_water) as u64;
        let low = (cap * self.cfg.low_water) as u64;
        // Usage we want to reach. Above the high-water mark we aim for the low
        // mark; an upload waiting for room additionally needs
        // `used <= capacity - reserved - size` (and also aims for the low mark
        // so that GC does not run again on the very next upload).
        let mut target = if used_before > high { low } else { u64::MAX };
        if opts.reserve_bytes > 0 {
            let room = self
                .cfg
                .capacity_bytes
                .saturating_sub(reserved)
                .saturating_sub(opts.reserve_bytes);
            target = target.min(room).min(low);
        }
        let max = opts.max_deletions.max(1);

        let mut report = GcReport {
            dry_run: opts.dry_run,
            used_bytes_before: used_before,
            ..GcReport::default()
        };

        let candidates: Vec<Candidate> = self.db.write(|c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            report.expired_actions = tx.execute(
                "DELETE FROM actions WHERE expires_at IS NOT NULL AND expires_at <= ?1",
                [now],
            )? as u64;

            if target != u64::MAX {
                // Evict one entry at a time, oldest first, counting the bytes
                // each eviction releases (blobs it leaves unreferenced), and
                // stop as soon as usage would reach the target. Every
                // unreferenced blob counts toward the target, including those
                // still inside the grace period: they will be deleted by a
                // later pass. Counting only blobs past the grace period here
                // would make each pass inside the grace period (scheduled, or
                // triggered by a full upload) evict more entries while
                // freeing nothing.
                let mut freeable: u64 = tx.query_row(
                    "SELECT COALESCE(SUM(size), 0) FROM blobs b
                     WHERE state = 0
                       AND NOT EXISTS (SELECT 1 FROM action_refs r WHERE r.ns_id = b.ns_id AND r.hash = b.hash)",
                    [],
                    |r| r.get(0),
                )?;
                while used_before.saturating_sub(freeable) > target && (report.evicted_actions as usize) < max {
                    let Some((ns_id, key)) = tx
                        .query_row(
                            "SELECT ns_id, key FROM actions ORDER BY last_access ASC, created_at ASC LIMIT 1",
                            [],
                            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)),
                        )
                        .optional()?
                    else {
                        break;
                    };
                    let refs: Vec<Vec<u8>> = {
                        let mut s = tx.prepare_cached("SELECT hash FROM action_refs WHERE ns_id = ?1 AND key = ?2")?;
                        let rows = s.query_map(rusqlite::params![ns_id, key], |r| r.get(0))?;
                        rows.collect::<rusqlite::Result<Vec<_>>>()?
                    };
                    tx.execute(
                        "DELETE FROM actions WHERE ns_id = ?1 AND key = ?2",
                        rusqlite::params![ns_id, key],
                    )?;
                    report.evicted_actions += 1;
                    let mut released = tx.prepare_cached(
                        "SELECT COALESCE(SUM(size), 0) FROM blobs b
                         WHERE ns_id = ?1 AND hash = ?2 AND state = 0
                           AND NOT EXISTS (SELECT 1 FROM action_refs r WHERE r.ns_id = b.ns_id AND r.hash = b.hash)",
                    )?;
                    for h in &refs {
                        let n: u64 = released.query_row(rusqlite::params![ns_id, h], |r| r.get(0))?;
                        freeable += n;
                    }
                }
            }

            let rows: Vec<(i64, Vec<u8>, u64)> = {
                let mut s = tx.prepare_cached(
                    "SELECT ns_id, hash, size FROM blobs b
                     WHERE state = 0 AND last_access <= ?1
                       AND NOT EXISTS (SELECT 1 FROM action_refs r WHERE r.ns_id = b.ns_id AND r.hash = b.hash)
                     ORDER BY last_access ASC LIMIT ?2",
                )?;
                let rows = s.query_map(rusqlite::params![cutoff, max as i64], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut chosen = Vec::new();
            for (ns_id, raw, size) in rows {
                let Some(hash) = hash_from_db(&raw) else { continue };
                if self.pins.is_pinned(ns_id, &hash) {
                    report.skipped_pinned += 1;
                    continue;
                }
                tx.execute(
                    "UPDATE blobs SET state = 1 WHERE ns_id = ?1 AND hash = ?2 AND state = 0",
                    rusqlite::params![ns_id, raw],
                )?;
                report.candidate_blobs += 1;
                report.candidate_bytes += size;
                chosen.push(Candidate { ns_id, hash, size });
            }
            if opts.dry_run {
                tx.rollback()?;
            } else {
                tx.commit()?;
            }
            Ok(chosen)
        })?;
        fault::hit("gc.after_mark");

        if !opts.dry_run {
            for c in &candidates {
                if self.delete_claimed_blob(c.ns_id, &c.hash)? {
                    report.deleted_blobs += 1;
                    report.deleted_bytes += c.size;
                } else {
                    report.skipped_pinned += 1;
                }
            }
            let k = &self.counters;
            k.gc_runs.fetch_add(1, Ordering::Relaxed);
            k.gc_last_run_unix.store(now, Ordering::Relaxed);
            k.gc_deleted_blobs
                .fetch_add(report.deleted_blobs, Ordering::Relaxed);
            k.gc_deleted_bytes
                .fetch_add(report.deleted_bytes, Ordering::Relaxed);
            k.gc_evicted_actions.fetch_add(
                report.evicted_actions + report.expired_actions,
                Ordering::Relaxed,
            );
        }
        report.used_bytes_after = self
            .accounting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .used;
        Ok(report)
    }

    fn flush_access_for_gc(&self) -> Result<()> {
        // Recent reads must count as recent before candidates are chosen.
        self.flush_access().map(|_| ())
    }

    /// Re-hash one visible blob under its stripe; quarantine it if corrupt.
    fn check_and_quarantine(
        &self,
        ns_id: i64,
        hash: &Hash,
        size: u64,
        dry_run: bool,
    ) -> Result<VerifyOutcome> {
        let _g = self.stripes.lock(ns_id, hash);
        let path = self.paths.blob(ns_id, hash);
        let digest = Digest::new(*hash, size);
        let outcome = match crate::blobs::file_len(&path)? {
            None => VerifyOutcome::Missing,
            Some(len) if len != size => VerifyOutcome::Corrupt,
            Some(_) => {
                if hash_file(&path)? == digest {
                    VerifyOutcome::Ok
                } else {
                    VerifyOutcome::Corrupt
                }
            }
        };
        if outcome != VerifyOutcome::Ok {
            self.counters
                .corruption_events
                .fetch_add(1, Ordering::Relaxed);
            tracing::warn!(digest = %digest, ?outcome, "blob failed verification");
            if !dry_run {
                self.remove_bad_blob(ns_id, hash, size, &path, outcome == VerifyOutcome::Corrupt)?;
            }
        }
        Ok(outcome)
    }

    /// Drop a bad blob's row together with every action that references it
    /// (one transaction), then move the file to quarantine. Caller holds the stripe.
    fn remove_bad_blob(
        &self,
        ns_id: i64,
        hash: &Hash,
        size: u64,
        path: &Path,
        keep_file: bool,
    ) -> Result<u64> {
        let raw = hash.as_bytes().as_slice();
        let invalidated = self.db.write(|c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let n = tx.execute(
                "DELETE FROM actions WHERE (ns_id, key) IN
                   (SELECT ns_id, key FROM action_refs WHERE ns_id = ?1 AND hash = ?2)",
                rusqlite::params![ns_id, raw],
            )?;
            let removed = tx.execute(
                "DELETE FROM blobs WHERE ns_id = ?1 AND hash = ?2",
                rusqlite::params![ns_id, raw],
            )?;
            tx.commit()?;
            Ok((n as u64, removed))
        })?;
        if invalidated.1 > 0 {
            self.account_removed(ns_id, size);
        }
        if keep_file && path.exists() {
            let q = self
                .paths
                .quarantine
                .join(format!("{ns_id}-{}-{}", hash.to_hex(), self.now()));
            fs::rename(path, &q).map_err(io_err("quarantine blob"))?;
        }
        Ok(invalidated.0)
    }

    fn scrub(&self, dry_run: bool, max_blobs: usize) -> Result<ScrubReport> {
        let mut report = ScrubReport {
            dry_run,
            ..ScrubReport::default()
        };
        let start = self
            .scrub_cursor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or((i64::MIN, Vec::new()));
        // `usize::MAX` (offline "scan everything") must not wrap to a negative LIMIT.
        let limit = max_blobs.clamp(1, i64::MAX as usize);
        let batch: Vec<(i64, Vec<u8>, u64)> = self.db.read(|c| {
            let mut s = c.prepare(
                "SELECT ns_id, hash, size FROM blobs
                 WHERE state = 0 AND (ns_id > ?1 OR (ns_id = ?1 AND hash > ?2))
                 ORDER BY ns_id, hash LIMIT ?3",
            )?;
            let rows = s.query_map(rusqlite::params![start.0, start.1, limit as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        report.completed_cycle = batch.len() < limit;
        let mut last = None;
        for (ns_id, raw, size) in batch {
            let Some(hash) = hash_from_db(&raw) else {
                continue;
            };
            report.scanned += 1;
            self.counters
                .scrub_blobs_checked
                .fetch_add(1, Ordering::Relaxed);
            let outcome = self.check_and_quarantine(ns_id, &hash, size, dry_run)?;
            match outcome {
                VerifyOutcome::Ok => {}
                VerifyOutcome::Corrupt => {
                    report.corrupt += 1;
                    if !dry_run {
                        report.quarantined += 1;
                    }
                }
                VerifyOutcome::Missing => report.missing += 1,
            }
            last = Some((ns_id, raw));
        }
        if !dry_run {
            *self
                .scrub_cursor
                .lock()
                .unwrap_or_else(PoisonError::into_inner) =
                if report.completed_cycle { None } else { last };
        }
        Ok(report)
    }

    pub(crate) fn reconcile(&self, dry_run: bool) -> Result<ReconcileReport> {
        let mut report = ReconcileReport {
            dry_run,
            ..ReconcileReport::default()
        };
        // 1. Files without rows.
        for ns_entry in fs::read_dir(&self.paths.cas).map_err(io_err("list cas"))? {
            let ns_entry = ns_entry.map_err(io_err("list cas"))?;
            let Some(ns_id) = ns_entry
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<i64>().ok())
            else {
                report.unknown_files += 1;
                continue;
            };
            for file in walk_files(&ns_entry.path())? {
                report.files_scanned += 1;
                let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
                let Ok(hash) = Hash::parse_hex(name) else {
                    report.unknown_files += 1;
                    continue;
                };
                if self.paths.blob(ns_id, &hash) != file {
                    report.unknown_files += 1;
                    continue;
                }
                let _g = self.stripes.lock(ns_id, &hash);
                let has_row: bool = self.db.read(|c| {
                    Ok(c.query_row(
                        "SELECT 1 FROM blobs WHERE ns_id = ?1 AND hash = ?2",
                        rusqlite::params![ns_id, hash.as_bytes().as_slice()],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some())
                })?;
                if !has_row {
                    report.orphan_files += 1;
                    if !dry_run {
                        fs::remove_file(&file).map_err(io_err("remove orphan blob"))?;
                        report.orphan_files_removed += 1;
                    }
                }
            }
        }
        // 2. Rows without files.
        let rows: Vec<(i64, Vec<u8>, u64)> = self.db.read(|c| {
            let mut s = c.prepare("SELECT ns_id, hash, size FROM blobs WHERE state = 0")?;
            let rows = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        for (ns_id, raw, size) in rows {
            let Some(hash) = hash_from_db(&raw) else {
                continue;
            };
            let _g = self.stripes.lock(ns_id, &hash);
            let path = self.paths.blob(ns_id, &hash);
            if crate::blobs::file_len(&path)?.is_none() {
                report.missing_files += 1;
                if !dry_run {
                    report.actions_invalidated +=
                        self.remove_bad_blob(ns_id, &hash, size, &path, false)?;
                    report.rows_removed += 1;
                }
            }
        }
        Ok(report)
    }
}

/// All regular files below `dir` (the `aa/bb/<hash>` levels). Symlinks are
/// reported as files so they are classified as unknown, never followed.
fn walk_files(dir: &Path) -> Result<Vec<std::path::PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).map_err(io_err("list blob directory"))? {
            let e = e.map_err(io_err("list blob directory"))?;
            let ft = e.file_type().map_err(io_err("stat blob directory entry"))?;
            if ft.is_dir() {
                stack.push(e.path());
            } else {
                out.push(e.path());
            }
        }
    }
    Ok(out)
}
