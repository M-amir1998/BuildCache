//! HTTP handlers for the `/v1` API plus health, readiness and metrics.

use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{MatchedPath, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use cache_core::protocol::{
    ErrorCode, HealthResponse, PutActionResponse, PutBlobResponse, PutOutcome, REQUEST_ID_HEADER,
    VerifyResponse,
};
use cache_core::{ActionKey, ActionResult, Digest, Hash, Namespace};
use cache_storage::{GcOptions, StorageError};
use futures_util::TryStreamExt;
use prometheus_client::metrics::gauge::Gauge;
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::io::StreamReader;

use crate::AppState;
use crate::auth::{Need, Principal};
use crate::error::{ApiError, REQUEST_ID};
use crate::metrics::{
    LookupLabels, OutcomeLabels, RejectLabels, RequestLabels, RouteLabels, method_label,
};

const DOWNLOAD_CHUNK: usize = 64 * 1024;

pub(crate) const BLOB_ROUTE: &str = "/v1/namespaces/{ns}/blobs/{hash}/{size}";
pub(crate) const VERIFY_ROUTE: &str = "/v1/namespaces/{ns}/blobs/{hash}/{size}/verify";
pub(crate) const ACTION_ROUTE: &str = "/v1/namespaces/{ns}/actions/{key}";

/// What a request achieved, recorded by the handler (or by [`ApiError`]) in
/// the response extensions for the access log. Always a fixed string.
#[derive(Debug, Clone, Copy)]
pub struct Outcome(pub &'static str);

fn with_outcome(mut r: Response, o: &'static str) -> Response {
    r.extensions_mut().insert(Outcome(o));
    r
}

/// Fixed operation name for the access log.
fn operation(method: &axum::http::Method, route: &str) -> &'static str {
    match (method.as_str(), route) {
        ("GET", "/healthz") => "healthz",
        ("GET", "/readyz") => "readyz",
        ("GET", "/metrics") => "metrics",
        ("HEAD", BLOB_ROUTE) => "stat_blob",
        ("GET", BLOB_ROUTE) => "get_blob",
        ("PUT", BLOB_ROUTE) => "put_blob",
        ("POST", VERIFY_ROUTE) => "verify_blob",
        ("GET", ACTION_ROUTE) => "get_action",
        ("PUT", ACTION_ROUTE) => "put_action",
        ("DELETE", ACTION_ROUTE) => "delete_action",
        ("GET", "/v1/admin/stats") => "admin_stats",
        ("POST", "/v1/admin/gc") => "admin_gc",
        ("POST", "/v1/admin/scrub") => "admin_scrub",
        ("POST", "/v1/admin/reconcile") => "admin_reconcile",
        _ => "other",
    }
}

/// The namespace in a `/v1/namespaces/{ns}/...` path, only if it is valid
/// (so arbitrary client strings never reach the log).
fn namespace_of(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/v1/namespaces/")?;
    let ns = rest.split('/').next()?;
    Namespace::new(ns).ok().map(|n| n.as_str().to_owned())
}

fn content_length(h: &HeaderMap) -> u64 {
    h.get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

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
        StorageError::NamespaceQuotaExceeded { .. } => "namespace_quota",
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

/// Assigns a request id, records metrics and writes one structured log line
/// per request. Handler events are emitted inside a span that carries the
/// request id. Logged fields are bounded: fixed operation and outcome names,
/// a validated namespace, sizes and timings; never tokens, keys or content.
pub async fn observe(State(app): State<AppState>, req: Request, next: Next) -> Response {
    use tracing::Instrument;
    let id = next_request_id();
    let method = method_label(req.method());
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|m| m.as_str().to_owned())
        .unwrap_or_else(|| "unmatched".into());
    let op = operation(req.method(), &route);
    let ns = namespace_of(req.uri().path());
    let request_bytes = content_length(req.headers());
    let start = Instant::now();
    let span = tracing::info_span!("request", request_id = %id, op);
    let mut resp = REQUEST_ID
        .scope(id.clone(), next.run(req).instrument(span))
        .await;
    let elapsed = start.elapsed();
    if let Ok(v) = HeaderValue::from_str(&id) {
        resp.headers_mut().insert(REQUEST_ID_HEADER, v);
    }
    let status = resp.status().as_u16();
    let bytes = match method {
        "PUT" | "POST" => request_bytes,
        "GET" => content_length(resp.headers()),
        _ => 0,
    };
    let outcome = match resp.extensions().get::<Outcome>().map(|o| o.0) {
        Some("not_found") if matches!(op, "stat_blob" | "get_blob" | "get_action") => "miss",
        Some(o) => o,
        None if resp.status().is_success() => "ok",
        None => "error",
    };
    app.metrics
        .requests
        .get_or_create(&RequestLabels {
            method,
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
        op,
        method,
        route = %route,
        ns = ns.as_deref().unwrap_or(""),
        status,
        outcome,
        bytes,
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
    let stats = app.store.stats().await.ok();
    app.metrics.sync_store(stats.as_ref(), app.store.counters());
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
            Ok(with_outcome(
                (
                    StatusCode::OK,
                    [
                        (header::CONTENT_LENGTH, len.to_string()),
                        (header::ETAG, format!("\"{}\"", digest.hash)),
                    ],
                )
                    .into_response(),
                "hit",
            ))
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
        .map(|r| with_outcome(r, "hit"))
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
    // Every rejection below happens before the body is read. Each drains a
    // bounded amount first, so the client reads the status code instead of
    // a connection reset (which it would treat as a retryable outage).
    let mut reader = StreamReader::new(body.into_data_stream().map_err(io::Error::other));
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let early_drain = declared.unwrap_or(digest.size_bytes).min(MAX_DRAIN_BYTES);
    if digest.size_bytes > app.store.config().max_blob_bytes {
        app.metrics
            .blob_uploads
            .get_or_create(&OutcomeLabels {
                outcome: "too_large",
            })
            .inc();
        drain(&mut reader, early_drain).await;
        return Err(ApiError::new(
            ErrorCode::PayloadTooLarge,
            format!(
                "blob exceeds the {}-byte limit",
                app.store.config().max_blob_bytes
            ),
        ));
    }
    if headers.contains_key(header::CONTENT_LENGTH) && declared != Some(digest.size_bytes) {
        drain(&mut reader, early_drain).await;
        return Err(ApiError::new(
            ErrorCode::DigestMismatch,
            "Content-Length does not match the size in the digest",
        ));
    }
    let _permit = match admit(&app, &app.upload_slots, "upload_slots").await {
        Ok(p) => p,
        Err(e) => {
            drain(&mut reader, early_drain).await;
            return Err(e);
        }
    };
    let _active = GaugeGuard::new(&app.metrics.active_uploads);

    let deadline = Duration::from_secs(app.limits.transfer_timeout_secs);
    let result = tokio::time::timeout(deadline, app.store.put_blob(&ns, digest, &mut reader)).await;
    if let Ok(Err(
        StorageError::InsufficientStorage { .. } | StorageError::NamespaceQuotaExceeded { .. },
    )) = &result
    {
        // Rejected before the body was read. Consume it (bounded by the
        // digest size, already checked against the blob limit, and by time)
        // so the client reads the 507 instead of a connection reset.
        drain(&mut reader, digest.size_bytes).await;
    }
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
    Ok(with_outcome(
        (
            put_status(outcome),
            Json(PutBlobResponse { digest, outcome }),
        )
            .into_response(),
        outcome_label(outcome),
    ))
}

/// Bytes of an oversized request body read and discarded before replying, so
/// the client receives the error status instead of a connection reset.
const MAX_DRAIN_BYTES: u64 = 8 * 1024 * 1024;

/// Collect a body of at most `limit` bytes. A larger body is drained
/// (bounded) and rejected with 413.
async fn read_limited(body: Body, limit: usize) -> Result<Bytes, ApiError> {
    let mut stream = body.into_data_stream();
    let mut buf = Vec::new();
    while let Some(chunk) = stream
        .try_next()
        .await
        .map_err(|_| ApiError::new(ErrorCode::BadRequest, "request body stream failed"))?
    {
        if buf.len() + chunk.len() > limit {
            let reader = StreamReader::new(stream.map_err(io::Error::other));
            tokio::pin!(reader);
            drain(&mut reader, MAX_DRAIN_BYTES).await;
            return Err(ApiError::new(
                ErrorCode::PayloadTooLarge,
                format!("manifest exceeds {limit} bytes"),
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(buf))
}

/// Read and discard up to `limit` bytes of a request body, for at most 5 s.
async fn drain<R: tokio::io::AsyncRead + Unpin>(reader: &mut R, limit: u64) {
    let sink = async {
        let mut take = reader.take(limit);
        let _ = tokio::io::copy(&mut take, &mut tokio::io::sink()).await;
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), sink).await;
}

/// Re-hash one blob on the server. Clients call this after a downloaded blob
/// failed digest verification; a corrupt copy is quarantined and its actions
/// invalidated, so the client may rebuild and publish again. Requires read
/// access: the server decides from its own hash, never from the caller.
pub async fn verify_blob(
    State(app): State<AppState>,
    principal: Principal,
    Path((ns, hash, size)): Path<(String, String, String)>,
) -> Result<Response, ApiError> {
    let (ns, digest) = parse_blob_path(&ns, &hash, &size)?;
    principal.require(&ns, Need::Read)?;
    // A re-hash reads the whole blob, like a download: it takes a download
    // slot so read-scope callers cannot tie up the storage workers with it.
    let _permit = admit(&app, &app.download_slots, "download_slots").await?;
    let outcome = app.store.verify_blob(&ns, digest).await.inspect_err(|e| {
        record_storage_error(&app, e);
    })?;
    let label = match outcome {
        cache_core::protocol::VerifyOutcome::Ok => "ok",
        cache_core::protocol::VerifyOutcome::Corrupt => "corrupt",
        cache_core::protocol::VerifyOutcome::Missing => "missing",
    };
    app.metrics
        .blob_verifications
        .get_or_create(&OutcomeLabels { outcome: label })
        .inc();
    Ok(with_outcome(
        Json(VerifyResponse { digest, outcome }).into_response(),
        label,
    ))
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
            Ok(with_outcome(Json(entry).into_response(), "hit"))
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
    let bytes = match tokio::time::timeout(deadline, read_limited(body, limit)).await {
        Err(_) => {
            return Err(ApiError::new(
                ErrorCode::Timeout,
                "manifest upload timed out",
            ));
        }
        Ok(Err(e)) => return Err(e),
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
            Ok(with_outcome(
                (
                    put_status(outcome),
                    Json(PutActionResponse {
                        manifest_digest,
                        outcome,
                    }),
                )
                    .into_response(),
                outcome_label(outcome),
            ))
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
        Ok(with_outcome(
            StatusCode::NO_CONTENT.into_response(),
            "deleted",
        ))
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
    let stats = app.store.stats().await?;
    let mut v = serde_json::to_value(&stats)
        .map_err(|_| ApiError::new(ErrorCode::Internal, "failed to encode stats"))?;
    v["counters"] = serde_json::to_value(app.store.counters())
        .map_err(|_| ApiError::new(ErrorCode::Internal, "failed to encode stats"))?;
    Ok(Json(v).into_response())
}

#[derive(Debug, Deserialize)]
pub struct DryRun {
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize)]
pub struct ScrubParams {
    #[serde(default)]
    pub dry_run: bool,
    pub max_blobs: Option<usize>,
}

/// Upper bound for one scrub request so a single call cannot pin the
/// blocking pool for a long time.
const MAX_SCRUB_PER_REQUEST: usize = 100_000;

pub async fn admin_gc(
    State(app): State<AppState>,
    principal: Principal,
    Query(q): Query<DryRun>,
) -> Result<Response, ApiError> {
    principal.require_admin()?;
    let t = Instant::now();
    let report = app
        .store
        .gc(GcOptions {
            dry_run: q.dry_run,
            max_deletions: app.gc.max_deletions_per_run,
            reserve_bytes: 0,
        })
        .await?;
    crate::log_gc("admin", &report, t.elapsed());
    Ok(Json(report).into_response())
}

pub async fn admin_scrub(
    State(app): State<AppState>,
    principal: Principal,
    Query(q): Query<ScrubParams>,
) -> Result<Response, ApiError> {
    principal.require_admin()?;
    let max = q
        .max_blobs
        .unwrap_or(app.gc.scrub_max_blobs_per_run)
        .clamp(1, MAX_SCRUB_PER_REQUEST);
    let t = Instant::now();
    let report = app.store.scrub(q.dry_run, max).await?;
    crate::log_scrub("admin", &report, t.elapsed());
    Ok(Json(report).into_response())
}

pub async fn admin_reconcile(
    State(app): State<AppState>,
    principal: Principal,
    Query(q): Query<DryRun>,
) -> Result<Response, ApiError> {
    principal.require_admin()?;
    let t = Instant::now();
    let report = app.store.reconcile(q.dry_run).await?;
    tracing::info!(
        dry_run = report.dry_run,
        files_scanned = report.files_scanned,
        orphan_files = report.orphan_files,
        orphan_files_removed = report.orphan_files_removed,
        unknown_files = report.unknown_files,
        missing_files = report.missing_files,
        rows_removed = report.rows_removed,
        actions_invalidated = report.actions_invalidated,
        duration_ms = t.elapsed().as_secs_f64() * 1000.0,
        "reconcile"
    );
    Ok(Json(report).into_response())
}
