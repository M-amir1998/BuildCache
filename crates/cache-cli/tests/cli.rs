//! End-to-end tests of the `buildcache` binary against an in-process server.
#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::process::{Command, Output};

use cache_server::config::ServerConfig;

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_buildcache"));
    c.env_remove("BUILDCACHE_SERVER")
        .env_remove("BUILDCACHE_NAMESPACE")
        .env_remove("BUILDCACHE_TOKEN");
    c
}

fn run(cmd: &mut Command) -> (i32, String, String) {
    let Output {
        status,
        stdout,
        stderr,
    } = cmd.output().unwrap();
    (
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

async fn server(dir: &Path) -> cache_server::RunningServer {
    let root = dir.join("store").to_string_lossy().replace('\\', "/");
    let cfg = ServerConfig::from_toml_str(&format!(
        "listen = \"127.0.0.1:0\"\n[storage]\nroot = \"{root}\"\ncapacity_bytes = 50000000\nmax_blob_bytes = 10000000\n"
    ))
    .unwrap();
    cache_server::start(cfg).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_get_and_exit_codes() {
    let dir = tempfile::tempdir().unwrap();
    let srv = server(dir.path()).await;
    let url = srv.base_url();
    let file = dir.path().join("artifact.bin");
    std::fs::write(&file, b"cli payload").unwrap();

    let (code, out, _) = run(bin().args(["--json", "digest"]).arg(&file));
    assert_eq!(code, 0);
    let digest = serde_json::from_str::<serde_json::Value>(&out).unwrap()["digest"]
        .as_str()
        .unwrap()
        .to_owned();

    let (code, out, err) = run(bin().args(["--server", &url, "--json", "put"]).arg(&file));
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("uploaded"));
    let (_, out, _) = run(bin().args(["--server", &url, "--json", "put"]).arg(&file));
    assert!(out.contains("already_present"));

    let dest = dir.path().join("restored.bin");
    let (code, _, err) = run(bin()
        .args(["--server", &url, "get", &digest, "-o"])
        .arg(&dest));
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read(&dest).unwrap(), b"cli payload");

    // Miss -> 3, invalid digest -> 2, existing output -> 2.
    let absent = format!("{}/{}", "0".repeat(64), 1);
    let (code, _, _) = run(bin()
        .args(["--server", &url, "get", &absent, "-o"])
        .arg(dir.path().join("x")));
    assert_eq!(code, 3);
    let (code, _, _) = run(bin()
        .args(["--server", &url, "get", "nonsense", "-o"])
        .arg(dir.path().join("y")));
    assert_eq!(code, 2);
    let (code, _, _) = run(bin()
        .args(["--server", &url, "get", &digest, "-o"])
        .arg(&dest));
    assert_eq!(code, 2);

    // Action miss -> 3.
    let (code, _, _) = run(bin().args(["--server", &url, "action", "get", &"a".repeat(64)]));
    assert_eq!(code, 3);
    srv.shutdown().await.unwrap();
}

#[test]
fn unavailable_server_exits_4_and_missing_server_exits_2() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (code, _, err) = run(bin().args([
        "--server",
        &format!("http://127.0.0.1:{port}"),
        "action",
        "get",
        &"b".repeat(64),
    ]));
    assert_eq!(code, 4, "{err}");
    let (code, _, _) = run(bin().args(["action", "get", &"b".repeat(64)]));
    assert_eq!(code, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn maintenance_commands_online_and_offline() {
    let dir = tempfile::tempdir().unwrap();
    let srv = server(dir.path()).await;
    let url = srv.base_url();
    let file = dir.path().join("artifact.bin");
    std::fs::write(&file, b"maintenance payload").unwrap();
    let (code, out, err) = run(bin().args(["--server", &url, "--json", "put"]).arg(&file));
    assert_eq!(code, 0, "{err}");
    let digest = serde_json::from_str::<serde_json::Value>(&out).unwrap()["digest"]
        .as_str()
        .unwrap()
        .to_owned();

    for args in [
        vec!["gc", "--dry-run"],
        vec!["scrub", "--max-blobs", "5"],
        vec!["reconcile", "--dry-run"],
    ] {
        let (code, out, err) = run(bin().args(["--server", &url, "--json"]).args(&args));
        assert_eq!(code, 0, "{args:?}: {err}");
        let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
        assert!(v.is_object(), "{args:?}: {out}");
    }
    let (code, out, _) = run(bin().args(["--server", &url, "--json", "verify", &digest]));
    assert_eq!(code, 0);
    assert!(out.contains("\"ok\""), "{out}");

    // Offline maintenance needs the store lock: refused while the server runs.
    let root = dir
        .path()
        .join("store")
        .to_string_lossy()
        .replace('\\', "/");
    let cfg = dir.path().join("server.toml");
    std::fs::write(&cfg, format!("[storage]\nroot = \"{root}\"\n")).unwrap();
    let (code, _, err) = run(bin().args(["gc", "--offline"]).arg(&cfg));
    assert_eq!(code, 4, "{err}");
    srv.shutdown().await.unwrap();

    let (code, out, err) = run(bin().args(["--json", "scrub", "--offline"]).arg(&cfg));
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(
        (v["scanned"].as_u64(), v["completed_cycle"].as_bool()),
        (Some(1), Some(true))
    );
    let (code, out, err) = run(bin().args(["--json", "gc", "--offline"]).arg(&cfg));
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(
        v["deleted_blobs"], 0,
        "fresh blob is inside the grace period"
    );
}
