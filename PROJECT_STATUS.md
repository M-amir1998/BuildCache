# Project status

Status labels: **planned** (not started), **implemented** (code exists), **tested** (automated tests pass locally), **verified remotely** (pushed and confirmed on GitHub).

## Environment (verified)

| Item | Value |
|---|---|
| OS | Windows 11 Pro (x86_64), native; no Linux/WSL distro available |
| Toolchain | Rust 1.95.0 stable, `x86_64-pc-windows-msvc` |
| CPU / RAM | Intel Core i5-1335U, 15.6 GB RAM (often < 2 GB free) |
| Disk | ~22.3 GiB free at start; 19.7 GiB after milestone 7 (below the 20 GiB warning threshold). Incremental compilation disabled and `target/debug/incremental` (1 GiB, project build cache) removed → 20.7 GiB free. At milestone 9: 21.6 GiB free, `target/` ≈ 1.8 GiB. At milestone 11, after the release build: 20.4 GiB free, `target/` ≈ 2.5 GiB (release 383 MiB). At milestone 12: 20.07 GiB free before the full CI runs. At milestone 13: 19.88 GiB free (below the 20 GiB warning threshold). At milestone 15: 19.64 GiB free after removing the fresh clone (its debug build took 441 MiB); 19.61 GiB after tagging, `target/` ≈ 2.5 GiB |
| Not available | WSL Linux distro, running Docker daemon, Jenkins controller, cargo-audit, cargo-deny, gitleaks |

Only Windows is verified. Linux/POSIX code paths compile in principle but are **unverified**.

## Milestones

| # | Milestone | State | Pushed commit |
|---|---|---|---|
| 1 | Bootstrap workspace | verified remotely | 2aed454 |
| 2 | Digests and canonical action keys | verified remotely | 0381751 |
| 3 | Durable CAS blob store | verified remotely | 17d0636 |
| 4 | Transactional action manifests | verified remotely | 8c8afa6 |
| 5 | Bounded HTTP API | verified remotely | 8898197 |
| 6 | Verified client and CLI | verified remotely | 3797efe |
| 7 | Cold/warm build demo (P0 gate) | verified remotely | d0302c3 |
| 7a | P0 follow-ups (stdout, clean_env key, docs) | verified remotely | 2c0cbe9 |
| 8 | Quotas and safe GC | verified remotely | 59dde92 |
| 9 | Recovery and race tests | verified remotely | 325d10d |
| 10 | Observability | verified remotely | 939bf44 |
| 10a | GC re-eviction and early-reject drain fixes | verified remotely | 8d39bdd |
| 11 | Benchmarks | verified remotely | cd61245, 259976e |
| 11a | Benchmark baseline wording, CI smoke path | verified remotely | ca5534c |
| 12 | Jenkins and local CI parity | verified remotely (local scripts run); Jenkinsfile, Docker and deny.toml supplied only | d475b12 |
| 13 | Docs and visuals (P1) | verified remotely | 63ade65 |
| 14 | External cache adapter (optional, P2) | not started: skipped, see NEXT_STEPS | |
| 15 | Release readiness | verified remotely; tag `v0.1.0` (tag object 5899149) on this commit, confirmed with `git ls-remote --tags origin` | 327692d |
| 15a | Security policy names supported versions (after the tag) | verified remotely | bff9ff4 |

"Verified remotely" means `git ls-remote origin main` returned the same SHA as the local commit after the push.

## Last validation

Milestone 15 (release readiness), on the tree that became the tagged commit; its Rust code is identical to `63ade65`. After the push, a second fresh clone of the tagged commit `327692d` was clean, passed the parity and secret-scan steps, and matched all seven graphic hashes (no build there: only documentation and the diagram script differ from `63ade65`). The tagged tree's SECURITY.md still said that no release had been published; `bff9ff4` corrects that on `main`, and the tag was not moved. The blob lifecycle SVG was checked on github.com after the push.


| Criterion | Evidence |
|---|---|
| Fresh clone builds CPU-only with the documented toolchain | `git clone` from GitHub at `63ade65` into an empty directory; `cargo build -p cache-cli` with an empty target directory succeeded in 2 min 40 s |
| README quickstart works | in that clone, the three commands exactly as written: `miss` (`published: created`), then `hit` with the same key; the restored program's self-test passed |
| Deterministic digests and action keys | `key_is_stable_and_known`, `input_order_does_not_matter_but_argv_order_does`, SHA-256 test vectors (cache-core) |
| Blob upload and download, bounded transfers | `blob_put_head_get_and_errors`, `stalled_upload_hits_transfer_deadline_and_leaves_nothing`, `large_uploads_rejected_early_get_a_status_not_a_reset`, `overload_is_rejected_with_retry_after` |
| Durable, complete publication; recovery | fault-injection crash tests at 8 points, `kill_during_upload_leaves_no_partial_blob`, `kill_during_download_keeps_acknowledged_data` |
| Manifests reference existing, authorized blobs | `action_lifecycle_over_http` (422, 409), `actions_and_references_are_namespace_scoped`, `database_refuses_to_delete_referenced_blob_rows` |
| Namespace separation by token | `token_scopes_are_enforced_per_namespace`, `read_only_token_reads_but_never_writes` |
| Cold, warm, changed and unavailable builds | `scripts/demo.sh` (run by both CI scripts: miss, hit, miss, miss, hit, bypass) and `cold_warm_change_and_failure_paths`, `unavailable_cache_falls_back_unless_strict` |
| Race-safe GC and quotas | `gc_races_with_uploads_publishes_and_reads`, `gc_collects_only_old_unreferenced_blobs`, the GC benchmark (0 rejected uploads, 0 missing blobs) |
| Tests pass | `bash scripts/ci.sh` and `scripts/ci.ps1`, every default step: 122 passed, 0 failed in each (audit skipped: cargo-deny not installed) |
| No leaked secrets | secret scan clean in the working tree and in the fresh clone |
| Measured benchmarks | docs/benchmarks.md, from `buildcache-bench --reps 3` at `cd61245` |
| Jenkins definition and local validation | Jenkinsfile stages call `scripts/ci.sh <step>`; the parity step passed in the working tree and in the clone. The Jenkinsfile itself has not run |
| Install | `cargo install --path crates/cache-cli --locked` into a scratch prefix; `buildcache --version` printed `buildcache 0.1.0`, `doctor` passed |
| Incremental history, remote verification | one commit per milestone; each push verified with `git ls-remote origin main` |

Also checked: in the clone, every graphic matched the SHA-256 recorded in docs/assets/manifest.json (`.gitattributes` keeps them LF on Windows). The README was rendered on github.com in light and dark mode and displays correctly. On the architecture page, GitHub's mermaid renderer showed "Unable to render rich display" for the blob lifecycle diagram in a headless browser, so that diagram is now a generated SVG (docs/assets/lifecycle.svg) like the others.

Milestone 13 working tree (documentation only; no Rust code changed):

- New documents: docs/architecture.md, docs/security.md, SECURITY.md, docs/runbook.md, eight ADRs under docs/adr, docs/interview-guide.md, CONTRIBUTING.md; README rewritten as the landing page.
- Every command in the interview guide's by-hand walkthrough was run against a temporary local server (digest, put, get with a byte-identical copy, key --explain, run miss then hit, action get); the server was stopped and its data removed afterwards. Factual statements in the new documents were checked against the code (for example: the access log carries no token name, tokens are read only from the `Authorization` header).
- `scripts/draw_diagrams.py` (standard library only) writes hero.svg, architecture.svg and sequence.svg; running it and `scripts/plot_bench.py` again reproduced all six SVGs byte for byte. Hashes and commands are in docs/assets/manifest.json.
- The diagrams were rendered with headless Microsoft Edge in light and in forced dark mode and inspected; all six graphics were rendered in a 358 px column to check that they scale to a phone-width layout (they do; diagram text is small there, and the alt text carries the content).
- All relative links and heading anchors in the 28 Markdown files resolve (script check). The seven external references were fetched and their titles confirmed.

Milestone 12 working tree:

- `scripts/ci.sh` (Git Bash) ran every default step: toolchain, parity, fmt, clippy, unit-tests, integration-tests, release, secret-scan, audit (skipped: cargo-deny not installed), demo (all 6 scenarios), bench-smoke. Exit 0; 122 tests passed (119 plus 3 new shipped-config tests), so splitting the suite into unit and integration steps neither lost nor duplicated a test. Its first attempt failed at `fmt` on an unformatted new test file, as it should.
- `scripts/ci.ps1` (Windows PowerShell 5.1) ran the same default steps: exit 0, 122 tests passed, demo run through Git Bash (all 6 scenarios), audit skipped with its message.
- Parity check verified negatively: with an unknown step added to the Jenkinsfile, both scripts' `parity` step failed.
- README quickstart run exactly as written, from a clean state, in Git Bash and in PowerShell: first run `miss` (compile and upload), second run `hit` (verified restore).
- New tests validate configs/server.example.toml and both container configurations with the real loader; the networked one refuses to validate without its token files and accepts them with a trailing newline.
- Not run, because the tool or service is absent: the Jenkinsfile (no controller), the Dockerfile and compose.yaml (Docker daemon stopped; compose.yaml parsed as YAML only), deny.toml (no cargo-deny; parsed as TOML only).

Milestone 11 working tree:

- `cargo test --workspace --locked` — 119 passed: the 115 below plus 4 benchmark unit tests (nearest-rank percentiles, spread, seeded payloads distinct across 1000 indices, civil date).
- `buildcache-bench --reps 3` (release, clean tree at the code commit) completed every workload with 0 errors and 0 failed trials; results in docs/benchmarks.md, docs/benchmarks/summary.{json,csv}. `scripts/plot_bench.py` regenerated the three SVGs byte-identically on a second run.
- Found while building the benchmark: the first payload generator forced the low seed bit, so indices 0 and 1 produced identical bytes (would have made two "cold" uploads duplicates); whole-store statistics contaminated the dedup figure; and the first timed build mode paid alone for cold caches. All three fixed before the measured run.
- `scripts/ci.ps1` run in full for the first time (toolchain, fmt, clippy, tests, release build, benchmark smoke, secret scan): exit 0. Its first attempt failed at the secret scan because `bash` in plain Windows PowerShell is the WSL launcher with no distribution; the step now runs `scripts/secret-scan.ps1`, a native port tested against a planted key and a planted private path (both reported, exit 1). `scripts/ci.sh` was not run end to end in this milestone; its steps were run individually from Git Bash.

Milestone 10 working tree:

- `cargo test --workspace --locked` — 115 passed (after the 10a fixes): core 28, storage 47, server 18 + access-log 1, client 11, cli 3, run 5, crash (real server kill) 2.
- New: every metric family in docs/observability.md is exported and every exported family is documented (scrape test); the JSON access log carries request_id, op, ns, status, outcome, bytes and duration_ms and contains no token or payload bytes (separate test binary with a process-wide subscriber); `ErrorCode::as_str` matches the wire form.
- deploy/prometheus/alerts.yml parsed with PyYAML (8 rules); deploy/grafana/buildcache-dashboard.json parsed as JSON (12 panels). Neither was loaded into Prometheus or Grafana; no alert delivery was tested.
- `cargo clippy --workspace --all-targets --locked -- -D warnings` clean; `cargo fmt --check` clean.

Milestone 9 findings fixed (kept for reference):
A truncated response body was classified as a non-retryable protocol error (now `unavailable`, retried); crash orphans (file published, row not committed) were invisible but never reclaimed (now removed by the reconcile that runs after an unclean shutdown); paths through linked parent directories were followed.

## Decisions made without user guidance

1. `rust-toolchain.toml` tracks `stable` and `rust-version = "1.95"` enforces the minimum, instead of pinning `1.95.0` exactly, to avoid a duplicate toolchain download on a disk-constrained machine.
2. The HTTP client is built without TLS (reqwest 0.13's default rustls backend needs aws-lc-rs, which requires CMake/NASM on MSVC). Remote TLS deployments are out of scope for P0; see roadmap.
3. Milestones are developed on local `milestone/*` branches, fast-forwarded into `main`, and only `main` is pushed.
4. Blob URLs carry both parts of the digest: `/v1/namespaces/{ns}/blobs/{hash}/{size}`.
5. A manifest that references absent blobs gets `422 missing_blobs` (with the list); a transfer deadline gets `408 timeout`.
6. Namespaces are created implicitly on the first authorized write; reads of an unknown namespace are plain misses.
7. The CAS is namespace-local (no cross-namespace dedup) to keep authorization and GC simple.
8. `buildcache run` forwards the build's stdout to stderr and uses a 1 s connect timeout with 2 attempts.
9. Dev builds have incremental compilation disabled to stay within the disk budget.
10. A namespace over its quota gets `507` without running GC: one tenant's uploads must not evict other namespaces' data.
11. LRU eviction counts bytes released by evicted entries toward the target even while those blobs are inside the grace period (they are deleted by a later pass), so a single pass never empties the cache because of fresh uploads.
12. The blob `verify` endpoint requires only read scope: the server acts on its own re-hash, so a reader cannot remove good data.
13. The server drains bodies it rejects early (bounded by size, 8 MiB for manifests and 5 s) so clients receive the status code instead of a connection reset — found because Windows reset an oversized-manifest request in an existing test.
14. Fault injection exits the process (`exit`, no destructors) instead of `abort`, to avoid Windows Error Reporting; it models a crash or kill, not power loss.
15. A full reconcile runs at startup only when the `OPEN` marker shows the previous process died with the store open, keeping normal startup bounded.
16. Benchmarks run the client with retries disabled so that rejections are counted, and report the median and min–max of per-repetition percentiles rather than pooling samples across repetitions.
17. The Windows CI script uses a PowerShell port of the secret scan instead of depending on which `bash` the PATH resolves to.
18. Every Jenkins stage runs one step of `scripts/ci.sh`, so local runs and Jenkins share one command list; a `parity` step fails when they drift.
19. The container image's default configuration listens on loopback inside the container; the networked configuration (all interfaces, token auth from Docker secrets) is opt-in through compose.yaml, which publishes on the host's loopback only.
20. The audit step skips with a visible message when cargo-deny is missing locally, and fails instead in Jenkins (`CI_REQUIRE_AUDIT=1`).
21. Diagrams are generated by a standard-library Python script, each SVG carrying its own light and dark palette on an opaque background, so they read on either page theme without a `<picture>` element.
22. The README carries only two static badges, both facts checked in the repository (MIT licence, Rust 1.95+); no build-status badge, since no Jenkins run exists.
23. Milestone 14 (an adapter for Bazel or another REAPI client) was skipped: compatibility could not be tested without such a client, and an untested adapter would only be scaffolding.
24. `v0.1.0` is tagged on the milestone 15 commit because every P0 and P1 criterion above has evidence; Jenkins, Docker, cargo-deny and Linux are reported as not run rather than counted.

## Blockers

None blocking. Unavailable here, so supplied but not executed: a Jenkins controller, a running Docker daemon, cargo-deny. Warning: free disk is below the 20 GiB threshold (19.61 GiB after milestone 15; `target/` holds ≈ 2.5 GiB of rebuildable output); avoid extra build trees. GitHub private vulnerability reporting is disabled for the repository, so SECURITY.md's fallback (an issue asking for a private channel) applies until the owner enables it.
