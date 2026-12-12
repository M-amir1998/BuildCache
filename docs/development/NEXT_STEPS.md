# Next steps

Resume procedure: read `PROJECT_STATUS.md`, run `git status` and `git log --oneline -5`, compare with `git ls-remote origin main`, then run `scripts/ci.ps1 -Quick` (or `scripts/ci.sh --quick`).

Next smallest task: milestone 7 — `buildcache run` adapter (run config, input collection, toolchain fingerprint, key, verified restore via staging dir, local build on miss, upload, fallback when server unavailable) plus `buildcache key --explain` and the examples/fixture demo.
