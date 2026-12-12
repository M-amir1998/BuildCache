//! SQLite metadata database.
//!
//! One writer connection and a small pool of reader connections, each behind
//! a `std::sync::Mutex`. All access happens on Tokio's blocking pool (bounded
//! by the store's semaphore), never on async worker threads. Transactions are
//! short: no transaction is ever held open across network or bulk file I/O.
//!
//! Durability settings: WAL journal, `synchronous=FULL` (a committed
//! transaction survives an OS crash, given an honest disk), foreign keys on,
//! and a busy timeout so transient contention waits instead of failing.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rusqlite::Connection;

use crate::error::{Result, StorageError};

/// Schema version this binary creates and understands.
pub const SCHEMA_VERSION: i64 = 1;

const MIGRATIONS: &[&str] = &[
    // v1: namespaces, blobs, actions and the references between them.
    r#"
    CREATE TABLE namespaces (
        id          INTEGER PRIMARY KEY,
        name        TEXT NOT NULL UNIQUE,
        created_at  INTEGER NOT NULL
    );

    -- state: 0 = ready (visible), 1 = deleting (claimed by GC, invisible)
    CREATE TABLE blobs (
        ns_id       INTEGER NOT NULL REFERENCES namespaces(id),
        hash        BLOB    NOT NULL CHECK (length(hash) = 32),
        size        INTEGER NOT NULL CHECK (size >= 0),
        state       INTEGER NOT NULL DEFAULT 0 CHECK (state IN (0, 1)),
        created_at  INTEGER NOT NULL,
        last_access INTEGER NOT NULL,
        PRIMARY KEY (ns_id, hash)
    ) WITHOUT ROWID;
    CREATE INDEX blobs_by_state_access ON blobs(state, last_access);

    CREATE TABLE actions (
        ns_id          INTEGER NOT NULL REFERENCES namespaces(id),
        key            BLOB    NOT NULL CHECK (length(key) = 32),
        manifest       BLOB    NOT NULL,
        manifest_hash  BLOB    NOT NULL CHECK (length(manifest_hash) = 32),
        manifest_size  INTEGER NOT NULL,
        logical_bytes  INTEGER NOT NULL,
        created_at     INTEGER NOT NULL,
        last_access    INTEGER NOT NULL,
        expires_at     INTEGER,
        PRIMARY KEY (ns_id, key)
    ) WITHOUT ROWID;
    CREATE INDEX actions_by_access ON actions(last_access);
    CREATE INDEX actions_by_expiry ON actions(expires_at) WHERE expires_at IS NOT NULL;

    -- A referenced blob row cannot be deleted (default NO ACTION foreign key),
    -- so the database itself refuses to drop bytes an action still needs.
    CREATE TABLE action_refs (
        ns_id INTEGER NOT NULL,
        key   BLOB    NOT NULL,
        hash  BLOB    NOT NULL,
        PRIMARY KEY (ns_id, key, hash),
        FOREIGN KEY (ns_id, key)  REFERENCES actions(ns_id, key) ON DELETE CASCADE,
        FOREIGN KEY (ns_id, hash) REFERENCES blobs(ns_id, hash)
    ) WITHOUT ROWID;
    CREATE INDEX action_refs_by_blob ON action_refs(ns_id, hash);
    "#,
];

#[derive(Debug)]
pub(crate) struct Db {
    writer: Mutex<Connection>,
    readers: Vec<Mutex<Connection>>,
    next: AtomicUsize,
}

impl Db {
    pub fn open(path: &Path, readers: usize) -> Result<Db> {
        let mut writer = Connection::open(path)?;
        configure(&writer)?;
        migrate(&mut writer)?;
        let mut pool = Vec::with_capacity(readers.max(1));
        for _ in 0..readers.max(1) {
            let c = Connection::open(path)?;
            configure(&c)?;
            pool.push(Mutex::new(c));
        }
        Ok(Db {
            writer: Mutex::new(writer),
            readers: pool,
            next: AtomicUsize::new(0),
        })
    }

    /// Run `f` with exclusive access to the writer connection.
    pub fn write<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut c = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut c)
    }

    /// Run `f` on one of the reader connections (WAL readers see the latest
    /// committed state as of their statement start).
    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let i = self.next.fetch_add(1, Ordering::Relaxed) % self.readers.len();
        let c = self.readers[i]
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        f(&c)
    }
}

fn configure(c: &Connection) -> Result<()> {
    c.busy_timeout(Duration::from_secs(5))?;
    c.pragma_update(None, "foreign_keys", true)?;
    let mode: String = c.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        tracing::warn!(%mode, "SQLite WAL mode unavailable; continuing with fallback journal");
    }
    c.pragma_update(None, "synchronous", "FULL")?;
    Ok(())
}

fn migrate(c: &mut Connection) -> Result<()> {
    let current: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if current > SCHEMA_VERSION {
        return Err(StorageError::SchemaTooNew {
            found: current,
            supported: SCHEMA_VERSION,
        });
    }
    for (i, sql) in MIGRATIONS.iter().enumerate() {
        let version = i as i64 + 1;
        if version <= current {
            continue;
        }
        let tx = c.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
        tracing::info!(version, "applied metadata schema migration");
    }
    Ok(())
}
