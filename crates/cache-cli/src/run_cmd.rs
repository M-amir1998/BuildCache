//! `buildcache key` and `buildcache run`.

use std::path::Path;
use std::time::Duration;

use cache_client::run::{RunError, RunOptions, RunReport, execute, prepare};
use cache_client::{CacheClient, ClientConfig, RetryPolicy};
use cache_core::Namespace;
use serde_json::json;

use crate::{Exit, Failure, Globals, exit_for_client_error, print_result};

fn run_failure(e: RunError) -> Failure {
    let code = match &e {
        RunError::Config(_) | RunError::Input(_) | RunError::Toolchain(_) => Exit::Invalid,
        RunError::Cache(c) => exit_for_client_error(c),
        _ => Exit::Error,
    };
    Failure(code, e.into())
}

pub async fn key(g: &Globals, config: &Path, explain: bool) -> Result<u8, Failure> {
    let prep = prepare(config).await.map_err(run_failure)?;
    let components = prep.spec.explain();
    if g.json {
        let comps: Vec<_> = components
            .iter()
            .map(|(k, v)| json!({ "name": k, "value": v }))
            .collect();
        println!(
            "{}",
            json!({ "key": prep.key.to_hex(), "components": comps })
        );
    } else {
        println!("{}", prep.key);
        if explain {
            for (k, v) in &components {
                println!("  {k:<28} {v}");
            }
        }
    }
    Ok(Exit::Ok as u8)
}

pub async fn run(g: &Globals, config: &Path, strict: bool, no_upload: bool) -> Result<u8, Failure> {
    let prep = prepare(config).await.map_err(run_failure)?;
    let server = g.server.clone().or_else(|| prep.server.url.clone());
    let client = match server {
        None => None,
        Some(url) => {
            let ns = g
                .namespace
                .clone()
                .or_else(|| prep.server.namespace.clone())
                .unwrap_or_else(|| "main".into());
            let ns = Namespace::new(&ns).map_err(|e| Failure(Exit::Invalid, e.into()))?;
            let mut cfg = ClientConfig::new(url, ns);
            cfg.token = std::env::var(&g.token_env).ok().filter(|t| !t.is_empty());
            // A build should not stall for long when the cache is down.
            cfg.connect_timeout = Duration::from_secs(1);
            cfg.retry = RetryPolicy {
                max_attempts: 2,
                base_delay: Duration::from_millis(100),
                max_delay: Duration::from_millis(500),
                deadline: Duration::from_secs(10),
            };
            Some(CacheClient::new(cfg).map_err(|e| Failure(Exit::Invalid, e.into()))?)
        }
    };
    let report = execute(
        &prep,
        client.as_ref(),
        RunOptions {
            strict,
            upload: !no_upload,
        },
    )
    .await
    .map_err(run_failure)?;
    print_result(g, serde_json::to_value(&report)?, &human(&report));
    if report.result == "build_failed" {
        let code = report.exit_code.clamp(1, 255) as u8;
        return Ok(code);
    }
    Ok(Exit::Ok as u8)
}

fn human(r: &RunReport) -> String {
    let mut s = format!(
        "buildcache: {} (key {}) total {:.0} ms [key {:.0} ms, lookup {:.0} ms, restore {:.0} ms, build {:.0} ms, upload {:.0} ms]",
        r.result,
        &r.key[..16.min(r.key.len())],
        r.total_ms,
        r.key_ms,
        r.lookup_ms,
        r.restore_ms,
        r.build_ms,
        r.upload_ms
    );
    s.push_str(&format!(
        "\n  outputs {} ({} bytes), downloaded {} bytes, uploaded {} bytes, published: {}",
        r.outputs, r.output_bytes, r.downloaded_bytes, r.uploaded_bytes, r.published
    ));
    if let Some(reason) = &r.reason {
        s.push_str(&format!("\n  reason: {reason}"));
    }
    for w in &r.warnings {
        s.push_str(&format!("\n  warning: {w}"));
    }
    s
}
