use cache_core::protocol::{ErrorBody, ErrorCode};
use cache_core::{CoreError, Digest};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("client configuration: {0}")]
    Config(String),
    /// The server could not be reached or did not answer in time.
    #[error("cache server unavailable: {0}")]
    Unavailable(String),
    #[error("server returned HTTP {status} ({code:?}): {message}", code = body.code, message = body.message)]
    Server { status: u16, body: ErrorBody },
    /// Downloaded bytes did not match the expected digest.
    #[error("integrity failure for {expected}: {detail}")]
    Integrity { expected: Digest, detail: String },
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("I/O error while trying to {op}: {source}")]
    Io {
        op: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Invalid(#[from] CoreError),
}

pub type Result<T, E = ClientError> = std::result::Result<T, E>;

impl ClientError {
    pub(crate) fn io(op: &'static str) -> impl FnOnce(std::io::Error) -> ClientError {
        move |source| ClientError::Io { op, source }
    }

    pub fn is_retryable(&self) -> bool {
        match self {
            ClientError::Unavailable(_) => true,
            ClientError::Server { body, .. } => body.code.is_retryable(),
            _ => false,
        }
    }

    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            ClientError::Server { body, .. } => Some(body.code),
            _ => None,
        }
    }
}

impl From<reqwest::Error> for ClientError {
    fn from(e: reqwest::Error) -> Self {
        // Bodies are read as raw bytes (JSON is parsed by us, compression is
        // not enabled), so a "decode" error can only be a transport failure
        // while reading the body, e.g. the connection closed mid-response.
        if e.is_connect() || e.is_timeout() || e.is_request() || e.is_body() || e.is_decode() {
            ClientError::Unavailable(e.to_string())
        } else {
            ClientError::Protocol(e.to_string())
        }
    }
}
