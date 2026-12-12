# Next steps

Resume procedure: read `PROJECT_STATUS.md`, run `git status` and `git log --oneline -5`, compare with `git ls-remote origin main`, then run `scripts/ci.ps1 -Quick` (or `scripts/ci.sh --quick`).

Next smallest task: milestone 3 — durable CAS blob store in `crates/cache-storage` (staging temp files, streamed hashing, no-clobber publish, SQLite migrations, store lock, restart tests).
