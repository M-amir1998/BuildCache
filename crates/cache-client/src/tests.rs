//! Client tests against a real in-process server.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cache_core::protocol::ErrorCode;
use cache_core::{ActionKey, ActionResult, Digest, Hash, Namespace, OutputFile, RelPath};
use cache_server::config::ServerConfig;

use crate::{CacheClient, ClientConfig, ClientError, RetryPolicy};

pub(crate) async fn server(dir: &Path) -> cache_server::RunningServer {
    let root = dir
        .join("server-store")
        .to_string_lossy()
        .replace('\\', "/");
    let cfg = ServerConfig::from_toml_str(&format!(
        "listen = \"127.0.0.1:0\"\n[storage]\nroot = \"{root}\"\ncapacity_bytes = 50000000\nmax_blob_bytes = 10000000\n"
    ))
    .unwrap();
    cache_server::start(cfg).await.unwrap()
}

pub(crate) fn client(base: &str) -> CacheClient {
    CacheClient::new(ClientConfig::new(base, Namespace::new("main").unwrap())).unwrap()
}

fn blob_file(srv: &cache_server::RunningServer, d: &Digest) -> PathBuf {
    let hex = d.hash.to_hex();
    srv.state
        .store
        .root()
        .join("cas")
        .join("1")
        .join(&hex[0..2])
        .join(&hex[2..4])
        .join(hex)
}

#[tokio::test]
async fn verified_upload_and_download() {
    let dir = tempfile::tempdir().unwrap();
    let srv = server(dir.path()).await;
    let c = client(&srv.base_url());
    assert_eq!(c.health().await.unwrap().status, "ok");

    let src = dir.path().join("src.bin");
    let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 256) as u8).collect();
    std::fs::write(&src, &data).unwrap();
    let d = Digest::of(&data);

    assert!(!c.has_blob(&d).await.unwrap());
    assert!(c.ensure_blob_file(&d, &src).await.unwrap());
    assert!(
        !c.ensure_blob_file(&d, &src).await.unwrap(),
        "second ensure skips upload"
    );
    assert!(c.has_blob(&d).await.unwrap());

    let dest = dir.path().join("out").join("copy.bin");
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    assert!(c.download_blob(&d, &dest).await.unwrap());
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    assert_eq!(c.get_blob_bytes(&d).await.unwrap().unwrap(), data);

    let missing = Digest::of(b"absent");
    let miss_dest = dir.path().join("out").join("missing.bin");
    assert!(!c.download_blob(&missing, &miss_dest).await.unwrap());
    assert!(!miss_dest.exists());
    srv.shutdown().await.unwrap();
}

#[tokio::test]
async fn corrupted_server_copy_is_detected_and_nothing_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let srv = server(dir.path()).await;
    let c = client(&srv.base_url());
    let data = b"precious artifact bytes".to_vec();
    let d = Digest::of(&data);
    c.put_blob_bytes(&d, data.clone()).await.unwrap();

    // Flip bytes on the server's disk, keeping the length.
    let path = blob_file(&srv, &d);
    let mut bad = std::fs::read(&path).unwrap();
    bad[0] ^= 0xff;
    std::fs::write(&path, &bad).unwrap();

    let out_dir = dir.path().join("restore");
    std::fs::create_dir_all(&out_dir).unwrap();
    let dest = out_dir.join("artifact");
    let err = c.download_blob(&d, &dest).await.unwrap_err();
    assert!(matches!(err, ClientError::Integrity { .. }), "{err:?}");
    assert!(!dest.exists());
    assert_eq!(
        std::fs::read_dir(&out_dir).unwrap().count(),
        0,
        "temp file removed"
    );
    assert!(matches!(
        c.get_blob_bytes(&d).await,
        Err(ClientError::Integrity { .. })
    ));

    // Reporting it makes the server re-hash, quarantine and forget the copy,
    // after which a fresh upload repairs the cache.
    use cache_core::protocol::VerifyOutcome;
    assert_eq!(c.verify_blob(&d).await.unwrap(), VerifyOutcome::Corrupt);
    assert!(!c.has_blob(&d).await.unwrap());
    assert_eq!(c.verify_blob(&d).await.unwrap(), VerifyOutcome::Missing);
    assert!(
        c.ensure_blob_file(&d, &{
            let p = dir.path().join("good");
            std::fs::write(&p, &data).unwrap();
            p
        })
        .await
        .unwrap()
    );
    assert_eq!(c.get_blob_bytes(&d).await.unwrap().unwrap(), data);
    assert_eq!(c.verify_blob(&d).await.unwrap(), VerifyOutcome::Ok);
    srv.shutdown().await.unwrap();
}

#[tokio::test]
async fn actions_round_trip_and_conflicts_are_not_retried() {
    let dir = tempfile::tempdir().unwrap();
    let srv = server(dir.path()).await;
    let c = client(&srv.base_url());
    for d in [&b"one"[..], b"two"] {
        c.put_blob_bytes(&Digest::of(d), d.to_vec()).await.unwrap();
    }
    let m = |d: &[u8]| {
        ActionResult::new(vec![OutputFile {
            path: RelPath::new("out").unwrap(),
            digest: Digest::of(d),
            executable: false,
        }])
        .unwrap()
    };
    let key = ActionKey(Hash::of(b"k"));
    assert!(c.get_action(&key).await.unwrap().is_none());
    c.put_action(&key, &m(b"one")).await.unwrap();
    assert_eq!(
        c.get_action(&key).await.unwrap().unwrap().manifest,
        m(b"one")
    );
    let start = Instant::now();
    let err = c.put_action(&key, &m(b"two")).await.unwrap_err();
    assert_eq!(err.code(), Some(ErrorCode::Conflict));
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "conflicts are not retried"
    );
    assert!(c.delete_action(&key).await.unwrap());
    srv.shutdown().await.unwrap();
}

#[tokio::test]
async fn unreachable_server_fails_fast_within_deadline() {
    // Bind then drop a listener to get a port with nothing listening.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut cfg = ClientConfig::new(
        format!("http://127.0.0.1:{port}"),
        Namespace::new("main").unwrap(),
    );
    cfg.retry = RetryPolicy {
        max_attempts: 3,
        base_delay: Duration::from_millis(20),
        max_delay: Duration::from_millis(50),
        deadline: Duration::from_secs(2),
    };
    let c = CacheClient::new(cfg).unwrap();
    let start = Instant::now();
    let err = c.get_action(&ActionKey(Hash::of(b"x"))).await.unwrap_err();
    assert!(matches!(err, ClientError::Unavailable(_)), "{err:?}");
    assert!(err.is_retryable());
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn rejects_unsupported_urls() {
    let ns = Namespace::new("main").unwrap();
    assert!(CacheClient::new(ClientConfig::new("ftp://x", ns.clone())).is_err());
    assert!(CacheClient::new(ClientConfig::new("https://x", ns)).is_err());
}

/// A fake server that announces the full length, sends half of the body and
/// hangs up, on every connection.
async fn truncating_server(body: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let body = body.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\ncontent-length: {}\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body[..body.len() / 2]).await;
                let _ = sock.flush().await;
                // Dropping the socket ends the response early.
            });
        }
    });
    (format!("http://{addr}"), task)
}

#[tokio::test]
async fn interrupted_download_writes_nothing() {
    let data: Vec<u8> = (0..500_000u32).map(|i| (i % 253) as u8).collect();
    let d = Digest::of(&data);
    let (url, server) = truncating_server(data).await;
    let mut cfg = ClientConfig::new(url, Namespace::new("main").unwrap());
    cfg.retry = RetryPolicy {
        max_attempts: 2,
        base_delay: Duration::from_millis(10),
        max_delay: Duration::from_millis(20),
        deadline: Duration::from_secs(5),
    };
    let c = CacheClient::new(cfg).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("artifact.bin");
    let err = c.download_blob(&d, &dest).await.unwrap_err();
    assert!(
        matches!(
            err,
            ClientError::Unavailable(_) | ClientError::Integrity { .. }
        ),
        "{err:?}"
    );
    assert!(!dest.exists());
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "no partial or temp file left"
    );
    assert!(c.get_blob_bytes(&d).await.is_err());
    server.abort();
}
