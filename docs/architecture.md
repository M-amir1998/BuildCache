# Architecture

BuildCache is a single-node remote build cache: one server process owns one
store directory and serves verified blobs and action results to build
clients over HTTP. It is a cache, not an artifact repository. Losing it
costs rebuild time, never correctness (see [runbook.md](runbook.md)).

![Components and trust boundaries](assets/architecture.svg)

## Components

| Crate | Responsibility |
|---|---|
| [`cache-core`](../crates/cache-core/src) | Digests (`<sha256>/<size>`), canonical action keys, `ActionResult` manifests with canonical JSON, portable relative paths, protocol types and error codes. No I/O. |
| [`cache-storage`](../crates/cache-storage/src) | The store: namespace-local CAS files, SQLite metadata, admission reservations, publication, GC, scrub, verify, reconcile, startup recovery. |
| [`cache-server`](../crates/cache-server/src) | Axum HTTP server: bearer-token auth, admission semaphores, bounded bodies and deadlines, Prometheus metrics, structured access log, GC and scrub schedulers. |
| [`cache-client`](../crates/cache-client/src) | Verified HTTP client (hashes every download, retries only retryable errors) and the `run` adapter that turns a build step into an action. |
| [`cache-cli`](../crates/cache-cli/src) | The `buildcache` binary: `serve`, `run`, `doctor`, blob and action commands, admin commands. |
| [`cache-bench`](../crates/cache-bench/src) | `buildcache-bench`: reproducible benchmarks against the real binaries ([benchmarks.md](benchmarks.md)). |

## Data model

- **Blob**: immutable bytes addressed by their digest. Stored once per
  namespace in `cas/<ns-id>/<aa>/<bb>/<hash>`, with a metadata row.
- **Action entry**: `action key → ActionResult`, a manifest listing output
  paths, digests and executable bits. The key is
  `SHA-256(canonical encoding of the action spec)`: command, declared inputs
  and their digests, allow-listed environment (values hashed), toolchain
  fingerprint, platform and output paths ([cache-key.md](cache-key.md)).
- **Namespace**: a trust domain (for example `main`, `release`, `pr`).
  Tokens are granted read and/or write per namespace; blobs are not shared
  across namespaces.

A manifest is accepted only if every blob it references is present in that
namespace, and a key that already maps to a *different* manifest is refused
with `409 conflict`. A stored entry never changes.

## The two paths

![Hit and miss sequence](assets/sequence.svg)

**Miss.** `buildcache run` hashes the declared inputs, computes the key and
looks it up (`404`). It runs the build, checks the declared outputs exist,
uploads each output the server does not already have (`HEAD`, then `PUT`;
the server stages, hashes and length-checks every byte before publishing),
then publishes the manifest. Publishing is best effort: unless `--strict`
is set, a failed publish is reported (`published: failed`) and the build
still succeeds. Failed builds and incomplete outputs are never cached.

**Hit.** The lookup returns the manifest. The client downloads each output
into a staging directory, verifies its SHA-256 and size, and only then moves
the outputs into place. A digest mismatch discards the download, asks the
server to re-hash its copy (`verify`; the server quarantines it if it is
corrupt), builds locally and republishes. The downstream test still runs
after a hit.

**Unavailable.** If the server cannot be reached (two 1 s connect attempts),
`run` builds locally (`bypass`), or fails with `--strict`.

## Blob lifecycle

```mermaid
stateDiagram-v2
    [*] --> Staged: PUT admitted, space reserved
    Staged --> [*]: length or SHA-256 mismatch, cancel, crash
    Staged --> Ready: fsync, no-clobber rename, row committed
    Ready --> Ready: read (pinned), duplicate upload (stored copy re-hashed)
    Ready --> Deleting: GC marks it (unreferenced, past grace, not pinned)
    Deleting --> Ready: same bytes uploaded again before deletion
    Deleting --> [*]: unlinked under its stripe, row deleted
    Ready --> Quarantined: scrub or verify finds corrupt bytes
    Quarantined --> [*]: row and referencing actions deleted
```

A crash in any state is resolved at the next open: staged files are deleted,
marked deletions finish, and after an unclean shutdown a full reconcile
removes files without rows and rows without files
([storage.md](storage.md#startup-recovery)).

## Concurrency

- **Async front, blocking back.** Request handling is async (Tokio). File
  and SQLite work runs on the blocking pool, bounded by
  `storage.blocking_tasks` (default 16). Uploads and downloads pass separate
  admission semaphores with a queue timeout; past it the server answers
  `503` with `Retry-After` rather than queueing without bound.
- **Space** is reserved before an upload is read (an RAII guard released on
  every exit path), so concurrent uploads cannot overcommit capacity or a
  namespace quota.
- **Lock order.** The GC mutex (one pass at a time) is taken first, then at
  most one of 256 **stripe** mutexes (indexed by namespace and blob hash),
  then the SQLite writer. Publication, repair and deletion of one blob hold
  its stripe, so they never interleave. Accounting, pins, the access-time
  buffer and the namespace cache are leaf locks held briefly and never
  across another lock. A thread holds at most one stripe, so stripes cannot
  deadlock with each other.
- **Pins.** A download pins its blob for the duration of the stream; GC
  skips pinned blobs, so a reader is never cut off by a deletion.
- **SQLite.** WAL mode with `synchronous=FULL`, one writer connection and a
  small pool of readers, foreign keys on, and a 5 s busy timeout. A
  referenced blob row cannot be deleted: the foreign key refuses it even if
  the GC query were wrong.

The full race table (reader vs GC, re-upload vs deletion, publish vs
deletion) and the crash tests are in [storage.md](storage.md).

## Trust boundaries

Clients are untrusted at the protocol level: the server re-hashes every
upload and checks every manifest's references. It cannot know whether a
writer built honestly, so **write access is the trust boundary**. Untrusted
builds get read-only tokens or their own namespace. Details:
[security.md](security.md).

## Limitations

- One node and one disk. No replication, sharding or high availability;
  restarting the server makes the cache unavailable, and clients bypass it.
- Plain HTTP only. Remote use needs a TLS-terminating proxy in front.
- A first-party protocol, not the Bazel remote cache or REAPI protocol, so
  no third-party build tool speaks it without an adapter.
- Tokens come from configuration, without expiry; rotating one means editing
  the configuration and restarting.
- Only Windows has been tested; Linux builds of the code and the container
  image have not been run.

## Roadmap (not implemented)

TLS, a Bazel- or REAPI-compatible adapter, token rotation without restart,
cross-namespace deduplication, HTTP Range and compression, and a
multi-node design with replication.
