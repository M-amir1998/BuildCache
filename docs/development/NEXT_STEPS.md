# Next steps

Resume procedure: read `PROJECT_STATUS.md`, run `git status` and `git log --oneline -5`, compare with `git ls-remote origin main`, then run `scripts/ci.ps1 -Quick` (or `scripts/ci.sh --quick`).

Next smallest task: milestone 12 — Jenkins and local CI parity: a declarative `Jenkinsfile` (timeout, `disableConcurrentBuilds`, `CARGO_BUILD_JOBS=2`; stages checkout, toolchain, fmt, clippy, tests, recovery tests, release build, secret scan, optional Docker, cold/warm demo, benchmark smoke, archive; credentials only through bindings) whose commands match `scripts/ci.sh`/`ci.ps1`; an optional multi-stage `Dockerfile` (non-root, volume, healthcheck, 127.0.0.1 bind by default) and compose file, supplied but not built while the Docker daemon is stopped; `deny.toml`; and a check that the README quickstart works exactly as written. Label each artifact as supplied, syntax-checked, run locally, or run on a controller — no Jenkins controller is available.

Benchmarks: rerun with `cargo build --release --locked -p cache-cli -p cache-bench && target/release/buildcache-bench --reps 3 --publish docs/benchmarks && python scripts/plot_bench.py`, then update the tables in docs/benchmarks.md from summary.json.
