//! HTTP integration tests against a real listener on an ephemeral port.

use std::path::Path;
use std::time::Duration;

use cache_core::protocol::{
    ActionEntry, ErrorBody, ErrorCode, PutActionResponse, PutBlobResponse, PutOutcome,
};
use cache_core::{ActionKey, ActionResult, Digest, Hash, OutputFile, RelPath};
use reqwest::StatusCode;

use super::*;
use crate::config::ServerConfig;

const CI: &str = "ci-token-0123456789abcdefghij";
const PR: &str = "pr-token-0123456789abcdefghij";
const OPS: &str = "ops-token-0123456789abcdefghij";

fn config(dir: &Path, extra: &str) -> ServerConfig {
    let root = dir.join("store").to_string_lossy().replace('\\', "/");
    let text = format!(
        "listen = \"127.0.0.1:0\"\n[storage]\nroot = \"{root}\"\ncapacity_bytes = 10000000\nmax_blob_bytes = 1000000\n{extra}"
    );
    ServerConfig::from_toml_str(&text).unwrap()
}

fn token_config(dir: &Path) -> ServerConfig {
    let mut c = config(dir, "");
    let auth = format!(
        r#"
mode = "token"
[[tokens]]
name = "ci"
sha256 = "{}"
namespaces = ["main"]
access = ["read", "write"]
[[tokens]]
name = "pr"
sha256 = "{}"
namespaces = ["main"]
access = ["read"]
[[tokens]]
name = "ops"
sha256 = "{}"
admin = true
"#,
        Hash::of(CI.as_bytes()),
        Hash::of(PR.as_bytes()),
        Hash::of(OPS.as_bytes())
    );
    c.auth = toml::from_str(&auth).unwrap();
    c
}

fn blob_url(base: &str, ns: &str, d: &Digest) -> String {
    format!(
        "{base}/v1/namespaces/{ns}/blobs/{}/{}",
        d.hash, d.size_bytes
    )
}

fn action_url(base: &str, ns: &str, k: &ActionKey) -> String {
    format!("{base}/v1/namespaces/{ns}/actions/{k}")
}

fn manifest(files: &[(&str, &[u8])]) -> ActionResult {
    ActionResult::new(
        files
            .iter()
            .map(|(p, d)| OutputFile {
                path: RelPath::new(p).unwrap(),
                digest: Digest::of(d),
                executable: false,
            })
            .collect(),
    )
    .unwrap()
}

async fn error_of(resp: reqwest::Response) -> (StatusCode, ErrorBody) {
    let status = resp.status();
    let body: ErrorBody = resp.json().await.unwrap();
    (status, body)
}

#[tokio::test]
async fn health_ready_and_unknown_routes() {
    let dir = tempfile::tempdir().unwrap();
    let srv = start(config(dir.path(), "")).await.unwrap();
    let base = srv.base_url();
    let c = reqwest::Client::new();
    let r = c.get(format!("{base}/healthz")).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.headers().contains_key("x-request-id"));
    assert_eq!(
        c.get(format!("{base}/readyz"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let (st, body) = error_of(c.get(format!("{base}/nope")).send().await.unwrap()).await;
    assert_eq!(st, 404);
    assert_eq!(body.code, ErrorCode::NotFound);
    assert!(body.request_id.is_some());
    srv.shutdown().await.unwrap();
}

#[tokio::test]
async fn blob_put_head_get_and_errors() {
    let dir = tempfile::tempdir().unwrap();
    let srv = start(config(dir.path(), "")).await.unwrap();
    let base = srv.base_url();
    let c = reqwest::Client::new();
    let data = b"hello build cache".to_vec();
    let d = Digest::of(&data);
    let url = blob_url(&base, "main", &d);

    let r = c.head(&url).send().await.unwrap();
    assert_eq!(r.status(), 404);

    let r = c.put(&url).body(data.clone()).send().await.unwrap();
    assert_eq!(r.status(), 201);
    let body: PutBlobResponse = r.json().await.unwrap();
    assert_eq!(body.outcome, PutOutcome::Created);

    let r = c.put(&url).body(data.clone()).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.json::<PutBlobResponse>().await.unwrap().outcome,
        PutOutcome::AlreadyPresent
    );

    let r = c.head(&url).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.headers()["content-length"],
        data.len().to_string().as_str()
    );

    let r = c.get(&url).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["etag"], format!("\"{}\"", d.hash).as_str());
    assert_eq!(r.bytes().await.unwrap().as_ref(), data.as_slice());

    // Wrong content for the claimed digest.
    let (st, e) = error_of(
        c.put(url.replace("main", "other"))
            .body(b"hello build cachE".to_vec())
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        (st, e.code),
        (StatusCode::BAD_REQUEST, ErrorCode::DigestMismatch)
    );
    assert!(e.request_id.is_some());

    // Malformed digests and namespaces.
    for bad in [
        format!(
            "{base}/v1/namespaces/main/blobs/{}/5",
            d.hash.to_hex().to_uppercase()
        ),
        format!("{base}/v1/namespaces/main/blobs/abc/5"),
        format!("{base}/v1/namespaces/main/blobs/{}/05", d.hash),
        format!("{base}/v1/namespaces/Main/blobs/{}/5", d.hash),
    ] {
        let (st, e) = error_of(c.get(&bad).send().await.unwrap()).await;
        assert_eq!(
            (st, e.code),
            (StatusCode::BAD_REQUEST, ErrorCode::BadRequest),
            "{bad}"
        );
    }

    // Declared size above the limit is refused before reading the body.
    let huge = Digest::new(d.hash, 2_000_000);
    let (st, e) = error_of(
        c.put(blob_url(&base, "main", &huge))
            .body(vec![0u8; 10])
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        (st, e.code),
        (StatusCode::PAYLOAD_TOO_LARGE, ErrorCode::PayloadTooLarge)
    );

    // Content-Length disagreeing with the digest size.
    let (st, e) = error_of(
        c.put(blob_url(&base, "main", &Digest::of(b"abc")))
            .body(b"abcd".to_vec())
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        (st, e.code),
        (StatusCode::BAD_REQUEST, ErrorCode::DigestMismatch)
    );
    srv.shutdown().await.unwrap();
}

#[tokio::test]
async fn action_lifecycle_over_http() {
    let dir = tempfile::tempdir().unwrap();
    let srv = start(config(dir.path(), "")).await.unwrap();
    let base = srv.base_url();
    let c = reqwest::Client::new();
    let key = ActionKey(Hash::of(b"action-1"));
    let m = manifest(&[("out/app", b"binary"), ("out/log.txt", b"log")]);

    let (st, e) = error_of(c.get(action_url(&base, "main", &key)).send().await.unwrap()).await;
    assert_eq!((st, e.code), (StatusCode::NOT_FOUND, ErrorCode::NotFound));

    // Publishing before uploading outputs names exactly the missing blobs.
    c.put(blob_url(&base, "main", &Digest::of(b"binary")))
        .body(&b"binary"[..])
        .send()
        .await
        .unwrap();
    let (st, e) = error_of(
        c.put(action_url(&base, "main", &key))
            .json(&m)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        (st, e.code),
        (StatusCode::UNPROCESSABLE_ENTITY, ErrorCode::MissingBlobs)
    );
    assert_eq!(e.missing, vec![Digest::of(b"log")]);

    c.put(blob_url(&base, "main", &Digest::of(b"log")))
        .body(&b"log"[..])
        .send()
        .await
        .unwrap();
    let r = c
        .put(action_url(&base, "main", &key))
        .json(&m)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let put: PutActionResponse = r.json().await.unwrap();
    let r = c
        .put(action_url(&base, "main", &key))
        .json(&m)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);

    let entry: ActionEntry = c
        .get(action_url(&base, "main", &key))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(entry.manifest, m);
    assert_eq!(entry.manifest_digest, put.manifest_digest);

    // A different result for the same key is a conflict.
    c.put(blob_url(&base, "main", &Digest::of(b"other")))
        .body(&b"other"[..])
        .send()
        .await
        .unwrap();
    let (st, e) = error_of(
        c.put(action_url(&base, "main", &key))
            .json(&manifest(&[("out/app", b"other")]))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!((st, e.code), (StatusCode::CONFLICT, ErrorCode::Conflict));

    // Hostile manifests are rejected.
    let text = String::from_utf8(m.canonical_bytes()).unwrap();
    for bad in [
        text.replace("out/app", "../app"),
        text.replace("out/app", "C:/app"),
        "{not json".into(),
    ] {
        let (st, e) = error_of(
            c.put(action_url(&base, "main", &key))
                .body(bad)
                .send()
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            (st, e.code),
            (StatusCode::BAD_REQUEST, ErrorCode::BadRequest)
        );
    }
    let (st, _) = error_of(
        c.put(action_url(&base, "main", &key))
            .body(vec![b' '; 2 << 20])
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);

    // Explicit invalidation.
    assert_eq!(
        c.delete(action_url(&base, "main", &key))
            .send()
            .await
            .unwrap()
            .status(),
        204
    );
    assert_eq!(
        c.get(action_url(&base, "main", &key))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        c.get(action_url(&base, "main", &ActionKey(Hash::of(b"x"))))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    srv.shutdown().await.unwrap();
}

#[tokio::test]
async fn token_scopes_are_enforced_per_namespace() {
    let dir = tempfile::tempdir().unwrap();
    let srv = start(token_config(dir.path())).await.unwrap();
    let base = srv.base_url();
    let c = reqwest::Client::new();
    let d = Digest::of(b"scoped");
    let main = blob_url(&base, "main", &d);
    let other = blob_url(&base, "other", &d);

    let (st, e) = error_of(c.put(&main).body(&b"scoped"[..]).send().await.unwrap()).await;
    assert_eq!(
        (st, e.code),
        (StatusCode::UNAUTHORIZED, ErrorCode::Unauthorized)
    );
    let (st, _) = error_of(
        c.get(&main)
            .bearer_auth("wrong-token-0123456789abcdef")
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st, 401);

    assert_eq!(
        c.put(&main)
            .bearer_auth(CI)
            .body(&b"scoped"[..])
            .send()
            .await
            .unwrap()
            .status(),
        201
    );
    assert_eq!(
        c.get(&main).bearer_auth(PR).send().await.unwrap().status(),
        200
    );
    let (st, e) = error_of(
        c.put(&main)
            .bearer_auth(PR)
            .body(&b"scoped"[..])
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!((st, e.code), (StatusCode::FORBIDDEN, ErrorCode::Forbidden));
    // Same answer for another namespace whether or not it exists.
    assert_eq!(
        c.get(&other).bearer_auth(CI).send().await.unwrap().status(),
        403
    );
    assert_eq!(
        c.get(blob_url(&base, "nonexistent", &d))
            .bearer_auth(CI)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    // Admin scope gates stats and metrics.
    assert_eq!(
        c.get(format!("{base}/v1/admin/stats"))
            .bearer_auth(CI)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        c.get(format!("{base}/v1/admin/stats"))
            .bearer_auth(OPS)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        c.get(format!("{base}/metrics"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let m = c
        .get(format!("{base}/metrics"))
        .bearer_auth(OPS)
        .send()
        .await
        .unwrap();
    assert_eq!(m.status(), 200);
    let text = m.text().await.unwrap();
    assert!(text.contains("buildcache_http_requests_total"), "{text}");
    assert!(text.contains("buildcache_stored_bytes"));
    assert!(!text.contains(CI) && !text.contains(OPS));
    // Health stays unauthenticated.
    assert_eq!(
        c.get(format!("{base}/healthz"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    srv.shutdown().await.unwrap();
}

#[tokio::test]
async fn overload_is_rejected_with_retry_after() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path(), "");
    cfg.limits.max_concurrent_uploads = 1;
    cfg.limits.queue_timeout_ms = 50;
    let srv = start(cfg).await.unwrap();
    let base = srv.base_url();
    let c = reqwest::Client::new();

    // First upload holds the only slot by streaming slowly.
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(1);
    let stream =
        futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|x| (x, rx)) });
    let slow_data = vec![5u8; 1000];
    let slow_url = blob_url(&base, "main", &Digest::of(&slow_data));
    let c2 = c.clone();
    let slow = tokio::spawn(async move {
        c2.put(slow_url)
            .body(reqwest::Body::wrap_stream(stream))
            .send()
            .await
    });
    tx.send(Ok(slow_data[..10].to_vec())).await.unwrap();
    // Wait until the server has admitted it.
    for _ in 0..200 {
        if srv.state.upload_slots.available_permits() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let r = c
        .put(blob_url(&base, "main", &Digest::of(b"x")))
        .body(&b"x"[..])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 503);
    assert_eq!(r.headers()["retry-after"], "1");
    assert_eq!(
        r.json::<ErrorBody>().await.unwrap().code,
        ErrorCode::Overloaded
    );

    tx.send(Ok(slow_data[10..].to_vec())).await.unwrap();
    drop(tx);
    assert_eq!(slow.await.unwrap().unwrap().status(), 201);
    srv.shutdown().await.unwrap();
}

#[tokio::test]
async fn stalled_upload_hits_transfer_deadline_and_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path(), "");
    cfg.limits.transfer_timeout_secs = 1;
    let srv = start(cfg).await.unwrap();
    let base = srv.base_url();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(1);
    let stream =
        futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|x| (x, rx)) });
    tx.send(Ok(vec![1u8; 10])).await.unwrap();
    let r = reqwest::Client::new()
        .put(blob_url(&base, "main", &Digest::of(&[1u8; 100])))
        .header("content-length", "100")
        .body(reqwest::Body::wrap_stream(stream))
        .send()
        .await;
    if let Ok(r) = r {
        assert_eq!(r.status(), StatusCode::REQUEST_TIMEOUT);
    }
    drop(tx);
    let stats = srv.state.store.stats().await.unwrap();
    assert_eq!(stats.blobs, 0);
    assert_eq!(stats.reserved_bytes, 0);
    srv.shutdown().await.unwrap();
}

#[tokio::test]
async fn graceful_shutdown_drains_in_flight_upload() {
    let dir = tempfile::tempdir().unwrap();
    let srv = start(config(dir.path(), "")).await.unwrap();
    let base = srv.base_url();
    let data = vec![3u8; 50_000];
    let d = Digest::of(&data);
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(1);
    let stream =
        futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|x| (x, rx)) });
    let url = blob_url(&base, "main", &d);
    let upload = tokio::spawn(async move {
        reqwest::Client::new()
            .put(url)
            .header("content-length", "50000")
            .body(reqwest::Body::wrap_stream(stream))
            .send()
            .await
    });
    tx.send(Ok(data[..1000].to_vec())).await.unwrap();
    for _ in 0..200 {
        if srv.state.store.stats().await.unwrap().reserved_bytes > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let state = Arc::clone(&srv.state);
    let stopping = tokio::spawn(srv.shutdown());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !state.ready.load(Ordering::SeqCst),
        "readiness drops during drain"
    );
    tx.send(Ok(data[1000..].to_vec())).await.unwrap();
    drop(tx);
    assert_eq!(upload.await.unwrap().unwrap().status(), 201);
    stopping.await.unwrap().unwrap();
    drop(state);

    // The store lock was released and the blob is durable.
    let (store, _) = cache_storage::Store::open(config(dir.path(), "").store_config()).unwrap();
    assert_eq!(
        store
            .stat_blob(&cache_core::Namespace::new("main").unwrap(), d)
            .await
            .unwrap(),
        Some(50_000)
    );
}

#[test]
fn config_validation_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = config(dir.path(), "");
    c.listen = "0.0.0.0:8080".parse().unwrap();
    assert!(
        c.validate().is_err(),
        "remote bind without auth must be refused"
    );

    let short = ServerConfig::from_toml_str(
        "listen = \"0.0.0.0:1\"\n[auth]\nmode = \"token\"\n[[auth.tokens]]\nname = \"a\"\ntoken_env = \"T\"\nnamespaces = [\"main\"]\naccess = [\"read\"]\n",
    )
    .unwrap();
    assert!(short.validate_with_env(|_| Some("short".into())).is_err());
    assert!(short.validate_with_env(|_| None).is_err());
    let ok = short
        .validate_with_env(|_| Some("a-long-enough-random-secret-value".into()))
        .unwrap();
    assert_eq!(ok.len(), 1);

    assert!(ServerConfig::from_toml_str("unknown_key = 1").is_err());
    assert!(
        ServerConfig::from_toml_str("[auth]\nmode = \"token\"")
            .unwrap()
            .validate()
            .is_err()
    );
    let mut env = ServerConfig::default_local();
    env.apply_env_from(|k| (k == "BUILDCACHE_LISTEN").then(|| "127.0.0.1:9999".into()))
        .unwrap();
    assert_eq!(env.listen.port(), 9999);
    assert!(
        env.apply_env_from(|k| (k == "BUILDCACHE_LOG_FORMAT").then(|| "xml".into()))
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_mixed_traffic() {
    let dir = tempfile::tempdir().unwrap();
    let srv = start(config(dir.path(), "")).await.unwrap();
    let base = srv.base_url();
    let c = reqwest::Client::new();
    let mut tasks = Vec::new();
    for i in 0..200u32 {
        let c = c.clone();
        let base = base.clone();
        tasks.push(tokio::spawn(async move {
            let data = format!("payload-{}", i % 50).into_bytes();
            let url = blob_url(&base, "main", &Digest::of(&data));
            let put = c
                .put(&url)
                .body(data.clone())
                .send()
                .await
                .unwrap()
                .status();
            assert!(put == 201 || put == 200, "{put}");
            let got = c.get(&url).send().await.unwrap().bytes().await.unwrap();
            assert_eq!(got.as_ref(), data.as_slice());
            let miss = blob_url(&base, "main", &Digest::of(format!("absent-{i}").as_bytes()));
            assert_eq!(c.head(&miss).send().await.unwrap().status(), 404);
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    assert_eq!(srv.state.store.stats().await.unwrap().blobs, 50);
    srv.shutdown().await.unwrap();
}

fn blob_file(dir: &Path, ns_id: i64, d: &Digest) -> std::path::PathBuf {
    let hex = d.hash.to_hex();
    dir.join("store/cas")
        .join(ns_id.to_string())
        .join(&hex[0..2])
        .join(&hex[2..4])
        .join(&hex)
}

#[tokio::test]
async fn admin_maintenance_endpoints_require_admin_and_report() {
    let dir = tempfile::tempdir().unwrap();
    let srv = start(token_config(dir.path())).await.unwrap();
    let base = srv.base_url();
    let c = reqwest::Client::new();
    let data = b"maintained".to_vec();
    let d = Digest::of(&data);
    let r = c
        .put(blob_url(&base, "main", &d))
        .bearer_auth(CI)
        .body(data)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);

    for path in ["gc", "scrub", "reconcile"] {
        let url = format!("{base}/v1/admin/{path}?dry_run=true");
        assert_eq!(c.post(&url).send().await.unwrap().status(), 401);
        assert_eq!(
            c.post(&url).bearer_auth(CI).send().await.unwrap().status(),
            403
        );
        let r = c.post(&url).bearer_auth(OPS).send().await.unwrap();
        assert_eq!(r.status(), 200, "{path}");
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(v["dry_run"], true, "{path}: {v}");
    }
    let r = c
        .post(format!("{base}/v1/admin/scrub?max_blobs=10"))
        .bearer_auth(OPS)
        .send()
        .await
        .unwrap();
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(
        (v["scanned"].as_u64(), v["corrupt"].as_u64()),
        (Some(1), Some(0))
    );
    // The fresh blob is inside the grace period: GC keeps it.
    let r = c
        .post(format!("{base}/v1/admin/gc"))
        .bearer_auth(OPS)
        .send()
        .await
        .unwrap();
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["deleted_blobs"], 0);
    let m = c
        .get(format!("{base}/metrics"))
        .bearer_auth(OPS)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(m.contains("buildcache_gc_runs_total 1"), "{m}");
    srv.shutdown().await.unwrap();
}

#[tokio::test]
async fn verify_quarantines_corrupt_blob_and_allows_republish() {
    let dir = tempfile::tempdir().unwrap();
    let srv = start(config(dir.path(), "")).await.unwrap();
    let base = srv.base_url();
    let c = reqwest::Client::new();
    let data = b"payload that will rot".to_vec();
    let d = Digest::of(&data);
    let k = ActionKey(Hash::of(b"verify-action"));
    c.put(blob_url(&base, "main", &d))
        .body(data.clone())
        .send()
        .await
        .unwrap();
    let r = c
        .put(action_url(&base, "main", &k))
        .json(&manifest(&[("out.bin", &data)]))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let verify = format!("{}/verify", blob_url(&base, "main", &d));
    let v: cache_core::protocol::VerifyResponse =
        c.post(&verify).send().await.unwrap().json().await.unwrap();
    assert_eq!(v.outcome, cache_core::protocol::VerifyOutcome::Ok);

    let mut rotten = data.clone();
    rotten[0] ^= 0xff;
    std::fs::write(blob_file(dir.path(), 1, &d), &rotten).unwrap();
    let v: cache_core::protocol::VerifyResponse =
        c.post(&verify).send().await.unwrap().json().await.unwrap();
    assert_eq!(v.outcome, cache_core::protocol::VerifyOutcome::Corrupt);
    assert_eq!(
        c.get(action_url(&base, "main", &k))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let r = c
        .put(blob_url(&base, "main", &d))
        .body(data.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let got = c
        .get(blob_url(&base, "main", &d))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(&got[..], &data[..]);
    let m = c
        .get(format!("{base}/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(m.contains("buildcache_corruption_events_total 1"), "{m}");
    srv.shutdown().await.unwrap();
}

#[tokio::test]
async fn early_rejected_large_upload_reports_507_not_a_reset() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir
        .path()
        .join("store")
        .to_string_lossy()
        .replace('\\', "/");
    let text = format!(
        "listen = \"127.0.0.1:0\"\n[storage]\nroot = \"{root}\"\ncapacity_bytes = 67108864\nmax_blob_bytes = 16777216\nnamespace_quota_bytes = 4194304\n"
    );
    let srv = start(ServerConfig::from_toml_str(&text).unwrap())
        .await
        .unwrap();
    let base = srv.base_url();
    let c = reqwest::Client::new();
    for i in 0..3u8 {
        let data = vec![i; 8 * 1024 * 1024];
        let d = Digest::of(&data);
        let r = c
            .put(blob_url(&base, "main", &d))
            .body(data)
            .send()
            .await
            .expect("the client must receive a response, not a connection error");
        let (st, body) = error_of(r).await;
        assert_eq!(st, 507);
        assert_eq!(body.code, ErrorCode::InsufficientStorage);
        assert!(body.message.contains("quota"), "{}", body.message);
    }
    srv.shutdown().await.unwrap();
}

#[tokio::test]
async fn unknown_methods_share_one_metrics_label() {
    let dir = tempfile::tempdir().unwrap();
    let srv = start(config(dir.path(), "")).await.unwrap();
    let base = srv.base_url();
    let c = reqwest::Client::new();
    for m in ["PURGE", "BREW", "X-ANYTHING"] {
        let method = reqwest::Method::from_bytes(m.as_bytes()).unwrap();
        c.request(method, format!("{base}/healthz"))
            .send()
            .await
            .unwrap();
    }
    let text = c
        .get(format!("{base}/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(text.contains("method=\"OTHER\""), "{text}");
    for m in ["PURGE", "BREW", "X-ANYTHING"] {
        assert!(!text.contains(m), "{m} leaked into labels");
    }
    srv.shutdown().await.unwrap();
}

#[tokio::test]
async fn client_disconnect_mid_upload_releases_everything() {
    use tokio::io::AsyncWriteExt;
    let dir = tempfile::tempdir().unwrap();
    let srv = start(config(dir.path(), "")).await.unwrap();
    let base = srv.base_url();
    let data: Vec<u8> = (0..900_000u32).map(|i| (i % 251) as u8).collect();
    let d = Digest::of(&data);

    let mut sock = tokio::net::TcpStream::connect(srv.addr).await.unwrap();
    let head = format!(
        "PUT /v1/namespaces/main/blobs/{}/{} HTTP/1.1\r\nhost: localhost\r\ncontent-length: {}\r\n\r\n",
        d.hash, d.size_bytes, d.size_bytes
    );
    sock.write_all(head.as_bytes()).await.unwrap();
    sock.write_all(&data[..400_000]).await.unwrap();
    sock.flush().await.unwrap();
    // Wait until the server has admitted the upload, then vanish.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while srv.state.metrics.active_uploads.get() == 0 {
        assert!(std::time::Instant::now() < deadline, "upload never started");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(sock);

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let st = srv.state.store.stats().await.unwrap();
        let staged = std::fs::read_dir(dir.path().join("store/tmp"))
            .unwrap()
            .count();
        if st.reserved_bytes == 0 && staged == 0 && srv.state.metrics.active_uploads.get() == 0 {
            assert_eq!(st.blobs, 0);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "not released: {st:?}, staged files {staged}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let c = reqwest::Client::new();
    let url = blob_url(&base, "main", &d);
    assert_eq!(c.head(&url).send().await.unwrap().status(), 404);
    assert_eq!(c.put(&url).body(data).send().await.unwrap().status(), 201);
    srv.shutdown().await.unwrap();
}

#[tokio::test]
async fn documented_metric_families_are_exported() {
    let doc = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/observability.md"),
    )
    .unwrap();
    // Table rows: | `name` | type | labels | meaning |
    let families: Vec<(String, String)> = doc
        .lines()
        .filter_map(|l| {
            let rest = l.strip_prefix("| `buildcache_")?;
            let (name, rest) = rest.split_once('`')?;
            let kind = rest.trim_start_matches(" |").split('|').next()?.trim();
            Some((format!("buildcache_{name}"), kind.to_owned()))
        })
        .collect();
    assert!(families.len() >= 25, "parsed {families:?}");

    let dir = tempfile::tempdir().unwrap();
    let srv = start(config(dir.path(), "")).await.unwrap();
    let base = srv.base_url();
    let c = reqwest::Client::new();
    // Request families get their first samples from this request.
    c.get(format!("{base}/healthz")).send().await.unwrap();
    let text = c
        .get(format!("{base}/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for (name, kind) in &families {
        let family = if kind == "counter" {
            name.strip_suffix("_total").unwrap_or(name)
        } else {
            name.as_str()
        };
        assert!(
            text.contains(&format!("# TYPE {family} {kind}")),
            "{family} ({kind}) is documented but not exported"
        );
    }
    // And nothing is exported that the documentation does not mention.
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# TYPE ") {
            let family = rest.split(' ').next().unwrap();
            assert!(
                families
                    .iter()
                    .any(|(n, _)| n == family || n.strip_suffix("_total") == Some(family)),
                "{family} is exported but not documented"
            );
        }
    }
    assert!(text.contains("buildcache_build_info{version=\""));
    srv.shutdown().await.unwrap();
}

#[tokio::test]
async fn large_uploads_rejected_early_get_a_status_not_a_reset() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path(), "");
    cfg.limits.max_concurrent_uploads = 1;
    cfg.limits.queue_timeout_ms = 50;
    let srv = start(cfg).await.unwrap();
    let base = srv.base_url();
    let c = reqwest::Client::new();

    // Hold the only upload slot.
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(1);
    let stream =
        futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|x| (x, rx)) });
    let slow_data = vec![5u8; 1000];
    let slow_url = blob_url(&base, "main", &Digest::of(&slow_data));
    let c2 = c.clone();
    let slow = tokio::spawn(async move {
        c2.put(slow_url)
            .body(reqwest::Body::wrap_stream(stream))
            .send()
            .await
    });
    tx.send(Ok(slow_data[..10].to_vec())).await.unwrap();
    for _ in 0..200 {
        if srv.state.upload_slots.available_permits() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // A 900 kB upload refused at admission: the client must read the 503.
    for i in 0..3u8 {
        let big = vec![i; 900_000];
        let r = c
            .put(blob_url(&base, "main", &Digest::of(&big)))
            .body(big)
            .send()
            .await
            .expect("503 response, not a connection reset");
        assert_eq!(r.status(), 503);
    }
    tx.send(Ok(slow_data[10..].to_vec())).await.unwrap();
    drop(tx);
    assert_eq!(slow.await.unwrap().unwrap().status(), 201);

    // Size mismatch and over-limit blobs are refused before reading too.
    let big = vec![9u8; 900_000];
    let d = Digest::of(&big);
    let wrong = Digest::new(d.hash, 900_001);
    let r = c
        .put(blob_url(&base, "main", &wrong))
        .body(big.clone())
        .send()
        .await
        .expect("400 response, not a connection reset");
    assert_eq!(r.status(), 400);
    let huge = Digest::new(d.hash, 2_000_000);
    let r = c
        .put(blob_url(&base, "main", &huge))
        .header("content-length", "900000")
        .body(big)
        .send()
        .await
        .expect("413 or 400 response, not a connection reset");
    assert!(r.status() == 413 || r.status() == 400, "{}", r.status());
    srv.shutdown().await.unwrap();
}
