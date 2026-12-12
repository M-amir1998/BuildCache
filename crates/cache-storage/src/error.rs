use std::io;
use std::path::PathBuf;

use cache_core::{CoreError, Digest};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("store root {0} is locked by another process")]
    Locked(PathBuf),
    #[error("database schema version {found} is newer than this binary supports ({supported})")]
    SchemaTooNew { found: i64, supported: i64 },
    #[error("blob of {size} bytes exceeds the {max}-byte limit")]
    TooLarge { size: u64, max: u64 },
    #[error("upload length mismatch: declared {expected} bytes, received {received}")]
    LengthMismatch { expected: u64, received: u64 },
    #[error("digest mismatch: declared {expected}, received {actual}")]
    DigestMismatch { expected: Digest, actual: Digest },
    #[error("insufficient storage: need {needed} bytes, {available} available")]
    InsufficientStorage { needed: u64, available: u64 },
    #[error("namespace quota exceeded: need {needed} bytes, {available} available")]
    NamespaceQuotaExceeded { needed: u64, available: u64 },
    #[error("{} referenced blob(s) are missing", .0.len())]
    MissingBlobs(Vec<Digest>),
    #[error("action already has a different result (existing manifest {existing})")]
    Conflict { existing: Digest },
    #[error(transparent)]
    Invalid(#[from] CoreError),
    /// The caller-provided byte stream failed (client disconnect, timeout).
    #[error("upload stream failed: {0}")]
    Source(#[source] io::Error),
    #[error("I/O error while trying to {op}: {source}")]
    Io {
        op: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("store is corrupt: {0}")]
    Corrupt(String),
    #[error("internal error: {0}")]
    Internal(String),
}

pub type Result<T, E = StorageError> = std::result::Result<T, E>;

pub(crate) fn io_err(op: &'static str) -> impl FnOnce(io::Error) -> StorageError {
    move |source| StorageError::Io { op, source }
}
