//! Action cache: `(namespace, action key) → immutable result manifest`.
//!
//! Visibility boundary: an entry and its blob references are inserted in one
//! SQLite transaction, and only after every referenced blob is verified to be
//! visible (state `ready`, correct size, file present) in the same namespace.
//! Entries are never overwritten: republishing the identical manifest is a
//! no-op, a different manifest for the same key is a [`StorageError::Conflict`].

use std::sync::PoisonError;

use cache_core::protocol::ActionEntry;
use cache_core::{ActionKey, ActionResult, Digest, Namespace};
use rusqlite::{OptionalExtension, TransactionBehavior};

use crate::blobs::file_len;
use crate::error::{Result, StorageError};
use crate::{Inner, PutOutcome, Store, fault, hash_from_db};

impl Store {
    /// Publish a manifest for `key`. Returns the outcome and the manifest digest.
    pub async fn put_action(
        &self,
        ns: &Namespace,
        key: ActionKey,
        manifest: ActionResult,
    ) -> Result<(PutOutcome, Digest)> {
        manifest.validate()?;
        let ns_id = self.ns_id_or_create(ns).await?;
        self.blocking(move |inner| inner.put_action(ns_id, key, &manifest))
            .await
    }

    /// Look up a complete, valid entry. Returns `None` on a miss, including
    /// when the entry has expired or any referenced blob is no longer intact
    /// (such an entry is removed so that a rebuild can republish).
    pub async fn get_action(&self, ns: &Namespace, key: ActionKey) -> Result<Option<ActionEntry>> {
        let Some(ns_id) = self.ns_id(ns).await? else {
            return Ok(None);
        };
        self.blocking(move |inner| inner.get_action(ns_id, key))
            .await
    }

    /// Explicitly remove one entry. Blobs stay until GC finds them unreferenced.
    pub async fn invalidate_action(&self, ns: &Namespace, key: ActionKey) -> Result<bool> {
        let Some(ns_id) = self.ns_id(ns).await? else {
            return Ok(false);
        };
        self.blocking(move |inner| inner.delete_action(ns_id, &key))
            .await
    }

    /// Remove every action entry in a namespace. Returns the number removed.
    pub async fn invalidate_namespace(&self, ns: &Namespace) -> Result<u64> {
        let Some(ns_id) = self.ns_id(ns).await? else {
            return Ok(0);
        };
        self.blocking(move |inner| {
            inner
                .db
                .write(|c| Ok(c.execute("DELETE FROM actions WHERE ns_id = ?1", [ns_id])? as u64))
        })
        .await
    }
}

/// Raw `actions` row: manifest bytes, manifest hash, manifest size, created, expires.
type StoredAction = (Vec<u8>, Vec<u8>, u64, i64, Option<i64>);

impl Inner {
    fn put_action(
        &self,
        ns_id: i64,
        key: ActionKey,
        m: &ActionResult,
    ) -> Result<(PutOutcome, Digest)> {
        let bytes = m.canonical_bytes();
        let mdigest = Digest::of(&bytes);
        let refs = m.referenced_blobs();
        let now = self.now();
        let expires = self
            .cfg
            .action_ttl_secs
            .map(|t| now.saturating_add(t as i64));
        let key_bytes = key.0.as_bytes().as_slice();

        let outcome = self.db.write(|c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing: Option<(Vec<u8>, u64, Option<i64>)> = tx
                .query_row(
                    "SELECT manifest_hash, manifest_size, expires_at FROM actions WHERE ns_id = ?1 AND key = ?2",
                    rusqlite::params![ns_id, key_bytes],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if let Some((h, size, exp)) = existing {
                let expired = exp.is_some_and(|e| e <= now);
                if !expired {
                    let existing = Digest::new(
                        hash_from_db(&h).ok_or_else(|| StorageError::Corrupt("bad manifest hash".into()))?,
                        size,
                    );
                    if existing == mdigest {
                        return Ok(PutOutcome::AlreadyPresent);
                    }
                    return Err(StorageError::Conflict { existing });
                }
                tx.execute(
                    "DELETE FROM actions WHERE ns_id = ?1 AND key = ?2",
                    rusqlite::params![ns_id, key_bytes],
                )?;
            }

            let mut missing = Vec::new();
            {
                let mut q = tx.prepare_cached(
                    "SELECT size FROM blobs WHERE ns_id = ?1 AND hash = ?2 AND state = 0",
                )?;
                for d in &refs {
                    let size: Option<u64> = q
                        .query_row(rusqlite::params![ns_id, d.hash.as_bytes().as_slice()], |r| r.get(0))
                        .optional()?;
                    let present = size == Some(d.size_bytes)
                        && file_len(&self.paths.blob(ns_id, &d.hash))? == Some(d.size_bytes);
                    if !present {
                        missing.push(*d);
                    }
                }
            }
            if !missing.is_empty() {
                return Err(StorageError::MissingBlobs(missing));
            }

            tx.execute(
                "INSERT INTO actions(ns_id, key, manifest, manifest_hash, manifest_size, logical_bytes,
                                     created_at, last_access, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8)",
                rusqlite::params![
                    ns_id,
                    key_bytes,
                    bytes,
                    mdigest.hash.as_bytes().as_slice(),
                    mdigest.size_bytes,
                    m.logical_bytes(),
                    now,
                    expires
                ],
            )?;
            {
                let mut ins = tx.prepare_cached(
                    "INSERT INTO action_refs(ns_id, key, hash) VALUES (?1, ?2, ?3)",
                )?;
                for d in &refs {
                    ins.execute(rusqlite::params![ns_id, key_bytes, d.hash.as_bytes().as_slice()])?;
                }
            }
            fault::hit("action.before_commit");
            tx.commit()?;
            fault::hit("action.after_commit");
            Ok(PutOutcome::Created)
        })?;
        Ok((outcome, mdigest))
    }

    fn get_action(&self, ns_id: i64, key: ActionKey) -> Result<Option<ActionEntry>> {
        let row: Option<StoredAction> = self.db.read(|c| {
            Ok(c.query_row(
                "SELECT manifest, manifest_hash, manifest_size, created_at, expires_at
                 FROM actions WHERE ns_id = ?1 AND key = ?2",
                rusqlite::params![ns_id, key.0.as_bytes().as_slice()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?)
        })?;
        let Some((bytes, mhash, msize, created_at, expires_at)) = row else {
            return Ok(None);
        };
        if expires_at.is_some_and(|e| e <= self.now()) {
            return Ok(None);
        }
        let digest = Digest::of(&bytes);
        let stored = hash_from_db(&mhash).map(|h| Digest::new(h, msize));
        let manifest = match ActionResult::from_json(&bytes) {
            Ok(m) if stored == Some(digest) => m,
            _ => {
                tracing::warn!(key = %key, "stored manifest failed validation; invalidating entry");
                self.delete_action(ns_id, &key)?;
                return Ok(None);
            }
        };
        for d in manifest.referenced_blobs() {
            if !self.blob_is_intact(ns_id, &d)? {
                tracing::warn!(key = %key, blob = %d, "action references a missing blob; invalidating entry");
                self.delete_action(ns_id, &key)?;
                return Ok(None);
            }
        }
        {
            let mut t = self.touched.lock().unwrap_or_else(PoisonError::into_inner);
            if t.actions.len() < crate::MAX_TOUCHED {
                t.actions.insert((ns_id, key));
            }
            for d in manifest.referenced_blobs() {
                if t.blobs.len() < crate::MAX_TOUCHED {
                    t.blobs.insert((ns_id, d.hash));
                }
            }
        }
        Ok(Some(ActionEntry {
            manifest,
            manifest_digest: digest,
            created_at,
        }))
    }

    pub(crate) fn delete_action(&self, ns_id: i64, key: &ActionKey) -> Result<bool> {
        let n = self.db.write(|c| {
            Ok(c.execute(
                "DELETE FROM actions WHERE ns_id = ?1 AND key = ?2",
                rusqlite::params![ns_id, key.0.as_bytes().as_slice()],
            )?)
        })?;
        Ok(n > 0)
    }
}
