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
- Structured access log (request id, operation, namespace, status, outcome, bytes, duration) with handler events inside a request span; structured GC, scrub and reconcile log lines.
- New metrics: dedup ratio, blob verifications, scrub progress, last GC time, build info, start time; fixed-label series start at zero. Every metric is documented in docs/observability.md, enforced by a test.
- Example Prometheus alert rules and a Grafana dashboard under deploy/ (syntax-checked only).
- Fixed: repeated GC passes inside the grace period kept evicting action entries while freeing nothing.
- Fixed: uploads refused at admission (503), for size or Content-Length (413/400) reached large-body clients as connection resets; the server now drains a bounded amount first.
- `verify` is admitted through the download slots.
- `buildcache-bench`: reproducible benchmarks of the real client and server (transfers by size, duplicate uploads, action publish and lookup, a concurrency sweep, bounded saturation, GC under capacity pressure, and the fixture built with the cache disabled, cold and warm), 3 repetitions, compact JSON/CSV summary, deterministic SVG plots; results in docs/benchmarks.md.
- Local CI scripts build the benchmark and run a quick smoke pass in their full mode.
