//! Storage tests. Everything runs in temp directories; no network.

use std::sync::Arc;

use cache_core::{Digest, Namespace};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

pub(crate) fn ns(s: &str) -> Namespace {
    Namespace::new(s).unwrap()
}

pub(crate) fn cfg(dir: &Path) -> StoreConfig {
    let mut c = StoreConfig::new(dir.join("store"));
    c.capacity_bytes = 64 << 20;
    c.max_blob_bytes = 8 << 20;
    c
}

pub(crate) fn open(dir: &Path) -> Store {
    Store::open(cfg(dir)).unwrap().0
}

pub(crate) async fn put(store: &Store, n: &str, data: &[u8]) -> Result<PutOutcome> {
    store.put_blob(&ns(n), Digest::of(data), data).await
}

pub(crate) async fn read_all(store: &Store, n: &str, d: Digest) -> Option<Vec<u8>> {
    let mut r = store.open_blob(&ns(n), d).await.unwrap()?;
    let mut v = Vec::new();
    r.read_to_end(&mut v).await.unwrap();
    Some(v)
}

pub(crate) fn tmp_files(store: &Store) -> usize {
    fs::read_dir(&store.inner.paths.tmp).unwrap().count()
}

pub(crate) fn reserved(store: &Store) -> u64 {
    store.inner.accounting.lock().unwrap().reserved
}

pub(crate) fn blob_rows(store: &Store) -> u64 {
    store
        .inner
        .db
        .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))?))
        .unwrap()
}

#[tokio::test]
async fn round_trip_including_empty_blob() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    for data in [&b""[..], b"hello", &vec![7u8; 300_000]] {
        let d = Digest::of(data);
        assert_eq!(put(&s, "main", data).await.unwrap(), PutOutcome::Created);
        assert_eq!(read_all(&s, "main", d).await.unwrap(), data);
        assert_eq!(
            s.stat_blob(&ns("main"), d).await.unwrap(),
            Some(d.size_bytes)
        );
    }
    assert_eq!(tmp_files(&s), 0);
    assert_eq!(reserved(&s), 0);
    let st = s.stats().await.unwrap();
    assert_eq!(st.blobs, 3);
    assert_eq!(st.physical_bytes, 5 + 300_000);
}

#[tokio::test]
async fn mismatched_uploads_publish_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    let n = ns("main");
    let claimed = Digest::of(b"expected");

    let wrong = s
        .put_blob(&n, Digest::new(claimed.hash, 8), &b"unexpect"[..])
        .await;
    assert!(
        matches!(wrong, Err(StorageError::DigestMismatch { .. })),
        "{wrong:?}"
    );
    let short = s.put_blob(&n, claimed, &b"expect"[..]).await;
    assert!(
        matches!(short, Err(StorageError::LengthMismatch { .. })),
        "{short:?}"
    );
    let long = s.put_blob(&n, claimed, &b"expected-and-more"[..]).await;
    assert!(
        matches!(long, Err(StorageError::LengthMismatch { .. })),
        "{long:?}"
    );

    assert_eq!(blob_rows(&s), 0);
    assert_eq!(tmp_files(&s), 0);
    assert_eq!(reserved(&s), 0);
    assert!(!s.inner.paths.blob(1, &claimed.hash).exists());
    assert!(read_all(&s, "main", claimed).await.is_none());
}

#[tokio::test]
async fn duplicate_upload_is_verified_and_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    assert_eq!(put(&s, "main", b"abc").await.unwrap(), PutOutcome::Created);
    assert_eq!(
        put(&s, "main", b"abc").await.unwrap(),
        PutOutcome::AlreadyPresent
    );
    // A duplicate claim with different bytes is still rejected.
    let bad = s
        .put_blob(&ns("main"), Digest::of(b"abc"), &b"abd"[..])
        .await;
    assert!(matches!(bad, Err(StorageError::DigestMismatch { .. })));
    assert_eq!(
        read_all(&s, "main", Digest::of(b"abc")).await.unwrap(),
        b"abc"
    );
    assert_eq!(s.stats().await.unwrap().physical_bytes, 3);
}

#[tokio::test]
async fn namespaces_are_isolated() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    put(&s, "team-a", b"secret").await.unwrap();
    assert!(
        read_all(&s, "team-b", Digest::of(b"secret"))
            .await
            .is_none()
    );
    assert_eq!(
        s.stat_blob(&ns("team-b"), Digest::of(b"secret"))
            .await
            .unwrap(),
        None
    );
    // Same content in another namespace is stored separately.
    assert_eq!(
        put(&s, "team-b", b"secret").await.unwrap(),
        PutOutcome::Created
    );
    assert_eq!(s.stats().await.unwrap().physical_bytes, 12);
}

#[tokio::test]
async fn size_limit_and_capacity_are_enforced() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(dir.path());
    c.capacity_bytes = 100;
    c.max_blob_bytes = 60;
    let (s, _) = Store::open(c).unwrap();
    let big = vec![1u8; 61];
    assert!(matches!(
        put(&s, "main", &big).await,
        Err(StorageError::TooLarge { .. })
    ));
    put(&s, "main", &[2u8; 60]).await.unwrap();
    let r = put(&s, "main", &[3u8; 50]).await;
    assert!(
        matches!(r, Err(StorageError::InsufficientStorage { .. })),
        "{r:?}"
    );
    assert_eq!(reserved(&s), 0);
    put(&s, "main", &[4u8; 40]).await.unwrap();
}

#[tokio::test]
async fn namespace_quota_is_enforced() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(dir.path());
    c.namespace_quota_bytes = Some(10);
    let (s, _) = Store::open(c).unwrap();
    put(&s, "a", &[1u8; 8]).await.unwrap();
    assert!(matches!(
        put(&s, "a", &[2u8; 8]).await,
        Err(StorageError::NamespaceQuotaExceeded { .. })
    ));
    put(&s, "b", &[2u8; 8]).await.unwrap();
}

#[tokio::test]
async fn store_survives_reopen_and_is_exclusively_locked() {
    let dir = tempfile::tempdir().unwrap();
    let d = Digest::of(b"persist me");
    {
        let s = open(dir.path());
        put(&s, "main", b"persist me").await.unwrap();
        let second = Store::open(cfg(dir.path()));
        assert!(matches!(second, Err(StorageError::Locked(_))), "{second:?}");
    }
    let s = open(dir.path());
    assert_eq!(read_all(&s, "main", d).await.unwrap(), b"persist me");
    assert_eq!(s.stats().await.unwrap().physical_bytes, 10);
}

#[tokio::test]
async fn newer_schema_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    drop(open(dir.path()));
    let db = dir.path().join("store").join("meta.db");
    let c = rusqlite::Connection::open(&db).unwrap();
    c.pragma_update(None, "user_version", 99).unwrap();
    drop(c);
    let r = Store::open(cfg(dir.path()));
    assert!(
        matches!(r, Err(StorageError::SchemaTooNew { found: 99, .. })),
        "{r:?}"
    );
}

#[tokio::test]
async fn stale_staging_files_are_removed_on_open() {
    let dir = tempfile::tempdir().unwrap();
    drop(open(dir.path()));
    let tmp = dir.path().join("store").join("tmp");
    fs::write(tmp.join("up-abandoned.part"), b"partial").unwrap();
    let (s, report) = Store::open(cfg(dir.path())).unwrap();
    assert_eq!(report.stale_temp_files_removed, 1);
    assert_eq!(tmp_files(&s), 0);
}

#[tokio::test]
async fn orphan_files_are_adopted_only_when_they_verify() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    let id = s.ns_id_or_create(&ns("main")).await.unwrap();

    // Verified orphan (as left by a crash between rename and commit).
    let good = Digest::of(b"orphan");
    let p = s.inner.paths.blob(id, &good.hash);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, b"orphan").unwrap();
    assert!(
        read_all(&s, "main", good).await.is_none(),
        "orphan must be invisible"
    );
    assert_eq!(
        put(&s, "main", b"orphan").await.unwrap(),
        PutOutcome::Created
    );
    assert_eq!(read_all(&s, "main", good).await.unwrap(), b"orphan");

    // Corrupt orphan with the right length is replaced by the verified upload.
    let d = Digest::of(b"genuine");
    let p = s.inner.paths.blob(id, &d.hash);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, b"corrupt").unwrap();
    assert_eq!(
        put(&s, "main", b"genuine").await.unwrap(),
        PutOutcome::Created
    );
    assert_eq!(fs::read(&p).unwrap(), b"genuine");
}

#[tokio::test]
async fn missing_or_truncated_file_is_a_miss_and_reupload_repairs() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    let d = Digest::of(b"fragile bytes");
    put(&s, "main", b"fragile bytes").await.unwrap();
    let id = s.ns_id(&ns("main")).await.unwrap().unwrap();
    let p = s.inner.paths.blob(id, &d.hash);

    fs::write(&p, b"frag").unwrap();
    assert!(read_all(&s, "main", d).await.is_none());
    assert_eq!(s.stat_blob(&ns("main"), d).await.unwrap(), None);
    fs::remove_file(&p).unwrap();
    assert!(read_all(&s, "main", d).await.is_none());

    assert_eq!(
        put(&s, "main", b"fragile bytes").await.unwrap(),
        PutOutcome::Created
    );
    assert_eq!(read_all(&s, "main", d).await.unwrap(), b"fragile bytes");
    assert_eq!(
        s.stats().await.unwrap().physical_bytes,
        13,
        "repair must not double count"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_identical_uploads_publish_once() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    let data: Arc<Vec<u8>> = Arc::new((0..200_000u32).map(|i| (i % 251) as u8).collect());
    let mut tasks = Vec::new();
    for _ in 0..32 {
        let s = s.clone();
        let data = Arc::clone(&data);
        tasks.push(tokio::spawn(async move {
            s.put_blob(&ns("main"), Digest::of(&data), &data[..]).await
        }));
    }
    let mut created = 0;
    for t in tasks {
        if t.await.unwrap().unwrap() == PutOutcome::Created {
            created += 1;
        }
    }
    assert_eq!(created, 1);
    assert_eq!(blob_rows(&s), 1);
    assert_eq!(s.stats().await.unwrap().physical_bytes, 200_000);
    assert_eq!(tmp_files(&s), 0);
    assert_eq!(reserved(&s), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_small_concurrent_uploads() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    let mut tasks = Vec::new();
    for i in 0..300u32 {
        let s = s.clone();
        tasks.push(tokio::spawn(async move {
            let data = format!("blob-{i}").into_bytes();
            s.put_blob(&ns("main"), Digest::of(&data), &data[..]).await
        }));
    }
    for t in tasks {
        assert_eq!(t.await.unwrap().unwrap(), PutOutcome::Created);
    }
    assert_eq!(blob_rows(&s), 300);
}

#[tokio::test]
async fn cancelled_upload_cleans_up() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    let data = vec![9u8; 100_000];
    let d = Digest::of(&data);
    let (mut tx, rx) = tokio::io::duplex(4096);
    let s2 = s.clone();
    let task = tokio::spawn(async move { s2.put_blob(&ns("main"), d, rx).await });
    tx.write_all(&data[..10_000]).await.unwrap();
    // Wait until the staging file exists, then cancel mid-stream.
    for _ in 0..200 {
        if tmp_files(&s) > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(tmp_files(&s), 1);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(tmp_files(&s), 0);
    assert_eq!(reserved(&s), 0);
    assert_eq!(blob_rows(&s), 0);
}

#[tokio::test]
async fn early_eof_is_a_length_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    let data = vec![1u8; 50_000];
    let (mut tx, rx) = tokio::io::duplex(1024);
    let s2 = s.clone();
    let task = tokio::spawn(async move { s2.put_blob(&ns("main"), Digest::of(&data), rx).await });
    tx.write_all(&[1u8; 1000]).await.unwrap();
    drop(tx); // EOF before the declared length
    let r = task.await.unwrap();
    assert!(
        matches!(r, Err(StorageError::LengthMismatch { received: 1000, .. })),
        "{r:?}"
    );
    assert_eq!(tmp_files(&s), 0);
}

#[tokio::test]
async fn access_times_are_flushed_in_batches() {
    let dir = tempfile::tempdir().unwrap();
    let now = Arc::new(std::sync::atomic::AtomicI64::new(1_000));
    let n2 = Arc::clone(&now);
    let (s, _) = Store::open_with_clock(
        cfg(dir.path()),
        Arc::new(move || n2.load(std::sync::atomic::Ordering::SeqCst)),
    )
    .unwrap();
    put(&s, "main", b"x").await.unwrap();
    now.store(2_000, std::sync::atomic::Ordering::SeqCst);
    read_all(&s, "main", Digest::of(b"x")).await.unwrap();
    assert!(s.flush_access().await.unwrap() >= 1);
    let la: i64 = s
        .inner
        .db
        .read(|c| Ok(c.query_row("SELECT last_access FROM blobs", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(la, 2_000);
    assert_eq!(s.flush_access().await.unwrap(), 0);
}

// ---------------------------------------------------------------- actions

use cache_core::{ActionKey, ActionResult, Hash, OutputFile, RelPath};

pub(crate) fn key(n: u8) -> ActionKey {
    ActionKey(Hash::of(&[n]))
}

pub(crate) fn manifest(files: &[(&str, &[u8])]) -> ActionResult {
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

#[tokio::test]
async fn action_requires_all_blobs_and_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    let m = manifest(&[("out/a", b"aaa"), ("out/b", b"bbb")]);
    put(&s, "main", b"aaa").await.unwrap();
    let r = s.put_action(&ns("main"), key(1), m.clone()).await;
    match r {
        Err(StorageError::MissingBlobs(missing)) => assert_eq!(missing, vec![Digest::of(b"bbb")]),
        other => panic!("expected missing blobs, got {other:?}"),
    }
    assert!(s.get_action(&ns("main"), key(1)).await.unwrap().is_none());

    put(&s, "main", b"bbb").await.unwrap();
    let (outcome, md) = s.put_action(&ns("main"), key(1), m.clone()).await.unwrap();
    assert_eq!(outcome, PutOutcome::Created);
    let e = s.get_action(&ns("main"), key(1)).await.unwrap().unwrap();
    assert_eq!(e.manifest, m);
    assert_eq!(e.manifest_digest, md);
    assert_eq!(s.stats().await.unwrap().logical_bytes, 6);
}

#[tokio::test]
async fn republish_is_idempotent_and_different_result_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    for d in [&b"v1"[..], b"v2"] {
        put(&s, "main", d).await.unwrap();
    }
    let m1 = manifest(&[("out", b"v1")]);
    let m2 = manifest(&[("out", b"v2")]);
    let (_, d1) = s.put_action(&ns("main"), key(1), m1.clone()).await.unwrap();
    let (again, _) = s.put_action(&ns("main"), key(1), m1.clone()).await.unwrap();
    assert_eq!(again, PutOutcome::AlreadyPresent);
    match s.put_action(&ns("main"), key(1), m2).await {
        Err(StorageError::Conflict { existing }) => assert_eq!(existing, d1),
        other => panic!("expected conflict, got {other:?}"),
    }
    assert_eq!(
        s.get_action(&ns("main"), key(1))
            .await
            .unwrap()
            .unwrap()
            .manifest,
        m1
    );
}

#[tokio::test]
async fn actions_and_references_are_namespace_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    put(&s, "a", b"data").await.unwrap();
    let m = manifest(&[("out", b"data")]);
    s.put_action(&ns("a"), key(1), m.clone()).await.unwrap();
    assert!(s.get_action(&ns("b"), key(1)).await.unwrap().is_none());
    // Knowing a digest stored in another namespace does not allow referencing it.
    assert!(matches!(
        s.put_action(&ns("b"), key(1), m).await,
        Err(StorageError::MissingBlobs(_))
    ));
}

#[tokio::test]
async fn missing_blob_turns_hit_into_miss_and_allows_republish() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    put(&s, "main", b"out-bytes").await.unwrap();
    let m = manifest(&[("out", b"out-bytes")]);
    s.put_action(&ns("main"), key(7), m.clone()).await.unwrap();
    let id = s.ns_id(&ns("main")).await.unwrap().unwrap();
    fs::remove_file(s.inner.paths.blob(id, &Digest::of(b"out-bytes").hash)).unwrap();

    assert!(s.get_action(&ns("main"), key(7)).await.unwrap().is_none());
    assert_eq!(
        s.stats().await.unwrap().actions,
        0,
        "broken entry is removed"
    );
    put(&s, "main", b"out-bytes").await.unwrap();
    let (o, _) = s.put_action(&ns("main"), key(7), m).await.unwrap();
    assert_eq!(o, PutOutcome::Created);
    assert!(s.get_action(&ns("main"), key(7)).await.unwrap().is_some());
}

#[tokio::test]
async fn explicit_invalidation() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    put(&s, "main", b"x").await.unwrap();
    put(&s, "main", b"y").await.unwrap();
    s.put_action(&ns("main"), key(1), manifest(&[("o", b"x")]))
        .await
        .unwrap();
    s.put_action(&ns("main"), key(2), manifest(&[("o", b"x")]))
        .await
        .unwrap();
    assert!(s.invalidate_action(&ns("main"), key(1)).await.unwrap());
    assert!(!s.invalidate_action(&ns("main"), key(1)).await.unwrap());
    assert!(s.get_action(&ns("main"), key(1)).await.unwrap().is_none());
    // After invalidation a different result may be published.
    s.put_action(&ns("main"), key(1), manifest(&[("o", b"y")]))
        .await
        .unwrap();
    assert_eq!(s.invalidate_namespace(&ns("main")).await.unwrap(), 2);
    assert_eq!(s.stats().await.unwrap().actions, 0);
    assert_eq!(s.stats().await.unwrap().blobs, 2, "blobs remain for GC");
}

#[tokio::test]
async fn ttl_expiry_with_controlled_clock() {
    let dir = tempfile::tempdir().unwrap();
    let now = Arc::new(std::sync::atomic::AtomicI64::new(10_000));
    let n2 = Arc::clone(&now);
    let mut c = cfg(dir.path());
    c.action_ttl_secs = Some(60);
    let (s, _) = Store::open_with_clock(
        c,
        Arc::new(move || n2.load(std::sync::atomic::Ordering::SeqCst)),
    )
    .unwrap();
    put(&s, "main", b"x").await.unwrap();
    put(&s, "main", b"y").await.unwrap();
    s.put_action(&ns("main"), key(1), manifest(&[("o", b"x")]))
        .await
        .unwrap();
    now.store(10_059, std::sync::atomic::Ordering::SeqCst);
    assert!(s.get_action(&ns("main"), key(1)).await.unwrap().is_some());
    now.store(10_060, std::sync::atomic::Ordering::SeqCst);
    assert!(s.get_action(&ns("main"), key(1)).await.unwrap().is_none());
    // An expired entry may be replaced.
    let (o, _) = s
        .put_action(&ns("main"), key(1), manifest(&[("o", b"y")]))
        .await
        .unwrap();
    assert_eq!(o, PutOutcome::Created);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_publishers_have_one_winner() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    put(&s, "main", b"left").await.unwrap();
    put(&s, "main", b"right").await.unwrap();
    let left = manifest(&[("o", b"left")]);
    let right = manifest(&[("o", b"right")]);
    let mut tasks = Vec::new();
    for i in 0..16 {
        let s = s.clone();
        let m = if i % 2 == 0 {
            left.clone()
        } else {
            right.clone()
        };
        tasks.push(tokio::spawn(async move {
            (m.clone(), s.put_action(&ns("main"), key(1), m).await)
        }));
    }
    let mut created = 0;
    let mut results = Vec::new();
    for t in tasks {
        results.push(t.await.unwrap());
    }
    let winner = s
        .get_action(&ns("main"), key(1))
        .await
        .unwrap()
        .unwrap()
        .manifest;
    for (m, r) in results {
        match r {
            Ok((PutOutcome::Created, _)) => {
                created += 1;
                assert_eq!(m, winner);
            }
            Ok((PutOutcome::AlreadyPresent, _)) => assert_eq!(m, winner),
            Err(StorageError::Conflict { .. }) => assert_ne!(m, winner),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(created, 1);
}

#[tokio::test]
async fn database_refuses_to_delete_referenced_blob_rows() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    put(&s, "main", b"pinned-by-ref").await.unwrap();
    s.put_action(&ns("main"), key(1), manifest(&[("o", b"pinned-by-ref")]))
        .await
        .unwrap();
    let r = s
        .inner
        .db
        .write(|c| Ok(c.execute("DELETE FROM blobs", [])?));
    assert!(r.is_err(), "foreign key must protect referenced blobs");
}

#[tokio::test]
async fn actions_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let m = manifest(&[("out/file", b"durable")]);
    {
        let s = open(dir.path());
        put(&s, "main", b"durable").await.unwrap();
        s.put_action(&ns("main"), key(3), m.clone()).await.unwrap();
    }
    let s = open(dir.path());
    assert_eq!(
        s.get_action(&ns("main"), key(3))
            .await
            .unwrap()
            .unwrap()
            .manifest,
        m
    );
}

// --------------------------------------------------------------------- gc

use std::sync::atomic::{AtomicI64, Ordering as AtomicOrdering};

use crate::gc::{GcOptions, VerifyOutcome};

pub(crate) fn open_clock(c: StoreConfig) -> (Store, Arc<AtomicI64>) {
    let now = Arc::new(AtomicI64::new(1_000_000));
    let n2 = Arc::clone(&now);
    let (s, _) =
        Store::open_with_clock(c, Arc::new(move || n2.load(AtomicOrdering::SeqCst))).unwrap();
    (s, now)
}

fn gc_cfg(dir: &Path) -> StoreConfig {
    let mut c = cfg(dir);
    c.unreferenced_grace_secs = 60;
    c
}

fn dry() -> GcOptions {
    GcOptions {
        dry_run: true,
        ..GcOptions::default()
    }
}

#[tokio::test]
async fn gc_collects_only_old_unreferenced_blobs() {
    let dir = tempfile::tempdir().unwrap();
    let (s, now) = open_clock(gc_cfg(dir.path()));
    put(&s, "main", b"referenced").await.unwrap();
    put(&s, "main", b"garbage").await.unwrap();
    s.put_action(&ns("main"), key(1), manifest(&[("o", b"referenced")]))
        .await
        .unwrap();
    now.fetch_add(30, AtomicOrdering::SeqCst);
    put(&s, "main", b"fresh").await.unwrap();
    now.fetch_add(40, AtomicOrdering::SeqCst); // garbage is 70 s old, fresh 40 s

    let d = s.gc(dry()).await.unwrap();
    assert_eq!(
        (d.candidate_blobs, d.candidate_bytes, d.deleted_blobs),
        (1, 7, 0)
    );
    assert_eq!(s.stats().await.unwrap().blobs, 3, "dry run mutates nothing");

    let r = s.gc(GcOptions::default()).await.unwrap();
    assert_eq!((r.deleted_blobs, r.deleted_bytes), (1, 7));
    assert!(read_all(&s, "main", Digest::of(b"garbage")).await.is_none());
    assert!(read_all(&s, "main", Digest::of(b"fresh")).await.is_some());
    assert!(s.get_action(&ns("main"), key(1)).await.unwrap().is_some());
    // Referenced blobs survive no matter how old.
    now.fetch_add(1_000_000, AtomicOrdering::SeqCst);
    s.gc(GcOptions::default()).await.unwrap();
    assert!(
        read_all(&s, "main", Digest::of(b"referenced"))
            .await
            .is_some()
    );
    assert_eq!(s.stats().await.unwrap().physical_bytes, 10);
    assert_eq!(s.counters().gc_deleted_blobs, 2);
}

#[tokio::test]
async fn expired_actions_release_their_blobs() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = gc_cfg(dir.path());
    c.action_ttl_secs = Some(100);
    let (s, now) = open_clock(c);
    put(&s, "main", b"out").await.unwrap();
    s.put_action(&ns("main"), key(1), manifest(&[("o", b"out")]))
        .await
        .unwrap();
    now.fetch_add(101, AtomicOrdering::SeqCst);
    let r = s.gc(GcOptions::default()).await.unwrap();
    assert_eq!(r.expired_actions, 1);
    assert_eq!(r.deleted_blobs, 1);
    assert_eq!(s.stats().await.unwrap().actions, 0);
}

#[tokio::test]
async fn lru_eviction_runs_above_high_water_down_to_low_water() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = gc_cfg(dir.path());
    c.capacity_bytes = 1000;
    c.max_blob_bytes = 400;
    c.high_water = 0.8;
    c.low_water = 0.5;
    let (s, now) = open_clock(c);
    for i in 0..3u8 {
        let data = vec![i; 300];
        put(&s, "main", &data).await.unwrap();
        s.put_action(&ns("main"), key(i), manifest(&[("o", &data)]))
            .await
            .unwrap();
        now.fetch_add(10, AtomicOrdering::SeqCst);
    }
    now.fetch_add(1000, AtomicOrdering::SeqCst);
    let d = s.gc(dry()).await.unwrap();
    assert_eq!((d.evicted_actions, d.candidate_bytes), (2, 600));
    assert_eq!(s.stats().await.unwrap().actions, 3);
    let r = s.gc(GcOptions::default()).await.unwrap();
    assert_eq!(
        (r.evicted_actions, r.deleted_bytes, r.used_bytes_after),
        (2, 600, 300)
    );
    // The most recently used entry survives.
    assert!(s.get_action(&ns("main"), key(2)).await.unwrap().is_some());
    assert!(s.get_action(&ns("main"), key(0)).await.unwrap().is_none());
}

#[tokio::test]
async fn active_reader_is_never_cut_off_by_gc() {
    let dir = tempfile::tempdir().unwrap();
    let (s, now) = open_clock(gc_cfg(dir.path()));
    let data = vec![42u8; 100_000];
    put(&s, "main", &data).await.unwrap();
    now.fetch_add(1000, AtomicOrdering::SeqCst);
    let mut reader = s
        .open_blob(&ns("main"), Digest::of(&data))
        .await
        .unwrap()
        .unwrap();
    s.flush_access().await.unwrap();
    now.fetch_add(1000, AtomicOrdering::SeqCst);
    let r = s.gc(GcOptions::default()).await.unwrap();
    assert_eq!((r.deleted_blobs, r.skipped_pinned), (0, 1));
    let mut got = Vec::new();
    reader.read_to_end(&mut got).await.unwrap();
    assert_eq!(got, data);
    drop(reader);
    let r = s.gc(GcOptions::default()).await.unwrap();
    assert_eq!(r.deleted_blobs, 1);
}

#[tokio::test]
async fn upload_resurrects_a_blob_claimed_by_gc() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    let d = Digest::of(b"contested");
    put(&s, "main", b"contested").await.unwrap();
    let id = s.ns_id(&ns("main")).await.unwrap().unwrap();
    // GC has marked the blob but not yet deleted it.
    s.inner
        .db
        .write(|c| Ok(c.execute("UPDATE blobs SET state = 1", [])?))
        .unwrap();
    assert!(
        read_all(&s, "main", d).await.is_none(),
        "marked blobs are invisible"
    );
    assert!(matches!(
        s.put_action(&ns("main"), key(1), manifest(&[("o", b"contested")]))
            .await,
        Err(StorageError::MissingBlobs(_))
    ));
    // A concurrent upload of the same content wins the stripe first.
    assert_eq!(
        put(&s, "main", b"contested").await.unwrap(),
        PutOutcome::Created
    );
    assert!(
        !s.inner.delete_claimed_blob(id, &d.hash).unwrap(),
        "GC must skip it"
    );
    assert_eq!(read_all(&s, "main", d).await.unwrap(), b"contested");
    assert_eq!(
        s.stats().await.unwrap().physical_bytes,
        9,
        "no double counting"
    );
}

#[tokio::test]
async fn full_cache_triggers_gc_for_new_upload() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = gc_cfg(dir.path());
    c.capacity_bytes = 1000;
    c.max_blob_bytes = 600;
    let (s, now) = open_clock(c);
    put(&s, "main", &[1u8; 450]).await.unwrap();
    put(&s, "main", &[2u8; 450]).await.unwrap();
    now.fetch_add(1000, AtomicOrdering::SeqCst);
    put(&s, "main", &[3u8; 500]).await.unwrap();
    let st = s.stats().await.unwrap();
    assert!(st.physical_bytes <= 1000, "{st:?}");
    assert!(
        read_all(&s, "main", Digest::of(&[3u8; 500]))
            .await
            .is_some()
    );
    // When nothing is collectable the upload is refused, not over-committed.
    let r = put(&s, "main", &[4u8; 600]).await;
    assert!(
        matches!(r, Err(StorageError::InsufficientStorage { .. })),
        "{r:?}"
    );
}

#[tokio::test]
async fn pending_deletions_are_finished_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let d = Digest::of(b"half deleted");
    {
        let s = open(dir.path());
        put(&s, "main", b"half deleted").await.unwrap();
        s.inner
            .db
            .write(|c| Ok(c.execute("UPDATE blobs SET state = 1", [])?))
            .unwrap();
    }
    let (s, report) = Store::open(cfg(dir.path())).unwrap();
    assert_eq!(report.pending_deletions_completed, 1);
    assert_eq!(blob_rows(&s), 0);
    assert!(!s.inner.paths.blob(1, &d.hash).exists());
    assert_eq!(s.stats().await.unwrap().physical_bytes, 0);
}

#[tokio::test]
async fn scrub_quarantines_corruption_and_invalidates_actions() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    put(&s, "main", b"good blob").await.unwrap();
    put(&s, "main", b"rotten blob").await.unwrap();
    s.put_action(&ns("main"), key(1), manifest(&[("o", b"rotten blob")]))
        .await
        .unwrap();
    s.put_action(&ns("main"), key(2), manifest(&[("o", b"good blob")]))
        .await
        .unwrap();
    let id = s.ns_id(&ns("main")).await.unwrap().unwrap();
    let p = s.inner.paths.blob(id, &Digest::of(b"rotten blob").hash);
    fs::write(&p, b"rotten blub").unwrap();

    let d = s.scrub(true, 100).await.unwrap();
    assert_eq!((d.scanned, d.corrupt, d.quarantined), (2, 1, 0));
    assert_eq!(
        s.stats().await.unwrap().actions,
        2,
        "dry run mutates nothing"
    );

    let r = s.scrub(false, 100).await.unwrap();
    assert_eq!((r.corrupt, r.quarantined), (1, 1));
    assert!(r.completed_cycle);
    assert!(s.get_action(&ns("main"), key(1)).await.unwrap().is_none());
    assert!(s.get_action(&ns("main"), key(2)).await.unwrap().is_some());
    assert_eq!(fs::read_dir(&s.inner.paths.quarantine).unwrap().count(), 1);
    // A fresh upload restores a clean copy.
    assert_eq!(
        put(&s, "main", b"rotten blob").await.unwrap(),
        PutOutcome::Created
    );
    assert_eq!(
        s.verify_blob(&ns("main"), Digest::of(b"rotten blob"))
            .await
            .unwrap(),
        VerifyOutcome::Ok
    );
    assert!(s.counters().corruption_events >= 1);
}

#[tokio::test]
async fn bounded_scrub_resumes_where_it_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    for i in 0..5u8 {
        put(&s, "main", &[i; 10]).await.unwrap();
    }
    let a = s.scrub(false, 2).await.unwrap();
    let b = s.scrub(false, 2).await.unwrap();
    let c = s.scrub(false, 2).await.unwrap();
    assert_eq!((a.scanned, b.scanned, c.scanned), (2, 2, 1));
    assert!(!a.completed_cycle && !b.completed_cycle && c.completed_cycle);
}

#[tokio::test]
async fn duplicate_upload_repairs_same_length_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    put(&s, "main", b"exact bytes").await.unwrap();
    let id = s.ns_id(&ns("main")).await.unwrap().unwrap();
    let p = s.inner.paths.blob(id, &Digest::of(b"exact bytes").hash);
    fs::write(&p, b"EXACT BYTES").unwrap();
    assert_eq!(
        put(&s, "main", b"exact bytes").await.unwrap(),
        PutOutcome::Created
    );
    assert_eq!(fs::read(&p).unwrap(), b"exact bytes");
    assert_eq!(s.stats().await.unwrap().physical_bytes, 11);
}

#[tokio::test]
async fn verify_reports_and_handles_each_case() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    put(&s, "main", b"verify me").await.unwrap();
    s.put_action(&ns("main"), key(1), manifest(&[("o", b"verify me")]))
        .await
        .unwrap();
    let d = Digest::of(b"verify me");
    assert_eq!(
        s.verify_blob(&ns("main"), d).await.unwrap(),
        VerifyOutcome::Ok
    );
    assert_eq!(
        s.verify_blob(&ns("main"), Digest::of(b"nope"))
            .await
            .unwrap(),
        VerifyOutcome::Missing
    );
    let id = s.ns_id(&ns("main")).await.unwrap().unwrap();
    fs::write(s.inner.paths.blob(id, &d.hash), b"verify mE").unwrap();
    assert_eq!(
        s.verify_blob(&ns("main"), d).await.unwrap(),
        VerifyOutcome::Corrupt
    );
    assert!(s.get_action(&ns("main"), key(1)).await.unwrap().is_none());
    assert_eq!(s.stat_blob(&ns("main"), d).await.unwrap(), None);
}

#[tokio::test]
async fn reconcile_removes_orphans_and_dangling_rows_only_inside_cas() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    put(&s, "main", b"kept").await.unwrap();
    put(&s, "main", b"lost").await.unwrap();
    s.put_action(&ns("main"), key(1), manifest(&[("o", b"lost")]))
        .await
        .unwrap();
    let id = s.ns_id(&ns("main")).await.unwrap().unwrap();
    fs::remove_file(s.inner.paths.blob(id, &Digest::of(b"lost").hash)).unwrap();
    let orphan = Digest::of(b"orphan");
    let op = s.inner.paths.blob(id, &orphan.hash);
    fs::create_dir_all(op.parent().unwrap()).unwrap();
    fs::write(&op, b"orphan").unwrap();
    let stray = s.inner.paths.cas.join(id.to_string()).join("README.txt");
    fs::write(&stray, b"not ours to delete").unwrap();
    let outside = dir.path().join("outside.txt");
    fs::write(&outside, b"user file").unwrap();

    let d = s.reconcile(true).await.unwrap();
    assert_eq!(
        (d.orphan_files, d.missing_files, d.unknown_files),
        (1, 1, 1)
    );
    assert!(op.exists());
    let r = s.reconcile(false).await.unwrap();
    assert_eq!(
        (
            r.orphan_files_removed,
            r.rows_removed,
            r.actions_invalidated
        ),
        (1, 1, 1)
    );
    assert!(!op.exists());
    assert!(
        stray.exists() && outside.exists(),
        "unknown and outside files untouched"
    );
    assert!(read_all(&s, "main", Digest::of(b"kept")).await.is_some());
    assert_eq!(s.stats().await.unwrap().physical_bytes, 4);
}

#[tokio::test]
async fn repeated_gc_inside_grace_does_not_keep_evicting() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = gc_cfg(dir.path());
    c.capacity_bytes = 1000;
    c.max_blob_bytes = 400;
    c.high_water = 0.8;
    c.low_water = 0.5;
    let (s, now) = open_clock(c);
    for i in 0..3u8 {
        let data = vec![i; 300];
        put(&s, "main", &data).await.unwrap();
        s.put_action(&ns("main"), key(i), manifest(&[("o", &data)]))
            .await
            .unwrap();
        now.fetch_add(1, AtomicOrdering::SeqCst);
    }
    // Everything is fresh: the first pass evicts down to the low-water mark
    // but cannot delete yet (grace period).
    let r1 = s.gc(GcOptions::default()).await.unwrap();
    assert_eq!((r1.evicted_actions, r1.deleted_blobs), (2, 0), "{r1:?}");
    // Further passes inside the grace period must not evict more entries:
    // the released bytes are already on their way out.
    for _ in 0..3 {
        let r = s.gc(GcOptions::default()).await.unwrap();
        assert_eq!(r.evicted_actions, 0, "{r:?}");
    }
    assert!(s.get_action(&ns("main"), key(2)).await.unwrap().is_some());
    // Once the grace period has passed, the released blobs are deleted.
    now.fetch_add(120, AtomicOrdering::SeqCst);
    let r = s.gc(GcOptions::default()).await.unwrap();
    assert_eq!((r.evicted_actions, r.deleted_bytes), (0, 600), "{r:?}");
}
