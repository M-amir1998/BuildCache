//! `buildcache-bench`: reproducible BuildCache benchmarks.
//!
//! Drives the real client against a real `buildcache serve` process on
//! loopback, with seeded payloads and a fresh store per repetition, and
//! writes raw trials (git-ignored) plus a compact summary (JSON and CSV).
//! See `docs/benchmarks.md` for method and limits.
#![forbid(unsafe_code)]

mod build;
mod env;
mod server;
mod stats;
mod workloads;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Parser;
use serde::Serialize;
use serde_json::{Value, json};

use crate::server::{Server, ServerOpts};
use crate::stats::{Spread, dist, spread};
use crate::workloads::{Plan, Trial};

#[derive(Parser, Debug)]
#[command(
    name = "buildcache-bench",
    version,
    about = "Reproducible BuildCache benchmarks"
)]
struct Args {
    /// Repetitions of every workload (each with a fresh store).
    #[arg(long, default_value_t = 3)]
    reps: usize,
    /// Small sizes and counts: a smoke test, not a measurement.
    #[arg(long)]
    quick: bool,
    /// Payload seed.
    #[arg(long, default_value_t = 42)]
    seed: u64,
    /// Directory for raw results and temporary stores (git-ignored).
    #[arg(long, default_value = "bench-results")]
    out: PathBuf,
    /// `buildcache` binary to benchmark (default: next to this executable).
    #[arg(long)]
    bin: Option<PathBuf>,
    /// Fixture used for the build comparison.
    #[arg(long, default_value = "examples/fixture")]
    fixture: PathBuf,
    /// Also copy summary.json and summary.csv into this directory.
    #[arg(long)]
    publish: Option<PathBuf>,
    /// Skip the fixture build comparison.
    #[arg(long)]
    no_build: bool,
}

#[derive(Debug, Serialize)]
struct FailedTrial {
    workload: String,
    rep: usize,
    error: String,
}

#[derive(Debug, Serialize)]
struct Summary {
    schema: u32,
    env: env::Env,
    quick: bool,
    reps: usize,
    seed: u64,
    method: &'static str,
    results: Vec<Value>,
    failed_trials: Vec<FailedTrial>,
}

fn default_bin() -> Result<PathBuf> {
    let me = std::env::current_exe()?;
    let dir = me.parent().context("executable has no directory")?;
    Ok(dir.join(format!("buildcache{}", std::env::consts::EXE_SUFFIX)))
}

/// Run directory under `out`, guarded by a marker file so that only
/// directories this tool created are ever deleted.
fn prepare_out(out: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(out)?;
    let marker = out.join(".buildcache-bench");
    if !marker.exists() {
        if std::fs::read_dir(out)?.next().is_some() {
            bail!(
                "{} is not empty and was not created by buildcache-bench",
                out.display()
            );
        }
        std::fs::write(&marker, b"buildcache-bench output\n")?;
    }
    let work = out.join("work");
    if work.exists() {
        std::fs::remove_dir_all(&work)?;
    }
    std::fs::create_dir_all(&work)?;
    Ok(work)
}

fn spread_json(s: Option<Spread>) -> Value {
    s.map_or(Value::Null, |s| json!(s))
}

/// Aggregate the repetitions of each (workload, params) series.
fn summarize(trials: &[Trial]) -> Vec<Value> {
    let mut groups: BTreeMap<(String, String), Vec<&Trial>> = BTreeMap::new();
    let mut order: Vec<(String, String)> = Vec::new();
    for t in trials {
        let k = (
            t.workload.clone(),
            serde_json::to_string(&t.params).unwrap_or_default(),
        );
        if !groups.contains_key(&k) {
            order.push(k.clone());
        }
        groups.entry(k).or_default().push(t);
    }
    order
        .into_iter()
        .filter_map(|k| {
            let ts = groups.get(&k)?;
            let dists: Vec<_> = ts.iter().filter_map(|t| dist(&t.latencies_ms)).collect();
            let pick = |f: &dyn Fn(&stats::Dist) -> Option<f64>| {
                let v: Vec<f64> = dists.iter().filter_map(f).collect();
                if v.len() == dists.len() {
                    spread(&v)
                } else {
                    None
                }
            };
            let tput: Vec<f64> = ts
                .iter()
                .filter(|t| t.wall_s > 0.0 && t.bytes > 0)
                .map(|t| t.bytes as f64 / t.wall_s)
                .collect();
            let rps: Vec<f64> = ts
                .iter()
                .filter(|t| t.wall_s > 0.0)
                .map(|t| t.ok as f64 / t.wall_s)
                .collect();
            let mut extra = serde_json::Map::new();
            let keys: std::collections::BTreeSet<&String> =
                ts.iter().flat_map(|t| t.extra.keys()).collect();
            for key in keys {
                let vals: Vec<&Value> = ts.iter().filter_map(|t| t.extra.get(key)).collect();
                let nums: Vec<f64> = vals.iter().filter_map(|v| v.as_f64()).collect();
                let v = if !nums.is_empty() && nums.len() == vals.len() {
                    spread_json(spread(&nums))
                } else {
                    json!(vals)
                };
                extra.insert(key.clone(), v);
            }
            Some(json!({
                "workload": ts[0].workload,
                "params": ts[0].params,
                "reps": ts.len(),
                "samples_per_rep": ts.iter().map(|t| t.latencies_ms.len()).collect::<Vec<_>>(),
                "latency_ms": {
                    "p50": spread_json(pick(&|d| Some(d.p50))),
                    "p95": spread_json(pick(&|d| Some(d.p95))),
                    "p99": spread_json(pick(&|d| d.p99)),
                    "mean": spread_json(pick(&|d| Some(d.mean))),
                },
                "throughput_bytes_per_s": spread_json(spread(&tput)),
                "ok_per_s": spread_json(spread(&rps)),
                "ok": ts.iter().map(|t| t.ok).sum::<u64>(),
                "errors": ts.iter().map(|t| t.errors).sum::<u64>(),
                "rejects": ts.iter().map(|t| t.rejects).sum::<u64>(),
                "extra": extra,
            }))
        })
        .collect()
}

fn med(v: &Value) -> String {
    v["median"]
        .as_f64()
        .map_or_else(|| "-".into(), |x| format!("{x:.3}"))
}

fn params_str(p: &Value) -> String {
    p.as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
}

fn write_csv(path: &Path, results: &[Value]) -> Result<()> {
    let mut f = std::fs::File::create(path)?;
    writeln!(
        f,
        "workload,params,reps,samples_per_rep,p50_ms,p50_ms_min,p50_ms_max,p95_ms,p99_ms,mean_ms,throughput_mib_s,ok_per_s,ok,errors,rejects"
    )?;
    for r in results {
        let l = &r["latency_ms"];
        let mib = r["throughput_bytes_per_s"]["median"]
            .as_f64()
            .map_or_else(|| "-".into(), |x| format!("{:.3}", x / 1_048_576.0));
        let samples: Vec<String> = r["samples_per_rep"]
            .as_array()
            .map(|a| a.iter().map(|v| v.to_string()).collect())
            .unwrap_or_default();
        writeln!(
            f,
            "{},\"{}\",{},{},{},{},{},{},{},{},{},{},{},{},{}",
            r["workload"].as_str().unwrap_or(""),
            params_str(&r["params"]),
            r["reps"],
            samples.join("/"),
            med(&l["p50"]),
            l["p50"]["min"]
                .as_f64()
                .map_or_else(|| "-".into(), |x| format!("{x:.3}")),
            l["p50"]["max"]
                .as_f64()
                .map_or_else(|| "-".into(), |x| format!("{x:.3}")),
            med(&l["p95"]),
            med(&l["p99"]),
            med(&l["mean"]),
            mib,
            med(&r["ok_per_s"]),
            r["ok"],
            r["errors"],
            r["rejects"],
        )?;
    }
    Ok(())
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> Result<()> {
    let args = Args::parse();
    if args.reps == 0 {
        bail!("--reps must be at least 1");
    }
    let bin = match &args.bin {
        Some(b) => b.clone(),
        None => default_bin()?,
    };
    if !bin.exists() {
        bail!(
            "{} not found; build it first: cargo build --release -p cache-cli -p cache-bench",
            bin.display()
        );
    }
    let plan = if args.quick {
        Plan::quick(args.seed)
    } else {
        Plan::full(args.seed)
    };
    let work = prepare_out(&args.out)?;
    let env = env::capture();
    eprintln!(
        "buildcache-bench: {} reps{}, seed {}, {} on {}",
        args.reps,
        if args.quick { " (quick)" } else { "" },
        args.seed,
        env.profile,
        env.cpu
    );

    let mut trials: Vec<Trial> = Vec::new();
    let mut failed: Vec<FailedTrial> = Vec::new();
    let mut record =
        |name: &str, rep: usize, r: Result<Vec<Trial>>, trials: &mut Vec<Trial>| match r {
            Ok(ts) => trials.extend(ts),
            Err(e) => {
                eprintln!("  {name} rep {rep} FAILED: {e:#}");
                failed.push(FailedTrial {
                    workload: name.into(),
                    rep,
                    error: format!("{e:#}"),
                });
            }
        };

    for rep in 0..args.reps {
        eprintln!("rep {}/{}", rep + 1, args.reps);
        let dir = work.join(format!("rep{rep}"));
        // Transfers, actions and concurrency share one fresh server.
        let main_srv = Server::start(&bin, &dir.join("main"), &ServerOpts::default());
        match main_srv {
            Ok(srv) => {
                let c = workloads::client(&srv.url)?;
                let before = srv.resources();
                let started = std::time::Instant::now();
                let r = workloads::transfers(&plan, &c, rep).await;
                record("transfers", rep, r, &mut trials);
                let r = workloads::actions(&plan, &c, rep).await;
                record("actions", rep, r, &mut trials);
                let r = workloads::concurrency(&plan, &c, rep).await;
                record("concurrency", rep, r, &mut trials);
                if let (Some(a), Some(b)) = (before, srv.resources()) {
                    let wall = started.elapsed().as_secs_f64();
                    let mut t = Trial {
                        workload: "server_resources".into(),
                        params: [("scope".to_owned(), json!("transfers+actions+concurrency"))]
                            .into_iter()
                            .collect(),
                        rep,
                        latencies_ms: Vec::new(),
                        ok: 0,
                        errors: 0,
                        rejects: 0,
                        bytes: 0,
                        wall_s: 0.0,
                        extra: Default::default(),
                    };
                    t.extra
                        .insert("server_peak_rss_bytes".into(), json!(b.peak_rss_bytes));
                    t.extra.insert(
                        "server_cpu_cores".into(),
                        json!((b.cpu_seconds - a.cpu_seconds) / wall.max(1e-9)),
                    );
                    trials.push(t);
                }
                srv.stop()?;
            }
            Err(e) => record("server", rep, Err(e), &mut trials),
        }
        let r = workloads::saturation(&plan, &bin, &dir.join("saturation"), rep)
            .await
            .map(|t| vec![t]);
        record("saturation", rep, r, &mut trials);
        let r = workloads::gc_pressure(&plan, &bin, &dir.join("gc"), rep)
            .await
            .map(|t| vec![t]);
        record("gc_pressure", rep, r, &mut trials);
        if !args.no_build {
            let r = build::fixture_builds(&bin, &args.fixture, &dir.join("build"), rep);
            record("fixture_build", rep, r, &mut trials);
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    let stamp = format!("{}-{}", env.date_utc, std::process::id());
    let run_dir = args.out.join(format!("run-{stamp}"));
    std::fs::create_dir_all(&run_dir)?;
    let mut raw = std::fs::File::create(run_dir.join("raw.jsonl"))?;
    for t in &trials {
        writeln!(raw, "{}", serde_json::to_string(t)?)?;
    }
    let results = summarize(&trials);
    let summary = Summary {
        schema: 1,
        env,
        quick: args.quick,
        reps: args.reps,
        seed: args.seed,
        method: "real buildcache client against a real `buildcache serve` process on loopback; \
                 fresh store per repetition; nearest-rank percentiles per repetition, reported \
                 as median and min-max across repetitions; p99 only with >= 100 samples",
        results: results.clone(),
        failed_trials: failed,
    };
    let json_text = serde_json::to_string_pretty(&summary)? + "\n";
    std::fs::write(run_dir.join("summary.json"), &json_text)?;
    write_csv(&run_dir.join("summary.csv"), &results)?;
    if let Some(p) = &args.publish {
        std::fs::create_dir_all(p)?;
        std::fs::write(p.join("summary.json"), &json_text)?;
        write_csv(&p.join("summary.csv"), &results)?;
    }
    std::fs::remove_dir_all(&work).ok();

    println!(
        "{:<22} {:<44} {:>9} {:>9} {:>9} {:>10} {:>6} {:>6}",
        "workload", "params", "p50 ms", "p95 ms", "p99 ms", "MiB/s", "err", "rej"
    );
    for r in &results {
        let l = &r["latency_ms"];
        println!(
            "{:<22} {:<44} {:>9} {:>9} {:>9} {:>10} {:>6} {:>6}",
            r["workload"].as_str().unwrap_or(""),
            params_str(&r["params"]),
            med(&l["p50"]),
            med(&l["p95"]),
            med(&l["p99"]),
            r["throughput_bytes_per_s"]["median"]
                .as_f64()
                .map_or_else(|| "-".into(), |x| format!("{:.1}", x / 1_048_576.0)),
            r["errors"],
            r["rejects"],
        );
    }
    println!("results: {}", run_dir.display());
    if !summary.failed_trials.is_empty() {
        eprintln!(
            "{} trial(s) failed; see summary.json",
            summary.failed_trials.len()
        );
    }
    Ok(())
}
