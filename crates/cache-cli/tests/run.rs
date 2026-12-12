//! End-to-end tests of `buildcache run` with a real rustc build of the
//! examples/fixture program, isolated workspaces and an in-process server.
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use cache_client::run::RunReport;
use cache_server::config::ServerConfig;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/fixture")
}

/// Copy the fixture into a fresh, isolated workspace.
fn workspace(base: &Path, name: &str) -> PathBuf {
    let ws = base.join(name);
    std::fs::create_dir_all(ws.join("src")).unwrap();
    for cfg in ["buildcache.toml", "report.toml"] {
        std::fs::copy(fixture_dir().join(cfg), ws.join(cfg)).unwrap();
    }
    for e in std::fs::read_dir(fixture_dir().join("src")).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), ws.join("src").join(e.file_name())).unwrap();
    }
    ws
}

fn exe(ws: &Path) -> PathBuf {
    ws.join("out")
        .join(format!("fixture{}", std::env::consts::EXE_SUFFIX))
}

/// The downstream test: always executed, on cold and warm paths alike.
fn self_test(ws: &Path) {
    let out = Command::new(exe(ws)).arg("--self-test").output().unwrap();
    assert!(out.status.success(), "self-test failed in {}", ws.display());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "self-test ok");
}

fn buildcache(server: Option<&str>, args: &[&str], ws: &Path) -> (i32, String, String) {
    buildcache_cfg(server, args, &ws.join("buildcache.toml"))
}

fn buildcache_cfg(server: Option<&str>, args: &[&str], config: &Path) -> (i32, String, String) {
    buildcache_token(server, args, config, None)
}

fn buildcache_token(
    server: Option<&str>,
    args: &[&str],
    config: &Path,
    token: Option<&str>,
) -> (i32, String, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_buildcache"));
    c.env_remove("BUILDCACHE_SERVER")
        .env_remove("BUILDCACHE_NAMESPACE")
        .env_remove("BUILDCACHE_TOKEN")
        .env_remove("FIXTURE_VARIANT");
    if let Some(t) = token {
        c.env("BUILDCACHE_TOKEN", t);
    }
    if let Some(s) = server {
        c.args(["--server", s]);
    }
    c.arg("--json").args(args).arg("--config").arg(config);
    let out = c.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn run(server: Option<&str>, ws: &Path, extra: &[&str]) -> (i32, RunReport) {
    run_cfg(server, &ws.join("buildcache.toml"), extra)
}

fn run_cfg(server: Option<&str>, config: &Path, extra: &[&str]) -> (i32, RunReport) {
    run_token(server, config, extra, None)
}

fn run_token(
    server: Option<&str>,
    config: &Path,
    extra: &[&str],
    token: Option<&str>,
) -> (i32, RunReport) {
    let mut args = vec!["run"];
    args.extend_from_slice(extra);
    let (code, out, err) = buildcache_token(server, &args, config, token);
    let report: RunReport = serde_json::from_str(out.trim())
        .unwrap_or_else(|e| panic!("bad report ({e}); exit {code}; stdout {out}; stderr {err}"));
    (code, report)
}

async fn server(dir: &Path) -> cache_server::RunningServer {
    let root = dir.join("store").to_string_lossy().replace('\\', "/");
    let cfg = ServerConfig::from_toml_str(&format!(
        "listen = \"127.0.0.1:0\"\n[storage]\nroot = \"{root}\"\ncapacity_bytes = 200000000\nmax_blob_bytes = 50000000\n"
    ))
    .unwrap();
    cache_server::start(cfg).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cold_warm_change_and_failure_paths() {
    let dir = tempfile::tempdir().unwrap();
    let srv = server(dir.path()).await;
    let url = srv.base_url();
    let s = Some(url.as_str());

    // Cold build in workspace 1.
    let ws1 = workspace(dir.path(), "ws1");
    let (code, r) = run(s, &ws1, &[]);
    assert_eq!(code, 0);
    assert_eq!(r.result, "miss");
    assert_eq!(r.published, "created");
    assert!(r.build_ms > 0.0 && r.uploaded_bytes > 0);
    self_test(&ws1);

    // Warm build in an isolated workspace 2: restored, not rebuilt.
    let ws2 = workspace(dir.path(), "ws2");
    let (code, r) = run(s, &ws2, &[]);
    assert_eq!(code, 0);
    assert_eq!(r.result, "hit", "{r:?}");
    assert_eq!(r.build_ms, 0.0);
    assert!(r.downloaded_bytes > 0);
    assert_eq!(
        std::fs::read(exe(&ws2)).unwrap(),
        std::fs::read(exe(&ws1)).unwrap()
    );
    self_test(&ws2);
    assert!(
        std::fs::read_dir(&ws2).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".buildcache-staging")),
        "staging directory cleaned up"
    );

    // Second stage: the compiled program is the generator. It prints to
    // stdout, which must not corrupt the JSON report, and its output is
    // checked against an independent run of the same binary.
    let expected = Command::new(exe(&ws1)).output().unwrap().stdout;
    let (code, r) = run_cfg(s, &ws1.join("report.toml"), &[]);
    assert_eq!(
        (code, r.result.as_str(), r.published.as_str()),
        (0, "miss", "created")
    );
    assert_eq!(std::fs::read(ws1.join("out/report.txt")).unwrap(), expected);
    let (_, r) = run_cfg(s, &ws2.join("report.toml"), &[]);
    assert_eq!(r.result, "hit", "same binary bytes => same stage-two key");
    assert_eq!(std::fs::read(ws2.join("out/report.txt")).unwrap(), expected);

    // Warm again over an existing output.
    let (_, r) = run(s, &ws2, &[]);
    assert_eq!(r.result, "hit");
    self_test(&ws2);

    // Changed input content -> different key -> miss.
    let key_before = r.key.clone();
    let crc = ws2.join("src/crc.rs");
    let mut text = std::fs::read_to_string(&crc).unwrap();
    text.push_str("\n// changed input\n");
    std::fs::write(&crc, text).unwrap();
    let (_, r) = run(s, &ws2, &[]);
    assert_eq!(r.result, "miss");
    assert_ne!(r.key, key_before);
    self_test(&ws2);

    // Allow-listed environment variable changes the key.
    let (_, out, _) = buildcache(s, &["key"], &ws1);
    let k1: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_buildcache"))
        .env("FIXTURE_VARIANT", "b")
        .args(["--json", "key", "--config"])
        .arg(ws1.join("buildcache.toml"))
        .output()
        .unwrap();
    let k2: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_ne!(k1["key"], k2["key"]);
    let comps = k2["components"].to_string();
    assert!(
        comps.contains("env.FIXTURE_VARIANT") && !comps.contains("\"b\""),
        "{comps}"
    );

    // A failing build is reported with its exit code and never cached.
    let ws3 = workspace(dir.path(), "ws3");
    std::fs::write(ws3.join("src/sieve.rs"), "this is not rust").unwrap();
    let (code, r) = run(s, &ws3, &[]);
    assert_eq!(r.result, "build_failed");
    assert_ne!(code, 0);
    assert_eq!(r.published, "skipped");
    assert!(!exe(&ws3).exists());
    let (_, r) = run(s, &ws3, &[]);
    assert_eq!(
        r.result, "build_failed",
        "failed builds must not become hits"
    );

    let stats = srv.state.store.stats().await.unwrap();
    assert_eq!(stats.actions, 3, "{stats:?}");
    srv.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unavailable_cache_falls_back_unless_strict() {
    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let dead = format!("http://127.0.0.1:{port}");
    let ws = workspace(dir.path(), "ws");

    let (code, r) = run(Some(&dead), &ws, &[]);
    assert_eq!(code, 0);
    assert_eq!(r.result, "bypass");
    assert!(r.reason.unwrap().contains("unavailable"));
    self_test(&ws);

    let (code, _, err) = buildcache(Some(&dead), &["run", "--strict"], &ws);
    assert_eq!(code, 4, "{err}");

    // No server configured at all: plain local build.
    let (code, r) = run(None, &ws, &[]);
    assert_eq!((code, r.result.as_str()), (0, "bypass"));
    self_test(&ws);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn corrupted_or_mismatched_cache_entries_trigger_a_correct_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let srv = server(dir.path()).await;
    let url = srv.base_url();
    let s = Some(url.as_str());

    let ws1 = workspace(dir.path(), "ws1");
    let (_, r) = run(s, &ws1, &[]);
    assert_eq!(r.result, "miss");

    // Corrupt the stored executable (same length) on the server's disk.
    let digest = {
        let out = Command::new(env!("CARGO_BIN_EXE_buildcache"))
            .args(["--json", "digest"])
            .arg(exe(&ws1))
            .output()
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        v["hash"].as_str().unwrap().to_owned()
    };
    let blob = srv
        .state
        .store
        .root()
        .join("cas")
        .join("1")
        .join(&digest[0..2])
        .join(&digest[2..4])
        .join(&digest);
    let mut bytes = std::fs::read(&blob).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0x55;
    std::fs::write(&blob, &bytes).unwrap();

    let ws2 = workspace(dir.path(), "ws2");
    let (code, r) = run(s, &ws2, &[]);
    assert_eq!(code, 0);
    assert_eq!(r.result, "miss", "{r:?}");
    assert!(
        r.warnings.iter().any(|w| w.contains("integrity")),
        "{:?}",
        r.warnings
    );
    assert!(
        r.warnings.iter().any(|w| w.contains("quarantined")),
        "server re-check: {:?}",
        r.warnings
    );
    assert!(r.build_ms > 0.0);
    self_test(&ws2);
    // The server confirmed the damage, so the rebuilt result was republished
    // and the next run is a verified hit again.
    assert_eq!(r.published, "created", "{r:?}");
    let ws2b = workspace(dir.path(), "ws2b");
    let (code, r) = run(s, &ws2b, &[]);
    assert_eq!((code, r.result.as_str()), (0, "hit"), "{r:?}");
    self_test(&ws2b);

    // A manifest that lists undeclared outputs is never restored.
    let ws3 = workspace(dir.path(), "ws3");
    let (_, out, _) = buildcache(s, &["key"], &ws3);
    let key = serde_json::from_str::<serde_json::Value>(out.trim()).unwrap()["key"]
        .as_str()
        .unwrap()
        .to_owned();
    srv.state
        .store
        .invalidate_action(
            &cache_core::Namespace::new("main").unwrap(),
            cache_core::ActionKey::parse(&key).unwrap(),
        )
        .await
        .unwrap();
    let evil = b"not a program".to_vec();
    let d = cache_core::Digest::of(&evil);
    let ns = cache_core::Namespace::new("main").unwrap();
    srv.state.store.put_blob(&ns, d, &evil[..]).await.unwrap();
    let m = cache_core::ActionResult::new(vec![cache_core::OutputFile {
        path: cache_core::RelPath::new("evil.txt").unwrap(),
        digest: d,
        executable: false,
    }])
    .unwrap();
    srv.state
        .store
        .put_action(&ns, cache_core::ActionKey::parse(&key).unwrap(), m)
        .await
        .unwrap();
    let (code, r) = run(s, &ws3, &[]);
    assert_eq!(code, 0);
    assert_eq!(r.result, "miss");
    assert_eq!(r.published, "conflict");
    assert!(!ws3.join("evil.txt").exists());
    self_test(&ws3);
    srv.shutdown().await.unwrap();
}

/// Replace the fixture's toolchain fingerprint with one that also reads a
/// version file, standing in for an upgraded compiler: argv and inputs stay
/// identical, only the fingerprint output changes.
fn with_fake_toolchain(ws: &Path, version: &str) {
    std::fs::write(ws.join("toolchain-version.txt"), version).unwrap();
    let cmd = if cfg!(windows) {
        r#"["cmd", "/C", "type", "toolchain-version.txt"]"#
    } else {
        r#"["cat", "toolchain-version.txt"]"#
    };
    let cfg = ws.join("buildcache.toml");
    let text = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(&cfg, format!("{text}fake_compiler = {cmd}\n")).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn toolchain_change_is_a_miss() {
    let dir = tempfile::tempdir().unwrap();
    let srv = server(dir.path()).await;
    let url = srv.base_url();
    let s = Some(url.as_str());
    let ws1 = workspace(dir.path(), "ws1");
    with_fake_toolchain(&ws1, "fake-compiler 1.0.0\n");
    let (_, r1) = run(s, &ws1, &[]);
    assert_eq!(
        (r1.result.as_str(), r1.published.as_str()),
        ("miss", "created")
    );

    let ws2 = workspace(dir.path(), "ws2");
    with_fake_toolchain(&ws2, "fake-compiler 1.0.0\n");
    let (_, r2) = run(s, &ws2, &[]);
    assert_eq!(r2.result, "hit", "same toolchain hits");
    assert_eq!(r2.key, r1.key);

    let ws3 = workspace(dir.path(), "ws3");
    with_fake_toolchain(&ws3, "fake-compiler 1.0.1\n");
    let (code, r3) = run(s, &ws3, &[]);
    assert_eq!(code, 0);
    assert_eq!(
        r3.result, "miss",
        "upgraded toolchain must not reuse old outputs"
    );
    assert_ne!(r3.key, r1.key);
    self_test(&ws3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_token_reads_but_never_writes() {
    const WRITER: &str = "ci-writer-token-0123456789abcdef";
    const READER: &str = "pr-reader-token-0123456789abcdef";
    let dir = tempfile::tempdir().unwrap();
    let root = dir
        .path()
        .join("store")
        .to_string_lossy()
        .replace('\\', "/");
    let cfg = ServerConfig::from_toml_str(&format!(
        r#"listen = "127.0.0.1:0"
[storage]
root = "{root}"
capacity_bytes = 200000000
max_blob_bytes = 50000000
[auth]
mode = "token"
[[auth.tokens]]
name = "ci"
sha256 = "{}"
namespaces = ["main"]
access = ["read", "write"]
[[auth.tokens]]
name = "pr"
sha256 = "{}"
namespaces = ["main"]
access = ["read"]
"#,
        cache_core::Hash::of(WRITER.as_bytes()),
        cache_core::Hash::of(READER.as_bytes()),
    ))
    .unwrap();
    let srv = cache_server::start(cfg).await.unwrap();
    let url = srv.base_url();
    let s = Some(url.as_str());
    let actions = || async { srv.state.store.stats().await.unwrap().actions };

    // A read-only token builds locally; its publish is refused, the build
    // still succeeds, and nothing reaches the cache.
    let ws1 = workspace(dir.path(), "ws1");
    let cfg1 = ws1.join("buildcache.toml");
    let (code, r) = run_token(s, &cfg1, &[], Some(READER));
    assert_eq!(code, 0, "{r:?}");
    assert_eq!(
        (r.result.as_str(), r.published.as_str()),
        ("miss", "failed"),
        "{r:?}"
    );
    self_test(&ws1);
    let (_, r) = run_token(s, &cfg1, &["--no-upload"], Some(READER));
    assert_eq!(r.published, "skipped");
    assert_eq!(actions().await, 0);
    assert_eq!(
        srv.state.store.stats().await.unwrap().blobs,
        0,
        "no blob uploaded"
    );

    // Without any token the server refuses the lookup: bypass, or exit 6
    // (rejected) in strict mode.
    let (code, r) = run_token(s, &cfg1, &[], None);
    assert_eq!((code, r.result.as_str()), (0, "bypass"), "{r:?}");
    let (code, _, _) = buildcache_token(s, &["run", "--strict"], &cfg1, None);
    assert_eq!(code, 6);

    // The trusted writer populates the cache; the reader then hits.
    let ws2 = workspace(dir.path(), "ws2");
    let (_, r) = run_token(s, &ws2.join("buildcache.toml"), &[], Some(WRITER));
    assert_eq!(r.published, "created", "{r:?}");
    let ws3 = workspace(dir.path(), "ws3");
    let (_, r) = run_token(s, &ws3.join("buildcache.toml"), &[], Some(READER));
    assert_eq!(r.result, "hit", "{r:?}");
    self_test(&ws3);
    assert_eq!(actions().await, 1);
    srv.shutdown().await.unwrap();
}
