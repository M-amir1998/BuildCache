# Changelog

All notable changes are recorded here. Before 1.0, the protocol and the storage format may change between minor versions; storage changes ship with a schema migration.

## Unreleased

- SECURITY.md names `main` and the latest tag as supported (it still said no release had been published).

## 0.1.0 — 2026-12-12

First tagged version: a single-node remote build cache with a verified client, a cache-aware build runner, safe GC and quotas, crash recovery, metrics, benchmarks, local CI and documentation.

### Verified before tagging (Windows 11, Rust 1.95.0)

- `bash scripts/ci.sh`: every default step (toolchain, parity, fmt, clippy, unit-tests, integration-tests, release, secret-scan, audit, demo, bench-smoke) passed; 122 tests, 0 failures. The audit step was skipped because cargo-deny is not installed.
- `powershell -File scripts/ci.ps1`: the same steps, 122 tests, 0 failures.
- `git clone https://github.com/M-amir1998/BuildCache.git` at `63ade65` (later commits before the tag change only documentation and the diagram script), then the README quickstart exactly as written in the clone: `cargo build -p cache-cli` from an empty target directory (2 min 40 s), `buildcache serve --config configs/server.example.toml`, and `buildcache --server http://127.0.0.1:8080 run --config examples/fixture/buildcache.toml` twice: `miss` (`published: created`), then `hit` with the same key and the outputs verified. In the clone, `bash scripts/ci.sh toolchain parity secret-scan` passed and every graphic matched its SHA-256 in docs/assets/manifest.json.
- `cargo install --path crates/cache-cli --locked` into a scratch directory: `buildcache --version` printed `buildcache 0.1.0`; `buildcache doctor` passed.

### Not run

The Jenkinsfile (no controller), the Dockerfile and compose.yaml (no Docker daemon), the cargo-deny policy (tool not installed), any Linux build, and power-loss durability. See PROJECT_STATUS.md.

### Added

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
- `Jenkinsfile` (declarative; timeout, no concurrent builds, two cargo jobs) whose stages each run one step of `scripts/ci.sh`; optional container stage and a cache-enabled build through a remote BuildCache with the token bound from Jenkins credentials. Supplied, not run on a controller.
- `scripts/ci.sh` and `scripts/ci.ps1` run named steps (`toolchain`, `parity`, `fmt`, `clippy`, `unit-tests`, `integration-tests`, `release`, `secret-scan`, `audit`, `demo`, `bench-smoke`, `docker`); a parity step checks them against the Jenkinsfile.
- Multi-stage `Dockerfile` (non-root uid 10001, data volume, healthcheck, loopback-only default) and `compose.yaml` (token auth from Docker secrets, published on 127.0.0.1, read-only root filesystem). Supplied, not built.
- `deny.toml` for cargo-deny with a licence list derived from the locked dependency tree. Supplied, not run.
- Tests validate the shipped server configurations; shell scripts are tracked as executable.
- README rewritten as a landing page: hero diagram, quickstart, measured demo, feature status, guarantees and limitations, benchmark charts, trust model, CI, references.
- New documents: architecture (components, hit and miss paths, blob lifecycle, lock order, trust boundaries, roadmap), security model and SECURITY.md, operations runbook, eight architecture decision records, interview guide, CONTRIBUTING.md.
- `scripts/draw_diagrams.py` generates the hero, architecture, sequence and blob lifecycle diagrams (light and dark aware); docs/assets/manifest.json records the command, data, seed and hash of every graphic.
