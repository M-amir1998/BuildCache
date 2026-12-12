//! BuildCache HTTP server: Axum routes over `cache-storage`, with token
//! authentication, admission control, metrics and graceful shutdown.
//!
//! Concurrency model: async handlers on Tokio worker threads; SQLite and
//! filesystem metadata work on the blocking pool (bounded inside the store);
//! uploads and downloads are admitted through bounded semaphores with a queue
//! timeout, and each transfer has a deadline. No lock is held across network
//! I/O.
#![forbid(unsafe_code)]

pub mod auth;
pub mod config;
pub mod error;
pub mod metrics;
pub(crate) mod routes;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Router;
use axum::routing::{get, post};
use cache_storage::{GcOptions, StorageError, Store};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, oneshot, watch};
use tokio::task::JoinHandle;

use crate::auth::Authenticator;
use crate::config::{ConfigError, GcSection, LimitsSection, ServerConfig};
use crate::metrics::Metrics;

#[derive(Debug, Error)]
pub enum ServerError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("storage: {0}")]
    Storage(#[from] StorageError),
    #[error("cannot bind {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        source: std::io::Error,
    },
    #[error("server I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("internal error: {0}")]
    Internal(String),
}

/// Shared state of a running server.
#[derive(Debug)]
pub struct App {
    pub store: Store,
    pub auth: Authenticator,
    pub metrics: Metrics,
    pub limits: LimitsSection,
    pub gc: GcSection,
    pub metrics_public: bool,
    pub upload_slots: Arc<Semaphore>,
    pub download_slots: Arc<Semaphore>,
    /// Readiness: false during startup recovery and once shutdown begins.
    pub ready: AtomicBool,
}

pub type AppState = Arc<App>;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(routes::healthz))
        .route("/readyz", get(routes::readyz))
        .route("/metrics", get(routes::metrics))
        .route(
            routes::BLOB_ROUTE,
            get(routes::get_blob)
                .head(routes::head_blob)
                .put(routes::put_blob),
        )
        .route(
            routes::ACTION_ROUTE,
            get(routes::get_action)
                .put(routes::put_action)
                .delete(routes::delete_action),
        )
        .route(routes::VERIFY_ROUTE, post(routes::verify_blob))
        .route("/v1/admin/stats", get(routes::stats))
        .route("/v1/admin/gc", post(routes::admin_gc))
        .route("/v1/admin/scrub", post(routes::admin_scrub))
        .route("/v1/admin/reconcile", post(routes::admin_reconcile))
        .fallback(routes::not_found)
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&state),
            routes::observe,
        ))
        .with_state(state)
}

/// A server running in the background (used by tests, benchmarks and `serve`).
#[derive(Debug)]
pub struct RunningServer {
    pub addr: SocketAddr,
    pub state: AppState,
    shutdown: Option<oneshot::Sender<()>>,
    join: JoinHandle<Result<(), ServerError>>,
}

impl RunningServer {
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Stop accepting connections, drain in-flight requests (bounded by
    /// `limits.shutdown_grace_secs`), flush metadata and release the store lock.
    pub async fn shutdown(mut self) -> Result<(), ServerError> {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        self.wait().await
    }

    /// Wait for the server to stop on its own.
    pub async fn wait(self) -> Result<(), ServerError> {
        self.join
            .await
            .map_err(|e| ServerError::Internal(format!("server task failed: {e}")))?
    }

    /// A sender that triggers shutdown when sent to or dropped.
    pub fn take_shutdown_trigger(&mut self) -> Option<oneshot::Sender<()>> {
        self.shutdown.take()
    }
}

/// Validate config, open the store, bind the listener and start serving.
pub async fn start(cfg: ServerConfig) -> Result<RunningServer, ServerError> {
    let tokens = cfg.validate()?;
    let store_cfg = cfg.store_config();
    let (store, report) = tokio::task::spawn_blocking(move || Store::open(store_cfg))
        .await
        .map_err(|e| ServerError::Internal(format!("store open task failed: {e}")))??;
    tracing::info!(
        root = %store.root().display(),
        stale_temp_files_removed = report.stale_temp_files_removed,
        pending_deletions_completed = report.pending_deletions_completed,
        unclean_shutdown = report.unclean_shutdown,
        orphan_files_removed = report.orphan_files_removed,
        missing_rows_removed = report.missing_rows_removed,
        "store opened"
    );
    let listener = TcpListener::bind(cfg.listen)
        .await
        .map_err(|source| ServerError::Bind {
            addr: cfg.listen,
            source,
        })?;
    let addr = listener.local_addr()?;
    let app = Arc::new(App {
        store,
        auth: Authenticator::new(tokens),
        metrics: Metrics::new(),
        limits: cfg.limits.clone(),
        gc: cfg.gc.clone(),
        metrics_public: cfg.metrics.public,
        upload_slots: Arc::new(Semaphore::new(cfg.limits.max_concurrent_uploads)),
        download_slots: Arc::new(Semaphore::new(cfg.limits.max_concurrent_downloads)),
        ready: AtomicBool::new(false),
    });
    let (tx, rx) = oneshot::channel();
    let join = tokio::spawn(serve(listener, Arc::clone(&app), rx));
    app.ready.store(true, Ordering::SeqCst);
    tracing::info!(%addr, auth = app.auth.is_required(), "listening");
    Ok(RunningServer {
        addr,
        state: app,
        shutdown: Some(tx),
        join,
    })
}

async fn serve(
    listener: TcpListener,
    app: AppState,
    stop: oneshot::Receiver<()>,
) -> Result<(), ServerError> {
    let (stopping_tx, stopping_rx) = watch::channel(false);
    let background = spawn_background(Arc::clone(&app), stopping_rx.clone());

    let app_sig = Arc::clone(&app);
    let signal = async move {
        let _ = stop.await;
        app_sig.ready.store(false, Ordering::SeqCst);
        tracing::info!("shutdown requested; draining in-flight requests");
        let _ = stopping_tx.send(true);
    };
    let grace = Duration::from_secs(app.limits.shutdown_grace_secs);
    let server = axum::serve(listener, router(Arc::clone(&app)))
        .with_graceful_shutdown(signal)
        .into_future();
    tokio::pin!(server);
    let mut stopping = stopping_rx;
    tokio::select! {
        r = &mut server => r?,
        _ = async {
            // Only `true` is ever sent, so any change means shutdown began.
            let _ = stopping.changed().await;
            tokio::time::sleep(grace).await;
        } => tracing::warn!("drain period elapsed; closing remaining connections"),
    }
    let _ = background.await;
    match app.store.flush_access().await {
        Ok(n) => tracing::info!(flushed = n, "final access-time flush"),
        Err(e) => tracing::warn!(error = %e, "final access-time flush failed"),
    }
    tracing::info!("server stopped");
    Ok(())
}

/// An interval whose first tick is one period from now (or never, if 0).
fn schedule(secs: u64) -> Option<tokio::time::Interval> {
    (secs > 0).then(|| {
        let period = Duration::from_secs(secs);
        let mut i = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        i.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        i
    })
}

async fn tick(i: &mut Option<tokio::time::Interval>) {
    match i {
        Some(i) => {
            i.tick().await;
        }
        None => std::future::pending::<()>().await,
    }
}

/// Access-time flushing plus the GC and scrub schedulers. A GC pass already
/// running (for example an admin request) makes the scheduled one skip.
fn spawn_background(app: AppState, mut stopping: watch::Receiver<bool>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut flush = tokio::time::interval(Duration::from_secs(10));
        flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut gc = schedule(app.gc.interval_secs);
        let mut scrub = schedule(app.gc.scrub_interval_secs);
        loop {
            tokio::select! {
                _ = flush.tick() => {
                    if let Err(e) = app.store.flush_access().await {
                        tracing::warn!(error = %e, "access-time flush failed");
                    }
                }
                _ = tick(&mut gc) => {
                    let opts = GcOptions {
                        dry_run: false,
                        max_deletions: app.gc.max_deletions_per_run,
                        reserve_bytes: 0,
                    };
                    let t = std::time::Instant::now();
                    match app.store.try_gc(opts).await {
                        Ok(Some(r)) => log_gc("scheduled", &r, t.elapsed()),
                        Ok(None) => tracing::debug!("scheduled gc skipped: a pass is running"),
                        Err(e) => tracing::warn!(error = %e, "scheduled gc failed"),
                    }
                }
                _ = tick(&mut scrub) => {
                    let t = std::time::Instant::now();
                    match app.store.scrub(false, app.gc.scrub_max_blobs_per_run).await {
                        Ok(r) => log_scrub("scheduled", &r, t.elapsed()),
                        Err(e) => tracing::warn!(error = %e, "scheduled scrub failed"),
                    }
                }
                _ = stopping.changed() => break,
            }
        }
    })
}

/// One structured line per GC pass (debug level when it changed nothing).
pub(crate) fn log_gc(trigger: &'static str, r: &cache_storage::GcReport, took: Duration) {
    macro_rules! emit {
        ($lvl:ident) => {
            tracing::$lvl!(
                trigger,
                dry_run = r.dry_run,
                expired_actions = r.expired_actions,
                evicted_actions = r.evicted_actions,
                candidate_blobs = r.candidate_blobs,
                deleted_blobs = r.deleted_blobs,
                deleted_bytes = r.deleted_bytes,
                skipped_pinned = r.skipped_pinned,
                used_bytes_before = r.used_bytes_before,
                used_bytes_after = r.used_bytes_after,
                duration_ms = took.as_secs_f64() * 1000.0,
                "gc"
            )
        };
    }
    if trigger == "admin" || r.deleted_blobs + r.evicted_actions + r.expired_actions > 0 {
        emit!(info);
    } else {
        emit!(debug);
    }
}

/// One structured line per scrub pass; a warning when it found damage.
pub(crate) fn log_scrub(trigger: &'static str, r: &cache_storage::ScrubReport, took: Duration) {
    macro_rules! emit {
        ($lvl:ident) => {
            tracing::$lvl!(
                trigger,
                dry_run = r.dry_run,
                scanned = r.scanned,
                corrupt = r.corrupt,
                missing = r.missing,
                quarantined = r.quarantined,
                completed_cycle = r.completed_cycle,
                duration_ms = took.as_secs_f64() * 1000.0,
                "scrub"
            )
        };
    }
    if r.corrupt + r.missing > 0 {
        emit!(warn);
    } else if trigger == "admin" {
        emit!(info);
    } else {
        emit!(debug);
    }
}

/// Run until Ctrl-C (or SIGTERM on Unix), then shut down gracefully.
pub async fn run_until_signal(cfg: ServerConfig) -> Result<(), ServerError> {
    let server = start(cfg).await?;
    shutdown_signal().await;
    server.shutdown().await
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = term => {},
    }
}

#[cfg(test)]
mod tests;
