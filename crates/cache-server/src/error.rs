//! Mapping of every failure to a status code and a JSON error body.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use cache_core::protocol::{ErrorBody, ErrorCode};
use cache_core::{CoreError, Digest};
use cache_storage::StorageError;

tokio::task_local! {
    /// Request id of the request being handled (set by the middleware).
    pub static REQUEST_ID: String;
}

#[derive(Debug, Clone)]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
    pub missing: Vec<Digest>,
}

impl ApiError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        ApiError {
            code,
            message: message.into(),
            missing: Vec::new(),
        }
    }

    pub fn status(&self) -> StatusCode {
        match self.code {
            ErrorCode::BadRequest | ErrorCode::DigestMismatch => StatusCode::BAD_REQUEST,
            ErrorCode::Unauthorized => StatusCode::UNAUTHORIZED,
            ErrorCode::Forbidden => StatusCode::FORBIDDEN,
            ErrorCode::NotFound => StatusCode::NOT_FOUND,
            ErrorCode::Conflict => StatusCode::CONFLICT,
            ErrorCode::MissingBlobs => StatusCode::UNPROCESSABLE_ENTITY,
            ErrorCode::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            ErrorCode::InsufficientStorage => StatusCode::INSUFFICIENT_STORAGE,
            ErrorCode::Overloaded => StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Timeout => StatusCode::REQUEST_TIMEOUT,
            ErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl From<CoreError> for ApiError {
    fn from(e: CoreError) -> Self {
        ApiError::new(ErrorCode::BadRequest, e.to_string())
    }
}

impl From<StorageError> for ApiError {
    fn from(e: StorageError) -> Self {
        use StorageError as S;
        match e {
            S::TooLarge { .. } => ApiError::new(ErrorCode::PayloadTooLarge, e.to_string()),
            S::LengthMismatch { .. } | S::DigestMismatch { .. } => {
                ApiError::new(ErrorCode::DigestMismatch, e.to_string())
            }
            S::InsufficientStorage { .. } | S::NamespaceQuotaExceeded { .. } => {
                ApiError::new(ErrorCode::InsufficientStorage, e.to_string())
            }
            S::MissingBlobs(missing) => ApiError {
                code: ErrorCode::MissingBlobs,
                message: format!(
                    "{} referenced blob(s) must be uploaded first",
                    missing.len()
                ),
                missing,
            },
            S::Conflict { existing } => ApiError::new(
                ErrorCode::Conflict,
                format!("action already has a different result (manifest {existing})"),
            ),
            S::Invalid(core) => core.into(),
            S::Source(_) => ApiError::new(ErrorCode::BadRequest, "request body stream failed"),
            other => {
                // Internal details go to the log, not to the client.
                tracing::error!(error = %other, "storage failure");
                ApiError::new(ErrorCode::Internal, "internal storage error")
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        let body = ErrorBody {
            code: self.code,
            message: self.message,
            request_id: REQUEST_ID.try_with(Clone::clone).ok(),
            missing: self.missing,
        };
        let json = serde_json::to_vec(&body).unwrap_or_default();
        let mut resp = (status, json).into_response();
        resp.extensions_mut()
            .insert(crate::routes::Outcome(self.code.as_str()));
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        if self.code.is_retryable() {
            resp.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        resp
    }
}
