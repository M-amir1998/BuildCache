//! The access log is structured and never contains secrets. This lives in its
//! own test binary because it installs a process-wide log subscriber.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use cache_core::{ActionKey, Digest, Hash};
use cache_server::config::ServerConfig;

const WRITER: &str = "log-writer-token-0123456789abcdef";
const READER: &str = "log-reader-token-0123456789abcdef";
const BOGUS: &str = "not-a-real-token-but-long-enough";

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn access_log_is_structured_and_never_contains_secrets() {
    let buf = LogBuf::default();
    let writer = buf.clone();
    tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::INFO)
        .with_writer(move || writer.clone())
        .init();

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
        Hash::of(WRITER.as_bytes()),
        Hash::of(READER.as_bytes())
    ))
    .unwrap();
    let srv = cache_server::start(cfg).await.unwrap();
    let base = srv.base_url();
    let c = reqwest::Client::new();
    let payload = b"PAYLOAD-THAT-MUST-NOT-BE-LOGGED".to_vec();
    let d = Digest::of(&payload);
    let url = format!(
        "{base}/v1/namespaces/main/blobs/{}/{}",
        d.hash, d.size_bytes
    );
    let k = ActionKey(Hash::of(b"log-test"));

    let r = c
        .put(&url)
        .bearer_auth(WRITER)
        .body(payload.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let r = c.get(&url).bearer_auth(READER).send().await.unwrap();
    assert_eq!(r.bytes().await.unwrap().len(), payload.len());
    let r = c
        .get(format!("{base}/v1/namespaces/main/actions/{k}"))
        .bearer_auth(READER)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let r = c
        .put(&url)
        .bearer_auth(READER)
        .body(payload.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    let r = c.get(&url).bearer_auth(BOGUS).send().await.unwrap();
    assert_eq!(r.status(), 401);
    srv.shutdown().await.unwrap();

    let text = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    for secret in [WRITER, READER, BOGUS, "PAYLOAD-THAT-MUST-NOT"] {
        assert!(!text.contains(secret), "log contains {secret}");
    }
    let requests: Vec<serde_json::Value> = text
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["fields"]["message"] == "request")
        .map(|v| v["fields"].clone())
        .collect();
    let find = |op: &str, status: u64| {
        requests
            .iter()
            .find(|f| f["op"] == op && f["status"] == status)
            .unwrap_or_else(|| panic!("no {op} {status} line in {requests:#?}"))
            .clone()
    };
    let put = find("put_blob", 201);
    assert_eq!(put["outcome"], "created");
    assert_eq!(put["ns"], "main");
    assert_eq!(put["bytes"], payload.len() as u64);
    assert!(put["request_id"].as_str().is_some_and(|s| !s.is_empty()));
    let get = find("get_blob", 200);
    assert_eq!(get["outcome"], "hit");
    assert_eq!(get["bytes"], payload.len() as u64);
    assert_eq!(find("get_action", 404)["outcome"], "miss");
    assert_eq!(find("put_blob", 403)["outcome"], "forbidden");
    assert_eq!(find("get_blob", 401)["outcome"], "unauthorized");
    assert!(requests.iter().all(|f| f["duration_ms"].is_number()));
    let ids: std::collections::HashSet<&str> = requests
        .iter()
        .filter_map(|f| f["request_id"].as_str())
        .collect();
    assert_eq!(ids.len(), requests.len(), "request ids are unique");
}
