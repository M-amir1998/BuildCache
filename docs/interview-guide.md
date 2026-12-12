# Interview and learning guide

How the concepts behind BuildCache map to its code, how to reproduce the
core path by hand, questions with answers grounded in what is implemented,
and three debugging walkthroughs. Paths are relative to the repository root.

## Concept map

| Concept | Where to look | What to say about it |
|---|---|---|
| Ownership and borrowing | `Store` is a cheap handle around `Arc<Inner>` (`crates/cache-storage/src/lib.rs`); blocking closures receive `&Inner` | Shared state is owned once and borrowed by many tasks; `Arc` makes the lifetime dynamic only where it must be |
| `Send` / `Sync` | `Store::blocking` requires `F: FnOnce(&Inner) -> Result<T> + Send + 'static` | Work moved to another thread must own its data or borrow `'static` data; the compiler enforces it |
| Async vs threads | Axum handlers are async; file and SQLite work goes through `Store::blocking` (`spawn_blocking` behind a semaphore of `blocking_tasks`) | Never block a runtime worker on disk I/O or SQLite; bound the blocking pool too |
| RAII | `Reservation` (`blobs.rs`) returns reserved bytes in `Drop`; `tempfile::TempPath` deletes staging files; semaphore permits and pins are guards | Every exit path (error, cancellation, panic) releases resources without explicit cleanup code |
| Typed errors | `StorageError` (`cache-storage/src/error.rs`), `ErrorCode` (`cache-core/src/protocol.rs`), `ClientError::is_retryable` (`cache-client/src/error.rs`) | The wire code decides retries; internal details stay in server logs |
| Content addressing | `Digest` = SHA-256 + size (`cache-core/src/digest.rs`); blob URLs carry both | The name is the integrity check; the size is a cheap first check and bounds the transfer |
| Deterministic serialization | `ActionSpec::canonical_encoding` (`cache-core/src/action.rs`): tagged, length-prefixed, sorted; canonical JSON manifests (`manifest.rs`) | Same inputs give the same bytes on every machine, so the same key |
| Atomic publication, fsync | `Inner::publish_blob` (`blobs.rs`): verified, synced staging file, no-clobber rename, then the row | A reader sees all of a blob or none of it |
| Transactions and lock order | `db.rs` (WAL, `synchronous=FULL`, one writer); `sync.rs`: GC mutex, then one stripe, then the SQLite writer | Fixed acquisition order prevents deadlock; foreign keys back up the logic |
| Backpressure | `admit` in `cache-server/src/routes.rs`: semaphore with a queue timeout, `503` + `Retry-After` | Refusing quickly beats queueing without bound |
| Retries | `cache-client/src/client.rs`: exponential backoff with jitter, only for retryable codes, with a deadline | Retry `503`/`408`/transport errors; never retry `409` or `400` |
| Quotas and GC | `reserve_with_gc` (`blobs.rs`), `gc.rs` | Reserve before reading; mark-then-delete under stripes; pins and grace protect readers and fresh uploads |
| Metrics | `cache-server/src/metrics.rs`, [observability.md](observability.md) | Fixed label sets, no unbounded cardinality, no secrets |
| CI security | `cache-server/src/auth.rs`, [security.md](security.md), ADR [0008](adr/0008-ci-trust-boundary.md) | Write access is the trust boundary; untrusted builds read only |

## Reproduce the core path by hand

```sh
cargo build -p cache-cli
target/debug/buildcache serve --config configs/server.example.toml      # terminal 1

# terminal 2: a blob round trip
target/debug/buildcache digest README.md                                 # <sha256>/<size>
target/debug/buildcache --server http://127.0.0.1:8080 --namespace main put README.md
target/debug/buildcache --server http://127.0.0.1:8080 --namespace main get <digest> -o copy.md

# an action: the key, its components, a miss then a hit, the stored manifest
target/debug/buildcache key --config examples/fixture/buildcache.toml --explain
target/debug/buildcache --server http://127.0.0.1:8080 run --config examples/fixture/buildcache.toml
target/debug/buildcache --server http://127.0.0.1:8080 run --config examples/fixture/buildcache.toml
target/debug/buildcache --server http://127.0.0.1:8080 --namespace main action get <key>
```

`bash scripts/demo.sh` adds a changed input, a corrupted blob that the cache
repairs, and a stopped server ([demo.md](demo.md)).

## Questions and answers

**1. Why put the size in the digest when SHA-256 already identifies the content?**
The server can refuse an oversized upload before reading it and stop as soon
as more bytes arrive than declared, and a length mismatch is detected before
any hash is computed. It costs a few bytes in each URL.

**2. What do you assume about SHA-256 collisions?**
That finding two inputs with the same SHA-256 is infeasible, as for any
content-addressed store. No collision handling exists beyond that
assumption. The real integrity risks are elsewhere: undeclared inputs and
dishonest writers.

**3. How is the action key made deterministic?**
`canonical_encoding` writes a version, then tagged, length-prefixed fields;
lists carry counts; unordered sets (environment, inputs, outputs) are
sorted. `["ab","c"]` and `["a","bc"]` cannot collide. Absolute paths,
hostnames and timestamps are excluded, so two checkouts share keys.

**4. What makes a cache hit correct, as opposed to merely likely?**
Only declared inputs are in the key, so correctness depends on the
declaration. The code guarantees the rest: a hit restores exactly the
declared outputs, each verified against its digest before it appears, and
the downstream test still runs. A high hit rate from under-declared inputs
would be a bug, not a success.

**5. What is cache poisoning here, and what stops it?**
Wrong outputs stored under a valid key. Digests stop bit-level tampering, and
manifests cannot reference absent blobs, but a writer that builds
dishonestly cannot be detected by the server. So writers are restricted:
namespace-scoped write tokens for trusted CI only, read-only tokens for pull
requests.

**6. Walk through an upload. Where can it fail, and what is left behind?**
Admission (size limit, space reservation), staging into `tmp/` while
hashing, verification, fsync, no-clobber rename under the stripe lock, row
commit. A failure before the rename leaves a temp file that deletes itself
(or is removed at the next start); a crash between rename and commit leaves
an invisible orphan that reconcile removes. Never a visible partial blob.

**7. Why rename instead of writing the file in place?**
A rename within one filesystem is atomic: readers see the old state or the
complete new file. No-clobber means a concurrent publisher of the same bytes
cannot overwrite a file someone is reading; the loser finds it present and
re-verifies it.

**8. Why fsync before the rename, and what does it not guarantee?**
So a reported `created` survives a crash once the rename is visible. It is
not tested against power loss and depends on the disk honouring flushes.
Windows has no directory fsync; NTFS journals the rename.

**9. Why SQLite, and what does the transaction buy?**
Manifests and their references commit all-or-nothing; GC marks candidates
in one transaction; and the foreign key from references to blobs makes
deleting a referenced blob impossible even if a query were wrong. WAL gives
concurrent readers with one writer.

**10. What is the lock order, and why does it matter?**
GC mutex, then one stripe, then the SQLite writer; the other mutexes are
leaves. With a fixed order no two threads can wait on each other in a cycle,
and holding at most one stripe means stripes cannot deadlock among
themselves.

**11. How does GC avoid deleting what a reader is streaming or a client
just uploaded?**
Readers pin blobs and GC skips pinned ones; fresh unreferenced blobs wait
for the grace period. Candidates are marked invisible first, then deleted
one by one under their stripe after a re-check, and a re-upload of the same
bytes resurrects the row. See ADR [0007](adr/0007-gc-coordination.md).

**12. Why one GC eviction at a time instead of a batch?**
A fixed batch can free far more than needed and overshoot the low-water
mark. Instead, each evicted action's freed bytes are added up until the
target is reached. All unreferenced bytes count, including those still in
the grace period, so repeated passes cannot empty the cache (regression test
`repeated_gc_inside_grace_does_not_keep_evicting`).

**13. How does the server behave under overload?**
Each transfer needs a semaphore permit within `queue_timeout_ms`, or it gets
`503` with `Retry-After`. Bodies of refused uploads are drained up to a
bound, so the client sees the status code, not a reset. In the saturation
benchmark, 82% of requests were refused while admitted requests kept a p95
of 38 ms.

**14. Which errors does the client retry?**
Transport failures, `503`, `408` and truncated bodies (as `unavailable`),
with exponential backoff, jitter and a deadline. Never `400`, `401`, `403`,
`409` or `422`, since repeating them cannot help. When the cache is
unreachable, `run` builds locally.

**15. Why does a quota-limited namespace not trigger GC?**
GC is global. Running it for a namespace over its own quota would evict
other namespaces' data to make room for one tenant, so that namespace gets
`507` and the others are untouched.

**16. What would you change to run this across several nodes?**
Replace the local CAS with replicated storage, or shard by namespace and
hash; make GC reference tracking cluster-wide; move metadata to a store with
transactions across nodes or redesign around idempotent, immutable writes.
That is a different system, which is why ADR
[0001](adr/0001-single-node-scope.md) keeps one node.

## Debugging walkthroughs

### 1. Hash mismatch

*Upload side*: `400 digest_mismatch`. The bytes the client sent do not hash
to the digest in the URL. Usually the file changed between hashing and
uploading (a build still writing it) or was read through a link. Re-run the
build; never "fix" it by changing the digest.

*Download side*: the client reports an integrity failure. The stored copy is
damaged, or something on the path altered it.
1. `buildcache verify <digest>` asks the server to re-hash: exit 0 means the
   copy is fine (suspect the network path or a proxy); exit 5 means it was
   corrupt and is now quarantined, its entries removed.
2. `buildcache scrub` sweeps the rest of the store. Repeated hits point to a
   failing disk.
3. Reproduce it: `scripts/demo.sh` step 4 flips one byte of a stored blob and
   shows the client, the server and the republish repairing it.

### 2. `409 conflict`

`run` reports `published: conflict`: the key already maps to different
outputs. Either the build is not deterministic or an input is not declared.
1. `buildcache key --config … --explain` lists the key's components.
   Anything the build reads that is not listed is a suspect.
2. `buildcache action get <key>` shows the stored output digests; compare
   them with the local outputs (`buildcache digest`).
3. If only bytes differ for identical sources, the toolchain is not
   reproducible (MSVC, for example, embeds the absolute `.pdb` path; see
   [demo.md](demo.md)). Make the build deterministic or accept that the
   first result wins.
4. If the stored result is wrong, `buildcache action delete <key>`.

### 3. A GC race: `422 missing_blobs` on publish

`run` reports `published: failed` with `missing_blobs`. Between uploading
the outputs and publishing the manifest, a referenced blob became
unavailable: GC marked it (unreferenced and older than the grace period),
scrub quarantined it, or the store was reset.
1. Is `unreferenced_grace_secs` shorter than the gap between upload and
   publish (slow builds, large outputs)? Raise it.
2. Was capacity under pressure (`buildcache_gc_runs_total`,
   `buildcache_gc_evicted_actions_total`)?
3. Nothing is corrupted either way: the build succeeded, and the next run
   re-checks each blob with `HEAD`, uploads what is missing and publishes.
4. The design and its tests: the race table in [storage.md](storage.md),
   `gc_races_with_uploads_publishes_and_reads`, and the benchmark's GC
   workload (96 publishes into a 32 MiB cache with no grace period: 0
   missing blobs).
