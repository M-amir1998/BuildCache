//! Network workloads: each runs the real `CacheClient` against a real
//! server process and returns one [`Trial`] per measured configuration.
//! Payloads are generated before the timed region; durations use the
//! monotonic clock; a few unmeasured warm-up operations precede each series.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use cache_client::{CacheClient, ClientConfig, ClientError, RetryPolicy};
use cache_core::protocol::ErrorCode;
use cache_core::{ActionKey, ActionResult, Digest, Hash, Namespace, OutputFile, RelPath};
use serde::Serialize;
use serde_json::{Value, json};

use crate::server::{Server, ServerOpts};
use crate::stats::{Rng, payload};

/// One measured series in one repetition.
#[derive(Debug, Clone, Serialize)]
pub struct Trial {
    pub workload: String,
    pub params: BTreeMap<String, Value>,
    pub rep: usize,
    pub latencies_ms: Vec<f64>,
    pub ok: u64,
    pub errors: u64,
    pub rejects: u64,
    pub bytes: u64,
    pub wall_s: f64,
    pub extra: BTreeMap<String, Value>,
}

impl Trial {
    fn new(workload: &str, rep: usize, params: &[(&str, Value)]) -> Self {
        Trial {
            workload: workload.into(),
            params: params
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
            rep,
            latencies_ms: Vec::new(),
            ok: 0,
            errors: 0,
            rejects: 0,
            bytes: 0,
            wall_s: 0.0,
            extra: BTreeMap::new(),
        }
    }
}

/// Benchmark sizes.
#[derive(Debug, Clone)]
pub struct Plan {
    pub seed: u64,
    pub sizes: Vec<usize>,
    /// Bytes uploaded per size (sample counts are derived from it).
    pub byte_budget: usize,
    pub min_samples: usize,
    pub max_samples: usize,
    pub actions: usize,
    pub lookups: usize,
    pub concurrency: Vec<usize>,
    pub ops_per_client: usize,
    pub saturation_clients: usize,
    pub gc_capacity: u64,
}

impl Plan {
    pub fn full(seed: u64) -> Self {
        Plan {
            seed,
            sizes: vec![1 << 10, 64 << 10, 1 << 20, 8 << 20],
            byte_budget: 64 << 20,
            min_samples: 8,
            max_samples: 200,
            actions: 200,
            lookups: 400,
            concurrency: vec![1, 4, 8, 16],
            ops_per_client: 64,
            saturation_clients: 32,
            gc_capacity: 32 << 20,
        }
    }

    pub fn quick(seed: u64) -> Self {
        Plan {
            seed,
            sizes: vec![1 << 10, 1 << 20],
            byte_budget: 4 << 20,
            min_samples: 4,
            max_samples: 40,
            actions: 40,
            lookups: 60,
            concurrency: vec![1, 4],
            ops_per_client: 12,
            saturation_clients: 8,
            gc_capacity: 8 << 20,
        }
    }

    fn samples_for(&self, size: usize) -> usize {
        (self.byte_budget / size.max(1)).clamp(self.min_samples, self.max_samples)
    }
}

/// A client with retries disabled: backoff sleeps would pollute latencies
/// and hide rejections.
pub fn client(url: &str) -> Result<CacheClient> {
    let mut cfg = ClientConfig::new(url, Namespace::new("bench").map_err(|e| anyhow!("{e}"))?);
    cfg.retry = RetryPolicy {
        max_attempts: 1,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(1),
        deadline: Duration::from_secs(120),
    };
    cfg.request_timeout = Duration::from_secs(120);
    Ok(CacheClient::new(cfg)?)
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn is_reject(e: &ClientError) -> bool {
    e.code() == Some(ErrorCode::Overloaded)
}

async fn admin_stats(c: &CacheClient) -> Value {
    c.admin_get("/v1/admin/stats").await.unwrap_or(Value::Null)
}

fn blobs(seed: u64, tag: u64, count: usize, size: usize) -> Vec<(Digest, Vec<u8>)> {
    (0..count as u64)
        .map(|i| {
            let p = payload(seed, tag, i, size);
            (Digest::of(&p), p)
        })
        .collect()
}

/// Cold upload, duplicate upload and verified warm download per size.
pub async fn transfers(plan: &Plan, c: &CacheClient, rep: usize) -> Result<Vec<Trial>> {
    let mut out = Vec::new();
    for &size in &plan.sizes {
        let n = plan.samples_for(size);
        let tag = 1000 + size as u64 + rep as u64 * 7;
        let data = blobs(plan.seed, tag, n, size);
        for (d, p) in blobs(plan.seed, tag + 1, 2, size) {
            c.put_blob_bytes(&d, p).await?; // warm-up, not measured
        }
        let params = [("size_bytes", json!(size))];

        let mut cold = Trial::new("cold_upload", rep, &params);
        let start = Instant::now();
        for (d, p) in &data {
            let body = p.clone();
            let t = Instant::now();
            match c.put_blob_bytes(d, body).await {
                Ok(_) => {
                    cold.latencies_ms.push(ms(t));
                    cold.ok += 1;
                    cold.bytes += size as u64;
                }
                Err(e) if is_reject(&e) => cold.rejects += 1,
                Err(_) => cold.errors += 1,
            }
        }
        cold.wall_s = start.elapsed().as_secs_f64();
        out.push(cold);

        let mut dup = Trial::new("duplicate_upload", rep, &params);
        let start = Instant::now();
        for (d, p) in &data {
            let body = p.clone();
            let t = Instant::now();
            match c.put_blob_bytes(d, body).await {
                Ok(_) => {
                    dup.latencies_ms.push(ms(t));
                    dup.ok += 1;
                    dup.bytes += size as u64;
                }
                Err(e) if is_reject(&e) => dup.rejects += 1,
                Err(_) => dup.errors += 1,
            }
        }
        dup.wall_s = start.elapsed().as_secs_f64();
        out.push(dup);

        let mut down = Trial::new("warm_download", rep, &params);
        let start = Instant::now();
        let mut verified = 0u64;
        for (d, _) in &data {
            let t = Instant::now();
            match c.get_blob_bytes(d).await {
                Ok(Some(bytes)) => {
                    down.latencies_ms.push(ms(t));
                    down.ok += 1;
                    down.bytes += bytes.len() as u64;
                    // get_blob_bytes already verified the digest.
                    verified += 1;
                }
                Ok(None) => down.errors += 1,
                Err(e) if is_reject(&e) => down.rejects += 1,
                Err(_) => down.errors += 1,
            }
        }
        down.wall_s = start.elapsed().as_secs_f64();
        down.extra.insert("verified".into(), json!(verified));
        out.push(down);
    }
    Ok(out)
}

/// Publish actions that share outputs, then hit, miss and mixed lookups.
pub async fn actions(plan: &Plan, c: &CacheClient, rep: usize) -> Result<Vec<Trial>> {
    let seed = plan.seed ^ (rep as u64).wrapping_mul(0x9E37);
    let pool = blobs(seed, 7, (plan.actions / 2).max(4), 64 << 10);
    // The store already holds the transfer workloads' blobs: measure this
    // workload's logical and physical bytes as deltas.
    let before = admin_stats(c).await;
    for (d, p) in &pool {
        c.put_blob_bytes(d, p.clone()).await?;
    }
    let mut rng = Rng::new(seed ^ 11);
    let key = |i: u64| ActionKey(Hash::of(&[seed.to_le_bytes(), i.to_le_bytes()].concat()));
    let mut publish = Trial::new(
        "action_publish",
        rep,
        &[
            ("outputs_per_action", json!(4)),
            ("output_bytes", json!(64 << 10)),
        ],
    );
    let start = Instant::now();
    for i in 0..plan.actions as u64 {
        let outputs = (0..4)
            .map(|j| {
                let (d, _) = &pool[rng.below(pool.len() as u64) as usize];
                Ok(OutputFile {
                    path: RelPath::new(&format!("out/{j}.bin")).map_err(|e| anyhow!("{e}"))?,
                    digest: *d,
                    executable: false,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let m = ActionResult::new(outputs).map_err(|e| anyhow!("{e}"))?;
        let t = Instant::now();
        match c.put_action(&key(i), &m).await {
            Ok(_) => {
                publish.latencies_ms.push(ms(t));
                publish.ok += 1;
            }
            Err(e) if is_reject(&e) => publish.rejects += 1,
            Err(_) => publish.errors += 1,
        }
    }
    publish.wall_s = start.elapsed().as_secs_f64();
    let after = admin_stats(c).await;
    let delta = |k: &str| match (after[k].as_f64(), before[k].as_f64()) {
        (Some(a), Some(b)) => Some(a - b),
        _ => None,
    };
    for k in ["logical_bytes", "physical_bytes", "actions", "blobs"] {
        publish.extra.insert(k.into(), json!(delta(k)));
    }
    if let (Some(l), Some(p)) = (delta("logical_bytes"), delta("physical_bytes"))
        && p > 0.0
    {
        publish.extra.insert("dedup_ratio".into(), json!(l / p));
        publish
            .extra
            .insert("dedup_saved_bytes".into(), json!(l - p));
    }
    let mut out = vec![publish];

    for (kind, hit_share) in [("hit", 100u64), ("miss", 0), ("mixed_80_20", 80)] {
        let mut t = Trial::new("action_lookup", rep, &[("kind", json!(kind))]);
        let mut hits = 0u64;
        let start = Instant::now();
        for _ in 0..plan.lookups {
            let k = if rng.below(100) < hit_share {
                key(rng.below(plan.actions as u64))
            } else {
                key(1_000_000 + rng.below(1_000_000))
            };
            let t0 = Instant::now();
            match c.get_action(&k).await {
                Ok(found) => {
                    t.latencies_ms.push(ms(t0));
                    t.ok += 1;
                    hits += u64::from(found.is_some());
                }
                Err(e) if is_reject(&e) => t.rejects += 1,
                Err(_) => t.errors += 1,
            }
        }
        t.wall_s = start.elapsed().as_secs_f64();
        t.extra
            .insert("hit_rate".into(), json!(hits as f64 / t.ok.max(1) as f64));
        out.push(t);
    }
    Ok(out)
}

/// Verified 64 KiB downloads from 1, 4, 8, 16 concurrent clients.
pub async fn concurrency(plan: &Plan, c: &CacheClient, rep: usize) -> Result<Vec<Trial>> {
    let size = 64 << 10;
    let pool = blobs(plan.seed ^ rep as u64, 21, 32, size);
    for (d, p) in &pool {
        c.put_blob_bytes(d, p.clone()).await?;
    }
    let digests: Vec<Digest> = pool.iter().map(|(d, _)| *d).collect();
    let mut out = Vec::new();
    for &clients in &plan.concurrency {
        let mut t = Trial::new(
            "concurrent_download",
            rep,
            &[("clients", json!(clients)), ("size_bytes", json!(size))],
        );
        let start = Instant::now();
        let mut tasks = Vec::new();
        for w in 0..clients {
            let c = c.clone();
            let digests = digests.clone();
            let ops = plan.ops_per_client;
            let seed = plan.seed ^ (w as u64) << 8;
            tasks.push(tokio::spawn(async move {
                let mut rng = Rng::new(seed);
                let mut r = (Vec::with_capacity(ops), 0u64, 0u64, 0u64);
                for _ in 0..ops {
                    let d = digests[rng.below(digests.len() as u64) as usize];
                    let t0 = Instant::now();
                    match c.get_blob_bytes(&d).await {
                        Ok(Some(b)) => {
                            r.0.push(ms(t0));
                            r.3 += b.len() as u64;
                        }
                        Err(e) if is_reject(&e) => r.1 += 1,
                        _ => r.2 += 1,
                    }
                }
                r
            }));
        }
        for task in tasks {
            let (lat, rejects, errors, bytes) = task.await?;
            t.ok += lat.len() as u64;
            t.latencies_ms.extend(lat);
            t.rejects += rejects;
            t.errors += errors;
            t.bytes += bytes;
        }
        t.wall_s = start.elapsed().as_secs_f64();
        out.push(t);
    }
    Ok(out)
}

/// Many clients against a server with few download slots: measures how
/// admission control sheds load (503) and the latency of admitted requests.
pub async fn saturation(
    plan: &Plan,
    bin: &std::path::Path,
    dir: &std::path::Path,
    rep: usize,
) -> Result<Trial> {
    let opts = ServerOpts {
        // Few slots, a short queue and large bodies: more clients than the
        // server admits, so admission control has to reject.
        max_concurrent_downloads: 2,
        queue_timeout_ms: 20,
        ..ServerOpts::default()
    };
    let srv = Server::start(bin, dir, &opts)?;
    let c = client(&srv.url)?;
    let size = 4 << 20;
    let pool = blobs(plan.seed ^ rep as u64, 31, 16, size);
    for (d, p) in &pool {
        c.put_blob_bytes(d, p.clone()).await?;
    }
    let digests: Vec<Digest> = pool.iter().map(|(d, _)| *d).collect();
    let mut t = Trial::new(
        "saturation_download",
        rep,
        &[
            ("clients", json!(plan.saturation_clients)),
            ("download_slots", json!(opts.max_concurrent_downloads)),
            ("queue_timeout_ms", json!(opts.queue_timeout_ms)),
            ("size_bytes", json!(size)),
        ],
    );
    let before = srv.resources();
    let start = Instant::now();
    let mut tasks = Vec::new();
    for w in 0..plan.saturation_clients {
        let c = c.clone();
        let digests = digests.clone();
        let ops = plan.ops_per_client.min(16);
        let seed = plan.seed ^ 0x5A ^ (w as u64) << 4;
        tasks.push(tokio::spawn(async move {
            let mut rng = Rng::new(seed);
            let mut r = (Vec::new(), 0u64, 0u64, 0u64);
            for _ in 0..ops {
                let d = digests[rng.below(digests.len() as u64) as usize];
                let t0 = Instant::now();
                match c.get_blob_bytes(&d).await {
                    Ok(Some(b)) => {
                        r.0.push(ms(t0));
                        r.3 += b.len() as u64;
                    }
                    Err(e) if is_reject(&e) => r.1 += 1,
                    _ => r.2 += 1,
                }
            }
            r
        }));
    }
    for task in tasks {
        let (lat, rejects, errors, bytes) = task.await?;
        t.ok += lat.len() as u64;
        t.latencies_ms.extend(lat);
        t.rejects += rejects;
        t.errors += errors;
        t.bytes += bytes;
    }
    t.wall_s = start.elapsed().as_secs_f64();
    let total = (t.ok + t.rejects + t.errors).max(1) as f64;
    t.extra
        .insert("reject_rate".into(), json!(t.rejects as f64 / total));
    if let (Some(a), Some(b)) = (before, srv.resources()) {
        t.extra
            .insert("server_peak_rss_bytes".into(), json!(b.peak_rss_bytes));
        t.extra.insert(
            "server_cpu_cores".into(),
            json!((b.cpu_seconds - a.cpu_seconds) / t.wall_s.max(1e-9)),
        );
    }
    srv.stop()?;
    Ok(t)
}

/// Uploads (each followed by a manifest publish) totalling three times the
/// capacity, so every upload past the first third needs garbage collection
/// to make room. Grace is 0 here so evicted data is collectable at once; the
/// client is sequential, so nothing is collected between an upload and its
/// publish.
pub async fn gc_pressure(
    plan: &Plan,
    bin: &std::path::Path,
    dir: &std::path::Path,
    rep: usize,
) -> Result<Trial> {
    let size = 1 << 20;
    let opts = ServerOpts {
        capacity_bytes: plan.gc_capacity,
        max_blob_bytes: size as u64,
        unreferenced_grace_secs: 0,
        ..ServerOpts::default()
    };
    let srv = Server::start(bin, dir, &opts)?;
    let c = client(&srv.url)?;
    let n = (3 * plan.gc_capacity as usize) / size;
    let mut t = Trial::new(
        "gc_pressure_upload",
        rep,
        &[
            ("capacity_bytes", json!(plan.gc_capacity)),
            ("size_bytes", json!(size)),
            ("uploads", json!(n)),
        ],
    );
    let (mut full, mut missing) = (0u64, 0u64);
    let start = Instant::now();
    for i in 0..n as u64 {
        let p = payload(plan.seed ^ rep as u64, 41, i, size);
        let d = Digest::of(&p);
        let t0 = Instant::now();
        match c.put_blob_bytes(&d, p).await {
            Ok(_) => {
                t.latencies_ms.push(ms(t0));
                t.ok += 1;
                t.bytes += size as u64;
            }
            Err(e) if e.code() == Some(ErrorCode::InsufficientStorage) => {
                full += 1;
                continue;
            }
            Err(e) if is_reject(&e) => {
                t.rejects += 1;
                continue;
            }
            Err(_) => {
                t.errors += 1;
                continue;
            }
        }
        let m = ActionResult::new(vec![OutputFile {
            path: RelPath::new("out.bin").map_err(|e| anyhow!("{e}"))?,
            digest: d,
            executable: false,
        }])
        .map_err(|e| anyhow!("{e}"))?;
        let k = ActionKey(Hash::of(&i.to_le_bytes()));
        if let Err(e) = c.put_action(&k, &m).await {
            if e.code() == Some(ErrorCode::MissingBlobs) {
                missing += 1;
            } else {
                t.errors += 1;
            }
        }
    }
    t.wall_s = start.elapsed().as_secs_f64();
    let stats = admin_stats(&c).await;
    t.extra.insert("uploads_rejected_507".into(), json!(full));
    t.extra
        .insert("publish_missing_blobs".into(), json!(missing));
    t.extra.insert(
        "final_physical_bytes".into(),
        stats["physical_bytes"].clone(),
    );
    for k in ["gc_runs", "gc_deleted_bytes", "gc_evicted_actions"] {
        t.extra.insert(k.into(), stats["counters"][k].clone());
    }
    t.errors += full;
    srv.stop()?;
    Ok(t)
}
