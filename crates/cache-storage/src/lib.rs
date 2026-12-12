//! Durable single-node storage for BuildCache: a filesystem content-addressable
//! blob store plus a SQLite metadata database.
//!
//! # On-disk layout
//!
//! ```text
//! <root>/
//!   LOCK                      exclusive OS file lock, held while a Store is open
//!   meta.db                   SQLite metadata (WAL mode)
//!   cas/<ns-id>/<aa>/<bb>/<hash>   immutable blob files (namespace-local CAS)
//!   tmp/                      upload staging files (same filesystem as cas/)
//!   quarantine/               blobs that failed a scrub, kept for inspection
//! ```
//!
//! No component of a filesystem path is ever taken from a request: the
//! namespace directory is the namespace's integer id and the file name is the
//! re-encoded hash of verified content.
//!
//! # Assumptions
//!
//! One active server per store root (enforced by the `LOCK` file), a local
//! filesystem with atomic rename within a volume, and no untrusted local
//! writers inside the root. Network filesystems are not supported.
#![forbid(unsafe_code)]

mod actions;
mod blobs;
mod db;
mod error;
mod fault;
mod gc;
mod sync;

use std::collections::HashMap;
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use cache_core::{ActionKey, Hash, Namespace};
use rusqlite::OptionalExtension;
use tokio::sync::Semaphore;

pub use blobs::BlobReader;
pub use cache_core::protocol::PutOutcome;
pub use db::SCHEMA_VERSION;
pub use error::{Result, StorageError};
pub use gc::{GcOptions, GcReport, ReconcileReport, ScrubReport, VerifyOutcome};
pub use sync::PinGuard;

use crate::db::Db;
use crate::error::io_err;
use crate::sync::{Pins, Stripes};

/// Storage limits and tuning. All sizes are bytes.
#[derive(Debug, Clone)]
pub struct StoreConfig {
    pub root: PathBuf,
    /// Maximum unique physical bytes across all namespaces (plus in-flight reservations).
    pub capacity_bytes: u64,
    /// Largest single blob accepted.
    pub max_blob_bytes: u64,
    /// Optional per-namespace physical byte quota.
    pub namespace_quota_bytes: Option<u64>,
    /// Maximum concurrent blocking storage tasks (SQLite + filesystem).
    pub blocking_tasks: usize,
    /// Number of SQLite reader connections.
    pub reader_connections: usize,
    /// Optional time-to-live for action entries.
    pub action_ttl_secs: Option<u64>,
    /// Unreferenced blobs younger than this are never collected, giving
    /// clients time to publish the action that references them.
    pub unreferenced_grace_secs: u64,
    /// GC starts evicting when usage exceeds this fraction of capacity...
    pub high_water: f64,
    /// ...and stops once usage is below this fraction.
    pub low_water: f64,
}

impl StoreConfig {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        StoreConfig {
            root: root.into(),
            capacity_bytes: 1 << 30,
            max_blob_bytes: 64 << 20,
            namespace_quota_bytes: None,
            blocking_tasks: 16,
            reader_connections: 4,
            action_ttl_secs: None,
            unreferenced_grace_secs: 15 * 60,
            high_water: 0.90,
            low_water: 0.75,
        }
    }

    fn validate(&self) -> Result<()> {
        let bad = |m: &str| Err(StorageError::Internal(format!("invalid store config: {m}")));
        if self.capacity_bytes == 0 {
            return bad("capacity_bytes must be > 0");
        }
        if self.max_blob_bytes == 0 || self.max_blob_bytes > self.capacity_bytes {
            return bad("max_blob_bytes must be > 0 and <= capacity_bytes");
        }
        if self.blocking_tasks == 0 {
            return bad("blocking_tasks must be > 0");
        }
        if !(0.0 < self.low_water && self.low_water < self.high_water && self.high_water <= 1.0) {
            return bad("require 0 < low_water < high_water <= 1");
        }
        Ok(())
    }
}

pub(crate) type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

fn system_clock() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub(crate) struct Paths {
    pub root: PathBuf,
    pub db: PathBuf,
    pub cas: PathBuf,
    pub tmp: PathBuf,
    pub quarantine: PathBuf,
}

impl Paths {
    fn new(root: &Path) -> Self {
        Paths {
            root: root.to_path_buf(),
            db: root.join("meta.db"),
            cas: root.join("cas"),
            tmp: root.join("tmp"),
            quarantine: root.join("quarantine"),
        }
    }

    /// Path of a blob file. Built only from an integer id and a validated hash.
    pub fn blob(&self, ns_id: i64, hash: &Hash) -> PathBuf {
        let hex = hash.to_hex();
        self.cas
            .join(ns_id.to_string())
            .join(&hex[0..2])
            .join(&hex[2..4])
            .join(hex)
    }
}

/// Byte accounting for admission control. `used` mirrors the sum of blob
/// sizes in the database (ready + deleting); `reserved` covers admitted
/// uploads that are still streaming.
#[derive(Debug, Default)]
pub(crate) struct Accounting {
    pub used: u64,
    pub reserved: u64,
    pub ns_used: HashMap<i64, u64>,
    pub ns_reserved: HashMap<i64, u64>,
}

/// Accesses not yet written to the database, with the time of the latest
/// access (so a late flush does not make old entries look recent).
#[derive(Debug, Default)]
pub(crate) struct Touched {
    pub blobs: HashMap<(i64, Hash), i64>,
    pub actions: HashMap<(i64, ActionKey), i64>,
}

impl Touched {
    pub fn blob(&mut self, ns_id: i64, hash: Hash, now: i64) {
        if self.blobs.len() < MAX_TOUCHED || self.blobs.contains_key(&(ns_id, hash)) {
            self.blobs.insert((ns_id, hash), now);
        }
    }

    pub fn action(&mut self, ns_id: i64, key: ActionKey, now: i64) {
        if self.actions.len() < MAX_TOUCHED || self.actions.contains_key(&(ns_id, key)) {
            self.actions.insert((ns_id, key), now);
        }
    }
}

pub(crate) const MAX_TOUCHED: usize = 100_000;

pub(crate) struct Inner {
    pub cfg: StoreConfig,
    pub paths: Paths,
    pub db: Db,
    pub stripes: Stripes,
    pub pins: Pins,
    pub accounting: Mutex<Accounting>,
    pub ns_cache: RwLock<HashMap<String, i64>>,
    pub touched: Mutex<Touched>,
    pub clock: Clock,
    pub counters: Counters,
    /// Serializes garbage-collection passes (one at a time).
    pub gc_lock: tokio::sync::Mutex<()>,
    /// Where the next bounded scrub pass resumes (hash order).
    pub scrub_cursor: Mutex<Option<(i64, Vec<u8>)>>,
    /// Set once this process wrote the open marker; only then may a clean
    /// close remove it (a failed open must not erase evidence of a crash).
    owns_marker: std::sync::atomic::AtomicBool,
    blocking: Semaphore,
    _lock: File,
}

/// Monotonic event counters exported as metrics by the server.
#[derive(Debug, Default)]
pub struct Counters {
    pub corruption_events: std::sync::atomic::AtomicU64,
    pub gc_runs: std::sync::atomic::AtomicU64,
    pub gc_deleted_blobs: std::sync::atomic::AtomicU64,
    pub gc_deleted_bytes: std::sync::atomic::AtomicU64,
    pub gc_evicted_actions: std::sync::atomic::AtomicU64,
    pub scrub_blobs_checked: std::sync::atomic::AtomicU64,
    /// Unix time of the last completed (non-dry-run) GC pass; 0 if none.
    pub gc_last_run_unix: std::sync::atomic::AtomicI64,
}

/// Point-in-time copy of [`Counters`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CounterSnapshot {
    pub corruption_events: u64,
    pub gc_runs: u64,
    pub gc_deleted_blobs: u64,
    pub gc_deleted_bytes: u64,
    pub gc_evicted_actions: u64,
    pub scrub_blobs_checked: u64,
    pub gc_last_run_unix: i64,
}

impl Drop for Inner {
    /// Clean close: everything is committed, so drop the marker that would
    /// make the next open run a full reconcile. (A crash skips this.)
    fn drop(&mut self) {
        if *self.owns_marker.get_mut() {
            let _ = fs::remove_file(self.paths.root.join(DIRTY_MARKER));
        }
    }
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inner")
            .field("root", &self.paths.root)
            .finish_non_exhaustive()
    }
}

/// Handle to an open store. Cheap to clone; all clones share one lock,
/// database and accounting state.
#[derive(Debug, Clone)]
pub struct Store {
    pub(crate) inner: Arc<Inner>,
}

/// Summary of what startup recovery found and fixed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RecoveryReport {
    pub stale_temp_files_removed: u64,
    pub pending_deletions_completed: u64,
    /// The previous process did not close the store (crash or kill), so a
    /// full reconcile ran.
    pub unclean_shutdown: bool,
    /// Blob files without metadata (a crash between publishing the file and
    /// committing its row) that the reconcile removed.
    pub orphan_files_removed: u64,
    /// Metadata rows without a file that the reconcile dropped.
    pub missing_rows_removed: u64,
}

/// Present while a process has the store open; removed on clean close.
const DIRTY_MARKER: &str = "OPEN";

/// Aggregate store statistics.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StoreStats {
    pub namespaces: u64,
    pub blobs: u64,
    pub physical_bytes: u64,
    pub reserved_bytes: u64,
    pub capacity_bytes: u64,
    pub actions: u64,
    pub logical_bytes: u64,
    pub active_pins: u64,
}

impl Store {
    /// Open (or create) a store, take the exclusive root lock, migrate the
    /// schema and run bounded startup recovery. Blocking: call it from
    /// `spawn_blocking` or before starting the async runtime.
    pub fn open(cfg: StoreConfig) -> Result<(Store, RecoveryReport)> {
        Self::open_with_clock(cfg, Arc::new(system_clock))
    }

    pub(crate) fn open_with_clock(
        cfg: StoreConfig,
        clock: Clock,
    ) -> Result<(Store, RecoveryReport)> {
        cfg.validate()?;
        fs::create_dir_all(&cfg.root).map_err(io_err("create store root"))?;
        let root = fs::canonicalize(&cfg.root).map_err(io_err("resolve store root"))?;
        let paths = Paths::new(&root);
        for d in [&paths.cas, &paths.tmp, &paths.quarantine] {
            fs::create_dir_all(d).map_err(io_err("create store directory"))?;
        }

        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("LOCK"))
            .map_err(io_err("open lock file"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(StorageError::Locked(root)),
            Err(TryLockError::Error(e)) => return Err(io_err("lock store root")(e)),
        }

        let db = Db::open(&paths.db, cfg.reader_connections)?;
        let inner = Inner {
            blocking: Semaphore::new(cfg.blocking_tasks),
            cfg,
            paths,
            db,
            stripes: Stripes::new(),
            pins: Pins::default(),
            accounting: Mutex::new(Accounting::default()),
            ns_cache: RwLock::new(HashMap::new()),
            touched: Mutex::new(Touched::default()),
            clock,
            counters: Counters::default(),
            gc_lock: tokio::sync::Mutex::new(()),
            scrub_cursor: Mutex::new(None),
            owns_marker: std::sync::atomic::AtomicBool::new(false),
            _lock: lock,
        };
        let store = Store {
            inner: Arc::new(inner),
        };
        let mut report = store.inner.recover()?;
        store.inner.reload_accounting()?;
        // A marker left behind means the last process died with the store
        // open. Normal startup stays bounded; only then walk the whole CAS.
        let marker = store.inner.paths.root.join(DIRTY_MARKER);
        if marker.exists() {
            report.unclean_shutdown = true;
            let r = store.inner.reconcile(false)?;
            report.orphan_files_removed = r.orphan_files_removed;
            report.missing_rows_removed = r.rows_removed;
        }
        fs::write(&marker, b"open\n").map_err(io_err("write open marker"))?;
        store
            .inner
            .owns_marker
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Ok((store, report))
    }

    pub fn config(&self) -> &StoreConfig {
        &self.inner.cfg
    }

    pub fn root(&self) -> &Path {
        &self.inner.paths.root
    }

    /// Run a blocking closure on Tokio's blocking pool, bounded by the store's
    /// semaphore so storage work cannot exhaust the blocking thread pool.
    pub(crate) async fn blocking<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Inner) -> Result<T> + Send + 'static,
    {
        let _permit = self
            .inner
            .blocking
            .acquire()
            .await
            .map_err(|_| StorageError::Internal("storage executor closed".into()))?;
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || f(&inner))
            .await
            .map_err(|e| StorageError::Internal(format!("storage task failed: {e}")))?
    }

    /// Look up a namespace id without creating it.
    pub(crate) async fn ns_id(&self, ns: &Namespace) -> Result<Option<i64>> {
        if let Some(id) = self.inner.cached_ns(ns) {
            return Ok(Some(id));
        }
        let name = ns.as_str().to_owned();
        self.blocking(move |inner| inner.lookup_ns(&name)).await
    }

    /// Look up or create a namespace id.
    pub(crate) async fn ns_id_or_create(&self, ns: &Namespace) -> Result<i64> {
        if let Some(id) = self.inner.cached_ns(ns) {
            return Ok(id);
        }
        let name = ns.as_str().to_owned();
        self.blocking(move |inner| inner.create_ns(&name)).await
    }

    /// Persist batched last-access timestamps. Best effort: losing these on a
    /// crash only makes eviction slightly less accurate.
    pub async fn flush_access(&self) -> Result<usize> {
        self.blocking(|inner| inner.flush_access()).await
    }

    pub async fn stats(&self) -> Result<StoreStats> {
        self.blocking(|inner| inner.stats()).await
    }

    pub fn counters(&self) -> CounterSnapshot {
        use std::sync::atomic::Ordering::Relaxed;
        let c = &self.inner.counters;
        CounterSnapshot {
            corruption_events: c.corruption_events.load(Relaxed),
            gc_runs: c.gc_runs.load(Relaxed),
            gc_deleted_blobs: c.gc_deleted_blobs.load(Relaxed),
            gc_deleted_bytes: c.gc_deleted_bytes.load(Relaxed),
            gc_evicted_actions: c.gc_evicted_actions.load(Relaxed),
            scrub_blobs_checked: c.scrub_blobs_checked.load(Relaxed),
            gc_last_run_unix: c.gc_last_run_unix.load(Relaxed),
        }
    }
}

impl Inner {
    pub(crate) fn now(&self) -> i64 {
        (self.clock)()
    }

    fn cached_ns(&self, ns: &Namespace) -> Option<i64> {
        self.ns_cache
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(ns.as_str())
            .copied()
    }

    pub(crate) fn lookup_ns(&self, name: &str) -> Result<Option<i64>> {
        let id: Option<i64> = self.db.read(|c| {
            Ok(
                c.query_row("SELECT id FROM namespaces WHERE name = ?1", [name], |r| {
                    r.get(0)
                })
                .optional()?,
            )
        })?;
        if let Some(id) = id {
            self.ns_cache
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(name.to_owned(), id);
        }
        Ok(id)
    }

    pub(crate) fn create_ns(&self, name: &str) -> Result<i64> {
        let now = self.now();
        let id: i64 = self.db.write(|c| {
            c.execute(
                "INSERT INTO namespaces(name, created_at) VALUES (?1, ?2) ON CONFLICT(name) DO NOTHING",
                rusqlite::params![name, now],
            )?;
            Ok(c.query_row("SELECT id FROM namespaces WHERE name = ?1", [name], |r| {
                r.get(0)
            })?)
        })?;
        self.ns_cache
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), id);
        Ok(id)
    }

    pub(crate) fn touch_blob(&self, ns_id: i64, hash: Hash) {
        let now = self.now();
        self.touched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .blob(ns_id, hash, now);
    }

    fn flush_access(&self) -> Result<usize> {
        let taken =
            std::mem::take(&mut *self.touched.lock().unwrap_or_else(PoisonError::into_inner));
        let n = taken.blobs.len() + taken.actions.len();
        if n == 0 {
            return Ok(0);
        }
        self.db.write(|c| {
            let tx = c.transaction()?;
            {
                let mut b = tx.prepare_cached(
                    "UPDATE blobs SET last_access = ?3 WHERE ns_id = ?1 AND hash = ?2 AND last_access < ?3",
                )?;
                for ((ns, h), at) in &taken.blobs {
                    b.execute(rusqlite::params![ns, h.as_bytes().as_slice(), at])?;
                }
                let mut a = tx.prepare_cached(
                    "UPDATE actions SET last_access = ?3 WHERE ns_id = ?1 AND key = ?2 AND last_access < ?3",
                )?;
                for ((ns, k), at) in &taken.actions {
                    a.execute(rusqlite::params![ns, k.0.as_bytes().as_slice(), at])?;
                }
            }
            tx.commit()?;
            Ok(())
        })?;
        Ok(n)
    }

    /// Bounded startup recovery. Safe to run repeatedly; touches nothing
    /// outside the store root.
    fn recover(&self) -> Result<RecoveryReport> {
        let mut report = RecoveryReport::default();
        // 1. Staging files. We hold the exclusive root lock, so nothing else
        //    can be writing them: every file in tmp/ is an abandoned upload.
        for entry in fs::read_dir(&self.paths.tmp).map_err(io_err("list staging directory"))? {
            let entry = entry.map_err(io_err("list staging directory"))?;
            let ft = entry.file_type().map_err(io_err("stat staging file"))?;
            if ft.is_file() {
                fs::remove_file(entry.path()).map_err(io_err("remove stale staging file"))?;
                report.stale_temp_files_removed += 1;
            }
        }
        // 2. Deletions claimed by GC before a crash: finish them.
        report.pending_deletions_completed = self.finish_pending_deletions()?;
        Ok(report)
    }

    pub(crate) fn finish_pending_deletions(&self) -> Result<u64> {
        let pending: Vec<(i64, Vec<u8>)> = self.db.read(|c| {
            let mut s = c.prepare("SELECT ns_id, hash FROM blobs WHERE state = 1")?;
            let rows = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        let mut n = 0;
        for (ns_id, raw) in pending {
            let Some(hash) = hash_from_db(&raw) else {
                continue;
            };
            if self.delete_claimed_blob(ns_id, &hash)? {
                n += 1;
            }
        }
        Ok(n)
    }

    /// Delete a blob whose row is in state `deleting`, unless it is pinned by
    /// a reader (then the claim is released). Holds the blob's stripe so it
    /// cannot interleave with a concurrent upload of the same content.
    pub(crate) fn delete_claimed_blob(&self, ns_id: i64, hash: &Hash) -> Result<bool> {
        let _g = self.stripes.lock(ns_id, hash);
        let state: Option<(i64, u64)> = self.db.read(|c| {
            Ok(c.query_row(
                "SELECT state, size FROM blobs WHERE ns_id = ?1 AND hash = ?2",
                rusqlite::params![ns_id, hash.as_bytes().as_slice()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })?;
        let Some((1, size)) = state else {
            return Ok(false); // resurrected by an upload, or already gone
        };
        if self.pins.is_pinned(ns_id, hash) {
            self.db.write(|c| {
                c.execute(
                    "UPDATE blobs SET state = 0 WHERE ns_id = ?1 AND hash = ?2 AND state = 1",
                    rusqlite::params![ns_id, hash.as_bytes().as_slice()],
                )?;
                Ok(())
            })?;
            return Ok(false);
        }
        let path = self.paths.blob(ns_id, hash);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_err("unlink blob")(e)),
        }
        fault::hit("gc.after_unlink");
        let deleted = self.db.write(|c| {
            Ok(c.execute(
                "DELETE FROM blobs WHERE ns_id = ?1 AND hash = ?2 AND state = 1",
                rusqlite::params![ns_id, hash.as_bytes().as_slice()],
            )?)
        })?;
        if deleted > 0 {
            self.account_removed(ns_id, size);
        }
        Ok(deleted > 0)
    }

    pub(crate) fn account_added(&self, ns_id: i64, size: u64) {
        let mut a = self
            .accounting
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        a.used += size;
        *a.ns_used.entry(ns_id).or_insert(0) += size;
    }

    pub(crate) fn account_removed(&self, ns_id: i64, size: u64) {
        let mut a = self
            .accounting
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        a.used = a.used.saturating_sub(size);
        if let Some(v) = a.ns_used.get_mut(&ns_id) {
            *v = v.saturating_sub(size);
        }
    }

    pub(crate) fn reload_accounting(&self) -> Result<()> {
        let per_ns: Vec<(i64, u64)> = self.db.read(|c| {
            let mut s =
                c.prepare("SELECT ns_id, COALESCE(SUM(size), 0) FROM blobs GROUP BY ns_id")?;
            let rows = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        let mut a = self
            .accounting
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        a.ns_used = per_ns.iter().copied().collect();
        a.used = per_ns.iter().map(|(_, s)| s).sum();
        Ok(())
    }

    fn stats(&self) -> Result<StoreStats> {
        let (namespaces, blobs, physical, actions, logical): (u64, u64, u64, u64, u64) =
            self.db.read(|c| {
                Ok(c.query_row(
                    "SELECT (SELECT COUNT(*) FROM namespaces),
                            (SELECT COUNT(*) FROM blobs),
                            (SELECT COALESCE(SUM(size), 0) FROM blobs),
                            (SELECT COUNT(*) FROM actions),
                            (SELECT COALESCE(SUM(logical_bytes), 0) FROM actions)",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )?)
            })?;
        let reserved = self
            .accounting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reserved;
        Ok(StoreStats {
            namespaces,
            blobs,
            physical_bytes: physical,
            reserved_bytes: reserved,
            capacity_bytes: self.cfg.capacity_bytes,
            actions,
            logical_bytes: logical,
            active_pins: self.pins.count() as u64,
        })
    }
}

pub(crate) fn hash_from_db(raw: &[u8]) -> Option<Hash> {
    let arr: [u8; 32] = raw.try_into().ok()?;
    Some(Hash::from_bytes(arr))
}

#[cfg(test)]
mod crash_tests;
#[cfg(test)]
mod tests;
