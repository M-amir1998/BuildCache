//! Prometheus metrics. Label values are bounded: route templates (not raw
//! paths), methods, status codes and small fixed enums. Namespaces and keys
//! are never used as labels.

use std::sync::atomic::AtomicU64;

use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::Registry;

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct RequestLabels {
    /// One of a fixed set (see [`method_label`]).
    pub method: &'static str,
    pub route: String,
    pub status: u16,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct RouteLabels {
    pub route: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct LookupLabels {
    /// `action` or `blob`
    pub kind: &'static str,
    /// `hit` or `miss`
    pub result: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct OutcomeLabels {
    pub outcome: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct RejectLabels {
    pub reason: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct BuildLabels {
    pub version: &'static str,
}

/// Clamp the HTTP method to a fixed label set so arbitrary extension
/// methods sent by clients cannot create new time series.
pub fn method_label(m: &axum::http::Method) -> &'static str {
    use axum::http::Method;
    match *m {
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::PUT => "PUT",
        Method::POST => "POST",
        Method::DELETE => "DELETE",
        _ => "OTHER",
    }
}

fn latency_histogram() -> Histogram {
    // 0.5 ms .. ~16 s
    Histogram::new(exponential_buckets(0.0005, 2.0, 16))
}

#[derive(Debug)]
pub struct Metrics {
    registry: Registry,
    pub requests: Family<RequestLabels, Counter>,
    pub latency: Family<RouteLabels, Histogram, fn() -> Histogram>,
    pub lookups: Family<LookupLabels, Counter>,
    pub blob_uploads: Family<OutcomeLabels, Counter>,
    pub action_publishes: Family<OutcomeLabels, Counter>,
    pub admission_rejects: Family<RejectLabels, Counter>,
    pub uploaded_bytes: Counter,
    pub downloaded_bytes: Counter,
    pub active_uploads: Gauge,
    pub active_downloads: Gauge,
    pub stored_bytes: Gauge,
    pub stored_blobs: Gauge,
    pub stored_actions: Gauge,
    pub logical_bytes: Gauge,
    pub capacity_bytes: Gauge,
    pub reserved_bytes: Gauge,
    pub storage_errors: Counter,
    pub gc_deleted_blobs: Counter,
    pub gc_deleted_bytes: Counter,
    pub gc_evicted_actions: Counter,
    pub gc_runs: Counter,
    pub corruption_events: Counter,
    pub blob_verifications: Family<OutcomeLabels, Counter>,
    pub scrub_blobs_checked: Counter,
    pub gc_last_run_timestamp: Gauge,
    /// `logical_bytes / stored_bytes` (1.0 when nothing is stored).
    pub dedup_ratio: Gauge<f64, AtomicU64>,
    pub build_info: Family<BuildLabels, Gauge>,
    pub start_time: Gauge,
    /// Serializes [`Metrics::sync_store`] so concurrent scrapes cannot apply
    /// the same storage-counter delta twice.
    sync: std::sync::Mutex<()>,
}

impl Metrics {
    pub fn new() -> Self {
        let mut registry = Registry::with_prefix("buildcache");
        let m = Metrics {
            requests: Family::default(),
            latency: Family::new_with_constructor(latency_histogram as fn() -> Histogram),
            lookups: Family::default(),
            blob_uploads: Family::default(),
            action_publishes: Family::default(),
            admission_rejects: Family::default(),
            uploaded_bytes: Counter::default(),
            downloaded_bytes: Counter::default(),
            active_uploads: Gauge::default(),
            active_downloads: Gauge::default(),
            stored_bytes: Gauge::default(),
            stored_blobs: Gauge::default(),
            stored_actions: Gauge::default(),
            logical_bytes: Gauge::default(),
            capacity_bytes: Gauge::default(),
            reserved_bytes: Gauge::default(),
            storage_errors: Counter::default(),
            gc_deleted_blobs: Counter::default(),
            gc_deleted_bytes: Counter::default(),
            gc_evicted_actions: Counter::default(),
            gc_runs: Counter::default(),
            corruption_events: Counter::default(),
            blob_verifications: Family::default(),
            scrub_blobs_checked: Counter::default(),
            gc_last_run_timestamp: Gauge::default(),
            dedup_ratio: Gauge::default(),
            build_info: Family::default(),
            start_time: Gauge::default(),
            sync: std::sync::Mutex::new(()),
            registry: Registry::default(),
        };
        registry.register(
            "http_requests",
            "HTTP requests by method, route template and status",
            m.requests.clone(),
        );
        registry.register(
            "http_request_duration_seconds",
            "HTTP request latency by route template",
            m.latency.clone(),
        );
        registry.register(
            "cache_lookups",
            "Cache lookups by kind (action|blob) and result (hit|miss)",
            m.lookups.clone(),
        );
        registry.register(
            "blob_uploads",
            "Blob upload outcomes",
            m.blob_uploads.clone(),
        );
        registry.register(
            "action_publishes",
            "Action publish outcomes",
            m.action_publishes.clone(),
        );
        registry.register(
            "admission_rejects",
            "Requests rejected by admission control",
            m.admission_rejects.clone(),
        );
        registry.register(
            "uploaded_bytes",
            "Verified bytes received in blob uploads",
            m.uploaded_bytes.clone(),
        );
        registry.register(
            "downloaded_bytes",
            "Bytes streamed to clients",
            m.downloaded_bytes.clone(),
        );
        registry.register(
            "active_uploads",
            "Blob uploads in progress",
            m.active_uploads.clone(),
        );
        registry.register(
            "active_downloads",
            "Blob downloads in progress",
            m.active_downloads.clone(),
        );
        registry.register(
            "stored_bytes",
            "Unique physical bytes stored (sum of blob sizes)",
            m.stored_bytes.clone(),
        );
        registry.register(
            "stored_blobs",
            "Number of stored blobs",
            m.stored_blobs.clone(),
        );
        registry.register(
            "stored_actions",
            "Number of action cache entries",
            m.stored_actions.clone(),
        );
        registry.register(
            "logical_bytes",
            "Sum of output sizes referenced by action entries (counts duplicates)",
            m.logical_bytes.clone(),
        );
        registry.register(
            "capacity_bytes",
            "Configured physical capacity",
            m.capacity_bytes.clone(),
        );
        registry.register(
            "reserved_bytes",
            "Capacity reserved by in-flight uploads",
            m.reserved_bytes.clone(),
        );
        registry.register(
            "storage_errors",
            "Internal storage errors",
            m.storage_errors.clone(),
        );
        registry.register(
            "gc_deleted_blobs",
            "Blobs deleted by garbage collection",
            m.gc_deleted_blobs.clone(),
        );
        registry.register(
            "gc_deleted_bytes",
            "Bytes reclaimed by garbage collection",
            m.gc_deleted_bytes.clone(),
        );
        registry.register(
            "gc_evicted_actions",
            "Action entries removed by expiry or eviction",
            m.gc_evicted_actions.clone(),
        );
        registry.register(
            "gc_runs",
            "Completed garbage collection passes",
            m.gc_runs.clone(),
        );
        registry.register(
            "corruption_events",
            "Blobs found missing or corrupt",
            m.corruption_events.clone(),
        );
        registry.register(
            "blob_verifications",
            "Server-side blob re-hashes requested by clients, by outcome (ok|corrupt|missing)",
            m.blob_verifications.clone(),
        );
        registry.register(
            "scrub_blobs_checked",
            "Blobs re-hashed by scrub passes",
            m.scrub_blobs_checked.clone(),
        );
        registry.register(
            "gc_last_run_timestamp_seconds",
            "Unix time of the last completed garbage-collection pass (0 if none)",
            m.gc_last_run_timestamp.clone(),
        );
        registry.register(
            "dedup_ratio",
            "logical_bytes / stored_bytes: output bytes referenced by actions per unique byte stored",
            m.dedup_ratio.clone(),
        );
        registry.register(
            "build_info",
            "Constant 1, labelled with the server version",
            m.build_info.clone(),
        );
        registry.register(
            "start_time_seconds",
            "Unix time the server process started",
            m.start_time.clone(),
        );
        // Create every series with a fixed label set up front, at zero, so
        // rates and absence-based alerts work before the first event.
        for kind in ["action", "blob"] {
            for result in ["hit", "miss"] {
                let _ = m.lookups.get_or_create(&LookupLabels { kind, result });
            }
        }
        for outcome in ["created", "already_present"] {
            let _ = m.blob_uploads.get_or_create(&OutcomeLabels { outcome });
            let _ = m.action_publishes.get_or_create(&OutcomeLabels { outcome });
        }
        for outcome in ["ok", "corrupt", "missing"] {
            let _ = m
                .blob_verifications
                .get_or_create(&OutcomeLabels { outcome });
        }
        for reason in ["upload_slots", "download_slots"] {
            let _ = m.admission_rejects.get_or_create(&RejectLabels { reason });
        }
        m.build_info
            .get_or_create(&BuildLabels {
                version: env!("CARGO_PKG_VERSION"),
            })
            .set(1);
        m.start_time.set(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0),
        );
        Metrics { registry, ..m }
    }

    /// Copy store gauges and monotonic storage counters into the registry.
    pub fn sync_store(
        &self,
        stats: Option<&cache_storage::StoreStats>,
        c: cache_storage::CounterSnapshot,
    ) {
        let _g = self
            .sync
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(s) = stats {
            self.stored_bytes.set(s.physical_bytes as i64);
            self.stored_blobs.set(s.blobs as i64);
            self.stored_actions.set(s.actions as i64);
            self.logical_bytes.set(s.logical_bytes as i64);
            self.capacity_bytes.set(s.capacity_bytes as i64);
            self.reserved_bytes.set(s.reserved_bytes as i64);
            self.dedup_ratio.set(if s.physical_bytes == 0 {
                1.0
            } else {
                s.logical_bytes as f64 / s.physical_bytes as f64
            });
        }
        self.gc_last_run_timestamp.set(c.gc_last_run_unix);
        for (counter, value) in [
            (&self.gc_runs, c.gc_runs),
            (&self.gc_deleted_blobs, c.gc_deleted_blobs),
            (&self.gc_deleted_bytes, c.gc_deleted_bytes),
            (&self.gc_evicted_actions, c.gc_evicted_actions),
            (&self.corruption_events, c.corruption_events),
            (&self.scrub_blobs_checked, c.scrub_blobs_checked),
        ] {
            let seen = counter.get();
            if value > seen {
                counter.inc_by(value - seen);
            }
        }
    }

    pub fn encode(&self) -> String {
        let mut out = String::new();
        if prometheus_client::encoding::text::encode(&mut out, &self.registry).is_err() {
            out.clear();
        }
        out
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}
