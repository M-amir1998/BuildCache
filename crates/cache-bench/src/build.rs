//! Cache disabled vs cold vs warm build of `examples/fixture`, each in a
//! fresh workspace. The timed quantity is the wall-clock of the whole
//! `buildcache run` process (key computation, lookup, restore with digest
//! verification or compile + upload). The downstream self-test runs after
//! every build, outside the timed region, and must pass. An untimed
//! cache-disabled build runs first in every repetition.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::server::{Server, ServerOpts};
use crate::workloads::Trial;

fn copy_fixture(fixture: &Path, ws: &Path) -> Result<()> {
    std::fs::create_dir_all(ws.join("src"))?;
    std::fs::copy(fixture.join("buildcache.toml"), ws.join("buildcache.toml"))?;
    for e in std::fs::read_dir(fixture.join("src"))? {
        let e = e?;
        std::fs::copy(e.path(), ws.join("src").join(e.file_name()))?;
    }
    Ok(())
}

fn exe(ws: &Path) -> PathBuf {
    ws.join("out")
        .join(format!("fixture{}", std::env::consts::EXE_SUFFIX))
}

/// Run one build; returns wall-clock ms and the adapter's JSON report.
fn run(bin: &Path, server: Option<&str>, ws: &Path) -> Result<(f64, Value)> {
    let mut cmd = Command::new(bin);
    for v in [
        "BUILDCACHE_SERVER",
        "BUILDCACHE_NAMESPACE",
        "BUILDCACHE_TOKEN",
        "FIXTURE_VARIANT",
    ] {
        cmd.env_remove(v);
    }
    if let Some(s) = server {
        cmd.args(["--server", s]);
    }
    cmd.args(["--json", "run", "--config"])
        .arg(ws.join("buildcache.toml"));
    let t = Instant::now();
    let out = cmd.output().context("cannot run buildcache")?;
    let wall = t.elapsed().as_secs_f64() * 1000.0;
    if !out.status.success() {
        bail!(
            "buildcache run failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let report: Value = serde_json::from_slice(&out.stdout).context("bad run report")?;
    let test = Command::new(exe(ws)).arg("--self-test").output()?;
    if String::from_utf8_lossy(&test.stdout).trim() != "self-test ok" {
        bail!("downstream self-test failed in {}", ws.display());
    }
    Ok((wall, report))
}

fn trial(mode: &str, rep: usize, wall: f64, r: &Value) -> Trial {
    let mut t = Trial {
        workload: "fixture_build".into(),
        params: [("mode".to_owned(), json!(mode))].into_iter().collect(),
        rep,
        latencies_ms: vec![wall],
        ok: 1,
        errors: 0,
        rejects: 0,
        bytes: r["downloaded_bytes"].as_u64().unwrap_or(0)
            + r["uploaded_bytes"].as_u64().unwrap_or(0),
        wall_s: wall / 1000.0,
        extra: Default::default(),
    };
    for k in [
        "result",
        "total_ms",
        "key_ms",
        "build_ms",
        "restore_ms",
        "upload_ms",
        "downloaded_bytes",
        "uploaded_bytes",
        "published",
    ] {
        t.extra.insert(k.into(), r[k].clone());
    }
    t
}

pub fn fixture_builds(bin: &Path, fixture: &Path, dir: &Path, rep: usize) -> Result<Vec<Trial>> {
    let mut out = Vec::new();

    // One untimed build first, so that the first timed mode does not alone
    // pay for cold compiler and file-system caches.
    let ws = dir.join("warmup");
    copy_fixture(fixture, &ws)?;
    run(bin, None, &ws)?;

    let ws = dir.join("disabled");
    copy_fixture(fixture, &ws)?;
    let (wall, r) = run(bin, None, &ws)?;
    if r["result"] != "bypass" {
        bail!("cache-disabled build reported {}", r["result"]);
    }
    out.push(trial("disabled", rep, wall, &r));

    let srv = Server::start(bin, &dir.join("server"), &ServerOpts::default())?;
    let ws = dir.join("cold");
    copy_fixture(fixture, &ws)?;
    let (wall, r) = run(bin, Some(&srv.url), &ws)?;
    if r["result"] != "miss" {
        bail!("cold build reported {}", r["result"]);
    }
    out.push(trial("cold", rep, wall, &r));

    let ws = dir.join("warm");
    copy_fixture(fixture, &ws)?;
    let (wall, r) = run(bin, Some(&srv.url), &ws)?;
    if r["result"] != "hit" {
        bail!("warm build reported {}", r["result"]);
    }
    out.push(trial("warm", rep, wall, &r));
    srv.stop()?;
    for w in ["warmup", "disabled", "cold", "warm"] {
        std::fs::remove_dir_all(dir.join(w)).ok();
    }
    Ok(out)
}
