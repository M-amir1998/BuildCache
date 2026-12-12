//! Async HTTP client for the `/v1` protocol.
//!
//! * Every download is streamed into a temp file next to its destination,
//!   hashed while it arrives, and only renamed into place when length and
//!   SHA-256 match. A failed or interrupted download leaves nothing behind.
//! * Idempotent requests are retried only on transient failures (connection
//!   errors, timeouts, `overloaded`/`unavailable`/`timeout` responses) with
//!   bounded exponential backoff, jitter and an overall deadline. Auth
//!   failures, digest mismatches and conflicts are never retried.
//! * The client never executes or interprets downloaded content.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use cache_core::protocol::{
    ActionEntry, ErrorBody, ErrorCode, HealthResponse, PutActionResponse, PutBlobResponse,
    PutOutcome, VerifyOutcome, VerifyResponse,
};
use cache_core::{ActionKey, ActionResult, Digest, DigestHasher, Namespace};
use futures_util::StreamExt;
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;

use crate::error::{ClientError, Result};

/// Retry and timeout policy.
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
    /// Overall budget for one logical operation including retries.
    pub deadline: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        RetryPolicy {
            max_attempts: 4,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(2),
            deadline: Duration::from_secs(60),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Base URL, e.g. `http://127.0.0.1:8080`.
    pub server: String,
    pub namespace: Namespace,
    pub token: Option<String>,
    pub connect_timeout: Duration,
    /// Per-request timeout, including streaming the body.
    pub request_timeout: Duration,
    pub retry: RetryPolicy,
}

impl ClientConfig {
    pub fn new(server: impl Into<String>, namespace: Namespace) -> Self {
        ClientConfig {
            server: server.into(),
            namespace,
            token: None,
            connect_timeout: Duration::from_secs(3),
            request_timeout: Duration::from_secs(300),
            retry: RetryPolicy::default(),
        }
    }
}

#[derive(Clone)]
pub struct CacheClient {
    http: reqwest::Client,
    base: String,
    ns: Namespace,
    token: Option<String>,
    retry: RetryPolicy,
}

impl std::fmt::Debug for CacheClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CacheClient")
            .field("base", &self.base)
            .field("namespace", &self.ns)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl CacheClient {
    pub fn new(cfg: ClientConfig) -> Result<Self> {
        let base = cfg.server.trim_end_matches('/').to_owned();
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            return Err(ClientError::Config(
                "server URL must start with http:// or https://".into(),
            ));
        }
        if base.starts_with("https://") {
            return Err(ClientError::Config(
                "this build has no TLS support; use http:// to a local or proxied endpoint".into(),
            ));
        }
        let http = reqwest::Client::builder()
            .connect_timeout(cfg.connect_timeout)
            .timeout(cfg.request_timeout)
            .user_agent(concat!("buildcache-client/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| ClientError::Config(format!("cannot build HTTP client: {e}")))?;
        Ok(CacheClient {
            http,
            base,
            ns: cfg.namespace,
            token: cfg.token,
            retry: cfg.retry,
        })
    }

    pub fn namespace(&self) -> &Namespace {
        &self.ns
    }

    fn blob_url(&self, d: &Digest) -> String {
        format!(
            "{}/v1/namespaces/{}/blobs/{}/{}",
            self.base, self.ns, d.hash, d.size_bytes
        )
    }

    fn action_url(&self, k: &ActionKey) -> String {
        format!("{}/v1/namespaces/{}/actions/{}", self.base, self.ns, k)
    }

    fn request(&self, method: Method, url: &str) -> RequestBuilder {
        let rb = self.http.request(method, url);
        match &self.token {
            Some(t) => rb.bearer_auth(t),
            None => rb,
        }
    }

    /// Run `op` with bounded retries on transient failures.
    async fn retrying<T, F, Fut>(&self, mut op: F) -> Result<T>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let start = Instant::now();
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            match op().await {
                Ok(v) => return Ok(v),
                Err(e) if e.is_retryable() && attempt < self.retry.max_attempts => {
                    let delay = backoff(&self.retry, attempt);
                    if start.elapsed() + delay > self.retry.deadline {
                        return Err(e);
                    }
                    tracing::debug!(attempt, delay_ms = delay.as_millis() as u64, error = %e, "retrying");
                    tokio::time::sleep(delay).await;
                }
                Err(e) => return Err(e),
            }
        }
    }

    pub async fn health(&self) -> Result<HealthResponse> {
        self.retrying(|| async {
            let r = self
                .request(Method::GET, &format!("{}/healthz", self.base))
                .send()
                .await?;
            json_ok(r).await
        })
        .await
    }

    /// Authorized existence check.
    pub async fn has_blob(&self, d: &Digest) -> Result<bool> {
        self.retrying(|| async {
            let r = self.request(Method::HEAD, &self.blob_url(d)).send().await?;
            match r.status() {
                StatusCode::OK => Ok(true),
                StatusCode::NOT_FOUND => Ok(false),
                _ => Err(error_from(r).await),
            }
        })
        .await
    }

    pub async fn put_blob_bytes(&self, d: &Digest, data: Vec<u8>) -> Result<PutOutcome> {
        self.retrying(|| {
            let data = data.clone();
            async move {
                let r = self
                    .request(Method::PUT, &self.blob_url(d))
                    .header(reqwest::header::CONTENT_LENGTH, d.size_bytes)
                    .body(data)
                    .send()
                    .await?;
                Ok(json_ok::<PutBlobResponse>(r).await?.outcome)
            }
        })
        .await
    }

    /// Stream a file as a blob. The server re-hashes it, so a file that
    /// changed after `d` was computed is rejected with `digest_mismatch`.
    pub async fn put_blob_file(&self, d: &Digest, path: &Path) -> Result<PutOutcome> {
        self.retrying(|| async {
            let file = tokio::fs::File::open(path)
                .await
                .map_err(ClientError::io("open upload source"))?;
            let r = self
                .request(Method::PUT, &self.blob_url(d))
                .header(reqwest::header::CONTENT_LENGTH, d.size_bytes)
                .body(reqwest::Body::wrap_stream(ReaderStream::new(file)))
                .send()
                .await?;
            Ok(json_ok::<PutBlobResponse>(r).await?.outcome)
        })
        .await
    }

    /// Upload a file only if the server does not already have it.
    /// Returns `true` if bytes were sent.
    pub async fn ensure_blob_file(&self, d: &Digest, path: &Path) -> Result<bool> {
        if self.has_blob(d).await? {
            return Ok(false);
        }
        self.put_blob_file(d, path).await?;
        Ok(true)
    }

    /// Download a blob to `dest`, verifying length and SHA-256 before the
    /// file appears. Returns `false` on a miss. `dest` must not exist.
    pub async fn download_blob(&self, d: &Digest, dest: &Path) -> Result<bool> {
        let dir = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        self.retrying(|| async {
            let r = self.request(Method::GET, &self.blob_url(d)).send().await?;
            match r.status() {
                StatusCode::OK => {}
                StatusCode::NOT_FOUND => return Ok(false),
                _ => return Err(error_from(r).await),
            }
            if let Some(len) = r.content_length()
                && len != d.size_bytes
            {
                return Err(ClientError::Integrity {
                    expected: *d,
                    detail: format!("server announced {len} bytes"),
                });
            }
            let named = tempfile::Builder::new()
                .prefix(".bc-dl-")
                .tempfile_in(&dir)
                .map_err(ClientError::io("create download temp file"))?;
            let (file, temp_path) = named.into_parts();
            let mut file = tokio::fs::File::from_std(file);
            let mut hasher = DigestHasher::new();
            let mut stream = r.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk?;
                if hasher.len() + chunk.len() as u64 > d.size_bytes {
                    return Err(ClientError::Integrity {
                        expected: *d,
                        detail: "server sent more bytes than the digest size".into(),
                    });
                }
                hasher.update(&chunk);
                file.write_all(&chunk)
                    .await
                    .map_err(ClientError::io("write download"))?;
            }
            file.flush()
                .await
                .map_err(ClientError::io("flush download"))?;
            drop(file.into_std().await);
            let actual = hasher.finish();
            if actual != *d {
                return Err(ClientError::Integrity {
                    expected: *d,
                    detail: format!("received {actual}"),
                });
            }
            temp_path
                .persist_noclobber(dest)
                .map_err(|e| ClientError::Io {
                    op: "place verified download",
                    source: e.error,
                })?;
            Ok(true)
        })
        .await
    }

    /// Download a blob into memory (bounded by its declared size), verified.
    pub async fn get_blob_bytes(&self, d: &Digest) -> Result<Option<Vec<u8>>> {
        self.retrying(|| async {
            let r = self.request(Method::GET, &self.blob_url(d)).send().await?;
            match r.status() {
                StatusCode::OK => {}
                StatusCode::NOT_FOUND => return Ok(None),
                _ => return Err(error_from(r).await),
            }
            let mut out = Vec::with_capacity(d.size_bytes.min(1 << 20) as usize);
            let mut stream = r.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk?;
                if (out.len() + chunk.len()) as u64 > d.size_bytes {
                    return Err(ClientError::Integrity {
                        expected: *d,
                        detail: "server sent more bytes than the digest size".into(),
                    });
                }
                out.extend_from_slice(&chunk);
            }
            let actual = Digest::of(&out);
            if actual != *d {
                return Err(ClientError::Integrity {
                    expected: *d,
                    detail: format!("received {actual}"),
                });
            }
            Ok(Some(out))
        })
        .await
    }

    pub async fn get_action(&self, k: &ActionKey) -> Result<Option<ActionEntry>> {
        self.retrying(|| async {
            let r = self
                .request(Method::GET, &self.action_url(k))
                .send()
                .await?;
            if r.status() == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            let entry: ActionEntry = json_ok(r).await?;
            // Never trust the peer: re-validate the manifest structure.
            entry.manifest.validate().map_err(|e| {
                ClientError::Protocol(format!("server returned an invalid manifest: {e}"))
            })?;
            if entry.manifest.manifest_digest() != entry.manifest_digest {
                return Err(ClientError::Protocol(
                    "manifest digest does not match its content".into(),
                ));
            }
            Ok(Some(entry))
        })
        .await
    }

    pub async fn put_action(&self, k: &ActionKey, m: &ActionResult) -> Result<PutActionResponse> {
        let body = m.canonical_bytes();
        self.retrying(|| {
            let body = body.clone();
            async move {
                let r = self
                    .request(Method::PUT, &self.action_url(k))
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(body)
                    .send()
                    .await?;
                json_ok(r).await
            }
        })
        .await
    }

    pub async fn delete_action(&self, k: &ActionKey) -> Result<bool> {
        self.retrying(|| async {
            let r = self
                .request(Method::DELETE, &self.action_url(k))
                .send()
                .await?;
            match r.status() {
                StatusCode::NO_CONTENT => Ok(true),
                StatusCode::NOT_FOUND => Ok(false),
                _ => Err(error_from(r).await),
            }
        })
        .await
    }

    /// Ask the server to re-hash a blob, e.g. after a download failed digest
    /// verification. A corrupt server copy is quarantined and its actions are
    /// invalidated, so the result may be rebuilt and published again.
    pub async fn verify_blob(&self, d: &Digest) -> Result<VerifyOutcome> {
        let url = format!("{}/verify", self.blob_url(d));
        let r = self.request(Method::POST, &url).send().await?;
        let v: VerifyResponse = json_ok(r).await?;
        if v.digest != *d {
            return Err(ClientError::Protocol(
                "verify response names another digest".into(),
            ));
        }
        Ok(v.outcome)
    }

    /// Admin endpoints return arbitrary JSON documents.
    pub async fn admin_get(&self, path: &str) -> Result<serde_json::Value> {
        self.retrying(|| async {
            let r = self
                .request(Method::GET, &format!("{}{path}", self.base))
                .send()
                .await?;
            json_ok(r).await
        })
        .await
    }

    pub async fn admin_post(&self, path: &str) -> Result<serde_json::Value> {
        let r = self
            .request(Method::POST, &format!("{}{path}", self.base))
            .send()
            .await?;
        json_ok(r).await
    }
}

async fn json_ok<T: DeserializeOwned>(r: Response) -> Result<T> {
    if !r.status().is_success() {
        return Err(error_from(r).await);
    }
    let bytes = r.bytes().await?;
    serde_json::from_slice(&bytes)
        .map_err(|e| ClientError::Protocol(format!("unexpected response body: {e}")))
}

async fn error_from(r: Response) -> ClientError {
    let status = r.status().as_u16();
    // Bound how much of an error body we are willing to read.
    let body = match r.bytes().await {
        Ok(b) if b.len() <= 64 * 1024 => serde_json::from_slice::<ErrorBody>(&b).ok(),
        _ => None,
    };
    let body = body.unwrap_or_else(|| ErrorBody {
        code: match status {
            401 => ErrorCode::Unauthorized,
            403 => ErrorCode::Forbidden,
            404 => ErrorCode::NotFound,
            408 => ErrorCode::Timeout,
            503 => ErrorCode::Unavailable,
            _ => ErrorCode::Internal,
        },
        message: format!("HTTP {status}"),
        request_id: None,
        missing: vec![],
    });
    ClientError::Server { status, body }
}

static JITTER: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);

/// Exponential backoff with "full jitter": uniform in [delay/2, delay].
fn backoff(p: &RetryPolicy, attempt: u32) -> Duration {
    let exp = p
        .base_delay
        .saturating_mul(1u32 << attempt.min(16).saturating_sub(1));
    let capped = exp.min(p.max_delay);
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::from(d.subsec_nanos()))
        .unwrap_or(0);
    let mut x = JITTER.load(Ordering::Relaxed) ^ seed;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    JITTER.store(x, Ordering::Relaxed);
    let half = capped / 2;
    half + Duration::from_nanos(x % (half.as_nanos() as u64 + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_is_bounded() {
        let p = RetryPolicy::default();
        for attempt in 1..20 {
            let d = backoff(&p, attempt);
            assert!(d <= p.max_delay, "{d:?}");
            assert!(d >= Duration::from_millis(50));
        }
    }
}
