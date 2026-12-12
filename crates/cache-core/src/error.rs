use thiserror::Error;

/// Validation errors for the pure data model. None of these carry I/O state;
/// they describe why a value supplied by a caller or peer was rejected.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CoreError {
    #[error("invalid digest: {0}")]
    InvalidDigest(String),
    #[error("invalid action key: {0}")]
    InvalidActionKey(String),
    #[error("invalid namespace: {0}")]
    InvalidNamespace(String),
    #[error("invalid path {path:?}: {reason}")]
    InvalidPath { path: String, reason: &'static str },
    #[error("invalid manifest: {0}")]
    InvalidManifest(String),
    #[error("invalid action: {0}")]
    InvalidAction(String),
}

impl CoreError {
    pub(crate) fn path(path: &str, reason: &'static str) -> Self {
        // Bound the echoed value so a hostile path cannot blow up logs or responses.
        let mut shown: String = path.chars().take(128).collect();
        if shown.len() < path.len() {
            shown.push('…');
        }
        CoreError::InvalidPath {
            path: shown,
            reason,
        }
    }
}
