# Storage layout, publication protocol and durability

Implemented in [`crates/cache-storage`](../crates/cache-storage/src).

## Layout

```text
<root>/
  LOCK                            exclusive OS file lock (one server per root)
  OPEN                            present while a process has the store open
  meta.db, meta.db-wal            SQLite metadata, WAL mode, synchronous=FULL
  cas/<ns-id>/<aa>/<bb>/<hash>    immutable blob files
  tmp/                            upload staging (same filesystem as cas/)
  quarantine/                     blobs that failed a scrub or verify (kept for inspection)
```

The CAS is **namespace-local**: the same bytes uploaded to two namespaces are
stored twice. That keeps authorization and garbage collection simple (no
cross-namespace reference counting) at the cost of cross-namespace dedup,
which is deferred. Path components come only from integer namespace ids and
re-encoded hashes of verified content, never from request strings.

## Blob upload

1. **Admit.** Reject if the declared size exceeds `max_blob_bytes`. Reserve
   the declared size against the global capacity and the namespace quota
   under one mutex, so concurrent uploads cannot all believe space is free.
   The reservation is an RAII guard released on success, failure or
   cancellation.
2. **Stage.** Create a private temp file in `tmp/` (`tempfile`, mode 0600 on
   POSIX). Stream the body into it while hashing and counting. Abort as soon
   as more bytes arrive than declared. The temp path deletes itself on drop.
3. **Verify.** Length and SHA-256 must equal the declared digest. A mismatch
   publishes nothing and creates no metadata.
4. **Sync** the staged file (`fsync`/`FlushFileBuffers`), then close it.
5. **Publish** while holding the blob's stripe lock:
   - visible row + intact file → `already_present`. The uploaded bytes were
     verified, and the stored file is re-hashed too: if it no longer matches
     (same-length bit rot) it is replaced by the fresh copy and counted as a
     corruption event;
   - an existing file without a row (crash orphan) is kept only if it
     re-hashes to the digest, otherwise it is replaced;
   - otherwise rename the staging file into `cas/` with an atomic
     **no-clobber** rename (`tempfile::TempPath::persist_noclobber`:
     `link`+`unlink` on POSIX, `MoveFileExW` without replace on Windows),
     then sync the parent directory on POSIX.
6. **Commit metadata** — insert the row only after the file is in place.

Invariant: a metadata row never refers to bytes that were not completely
written and verified. A crash after step 5 and before step 6 leaves an
invisible orphan file that a later upload adopts after verification.

## Reads

A read pins the blob (in-memory refcount), then checks the row is visible and
the file exists with the right length; anything else is a **miss**, never an
error page with partial content. Content is not re-hashed on every read:
clients verify the digest of every download, and `scrub` re-hashes at rest.

## Quotas

Admission compares `used + reserved + size` with `capacity_bytes` and, when
`namespace_quota_bytes` is set, the namespace's own `used + reserved + size`
with the quota. `used` counts unique physical blob bytes (rows in either
state), so a blob shared by many actions counts once. A namespace over its
quota gets `507` immediately; GC is not run for it, because other namespaces'
data must not be evicted to make room for one tenant. When the *global*
capacity is short, the upload runs one GC pass that must free at least the
missing bytes and retries once; if that is not enough, `507`.

## Garbage collection

One pass ([`gc.rs`](../crates/cache-storage/src/gc.rs)) runs at a time
(an async mutex; the scheduler uses `try_gc` and skips if a pass is running):

1. Flush batched access times, so recent reads count as recent.
2. **Expire** action entries whose `expires_at` has passed (`action_ttl_secs`).
3. **Evict** if usage is above `high_water` (or an upload needs room): delete
   action entries one at a time, least recently used first, adding up the
   bytes each eviction leaves unreferenced, until usage would reach
   `low_water`. Every unreferenced blob counts toward the target, including
   those still inside the grace period (they are deleted by a later pass).
   So neither one pass nor a series of passes inside the grace period can
   empty the cache because of a burst of fresh uploads.
4. **Mark** candidates in the same write transaction:
   `state = ready AND last_access <= now - grace AND NOT EXISTS (reference)`,
   oldest first, at most `max_deletions_per_run`, skipping blobs pinned by an
   active reader. Marked rows (`state = deleting`) are invisible: reads miss
   and `put_action` reports them missing.
5. **Delete** each marked blob under its stripe lock after re-checking that
   it is still marked and unpinned; unlink the file, then delete the row.

| Race | Outcome |
|---|---|
| Reader opens a blob, then GC runs | The pin excludes it from marking; the reader finishes |
| GC marks, then a reader arrives | The reader misses (the row is invisible); the client falls back |
| GC marks, then the same bytes are uploaded | The upload takes the stripe first and resurrects the row; the deletion re-check sees `ready` and skips |
| GC marks, then `put_action` references the blob | `put_action` gets `missing_blobs`; the client re-uploads |
| Client uploads blobs, then publishes the manifest | Fresh blobs are protected by the grace period (default 900 s) until referenced |
| Crash after marking | The next startup finishes the deletions (rows still marked) |
| Crash after unlink, before row delete | Same: the row is still marked; startup deletes it |

A referenced blob can never be deleted: the foreign key from `action_refs`
to `blobs` rejects it even if the query above were wrong. A dry run executes
steps 2–4 inside a transaction that is rolled back and reports the same
counts without changing anything.

## Scrub, verify and reconcile

- **Scrub** re-hashes up to `N` blobs per pass in `(namespace, hash)` order
  and resumes after the last one. A blob whose content differs is moved to
  `quarantine/` and, in one transaction, its row and every action that
  references it are deleted. A blob whose file is missing loses its row and
  actions the same way. The scheduler runs a bounded pass every
  `gc.scrub_interval_secs`.
- **Verify** does the same for one blob. Clients call it when a download
  failed digest verification, so the server — which decides from its own
  hash, never from the caller's claim — removes the bad copy and the next
  build can publish a good one.
- **Reconcile** compares `cas/` with the metadata: files without a row are
  removed (under the stripe lock, so an in-progress publish is not raced),
  rows without a file are dropped with their actions, and anything else under
  `cas/` that is not a blob path is reported as `unknown_files` and left
  alone. Nothing outside `cas/` is touched.

All three run online through admin endpoints, or offline with
`buildcache <cmd> --offline server.toml` while the server is stopped (the
store lock refuses a second opener).

## Startup recovery

Every open, while holding the root lock:

1. delete every file in `tmp/` (abandoned uploads);
2. finish deletions GC had marked (`state = deleting`);
3. reload byte accounting from the metadata;
4. if the `OPEN` marker is still there, the previous process died with the
   store open: run a full **reconcile** (remove blob files without a row,
   drop rows without a file together with their actions);
5. write the `OPEN` marker. A clean close removes it.

Normal startup therefore costs one directory listing plus two queries; the
full walk of `cas/` happens only after a crash or kill. The server logs the
counts (`unclean_shutdown`, `stale_temp_files_removed`,
`pending_deletions_completed`, `orphan_files_removed`, `missing_rows_removed`).

## Durability statement

| Event | Guarantee | Evidence |
|---|---|---|
| Process crash / kill | A blob or manifest reported `created` survives; partial uploads are invisible; temp files and crash orphans are removed at the next open | fault-injection tests at 8 points; hard kill of a real `buildcache serve` during upload and download (see below) |
| OS crash / power loss | Intended via fsync of file + WAL commit with `synchronous=FULL` (and directory fsync on POSIX) — **not tested**; depends on the disk honouring flushes | none |
| Windows | No directory fsync is available; NTFS journals the rename metadata | not separately verified |
| Network filesystems | **Not supported** | — |

Last-access timestamps are batched in memory and flushed periodically; losing
them in a crash only makes eviction less accurate.

## Recovery and race tests

Fault injection ([`fault.rs`](../crates/cache-storage/src/fault.rs)) is
compiled only into test builds. A test starts a child copy of the test binary
with `BUILDCACHE_FAULT=<point>`; the child exits on the spot when it reaches
the point (no destructors run, like a kill; the OS keeps its page cache, so
this is not a power-loss test). The parent reopens the store and checks that
`reconcile` finds no orphan, missing or unknown files, a full scrub finds no
corruption, `tmp/` is empty, nothing is reserved, accounted bytes equal the
bytes on disk, and the store accepts the same upload again.

| Scenario | Expected after restart | Test |
|---|---|---|
| Crash after writing / syncing the staging file | Blob absent; temp file removed | `crash_before_publish_leaves_nothing_visible` |
| Crash after publishing the file, before the row commit | Orphan file removed by the unclean-shutdown reconcile; blob absent | `crash_between_publish_and_commit_…` |
| Crash after the row commit | Blob present and intact | `crash_after_commit_keeps_the_acknowledged_blob` |
| Crash before / after the manifest commit | Action absent / present, never partial | `crash_around_action_commit_is_all_or_nothing` |
| Crash after GC marks / after GC unlinks | Deletion finished at startup; referenced blob kept | `crash_during_gc_is_finished_at_startup` |
| Crash with 32 uploads in flight | Only complete, correct blobs visible | `crash_with_many_uploads_in_flight_…` |
| GC racing uploads, publishes and reads | No unexpected error; every hit restorable; consistent | `gc_races_with_uploads_publishes_and_reads` |
| Real server killed mid-upload | Temp removed, nothing visible, upload works again | `crates/cache-cli/tests/crash.rs` |
| Real server killed mid-download | Blob and manifest intact after restart | `crates/cache-cli/tests/crash.rs` |
| HTTP client disconnects mid-upload | Reservation, slot and temp file released | `client_disconnect_mid_upload_releases_everything` |
| Download cut short by the server | No partial or temp file at the destination | `interrupted_download_writes_nothing` |

## Metadata schema

Schema version 1 (see [`db.rs`](../crates/cache-storage/src/db.rs)) is applied
by an ordered migration list keyed by `PRAGMA user_version`. A database with a
newer version than the binary supports is refused rather than modified.
There is no automatic down-migration: the cache is disposable, so the
documented rollback is to stop the server and start an older binary on a new,
empty root.
