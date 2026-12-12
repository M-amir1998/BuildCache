//! Crash-recovery tests.
//!
//! Each case runs a child copy of this test binary (`child` below) that opens
//! a store, performs one operation and stops at a fault point (see
//! [`crate::fault`]): the process exits on the spot, without destructors,
//! like a kill. The parent then reopens the same store and checks the
//! invariants: nothing partial is visible, accounting matches the files on
//! disk, every visible blob re-hashes to its digest, and the store accepts
//! new work.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use cache_core::Digest;

use super::*;
use crate::fault::FAULT_EXIT;
use crate::tests::{blob_rows, cfg, key, manifest, ns, open, put, read_all, reserved, tmp_files};

const SCENARIO: &str = "BUILDCACHE_CRASH_SCENARIO";
const ROOT: &str = "BUILDCACHE_CRASH_ROOT";
/// Child exit code when the operation finished without reaching the point.
const NOT_HIT: i32 = 3;

fn data(seed: u32) -> Vec<u8> {
    (0..300_000u32)
        .map(|i| ((i ^ seed).wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect()
}

/// Entry point of the child process; does nothing in a normal test run.
#[test]
fn child() {
    let Ok(scenario) = std::env::var(SCENARIO) else {
        return;
    };
    let root = PathBuf::from(std::env::var(ROOT).unwrap());
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async move {
        match scenario.as_str() {
            "upload" => {
                let s = open(&root);
                put(&s, "main", &data(0)).await.unwrap();
            }
            "action" => {
                let s = open(&root);
                put(&s, "main", &data(0)).await.unwrap();
                s.put_action(&ns("main"), key(1), manifest(&[("out.bin", &data(0))]))
                    .await
                    .unwrap();
            }
            "many" => {
                let s = open(&root);
                let mut tasks = Vec::new();
                for i in 0..32u32 {
                    let s = s.clone();
                    tasks.push(tokio::spawn(async move {
                        put(&s, "main", &data(i)).await.unwrap();
                    }));
                }
                for t in tasks {
                    t.await.unwrap();
                }
            }
            "gc" => {
                // Far enough in the future that every blob is past the grace period.
                let clock: Clock = Arc::new(|| system_clock() + 10_000_000);
                let (s, _) = Store::open_with_clock(cfg(&root), clock).unwrap();
                s.gc(GcOptions::default()).await.unwrap();
            }
            other => panic!("unknown crash scenario {other}"),
        }
    });
    std::process::exit(NOT_HIT);
}

/// Run `scenario` in a child process that stops at fault `point`.
fn crash(scenario: &str, point: &str, dir: &Path) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "crash_tests::child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(SCENARIO, scenario)
        .env(ROOT, dir)
        .env("BUILDCACHE_FAULT", point)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(FAULT_EXIT),
        "child did not stop at {point}; stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn disk_bytes(dir: &Path) -> u64 {
    let mut total = 0;
    for e in fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        let m = e.metadata().unwrap();
        total += if m.is_dir() {
            disk_bytes(&e.path())
        } else {
            m.len()
        };
    }
    total
}

async fn assert_consistent(s: &Store) {
    let r = s.reconcile(true).await.unwrap();
    assert_eq!(
        (r.orphan_files, r.missing_files, r.unknown_files),
        (0, 0, 0),
        "{r:?}"
    );
    let sc = s.scrub(true, usize::MAX).await.unwrap();
    assert_eq!((sc.corrupt, sc.missing), (0, 0), "{sc:?}");
    assert_eq!(tmp_files(s), 0, "staging directory is empty");
    assert_eq!(reserved(s), 0);
    let st = s.stats().await.unwrap();
    assert_eq!(st.physical_bytes, disk_bytes(&s.inner.paths.cas), "{st:?}");
}

#[tokio::test]
async fn crash_before_publish_leaves_nothing_visible() {
    for point in ["upload.after_temp_write", "upload.after_temp_sync"] {
        let dir = tempfile::tempdir().unwrap();
        crash("upload", point, dir.path());
        let (s, rep) = Store::open(cfg(dir.path())).unwrap();
        assert!(rep.unclean_shutdown, "{point}");
        assert_eq!(rep.stale_temp_files_removed, 1, "{point}: {rep:?}");
        assert!(read_all(&s, "main", Digest::of(&data(0))).await.is_none());
        assert_eq!(blob_rows(&s), 0);
        assert_consistent(&s).await;
        assert_eq!(
            put(&s, "main", &data(0)).await.unwrap(),
            PutOutcome::Created
        );
        assert_consistent(&s).await;
    }
}

#[tokio::test]
async fn crash_between_publish_and_commit_leaves_an_orphan_that_recovery_removes() {
    let dir = tempfile::tempdir().unwrap();
    crash("upload", "upload.after_publish", dir.path());
    let (s, rep) = Store::open(cfg(dir.path())).unwrap();
    assert!(rep.unclean_shutdown);
    assert_eq!(rep.orphan_files_removed, 1, "{rep:?}");
    assert!(read_all(&s, "main", Digest::of(&data(0))).await.is_none());
    assert_consistent(&s).await;
    assert_eq!(
        put(&s, "main", &data(0)).await.unwrap(),
        PutOutcome::Created
    );
    assert_consistent(&s).await;
}

#[tokio::test]
async fn crash_after_commit_keeps_the_acknowledged_blob() {
    let dir = tempfile::tempdir().unwrap();
    crash("upload", "upload.after_db_commit", dir.path());
    let (s, rep) = Store::open(cfg(dir.path())).unwrap();
    assert!(rep.unclean_shutdown);
    assert_eq!(rep.orphan_files_removed, 0);
    assert_eq!(
        read_all(&s, "main", Digest::of(&data(0))).await.unwrap(),
        data(0)
    );
    assert_consistent(&s).await;
}

#[tokio::test]
async fn crash_around_action_commit_is_all_or_nothing() {
    let dir = tempfile::tempdir().unwrap();
    crash("action", "action.before_commit", dir.path());
    let (s, _) = Store::open(cfg(dir.path())).unwrap();
    assert!(s.get_action(&ns("main"), key(1)).await.unwrap().is_none());
    assert_consistent(&s).await;
    drop(s);

    let dir = tempfile::tempdir().unwrap();
    crash("action", "action.after_commit", dir.path());
    let (s, _) = Store::open(cfg(dir.path())).unwrap();
    let e = s.get_action(&ns("main"), key(1)).await.unwrap().unwrap();
    assert_eq!(e.manifest, manifest(&[("out.bin", &data(0))]));
    assert_consistent(&s).await;
}

#[tokio::test]
async fn crash_during_gc_is_finished_at_startup() {
    for point in ["gc.after_mark", "gc.after_unlink"] {
        let dir = tempfile::tempdir().unwrap();
        {
            let s = open(dir.path());
            put(&s, "main", &data(0)).await.unwrap();
            put(&s, "main", &data(1)).await.unwrap();
            s.put_action(&ns("main"), key(1), manifest(&[("kept", &data(1))]))
                .await
                .unwrap();
        }
        crash("gc", point, dir.path());
        let (s, rep) = Store::open(cfg(dir.path())).unwrap();
        assert_eq!(rep.pending_deletions_completed, 1, "{point}: {rep:?}");
        assert_eq!(blob_rows(&s), 1, "{point}");
        assert!(read_all(&s, "main", Digest::of(&data(0))).await.is_none());
        assert_eq!(
            read_all(&s, "main", Digest::of(&data(1))).await.unwrap(),
            data(1),
            "referenced blob survives"
        );
        assert_consistent(&s).await;
    }
}

#[tokio::test]
async fn crash_with_many_uploads_in_flight_keeps_only_complete_blobs() {
    let dir = tempfile::tempdir().unwrap();
    crash("many", "upload.after_publish", dir.path());
    let (s, rep) = Store::open(cfg(dir.path())).unwrap();
    assert!(rep.unclean_shutdown);
    assert!(rep.orphan_files_removed >= 1, "{rep:?}");
    let mut visible = 0;
    for i in 0..32u32 {
        if let Some(bytes) = read_all(&s, "main", Digest::of(&data(i))).await {
            assert_eq!(bytes, data(i), "blob {i} is complete and correct");
            visible += 1;
        }
    }
    assert_eq!(visible as u64, blob_rows(&s));
    assert_consistent(&s).await;
    for i in 0..32u32 {
        put(&s, "main", &data(i)).await.unwrap();
    }
    assert_eq!(blob_rows(&s), 32);
    assert_consistent(&s).await;
}

#[tokio::test]
async fn clean_close_does_not_trigger_a_full_reconcile() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = open(dir.path());
        put(&s, "main", &data(0)).await.unwrap();
    }
    let (_s, rep) = Store::open(cfg(dir.path())).unwrap();
    assert!(!rep.unclean_shutdown, "{rep:?}");
}

/// GC passes racing with uploads, publishes and reads under a clock that
/// moves fast enough for blobs to leave the grace period mid-test and a
/// capacity small enough to force eviction. No operation may fail with
/// anything but the documented outcomes, a returned hit must be fully
/// readable unless GC evicted it afterwards, and the store must be
/// consistent at the end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gc_races_with_uploads_publishes_and_reads() {
    use std::sync::atomic::{AtomicI64, Ordering as O};
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(dir.path());
    c.capacity_bytes = 2 << 20;
    c.max_blob_bytes = 128 << 10;
    c.unreferenced_grace_secs = 2;
    c.high_water = 0.8;
    c.low_water = 0.5;
    let now = Arc::new(AtomicI64::new(1_000_000));
    let n2 = Arc::clone(&now);
    let (s, _) = Store::open_with_clock(c, Arc::new(move || n2.load(O::SeqCst))).unwrap();
    let blob = |i: u32| -> Vec<u8> { data(i)[..64 * 1024].to_vec() };

    let mut tasks = Vec::new();
    for w in 0..4u32 {
        let s = s.clone();
        let now = Arc::clone(&now);
        tasks.push(tokio::spawn(async move {
            for j in 0..40u32 {
                let i = w * 1000 + j;
                let b = blob(i);
                now.fetch_add(1, O::SeqCst);
                match put(&s, "main", &b).await {
                    Ok(_) | Err(StorageError::InsufficientStorage { .. }) => {}
                    Err(e) => panic!("upload failed: {e}"),
                }
                let m = manifest(&[("o", &b)]);
                match s
                    .put_action(&ns("main"), ActionKey(Hash::of(&i.to_le_bytes())), m)
                    .await
                {
                    Ok(_) | Err(StorageError::MissingBlobs(_)) => {}
                    Err(e) => panic!("publish failed: {e}"),
                }
            }
        }));
    }
    for r in 0..2u32 {
        let s = s.clone();
        tasks.push(tokio::spawn(async move {
            for j in 0..200u32 {
                let i = (j % 4) * 1000 + (j / 4 + r) % 40;
                let k = ActionKey(Hash::of(&i.to_le_bytes()));
                if let Some(e) = s.get_action(&ns("main"), k).await.unwrap() {
                    for o in &e.manifest.outputs {
                        // GC may evict between the lookup and the read; a
                        // read that does open must return the exact bytes.
                        if let Some(mut rd) = s.open_blob(&ns("main"), o.digest).await.unwrap() {
                            let mut v = Vec::new();
                            tokio::io::AsyncReadExt::read_to_end(&mut rd, &mut v)
                                .await
                                .unwrap();
                            assert_eq!(Digest::of(&v), o.digest);
                        }
                    }
                }
            }
        }));
    }
    {
        let s = s.clone();
        tasks.push(tokio::spawn(async move {
            for _ in 0..60 {
                s.gc(GcOptions::default()).await.unwrap();
                tokio::task::yield_now().await;
            }
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    s.gc(GcOptions::default()).await.unwrap();
    let st = s.stats().await.unwrap();
    assert!(st.physical_bytes <= 2 << 20, "{st:?}");
    assert!(
        s.counters().gc_deleted_blobs > 0,
        "the test exercised deletion"
    );
    // Every remaining action is still fully restorable.
    let keys: Vec<Vec<u8>> = s
        .inner
        .db
        .read(|c| {
            let mut q = c.prepare("SELECT key FROM actions")?;
            let rows = q.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap();
    for raw in keys {
        let k = ActionKey(hash_from_db(&raw).unwrap());
        let e = s.get_action(&ns("main"), k).await.unwrap().unwrap();
        for o in &e.manifest.outputs {
            assert!(s.open_blob(&ns("main"), o.digest).await.unwrap().is_some());
        }
    }
    assert_consistent(&s).await;
}
