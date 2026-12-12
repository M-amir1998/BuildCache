# Changelog

All notable changes are recorded here. The project has not published a release yet.

## Unreleased

- Cargo workspace with `cache-core`, `cache-storage`, `cache-server`, `cache-client` and `cache-cli` crates.
- Local CI scripts (`scripts/ci.sh`, `scripts/ci.ps1`) and a pattern-based secret scan.
- Garbage collection: TTL expiry, LRU eviction between high and low water marks, race-safe collection of unreferenced blobs after a grace period, dry runs, a scheduler, and GC on demand when an upload needs room.
- Namespace quotas reported as `507`.
- Scrub (bounded, resumable), per-blob verify, and reconcile, online via admin endpoints or offline from the CLI; corrupt blobs are quarantined and their actions invalidated.
- `buildcache run` asks the server to verify a blob that failed digest checks and republishes once the server confirms the damage.
- GC and corruption counters exported as metrics; HTTP method labels limited to a fixed set.
- Crash-recovery harness (fault injection in child processes), hard-kill tests of a real server, GC race stress test, client-disconnect and interrupted-download tests.
- Startup runs a full reconcile after an unclean shutdown (detected with an `OPEN` marker), removing crash orphans.
- A response body cut short is now a retryable transport error in the client.
- `buildcache run` refuses input, output and working-directory paths that pass through symbolic links or junctions.
