# Next steps

Resume procedure: read `PROJECT_STATUS.md`, run `git status` and `git log --oneline -5`, compare with `git ls-remote origin main`, then run `scripts/ci.ps1 -Quick` (or `scripts/ci.sh --quick`).

Next smallest task: milestone 15 — release readiness. Run every applicable check (`scripts/ci.sh` and `scripts/ci.ps1` in full), confirm a clean tree, test the README quickstart from a fresh clone, give CHANGELOG.md a version section with the exact verification commands, and tag `v0.1.0` only if the P0 and P1 acceptance criteria hold (fresh-clone build, tests, demo, no leaked secrets, measured benchmarks, local CI, documentation). Report what is supplied but unexecuted (Jenkins, Docker, cargo-deny) rather than counting it as passed.

Milestone 14 (optional external cache adapter, P2) is skipped: the project plan allows it only with compatibility tested against a real external client, and neither Bazel nor another REAPI client is available here. An untested adapter would be scaffolding, and scaffolding is not to be labelled done.

Docs and visuals: regenerate diagrams with `python scripts/draw_diagrams.py` and charts with `python scripts/plot_bench.py`, then update the hashes in docs/assets/manifest.json. Check how the README renders on github.com after the next push.

CI: `scripts/ci.sh` / `scripts/ci.ps1` (steps in docs/ci.md). The Jenkinsfile, Dockerfile, compose.yaml and deny.toml have never been executed: run them when a controller, Docker daemon or cargo-deny is available, and record the result.

Benchmarks: rerun with `cargo build --release --locked -p cache-cli -p cache-bench && target/release/buildcache-bench --reps 3 --publish docs/benchmarks && python scripts/plot_bench.py`, then update the tables in docs/benchmarks.md from summary.json.
