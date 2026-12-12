# Next steps

Resume procedure: read `PROJECT_STATUS.md`, run `git status` and `git log --oneline -5`, compare with `git ls-remote origin main`, then run `scripts/ci.ps1 -Quick` (or `scripts/ci.sh --quick`).

State: milestones 1–13 and 15 are complete and `v0.1.0` is tagged on the milestone 15 commit (check with `git ls-remote --tags origin`). Milestone 14 (an optional adapter for Bazel or another REAPI client, P2) was skipped: it is allowed only with compatibility tested against a real external client, and none is available here. An untested adapter would be scaffolding, and scaffolding is not to be labelled done.

Next smallest tasks, in order:

1. Run what has never run, as soon as the tool exists: `cargo install cargo-deny --locked && cargo deny check` (or `scripts/ci.sh audit`); `scripts/ci.sh docker` with a Docker daemon; the Jenkinsfile on a controller with a `linux` agent. Record each result in PROJECT_STATUS.md.
2. Verify on Linux: `scripts/ci.sh` in a Linux environment, then fix whatever the POSIX code paths (directory fsync, signals, permissions) reveal.
3. Roadmap, each needing its own design note: TLS (or a documented reverse-proxy setup with a test), token rotation without restart, an adapter tested against a real Bazel client.

Docs and visuals: regenerate diagrams with `python scripts/draw_diagrams.py` and charts with `python scripts/plot_bench.py`, then update the hashes in docs/assets/manifest.json.

CI: `scripts/ci.sh` / `scripts/ci.ps1` (steps in docs/ci.md). The Jenkinsfile, Dockerfile, compose.yaml and deny.toml have never been executed: run them when a controller, Docker daemon or cargo-deny is available, and record the result.

Benchmarks: rerun with `cargo build --release --locked -p cache-cli -p cache-bench && target/release/buildcache-bench --reps 3 --publish docs/benchmarks && python scripts/plot_bench.py`, then update the tables in docs/benchmarks.md from summary.json.
