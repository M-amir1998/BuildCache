# Next steps

Resume procedure: read `PROJECT_STATUS.md`, run `git status` and `git log --oneline -5`, compare with `git ls-remote origin main`, then run `scripts/ci.ps1 -Quick` (or `scripts/ci.sh --quick`).

Next smallest task: milestone 10 — observability: review metric names and label sets (fixed method set done, route templates only), add request/upload/download/GC/scrub log fields, document every metric in docs/observability.md with example PromQL and alert rules, optional Grafana dashboard JSON (unverified unless imported), and a test that scrapes /metrics and checks the documented families exist.
