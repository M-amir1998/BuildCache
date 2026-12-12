//! `buildcache` command-line interface.
//!
//! Exit codes: 0 success/hit, 1 error, 2 invalid input, 3 miss, 4 cache
//! server unavailable, 5 integrity failure, 6 rejected by the server
//! (auth, conflict, quota). `run` exits with the build's own exit code when
//! the build itself fails.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, anyhow};
use cache_client::{CacheClient, ClientConfig, ClientError};
use cache_core::protocol::VerifyOutcome;
use cache_core::{ActionKey, ActionResult, Digest, DigestHasher, Namespace};
use clap::{Parser, Subcommand};
use serde_json::json;

mod run_cmd;

#[derive(Parser, Debug)]
#[command(
    name = "buildcache",
    version,
    about = "Remote build cache client and server"
)]
struct Cli {
    /// Cache server base URL (e.g. http://127.0.0.1:8080).
    #[arg(long, global = true, env = "BUILDCACHE_SERVER")]
    server: Option<String>,
    /// Namespace (trust domain) to use.
    #[arg(long, global = true, env = "BUILDCACHE_NAMESPACE")]
    namespace: Option<String>,
    /// Name of the environment variable that holds the bearer token.
    /// The token itself is never accepted on the command line.
    #[arg(long, global = true, default_value = "BUILDCACHE_TOKEN")]
    token_env: String,
    /// Machine-readable JSON output.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Run the cache server.
    Serve {
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Check configuration, store and server reachability.
    Doctor {
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Print the digest (<sha256>/<size>) of a local file.
    Digest { file: PathBuf },
    /// Upload a file as a blob; prints its digest.
    Put { file: PathBuf },
    /// Download a verified blob to a file (exit 3 on miss).
    Get {
        digest: String,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Action cache operations.
    Action {
        #[command(subcommand)]
        cmd: ActionCmd,
    },
    /// Compute the action key for a run config.
    Key {
        #[arg(long, default_value = "buildcache.toml")]
        config: PathBuf,
        /// List the non-secret identity components.
        #[arg(long)]
        explain: bool,
    },
    /// Run a configured build step through the cache.
    Run {
        #[arg(long, default_value = "buildcache.toml")]
        config: PathBuf,
        /// Fail instead of building locally when the cache is unavailable.
        #[arg(long)]
        strict: bool,
        /// Never upload results (read-only use, e.g. untrusted pull requests).
        #[arg(long)]
        no_upload: bool,
    },
    /// Server statistics (admin scope).
    Stats,
    /// Run one garbage-collection pass (admin scope).
    Gc {
        /// Report what would be removed without changing anything.
        #[arg(long)]
        dry_run: bool,
        /// Operate on a stopped server's store directly instead of over HTTP.
        #[arg(long, value_name = "SERVER_TOML")]
        offline: Option<PathBuf>,
    },
    /// Re-hash stored blobs, quarantining corrupt ones (admin scope).
    Scrub {
        #[arg(long)]
        dry_run: bool,
        /// Blobs to check in this pass; the next pass resumes after them.
        #[arg(long)]
        max_blobs: Option<usize>,
        #[arg(long, value_name = "SERVER_TOML")]
        offline: Option<PathBuf>,
    },
    /// Remove orphan blob files and entries whose file is missing (admin scope).
    Reconcile {
        #[arg(long)]
        dry_run: bool,
        #[arg(long, value_name = "SERVER_TOML")]
        offline: Option<PathBuf>,
    },
    /// Ask the server to re-hash one blob (exit 5 if it was corrupt, 3 if missing).
    Verify { digest: String },
}

#[derive(Subcommand, Debug)]
enum ActionCmd {
    /// Fetch a manifest (exit 3 on miss).
    Get { key: String },
    /// Publish a manifest from a JSON file.
    Put { key: String, manifest: PathBuf },
    /// Invalidate an entry.
    Delete { key: String },
}

/// Process exit codes (documented in `docs/cli.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Ok = 0,
    Error = 1,
    Invalid = 2,
    Miss = 3,
    Unavailable = 4,
    Integrity = 5,
    Rejected = 6,
}

pub fn exit_for_client_error(e: &ClientError) -> Exit {
    match e {
        ClientError::Unavailable(_) => Exit::Unavailable,
        ClientError::Integrity { .. } => Exit::Integrity,
        ClientError::Server { .. } => Exit::Rejected,
        ClientError::Invalid(_) | ClientError::Config(_) => Exit::Invalid,
        _ => Exit::Error,
    }
}

/// An error with an associated exit code.
#[derive(Debug)]
pub struct Failure(pub Exit, pub anyhow::Error);

impl<E: Into<anyhow::Error>> From<E> for Failure {
    fn from(e: E) -> Self {
        let e = e.into();
        let code = e
            .downcast_ref::<ClientError>()
            .map(exit_for_client_error)
            .unwrap_or(Exit::Error);
        Failure(code, e)
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: cannot start runtime: {e}");
            return ExitCode::from(Exit::Error as u8);
        }
    };
    match rt.block_on(dispatch(cli)) {
        Ok(code) => ExitCode::from(code),
        Err(Failure(code, e)) => {
            eprintln!("error: {e:#}");
            ExitCode::from(code as u8)
        }
    }
}

fn init_logging(json: bool, default: &str) {
    use tracing_subscriber::EnvFilter;
    let filter =
        EnvFilter::try_from_env("BUILDCACHE_LOG").unwrap_or_else(|_| EnvFilter::new(default));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    if json {
        builder.json().init();
    } else {
        builder.init();
    }
}

#[derive(Debug)]
pub(crate) struct Globals {
    pub server: Option<String>,
    pub namespace: Option<String>,
    pub token_env: String,
    pub json: bool,
}

impl Globals {
    pub fn client(
        &self,
        server: Option<&str>,
        namespace: Option<&str>,
    ) -> Result<CacheClient, Failure> {
        let server = self.server.as_deref().or(server).ok_or_else(|| {
            Failure(
                Exit::Invalid,
                anyhow!("no cache server configured (--server or BUILDCACHE_SERVER)"),
            )
        })?;
        let ns = self.namespace.as_deref().or(namespace).unwrap_or("main");
        let ns = Namespace::new(ns).map_err(|e| Failure(Exit::Invalid, e.into()))?;
        let mut cfg = ClientConfig::new(server, ns);
        cfg.token = std::env::var(&self.token_env)
            .ok()
            .filter(|t| !t.is_empty());
        CacheClient::new(cfg).map_err(|e| Failure(Exit::Invalid, e.into()))
    }
}

async fn dispatch(cli: Cli) -> Result<u8, Failure> {
    let g = Globals {
        server: cli.server,
        namespace: cli.namespace,
        token_env: cli.token_env,
        json: cli.json,
    };
    match cli.cmd {
        Cmd::Serve { config } => serve(config).await,
        Cmd::Doctor { config } => doctor(&g, config).await,
        Cmd::Digest { file } => {
            init_logging(false, "warn");
            let d = digest_file(&file).await?;
            print_result(
                &g,
                json!({ "digest": d.to_string(), "hash": d.hash, "size_bytes": d.size_bytes }),
                &d.to_string(),
            );
            Ok(Exit::Ok as u8)
        }
        Cmd::Put { file } => {
            init_logging(false, "warn");
            let c = g.client(None, None)?;
            let d = digest_file(&file).await?;
            let sent = c.ensure_blob_file(&d, &file).await?;
            let outcome = if sent { "uploaded" } else { "already_present" };
            print_result(
                &g,
                json!({ "digest": d.to_string(), "outcome": outcome }),
                &format!("{d} {outcome}"),
            );
            Ok(Exit::Ok as u8)
        }
        Cmd::Get { digest, output } => {
            init_logging(false, "warn");
            let c = g.client(None, None)?;
            let d = Digest::parse(&digest).map_err(|e| Failure(Exit::Invalid, e.into()))?;
            if output.exists() {
                return Err(Failure(
                    Exit::Invalid,
                    anyhow!("{} already exists", output.display()),
                ));
            }
            if c.download_blob(&d, &output).await? {
                print_result(
                    &g,
                    json!({ "digest": d.to_string(), "result": "hit" }),
                    &format!("{d} -> {}", output.display()),
                );
                Ok(Exit::Ok as u8)
            } else {
                print_result(
                    &g,
                    json!({ "digest": d.to_string(), "result": "miss" }),
                    &format!("{d} not found"),
                );
                Ok(Exit::Miss as u8)
            }
        }
        Cmd::Action { cmd } => {
            init_logging(false, "warn");
            let c = g.client(None, None)?;
            action(&g, &c, cmd).await
        }
        Cmd::Key { config, explain } => {
            init_logging(false, "warn");
            run_cmd::key(&g, &config, explain).await
        }
        Cmd::Run {
            config,
            strict,
            no_upload,
        } => {
            init_logging(false, "warn");
            run_cmd::run(&g, &config, strict, no_upload).await
        }
        Cmd::Stats => {
            init_logging(false, "warn");
            let c = g.client(None, None)?;
            let v = c.admin_get("/v1/admin/stats").await?;
            print_json(&g, &v);
            Ok(Exit::Ok as u8)
        }
        Cmd::Gc { dry_run, offline } => {
            init_logging(false, "warn");
            let v = match offline {
                Some(cfg) => {
                    let (store, max) = offline_store(&cfg).await?;
                    let opts = cache_storage::GcOptions {
                        dry_run,
                        max_deletions: max,
                        reserve_bytes: 0,
                    };
                    serde_json::to_value(store.gc(opts).await.map_err(storage_failure)?)?
                }
                None => {
                    let c = g.client(None, None)?;
                    c.admin_post(&format!("/v1/admin/gc?dry_run={dry_run}"))
                        .await?
                }
            };
            print_json(&g, &v);
            Ok(Exit::Ok as u8)
        }
        Cmd::Scrub {
            dry_run,
            max_blobs,
            offline,
        } => {
            init_logging(false, "warn");
            let v = match offline {
                Some(cfg) => {
                    let (store, _) = offline_store(&cfg).await?;
                    // Offline there is no request bound: scan everything by default.
                    let max = max_blobs.unwrap_or(usize::MAX);
                    serde_json::to_value(store.scrub(dry_run, max).await.map_err(storage_failure)?)?
                }
                None => {
                    let c = g.client(None, None)?;
                    let mut path = format!("/v1/admin/scrub?dry_run={dry_run}");
                    if let Some(n) = max_blobs {
                        path.push_str(&format!("&max_blobs={n}"));
                    }
                    c.admin_post(&path).await?
                }
            };
            print_json(&g, &v);
            let damaged = v["corrupt"].as_u64().unwrap_or(0) + v["missing"].as_u64().unwrap_or(0);
            Ok(if damaged > 0 {
                Exit::Integrity
            } else {
                Exit::Ok
            } as u8)
        }
        Cmd::Reconcile { dry_run, offline } => {
            init_logging(false, "warn");
            let v = match offline {
                Some(cfg) => {
                    let (store, _) = offline_store(&cfg).await?;
                    serde_json::to_value(store.reconcile(dry_run).await.map_err(storage_failure)?)?
                }
                None => {
                    let c = g.client(None, None)?;
                    c.admin_post(&format!("/v1/admin/reconcile?dry_run={dry_run}"))
                        .await?
                }
            };
            print_json(&g, &v);
            Ok(Exit::Ok as u8)
        }
        Cmd::Verify { digest } => {
            init_logging(false, "warn");
            let c = g.client(None, None)?;
            let d = Digest::parse(&digest).map_err(|e| Failure(Exit::Invalid, e.into()))?;
            let outcome = c.verify_blob(&d).await?;
            let label = serde_json::to_value(outcome)?;
            let text = label.as_str().unwrap_or("unknown").to_owned();
            print_result(
                &g,
                json!({ "digest": d.to_string(), "outcome": label }),
                &format!("{d} {text}"),
            );
            Ok(match outcome {
                VerifyOutcome::Ok => Exit::Ok,
                VerifyOutcome::Corrupt => Exit::Integrity,
                VerifyOutcome::Missing => Exit::Miss,
            } as u8)
        }
    }
}

fn print_json(g: &Globals, v: &serde_json::Value) {
    print_result(
        g,
        v.clone(),
        &serde_json::to_string_pretty(v).unwrap_or_default(),
    );
}

fn storage_failure(e: cache_storage::StorageError) -> Failure {
    let code = match e {
        cache_storage::StorageError::Locked(_) => Exit::Unavailable,
        _ => Exit::Error,
    };
    Failure(code, e.into())
}

/// Open a stopped server's store for offline maintenance. Fails (exit 4)
/// while the server holds the store lock.
async fn offline_store(cfg: &Path) -> Result<(cache_storage::Store, usize), Failure> {
    let cfg = cache_server::config::ServerConfig::from_file(cfg)
        .map_err(|e| Failure(Exit::Invalid, e.into()))?;
    let max = cfg.gc.max_deletions_per_run;
    let store_cfg = cfg.store_config();
    let (store, _) = tokio::task::spawn_blocking(move || cache_storage::Store::open(store_cfg))
        .await
        .map_err(|e| Failure(Exit::Error, anyhow!("store open task failed: {e}")))?
        .map_err(storage_failure)?;
    Ok((store, max))
}

pub(crate) fn print_result(g: &Globals, json_value: serde_json::Value, human: &str) {
    if g.json {
        println!("{json_value}");
    } else {
        println!("{human}");
    }
}

async fn digest_file(path: &Path) -> anyhow::Result<Digest> {
    use tokio::io::AsyncReadExt;
    let mut f = tokio::fs::File::open(path)
        .await
        .with_context(|| format!("cannot open {}", path.display()))?;
    let mut h = DigestHasher::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finish())
}

async fn action(g: &Globals, c: &CacheClient, cmd: ActionCmd) -> Result<u8, Failure> {
    let parse_key = |k: &str| ActionKey::parse(k).map_err(|e| Failure(Exit::Invalid, e.into()));
    match cmd {
        ActionCmd::Get { key } => match c.get_action(&parse_key(&key)?).await? {
            Some(entry) => {
                let v = serde_json::to_value(&entry)?;
                print_result(g, v.clone(), &serde_json::to_string_pretty(&v)?);
                Ok(Exit::Ok as u8)
            }
            None => {
                print_result(g, json!({ "key": key, "result": "miss" }), "miss");
                Ok(Exit::Miss as u8)
            }
        },
        ActionCmd::Put { key, manifest } => {
            let bytes = std::fs::read(&manifest)
                .with_context(|| format!("cannot read {}", manifest.display()))?;
            let m =
                ActionResult::from_json(&bytes).map_err(|e| Failure(Exit::Invalid, e.into()))?;
            let r = c.put_action(&parse_key(&key)?, &m).await?;
            let v = serde_json::to_value(&r)?;
            print_result(g, v, &format!("{:?} {}", r.outcome, r.manifest_digest));
            Ok(Exit::Ok as u8)
        }
        ActionCmd::Delete { key } => {
            let removed = c.delete_action(&parse_key(&key)?).await?;
            print_result(
                g,
                json!({ "key": key, "removed": removed }),
                if removed { "removed" } else { "not found" },
            );
            Ok(if removed { Exit::Ok } else { Exit::Miss } as u8)
        }
    }
}

fn load_server_config(path: Option<&Path>) -> Result<cache_server::config::ServerConfig, Failure> {
    let mut cfg = match path {
        Some(p) => cache_server::config::ServerConfig::from_file(p)
            .map_err(|e| Failure(Exit::Invalid, e.into()))?,
        None => cache_server::config::ServerConfig::default_local(),
    };
    cfg.apply_env()
        .map_err(|e| Failure(Exit::Invalid, e.into()))?;
    Ok(cfg)
}

async fn serve(config: Option<PathBuf>) -> Result<u8, Failure> {
    let cfg = load_server_config(config.as_deref())?;
    init_logging(
        cfg.log.format == cache_server::config::LogFormat::Json,
        "info",
    );
    cfg.validate()
        .map_err(|e| Failure(Exit::Invalid, e.into()))?;
    cache_server::run_until_signal(cfg)
        .await
        .map_err(|e| Failure(Exit::Error, e.into()))?;
    Ok(Exit::Ok as u8)
}

async fn doctor(g: &Globals, config: Option<PathBuf>) -> Result<u8, Failure> {
    init_logging(false, "warn");
    let mut checks: Vec<(String, bool, String)> = Vec::new();
    let mut ok = true;
    if config.is_some() || g.server.is_none() {
        match load_server_config(config.as_deref()).and_then(|c| {
            c.validate().map_err(|e| Failure(Exit::Invalid, e.into()))?;
            Ok(c)
        }) {
            Ok(c) => {
                checks.push((
                    "server config".into(),
                    true,
                    format!("valid; listen {}", c.listen),
                ));
                let root = &c.storage.root;
                let writable =
                    std::fs::create_dir_all(root).is_ok() && tempfile::tempfile_in(root).is_ok();
                ok &= writable;
                checks.push((
                    "storage root writable".into(),
                    writable,
                    root.display().to_string(),
                ));
            }
            Err(Failure(_, e)) => {
                ok = false;
                checks.push(("server config".into(), false, format!("{e:#}")));
            }
        }
    }
    if g.server.is_some() {
        let c = g.client(None, None)?;
        match c.health().await {
            Ok(h) => checks.push((
                "server reachable".into(),
                true,
                format!("version {}", h.version),
            )),
            Err(e) => {
                ok = false;
                checks.push(("server reachable".into(), false, e.to_string()));
            }
        }
    }
    if g.json {
        let v: Vec<_> = checks
            .iter()
            .map(|(n, pass, d)| json!({ "check": n, "ok": pass, "detail": d }))
            .collect();
        println!("{}", json!({ "ok": ok, "checks": v }));
    } else {
        for (n, pass, d) in &checks {
            println!("[{}] {n}: {d}", if *pass { " ok " } else { "FAIL" });
        }
    }
    Ok(if ok { Exit::Ok } else { Exit::Error } as u8)
}
