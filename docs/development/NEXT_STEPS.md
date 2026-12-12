# Next steps

Resume procedure: read `PROJECT_STATUS.md`, run `git status` and `git log --oneline -5`, compare with `git ls-remote origin main`, then run `scripts/ci.ps1 -Quick` (or `scripts/ci.sh --quick`).

Next smallest task: milestone 13 — documentation and visuals (P1 target): README rewritten around a first-screen summary, quickstart, architecture diagram and the benchmark plots; docs/architecture.md (components, request and storage paths, trust boundaries), docs/security.md and SECURITY.md (threat model, token handling, known limits such as plain HTTP and undrained 401/403 bodies), docs/runbook.md (full disk, corrupt blob, database locked, slow upload, expired token, GC backlog, backup and rebuild; cache loss versus loss of authoritative release artifacts), ADRs for the main decisions, CONTRIBUTING.md, docs/interview-guide.md, and docs/assets/manifest.json recording how each asset was produced. Check the README in a browser-like renderer before claiming the visuals work.

CI: `scripts/ci.sh` / `scripts/ci.ps1` (steps in docs/ci.md). The Jenkinsfile, Dockerfile, compose.yaml and deny.toml have never been executed: run them when a controller, Docker daemon or cargo-deny is available, and record the result.

Benchmarks: rerun with `cargo build --release --locked -p cache-cli -p cache-bench && target/release/buildcache-bench --reps 3 --publish docs/benchmarks && python scripts/plot_bench.py`, then update the tables in docs/benchmarks.md from summary.json.
