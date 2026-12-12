# Next steps

Resume procedure: read `PROJECT_STATUS.md`, run `git status` and `git log --oneline -5`, compare with `git ls-remote origin main`, then run `scripts/ci.ps1 -Quick` (or `scripts/ci.sh --quick`).

Next smallest task: milestone 6 — `cache-client` (streaming verified uploads/downloads, bounded retry with jitter and deadline, temp-file downloads) and `buildcache` CLI commands (serve, put, get, action get/put, key, stats, doctor).
