# Project status

Status labels: **planned** (not started), **implemented** (code exists), **tested** (automated tests pass locally), **verified remotely** (pushed and confirmed on GitHub).

## Environment (verified)

| Item | Value |
|---|---|
| OS | Windows 11 Pro (x86_64), native; no Linux/WSL distro available |
| Toolchain | Rust 1.95.0 stable, `x86_64-pc-windows-msvc` |
| CPU / RAM | Intel Core i5-1335U, 15.6 GB RAM (often < 2 GB free) |
| Disk | ~22.3 GiB free at start; 19.7 GiB after milestone 7 (below the 20 GiB warning threshold). Incremental compilation disabled and `target/debug/incremental` (1 GiB, project build cache) removed → 20.7 GiB free; `target/` ≈ 1.4 GiB |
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
| 8 | Quotas and safe GC | tested | (this commit) |
| 9 | Recovery and race tests | planned | |
| 10 | Observability | planned | |
| 11 | Benchmarks | planned | |
| 12 | Jenkins and local CI parity | planned | |
| 13 | Docs and visuals (P1) | planned | |

"Verified remotely" means `git ls-remote origin main` returned the same SHA as the local commit after the push.

## Last validation

Milestone 8 working tree:

- `cargo test --workspace --locked` — 94 passed: core 27, storage 37, server 15, client 9, cli 3, run 3.
- New storage tests: grace period and dry run, TTL expiry releasing blobs, LRU eviction from high to low water, active reader never cut off, upload resurrecting a GC-marked blob, capacity-triggered GC for an upload (and 507 when nothing is collectable), marked rows finished after restart, scrub quarantine + action invalidation, resumable bounded scrub, same-length corruption repaired by duplicate upload, verify outcomes, reconcile limited to `cas/`.
- New server tests: admin gc/scrub/reconcile need admin scope; verify quarantines and allows republish; an 8 MiB upload refused for quota gets a 507 response (not a reset); unknown HTTP methods share one `OTHER` metrics label. Server tests run 5 times in a row without failure.
- New CLI tests: online gc/scrub/reconcile/verify; offline maintenance refused (exit 4) while the server holds the lock, then works after shutdown. The run e2e test now checks the corrupt-blob path republishes and the next run hits.
- `cargo clippy --workspace --all-targets --locked -- -D warnings` clean; `cargo fmt --check` clean.
- `bash scripts/demo.sh` — all 6 steps pass, numbers in docs/demo.md.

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

## Blockers

None. Warning: free disk is close to the 20 GiB threshold; avoid extra build trees.
