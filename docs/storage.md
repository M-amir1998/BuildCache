# Storage layout, publication protocol and durability

Implemented in [`crates/cache-storage`](../crates/cache-storage/src).

## Layout

```text
<root>/
  LOCK                            exclusive OS file lock (one server per root)
  meta.db, meta.db-wal            SQLite metadata, WAL mode, synchronous=FULL
  cas/<ns-id>/<aa>/<bb>/<hash>    immutable blob files
  tmp/                            upload staging (same filesystem as cas/)
  quarantine/                     blobs that failed a scrub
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
   - visible row + intact file → `already_present` (the uploaded bytes were
     still verified; the staging file is discarded);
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

## Durability statement

| Event | Guarantee | Evidence |
|---|---|---|
| Process crash / kill | A blob reported `created` survives; partial uploads are invisible; stale temp files are removed at next open | crash-injection tests (milestone 9) |
| OS crash / power loss | Intended via fsync of file + WAL commit with `synchronous=FULL` (and directory fsync on POSIX) — **not tested**; depends on the disk honouring flushes | none |
| Windows | No directory fsync is available; NTFS journals the rename metadata | not separately verified |
| Network filesystems | **Not supported** | — |

Last-access timestamps are batched in memory and flushed periodically; losing
them in a crash only makes eviction less accurate.

## Metadata schema

Schema version 1 (see [`db.rs`](../crates/cache-storage/src/db.rs)) is applied
by an ordered migration list keyed by `PRAGMA user_version`. A database with a
newer version than the binary supports is refused rather than modified.
There is no automatic down-migration: the cache is disposable, so the
documented rollback is to stop the server and start an older binary on a new,
empty root.
