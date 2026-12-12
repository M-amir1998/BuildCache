# Next steps

Resume procedure: read `PROJECT_STATUS.md`, run `git status` and `git log --oneline -5`, compare with `git ls-remote origin main`, then run `scripts/ci.ps1 -Quick` (or `scripts/ci.sh --quick`).

Next smallest task: milestone 11 — reproducible benchmarks: a `bench` binary (release build) that runs a fresh store/server per cold repetition, seeded synthetic workloads (blob upload/download throughput by size, action lookup latency hit/miss, concurrent clients) plus the fixture build cold vs warm, 3+ repetitions with p50/p95/p99, CSV/JSON output under bench-results/ (git-ignored raw, compact summary committed), matplotlib SVG plots in docs/assets, and docs/benchmarks.md with machine, method and limits.
