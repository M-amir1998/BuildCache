# Next steps

Resume procedure: read `PROJECT_STATUS.md`, run `git status` and `git log --oneline -5`, compare with `git ls-remote origin main`, then run `scripts/ci.ps1 -Quick` (or `scripts/ci.sh --quick`).

Next smallest task: milestone 9 — recovery and race tests: crash children that re-exec the test binary with `BUILDCACHE_FAULT` set (crash after staging, after publish before commit, after GC mark, after unlink), a killed `buildcache serve` during upload and download, HTTP client disconnect mid-upload, interrupted download, toolchain-change miss, `run` with a read-only token, symlinked parent directories in restore/clear/inputs.
