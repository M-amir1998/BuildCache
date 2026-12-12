//! Versioned wire types for the `/v1` HTTP API, shared by server and client.
//! These are plain data: no HTTP or storage types leak in here.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::digest::Digest;
use crate::error::CoreError;
use crate::manifest::ActionResult;

/// Prefix of every versioned route.
pub const API_PREFIX: &str = "/v1";
/// Response header carrying the per-request correlation id.
pub const REQUEST_ID_HEADER: &str = "x-request-id";

/// A cache namespace (trust domain): `[a-z0-9][a-z0-9_-]{0,62}`.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Namespace(String);

impl Namespace {
    pub fn new(s: &str) -> Result<Self, CoreError> {
        let b = s.as_bytes();
        let ok = !b.is_empty()
            && b.len() <= 63
            && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
            && b.iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-' || *c == b'_');
        if ok {
            Ok(Namespace(s.to_owned()))
        } else {
            Err(CoreError::InvalidNamespace(
                "namespace must match [a-z0-9][a-z0-9_-]{0,62}".into(),
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Namespace {
    type Error = CoreError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Namespace::new(&s)
    }
}

impl From<Namespace> for String {
    fn from(n: Namespace) -> String {
        n.0
    }
}

impl FromStr for Namespace {
    type Err = CoreError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Namespace::new(s)
    }
}

impl fmt::Display for Namespace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for Namespace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Namespace({})", self.0)
    }
}

/// Machine-readable error codes. Retry guidance is part of the contract:
/// only `overloaded`, `unavailable` and `timeout` are retryable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    Unauthorized,
    Forbidden,
    NotFound,
    Conflict,
    MissingBlobs,
    DigestMismatch,
    PayloadTooLarge,
    InsufficientStorage,
    Overloaded,
    Timeout,
    Unavailable,
    Internal,
}

impl ErrorCode {
    /// The wire name (same as the serialized form).
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::BadRequest => "bad_request",
            ErrorCode::Unauthorized => "unauthorized",
            ErrorCode::Forbidden => "forbidden",
            ErrorCode::NotFound => "not_found",
            ErrorCode::Conflict => "conflict",
            ErrorCode::MissingBlobs => "missing_blobs",
            ErrorCode::DigestMismatch => "digest_mismatch",
            ErrorCode::PayloadTooLarge => "payload_too_large",
            ErrorCode::InsufficientStorage => "insufficient_storage",
            ErrorCode::Overloaded => "overloaded",
            ErrorCode::Timeout => "timeout",
            ErrorCode::Unavailable => "unavailable",
            ErrorCode::Internal => "internal",
        }
    }

    pub fn is_retryable(self) -> bool {
        matches!(
            self,
            ErrorCode::Overloaded | ErrorCode::Unavailable | ErrorCode::Timeout
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Blobs a manifest referenced that the namespace does not hold.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<Digest>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PutOutcome {
    /// The blob or action entry was newly published.
    Created,
    /// Identical content was already present; nothing changed.
    AlreadyPresent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutBlobResponse {
    pub digest: Digest,
    pub outcome: PutOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutActionResponse {
    pub manifest_digest: Digest,
    pub outcome: PutOutcome,
}

/// A stored action-cache entry as returned by `GET .../actions/{key}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionEntry {
    pub manifest: ActionResult,
    pub manifest_digest: Digest,
    /// Server-side publication time (seconds since the Unix epoch).
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
}

/// Result of a server-side re-hash of one blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyOutcome {
    /// The stored bytes match the digest.
    Ok,
    /// The stored bytes did not match; the blob was quarantined and every
    /// action referencing it was invalidated, so it can be uploaded again.
    Corrupt,
    /// No such blob (or its file was missing and the entry was dropped).
    Missing,
}

/// Body of `POST /v1/namespaces/{ns}/blobs/{hash}/{size}/verify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyResponse {
    pub digest: Digest,
    pub outcome: VerifyOutcome,
}

#[cfg(test)]
mod error_code_tests {
    use super::ErrorCode;

    #[test]
    fn as_str_matches_serialized_form() {
        for c in [
            ErrorCode::BadRequest,
            ErrorCode::Unauthorized,
            ErrorCode::Forbidden,
            ErrorCode::NotFound,
            ErrorCode::Conflict,
            ErrorCode::MissingBlobs,
            ErrorCode::DigestMismatch,
            ErrorCode::PayloadTooLarge,
            ErrorCode::InsufficientStorage,
            ErrorCode::Overloaded,
            ErrorCode::Timeout,
            ErrorCode::Unavailable,
            ErrorCode::Internal,
        ] {
            assert_eq!(
                serde_json::to_string(&c).unwrap(),
                format!("\"{}\"", c.as_str())
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespace_rules() {
        for ok in ["main", "ci-trusted", "pr_123", "0", &"a".repeat(63)] {
            assert!(Namespace::new(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "Main",
            "-x",
            "_x",
            "a/b",
            "a.b",
            "..",
            "con ",
            &"a".repeat(64),
        ] {
            assert!(Namespace::new(bad).is_err(), "{bad}");
        }
        assert!(serde_json::from_str::<Namespace>("\"ok\"").is_ok());
        assert!(serde_json::from_str::<Namespace>("\"NO\"").is_err());
    }

    #[test]
    fn error_codes_serialize_snake_case() {
        let body = ErrorBody {
            code: ErrorCode::MissingBlobs,
            message: "m".into(),
            request_id: None,
            missing: vec![],
        };
        assert_eq!(
            serde_json::to_string(&body).unwrap(),
            r#"{"code":"missing_blobs","message":"m"}"#
        );
        assert!(ErrorCode::Overloaded.is_retryable());
        assert!(!ErrorCode::DigestMismatch.is_retryable());
        assert!(!ErrorCode::Unauthorized.is_retryable());
    }
}
