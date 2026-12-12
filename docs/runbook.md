# Operations runbook

For an operator of one BuildCache server. Admin commands need an admin token
in `BUILDCACHE_TOKEN` and `--server URL`; with the server stopped, `gc`,
`scrub` and `reconcile` also work offline (`--offline server.toml`). Metrics
and alerts are described in [observability.md](observability.md), the store
in [storage.md](storage.md).

**First principle: the cache is disposable.** Every entry can be rebuilt
from source, and clients build locally when the cache is unavailable or
returns bad data. When in doubt, prefer a slower build over a manual repair
of the store, and never edit or delete files under `cas/` by hand.

## Cache loss versus loss of release artifacts

| | Losing the cache | Losing an authoritative release artifact |
|---|---|---|
| Effect | Builds are slower until the cache refills | The shipped bytes are gone |
| Correctness | Unaffected: clients fall back to building | Rebuilding may not reproduce the same bytes (on MSVC, for example, the linker embeds absolute paths) |
| Recovery | Start on an empty store | Only from another copy |

BuildCache entries can disappear at any time: eviction, TTL expiry,
quarantine, an operator reset. They are not signed and carry no provenance or
retention promise. Publish release artifacts to an artifact repository with
retention, checksums or signatures and provenance. Never let a cache be the
only copy of something you ship.

## Disk full

**Symptoms.** Two different conditions:
- *The cache's own capacity is used up*: `507 insufficient_storage`,
  alerts `BuildCacheCapacityHigh` and `BuildCacheInsufficientStorage`,
  `buildcache_stored_bytes` near `buildcache_capacity_bytes`. GC already ran
  and could not free enough: what is left is referenced, or inside the grace
  period.
- *The filesystem is full*: `500 internal`, `BuildCacheStorageErrors`, and
  log lines like `I/O error while trying to …`.

**Act.**
1. `buildcache stats` to see bytes, blobs, actions and reservations.
2. Capacity: `buildcache gc --dry-run`, then `buildcache gc`. If that frees
   little, lower `action_ttl_secs`, raise `capacity_bytes`, set
   `namespace_quota_bytes` so one namespace cannot take everything, or
   delete specific entries with `buildcache action delete KEY`.
3. Filesystem: free space outside the store, or set `capacity_bytes` well
   below the filesystem's free space. Abandoned uploads in `tmp/` are
   removed at the next start.

**Prevent.** Keep `capacity_bytes` at most about 80% of the filesystem, and
alert on filesystem free space as well, since BuildCache only knows its own
accounting.

## Corrupt blob

**Symptoms.** `BuildCacheCorruptionDetected`,
`buildcache_corruption_events_total` rising, client reports warning of
integrity failures (`run` rebuilds and republishes in that case).

**What already happened.** A client that downloads a damaged blob asks the
server to re-hash it. The server moves the file to `quarantine/` and deletes
the row and every action that references it; the next build republishes.
Scrub does the same in the background.

**Act.**
1. `buildcache scrub --max-blobs 100000` to sweep the whole store now
   (exit code 5 means it found and quarantined damage).
2. Look at `quarantine/` and the system logs: repeated corruption means a
   failing disk, a filesystem problem, or another program writing into the
   store.
3. Delete quarantined files once they have been inspected; nothing reads
   them.

## Database or store locked

**Symptoms.**
- At startup: `store root … is locked by another process`. Another
  BuildCache process (a server or an offline `gc`/`scrub`) holds the root.
- While running: `database error: … database is locked` with
  `BuildCacheStorageErrors` and `500`s. Something outside BuildCache keeps
  `meta.db` busy for more than the 5 s busy timeout: a `sqlite3` shell, a
  backup or indexing tool, antivirus.

**Act.** Find and stop the other process. The store lock is an operating
system lock and disappears with its process, so a crash leaves nothing to
clean up; do not delete `LOCK` or `meta.db-wal` by hand. Never open
`meta.db` with other tools while the server runs.

## Slow uploads or downloads

**Symptoms.** `503 overloaded` with `Retry-After`, `408 timeout`,
`BuildCacheOverloaded`, `buildcache_active_uploads` or
`buildcache_active_downloads` pinned at the configured maximum, high p95 in
`buildcache_http_request_duration_seconds`.

**Act.**
1. Distinguish many clients from slow ones. Slots held by slow clients show
   long durations with few requests; the transfer deadline
   (`transfer_timeout_secs`) frees them eventually.
2. Check disk latency: every new blob is fsynced before it is published, and
   antivirus scanning of `tmp/` and `cas/` adds to each write.
3. Raise `max_concurrent_uploads` / `max_concurrent_downloads` only if CPU,
   disk and memory have headroom. A longer `queue_timeout_ms` hides overload
   rather than fixing it.

## Expired, revoked or missing token

Tokens have no expiry. A `401` means the server does not recognise the token,
or none was sent. A `403` means the token is valid but lacks the scope for
that namespace (for example a read-only pull-request token trying to publish).

**Act.**
1. On the client: is the token's environment variable set
   (`BUILDCACHE_TOKEN`, or the one named by `--token-env`)? In Jenkins, is the
   credential bound in that stage? Without a token, `run` falls back to a
   local build and says so.
2. On the server: does a `[[auth.tokens]]` entry exist for it, and do its
   `namespaces` and `access` match the request?
3. Rotate without downtime for clients: add the new token as a second entry,
   restart, switch the clients, remove the old entry, restart again.

## GC backlog

**Symptoms.** `BuildCacheGcStalled`, an old
`buildcache_gc_last_run_timestamp_seconds`, capacity creeping up although
entries expire.

**Act.**
1. Is `gc.interval_secs` 0 (scheduler off)? Does the log show GC errors?
2. `buildcache gc --dry-run` shows what one pass would expire, evict and
   delete. A pass deletes at most `max_deletions_per_run` blobs; raise it
   if churn exceeds that.
3. Blobs being downloaded are pinned and skipped, and fresh unreferenced
   blobs wait for `unreferenced_grace_secs`; both are expected to delay
   deletion.
4. Deletions that were marked but not finished (for example after a crash)
   complete at the next start.

## Backup and rebuild

**Rebuild (preferred).** Stop the server, move the store root aside, start
again: the server creates an empty store and the first builds are misses.
Delete the old root once you no longer need it.

**Keep a warm copy.** Stop the server first (SQLite WAL and the store lock
make a copy of a running store inconsistent), copy the whole root, and
restart. To use a copy, start a server on it: startup recovery runs, then
`buildcache reconcile` and `buildcache scrub --max-blobs 100000` confirm
that the files and metadata agree.

**Upgrades and rollback.** A database written by a newer binary is refused,
not modified. To roll back, start the older binary on a new, empty root.
