# Next steps

Resume procedure: read `PROJECT_STATUS.md`, run `git status` and `git log --oneline -5`, compare with `git ls-remote origin main`, then run `scripts/ci.ps1 -Quick` (or `scripts/ci.sh --quick`).

Next smallest task: milestone 4 — transactional action manifests in `crates/cache-storage/src/actions.rs` (reference checks, idempotent publish, 409 conflicts, invalidation).
