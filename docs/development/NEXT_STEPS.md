# Next steps

Resume procedure: read `PROJECT_STATUS.md`, run `git status` and `git log --oneline -5`, compare with `git ls-remote origin main`, then run `scripts/ci.ps1 -Quick` (or `scripts/ci.sh --quick`).

Next smallest task: milestone 8 — GC: TTL expiry, LRU eviction above high water, race-safe unreferenced-blob collection with grace period, dry-run, admin endpoints, scrub with quarantine, verify-on-report.
