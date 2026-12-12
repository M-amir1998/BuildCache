//! HTTP handlers for the `/v1` API plus health, readiness and metrics.

use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{MatchedPath, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use cache_core::protocol::{
    ErrorCode, HealthResponse, PutActionResponse, PutBlobResponse, PutOutcome, REQUEST_ID_HEADER,
};
use cache_core::{ActionKey, ActionResult, Digest, Hash, Namespace};
use cache_storage::StorageError;
use futures_util::TryStreamExt;
use prometheus_client::metrics::gauge::Gauge;
use tokio::io::AsyncReadExt;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::io::StreamReader;

use crate::AppState;
use crate::auth::{Need, Principal};
use crate::error::{ApiError, REQUEST_ID};
use crate::metrics::{LookupLabels, OutcomeLabels, RejectLabels, RequestLabels, RouteLabels};

const DOWNLOAD_CHUNK: usize = 64 * 1024;

// ------------------------------------------------------------------ helpers

fn parse_blob_path(ns: &str, hash: &str, size: &str) -> Result<(Namespace, Digest), ApiError> {
    let ns = Namespace::new(ns)?;
    let digest = Digest::new(Hash::parse_hex(hash)?, Digest::parse_size(size)?);
    Ok((ns, digest))
}

/// Decrements a gauge when dropped, so cancelled requests are accounted for.
struct GaugeGuard(Gauge);

impl GaugeGuard {
    fn new(g: &Gauge) -> Self {
        g.inc();
        GaugeGuard(g.clone())
    }
}

impl Drop for GaugeGuard {
    fn drop(&mut self) {
        self.0.dec();
    }
}

async fn admit(
    app: &AppState,
    sem: &Arc<Semaphore>,
    reason: &'static str,
) -> Result<OwnedSemaphorePermit, ApiError> {
    let wait = Duration::from_millis(app.limits.queue_timeout_ms);
    match tokio::time::timeout(wait, Arc::clone(sem).acquire_owned()).await {
        Ok(Ok(p)) => Ok(p),
        _ => {
            app.metrics
                .admission_rejects
                .get_or_create(&RejectLabels { reason })
                .inc();
            Err(ApiError::new(
                ErrorCode::Overloaded,
                "server is busy; retry later",
            ))
        }
    }
}

fn storage_outcome(e: &StorageError) -> &'static str {
    match e {
        StorageError::TooLarge { .. } => "too_large",
        StorageError::LengthMismatch { .. } | StorageError::DigestMismatch { .. } => {
            "digest_mismatch"
        }
        StorageError::InsufficientStorage { .. } => "insufficient_storage",
        StorageError::MissingBlobs(_) => "missing_blobs",
        StorageError::Conflict { .. } => "conflict",
        StorageError::Invalid(_) => "invalid",
        StorageError::Source(_) => "client_error",
        _ => "internal_error",
    }
}

fn record_storage_error(app: &AppState, e: &StorageError) {
    if storage_outcome(e) == "internal_error" {
        app.metrics.storage_errors.inc();
    }
}

fn outcome_label(o: PutOutcome) -> &'static str {
    match o {
        PutOutcome::Created => "created",
        PutOutcome::AlreadyPresent => "already_present",
    }
}

fn put_status(o: PutOutcome) -> StatusCode {
    match o {
        PutOutcome::Created => StatusCode::CREATED,
        PutOutcome::AlreadyPresent => StatusCode::OK,
    }
}

// --------------------------------------------------------------- middleware

static REQUEST_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_request_id() -> String {
    static TAG: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let tag = *TAG.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() ^ (d.as_secs() as u32))
            .unwrap_or(0)
    });
    let n = REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{tag:08x}-{n:08x}")
}

/// Assigns a request id, records metrics and writes one structured log line.
pub async fn observe(State(app): State<AppState>, req: Request, next: Next) -> Response {
    let id = next_request_id();
    let method = req.method().to_string();
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|m| m.as_str().to_owned())
        .unwrap_or_else(|| "unmatched".into());
    let start = Instant::now();
    let mut resp = REQUEST_ID.scope(id.clone(), next.run(req)).await;
    let elapsed = start.elapsed();
    if let Ok(v) = HeaderValue::from_str(&id) {
        resp.headers_mut().insert(REQUEST_ID_HEADER, v);
    }
    let status = resp.status().as_u16();
    app.metrics
        .requests
        .get_or_create(&RequestLabels {
            method: method.clone(),
            route: route.clone(),
            status,
        })
        .inc();
    app.metrics
        .latency
        .get_or_create(&RouteLabels {
            route: route.clone(),
        })
        .observe(elapsed.as_secs_f64());
    tracing::info!(
        request_id = %id,
        method = %method,
        route = %route,
        status,
        duration_ms = elapsed.as_secs_f64() * 1000.0,
        "request"
    );
    resp
}

// ----------------------------------------------------------- health/metrics

pub async fn healthz() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".into(),
        version: env!("CARGO_PKG_VERSION").into(),
    })
}

pub async fn readyz(State(app): State<AppState>) -> Response {
    if app.ready.load(Ordering::SeqCst) {
        (
            StatusCode::OK,
            Json(serde_json::json!({ "status": "ready" })),
        )
            .into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "status": "not_ready" })),
        )
            .into_response()
    }
}

pub async fn metrics(
    State(app): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if app.auth.is_required() && !app.metrics_public {
        let h = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        app.auth.authenticate(h)?.require_admin()?;
    }
    if let Ok(s) = app.store.stats().await {
        let m = &app.metrics;
        m.stored_bytes.set(s.physical_bytes as i64);
        m.stored_blobs.set(s.blobs as i64);
        m.stored_actions.set(s.actions as i64);
        m.logical_bytes.set(s.logical_bytes as i64);
        m.capacity_bytes.set(s.capacity_bytes as i64);
        m.reserved_bytes.set(s.reserved_bytes as i64);
    }
    let body = app.metrics.encode();
    Ok((
        [(
            header::CONTENT_TYPE,
            "application/openmetrics-text; version=1.0.0; charset=utf-8",
        )],
        body,
    )
        .into_response())
}

pub async fn not_found() -> ApiError {
    ApiError::new(ErrorCode::NotFound, "no such route")
}

// -------------------------------------------------------------------- blobs

pub async fn head_blob(
    State(app): State<AppState>,
    principal: Principal,
    Path((ns, hash, size)): Path<(String, String, String)>,
) -> Result<Response, ApiError> {
    let (ns, digest) = parse_blob_path(&ns, &hash, &size)?;
    principal.require(&ns, Need::Read)?;
    match app.store.stat_blob(&ns, digest).await? {
        Some(len) => {
            app.metrics
                .lookups
                .get_or_create(&LookupLabels {
                    kind: "blob",
                    result: "hit",
                })
                .inc();
            Ok((
                StatusCode::OK,
                [
                    (header::CONTENT_LENGTH, len.to_string()),
                    (header::ETAG, format!("\"{}\"", digest.hash)),
                ],
            )
                .into_response())
        }
        None => {
            app.metrics
                .lookups
                .get_or_create(&LookupLabels {
                    kind: "blob",
                    result: "miss",
                })
                .inc();
            Err(ApiError::new(ErrorCode::NotFound, "blob not found"))
        }
    }
}

pub async fn get_blob(
    State(app): State<AppState>,
    principal: Principal,
    Path((ns, hash, size)): Path<(String, String, String)>,
) -> Result<Response, ApiError> {
    let (ns, digest) = parse_blob_path(&ns, &hash, &size)?;
    principal.require(&ns, Need::Read)?;
    let permit = admit(&app, &app.download_slots, "download_slots").await?;
    let Some(mut reader) = app.store.open_blob(&ns, digest).await? else {
        app.metrics
            .lookups
            .get_or_create(&LookupLabels {
                kind: "blob",
                result: "miss",
            })
            .inc();
        return Err(ApiError::new(ErrorCode::NotFound, "blob not found"));
    };
    app.metrics
        .lookups
        .get_or_create(&LookupLabels {
            kind: "blob",
            result: "hit",
        })
        .inc();

    // A producer task owns the file, the pin and the transfer permit. It
    // stops (releasing all three) when the client disconnects or the
    // transfer deadline passes, even if the client simply stops reading.
    let (tx, rx) = tokio::sync::mpsc::channel::<io::Result<Bytes>>(4);
    let deadline =
        tokio::time::Instant::now() + Duration::from_secs(app.limits.transfer_timeout_secs);
    let app2 = Arc::clone(&app);
    tokio::spawn(async move {
        let _permit = permit;
        let _active = GaugeGuard::new(&app2.metrics.active_downloads);
        loop {
            let mut chunk = vec![0u8; DOWNLOAD_CHUNK];
            let n = match reader.read(&mut chunk).await {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    break;
                }
            };
            chunk.truncate(n);
            match tokio::time::timeout_at(deadline, tx.send(Ok(Bytes::from(chunk)))).await {
                Ok(Ok(())) => app2.metrics.downloaded_bytes.inc_by(n as u64),
                _ => break,
            };
        }
    });
    let stream =
        futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|x| (x, rx)) });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, digest.size_bytes)
        .header(header::ETAG, format!("\"{}\"", digest.hash))
        .header(
            header::CACHE_CONTROL,
            "private, max-age=31536000, immutable",
        )
        .body(Body::from_stream(stream))
        .map_err(|_| ApiError::new(ErrorCode::Internal, "failed to build response"))
}

pub async fn put_blob(
    State(app): State<AppState>,
    principal: Principal,
    Path((ns, hash, size)): Path<(String, String, String)>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    let (ns, digest) = parse_blob_path(&ns, &hash, &size)?;
    principal.require(&ns, Need::Write)?;
    if digest.size_bytes > app.store.config().max_blob_bytes {
        app.metrics
            .blob_uploads
            .get_or_create(&OutcomeLabels {
                outcome: "too_large",
            })
            .inc();
        return Err(ApiError::new(
            ErrorCode::PayloadTooLarge,
            format!(
                "blob exceeds the {}-byte limit",
                app.store.config().max_blob_bytes
            ),
        ));
    }
    if let Some(cl) = headers.get(header::CONTENT_LENGTH) {
        let declared = cl.to_str().ok().and_then(|v| v.parse::<u64>().ok());
        if declared != Some(digest.size_bytes) {
            return Err(ApiError::new(
                ErrorCode::DigestMismatch,
                "Content-Length does not match the size in the digest",
            ));
        }
    }
    let _permit = admit(&app, &app.upload_slots, "upload_slots").await?;
    let _active = GaugeGuard::new(&app.metrics.active_uploads);

    let reader = StreamReader::new(body.into_data_stream().map_err(io::Error::other));
    let deadline = Duration::from_secs(app.limits.transfer_timeout_secs);
    let result = tokio::time::timeout(deadline, app.store.put_blob(&ns, digest, reader)).await;
    let outcome = match result {
        Err(_) => {
            app.metrics
                .blob_uploads
                .get_or_create(&OutcomeLabels { outcome: "timeout" })
                .inc();
            return Err(ApiError::new(
                ErrorCode::Timeout,
                "upload exceeded the transfer deadline",
            ));
        }
        Ok(Err(e)) => {
            app.metrics
                .blob_uploads
                .get_or_create(&OutcomeLabels {
                    outcome: storage_outcome(&e),
                })
                .inc();
            record_storage_error(&app, &e);
            return Err(e.into());
        }
        Ok(Ok(o)) => o,
    };
    app.metrics.uploaded_bytes.inc_by(digest.size_bytes);
    app.metrics
        .blob_uploads
        .get_or_create(&OutcomeLabels {
            outcome: outcome_label(outcome),
        })
        .inc();
    Ok((
        put_status(outcome),
        Json(PutBlobResponse { digest, outcome }),
    )
        .into_response())
}

// ------------------------------------------------------------------ actions

pub async fn get_action(
    State(app): State<AppState>,
    principal: Principal,
    Path((ns, key)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let ns = Namespace::new(&ns)?;
    let key = ActionKey::parse(&key)?;
    principal.require(&ns, Need::Read)?;
    match app.store.get_action(&ns, key).await {
        Ok(Some(entry)) => {
            app.metrics
                .lookups
                .get_or_create(&LookupLabels {
                    kind: "action",
                    result: "hit",
                })
                .inc();
            Ok(Json(entry).into_response())
        }
        Ok(None) => {
            app.metrics
                .lookups
                .get_or_create(&LookupLabels {
                    kind: "action",
                    result: "miss",
                })
                .inc();
            Err(ApiError::new(ErrorCode::NotFound, "action not found"))
        }
        Err(e) => {
            record_storage_error(&app, &e);
            Err(e.into())
        }
    }
}

pub async fn put_action(
    State(app): State<AppState>,
    principal: Principal,
    Path((ns, key)): Path<(String, String)>,
    body: Body,
) -> Result<Response, ApiError> {
    let ns = Namespace::new(&ns)?;
    let key = ActionKey::parse(&key)?;
    principal.require(&ns, Need::Write)?;
    let limit = app.limits.max_manifest_bytes;
    let deadline = Duration::from_secs(app.limits.transfer_timeout_secs);
    let bytes = match tokio::time::timeout(deadline, axum::body::to_bytes(body, limit)).await {
        Err(_) => {
            return Err(ApiError::new(
                ErrorCode::Timeout,
                "manifest upload timed out",
            ));
        }
        Ok(Err(_)) => {
            return Err(ApiError::new(
                ErrorCode::PayloadTooLarge,
                format!("manifest exceeds {limit} bytes or the body failed"),
            ));
        }
        Ok(Ok(b)) => b,
    };
    let manifest = ActionResult::from_json(&bytes)?;
    match app.store.put_action(&ns, key, manifest).await {
        Ok((outcome, manifest_digest)) => {
            app.metrics
                .action_publishes
                .get_or_create(&OutcomeLabels {
                    outcome: outcome_label(outcome),
                })
                .inc();
            Ok((
                put_status(outcome),
                Json(PutActionResponse {
                    manifest_digest,
                    outcome,
                }),
            )
                .into_response())
        }
        Err(e) => {
            app.metrics
                .action_publishes
                .get_or_create(&OutcomeLabels {
                    outcome: storage_outcome(&e),
                })
                .inc();
            record_storage_error(&app, &e);
            Err(e.into())
        }
    }
}

pub async fn delete_action(
    State(app): State<AppState>,
    principal: Principal,
    Path((ns, key)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let ns = Namespace::new(&ns)?;
    let key = ActionKey::parse(&key)?;
    principal.require(&ns, Need::Write)?;
    if app.store.invalidate_action(&ns, key).await? {
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        Err(ApiError::new(ErrorCode::NotFound, "action not found"))
    }
}

// -------------------------------------------------------------------- admin

pub async fn stats(
    State(app): State<AppState>,
    principal: Principal,
) -> Result<Response, ApiError> {
    principal.require_admin()?;
    Ok(Json(app.store.stats().await?).into_response())
}
