//! Hard-kill tests: a real `buildcache serve` process is killed (SIGKILL on
//! Unix, TerminateProcess on Windows) in the middle of an upload or a
//! download, then a new server is started on the same store. Acknowledged
//! data must survive, partial data must be invisible, and the restarted
//! server must report and repair the unclean shutdown.
#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use cache_client::{CacheClient, ClientConfig};
use cache_core::{ActionKey, ActionResult, Digest, Hash, Namespace, OutputFile, RelPath};

struct Server {
    child: Child,
    addr: String,
    /// Fields of the "store opened" log record.
    opened: serde_json::Value,
}

impl Server {
    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_config(dir: &Path) -> std::path::PathBuf {
    let root = dir.join("store").to_string_lossy().replace('\\', "/");
    let cfg = dir.join("server.toml");
    std::fs::write(
        &cfg,
        format!(
            "listen = \"127.0.0.1:0\"\n[storage]\nroot = \"{root}\"\ncapacity_bytes = 268435456\nmax_blob_bytes = 33554432\n[log]\nformat = \"json\"\n"
        ),
    )
    .unwrap();
    cfg
}

/// Start `buildcache serve` and wait for its "listening" record. Retries
/// briefly if the previous (killed) process still holds the store lock.
fn start(cfg: &Path) -> Server {
    for _ in 0..20 {
        let mut child = Command::new(env!("CARGO_BIN_EXE_buildcache"))
            .args(["serve", "--config"])
            .arg(cfg)
            .env("BUILDCACHE_LOG", "info")
            .env_remove("BUILDCACHE_LISTEN")
            .env_remove("BUILDCACHE_STORAGE_ROOT")
            .env_remove("BUILDCACHE_LOG_FORMAT")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut opened = serde_json::Value::Null;
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut log = String::new();
        while Instant::now() < deadline {
            let Ok(line) = rx.recv_timeout(Duration::from_millis(200)) else {
                if child.try_wait().unwrap().is_some() {
                    break;
                }
                continue;
            };
            log.push_str(&line);
            log.push('\n');
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            match v["fields"]["message"].as_str() {
                Some("store opened") => opened = v["fields"].clone(),
                Some("listening") => {
                    let addr = v["fields"]["addr"].as_str().unwrap().to_owned();
                    // Keep draining stderr so the server never blocks on it.
                    std::thread::spawn(move || for _ in rx {});
                    return Server {
                        child,
                        addr,
                        opened,
                    };
                }
                _ => {}
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        assert!(log.contains("locked"), "server failed to start:\n{log}");
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("store stayed locked after the previous server was killed");
}

fn client(url: &str) -> CacheClient {
    CacheClient::new(ClientConfig::new(url, Namespace::new("main").unwrap())).unwrap()
}

fn payload(seed: u8) -> Vec<u8> {
    (0..4 * 1024 * 1024u32)
        .map(|i| (i.wrapping_mul(31).wrapping_add(seed as u32) >> 3) as u8)
        .collect()
}

fn metric(url: &str, name: &str) -> f64 {
    let addr = url.trim_start_matches("http://");
    let mut s = TcpStream::connect(addr).unwrap();
    write!(
        s,
        "GET /metrics HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n"
    )
    .unwrap();
    let mut text = String::new();
    s.read_to_string(&mut text).unwrap();
    text.lines()
        .find_map(|l| l.strip_prefix(name)?.trim().parse().ok())
        .unwrap_or(0.0)
}

/// Bytes written to staging files so far. `fs::metadata` on the path is
/// used because a directory listing on NTFS reports a stale size for a file
/// that is still open for writing.
fn staged_bytes(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir.join("store/tmp")) else {
        return 0;
    };
    rd.filter_map(|e| std::fs::metadata(e.ok()?.path()).ok())
        .map(|m| m.len())
        .sum()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kill_during_upload_leaves_no_partial_blob() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = write_config(dir.path());
    let srv = start(&cfg);
    assert_eq!(srv.opened["unclean_shutdown"], false);
    let data = payload(1);
    let d = Digest::of(&data);

    // Send the headers and a quarter of the body, then kill the server
    // while the upload is in progress.
    let mut sock = TcpStream::connect(&srv.addr).unwrap();
    write!(
        sock,
        "PUT /v1/namespaces/main/blobs/{}/{} HTTP/1.1\r\nhost: localhost\r\ncontent-length: {}\r\n\r\n",
        d.hash, d.size_bytes, d.size_bytes
    )
    .unwrap();
    sock.write_all(&data[..data.len() / 4]).unwrap();
    sock.flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while metric(&srv.url(), "buildcache_active_uploads") < 1.0 || staged_bytes(dir.path()) == 0 {
        assert!(Instant::now() < deadline, "upload never started streaming");
        std::thread::sleep(Duration::from_millis(20));
    }
    srv.kill();
    drop(sock);

    let srv = start(&cfg);
    assert_eq!(srv.opened["unclean_shutdown"], true, "{}", srv.opened);
    assert_eq!(srv.opened["stale_temp_files_removed"], 1, "{}", srv.opened);
    let c = client(&srv.url());
    assert!(!c.has_blob(&d).await.unwrap());
    assert_eq!(
        std::fs::read_dir(dir.path().join("store/tmp"))
            .unwrap()
            .count(),
        0
    );
    let stats = c.admin_get("/v1/admin/stats").await.unwrap();
    assert_eq!(stats["blobs"], 0);
    assert_eq!(stats["reserved_bytes"], 0);
    c.put_blob_bytes(&d, data.clone()).await.unwrap();
    assert_eq!(c.get_blob_bytes(&d).await.unwrap().unwrap(), data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kill_during_download_keeps_acknowledged_data() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = write_config(dir.path());
    let srv = start(&cfg);
    let c = client(&srv.url());
    let data = payload(2);
    let d = Digest::of(&data);
    c.put_blob_bytes(&d, data.clone()).await.unwrap();
    let key = ActionKey(Hash::of(b"kill-test-action"));
    let manifest = ActionResult::new(vec![OutputFile {
        path: RelPath::new("out/big.bin").unwrap(),
        digest: d,
        executable: false,
    }])
    .unwrap();
    c.put_action(&key, &manifest).await.unwrap();

    // Start a download, read part of it, then kill the server.
    let mut sock = TcpStream::connect(&srv.addr).unwrap();
    write!(
        sock,
        "GET /v1/namespaces/main/blobs/{}/{} HTTP/1.1\r\nhost: localhost\r\n\r\n",
        d.hash, d.size_bytes
    )
    .unwrap();
    let mut first = vec![0u8; 64 * 1024];
    sock.read_exact(&mut first).unwrap();
    srv.kill();
    let mut rest = Vec::new();
    let _ = sock.read_to_end(&mut rest);
    assert!(
        first.len() + rest.len() < data.len(),
        "the download was cut short"
    );

    // Acknowledged blob and manifest survive the kill intact.
    let srv = start(&cfg);
    assert_eq!(srv.opened["unclean_shutdown"], true, "{}", srv.opened);
    assert_eq!(srv.opened["orphan_files_removed"], 0, "{}", srv.opened);
    assert_eq!(srv.opened["missing_rows_removed"], 0, "{}", srv.opened);
    let c = client(&srv.url());
    let entry = c.get_action(&key).await.unwrap().unwrap();
    assert_eq!(entry.manifest, manifest);
    // get_blob_bytes verifies the digest of what it receives.
    assert_eq!(c.get_blob_bytes(&d).await.unwrap().unwrap(), data);
}
