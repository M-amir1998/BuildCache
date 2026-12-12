# Project status

Status labels: **planned** (not started), **implemented** (code exists), **tested** (automated tests pass locally), **verified remotely** (pushed and confirmed on GitHub).

## Environment (verified)

| Item | Value |
|---|---|
| OS | Windows 11 Pro (x86_64), native; no Linux/WSL distro available |
| Toolchain | Rust 1.95.0 stable, `x86_64-pc-windows-msvc` |
| CPU / RAM | Intel Core i5-1335U, 15.6 GB RAM (often < 2 GB free) |
| Disk | ~22.3 GiB free at start; 19.7 GiB after milestone 7 (below the 20 GiB warning threshold). Incremental compilation disabled and `target/debug/incremental` (1 GiB, project build cache) removed → 20.7 GiB free. At milestone 9: 21.6 GiB free, `target/` ≈ 1.8 GiB |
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
| 9 | Recovery and race tests | tested | (this commit) |
| 10 | Observability | planned | |
| 11 | Benchmarks | planned | |
| 12 | Jenkins and local CI parity | planned | |
| 13 | Docs and visuals (P1) | planned | |

"Verified remotely" means `git ls-remote origin main` returned the same SHA as the local commit after the push.

## Last validation

Milestone 9 working tree:

- `cargo test --workspace --locked` — 110 passed: core 27, storage 46, server 16, client 11, cli 3, run 5, crash (real server kill) 2.
- Storage crash harness: child processes stopped at all 8 fault points (staging write/sync, after publish, after row commit, before/after manifest commit, after GC mark/unlink) plus 32 concurrent uploads in flight; after reopen the store is consistent and accepts new work. GC race stress test (4 writers, 2 readers, 60 GC passes, eviction forced). Storage suite run 5 times in a row without failure.
- Real `buildcache serve` hard-killed mid-upload and mid-download, restarted on the same root: temp removed, unclean shutdown reported, acknowledged blob and manifest intact (run 3 times).
- Client disconnect mid-upload releases reservation, slot and temp file; a download cut short leaves no file; toolchain fingerprint change misses; a read-only token builds but cannot publish, no token bypasses (strict: exit 6); links and junctions in input/output/working-dir paths are refused (tested with real junctions on Windows).
- `cargo clippy --workspace --all-targets --locked -- -D warnings` clean; `cargo fmt --check` clean.

Findings fixed in this milestone: a truncated response body was classified as a non-retryable protocol error (now `unavailable`, retried); crash orphans (file published, row not committed) were invisible but never reclaimed (now removed by the reconcile that runs after an unclean shutdown); paths through linked parent directories were followed.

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

## Blockers

None. Warning: free disk is close to the 20 GiB threshold; avoid extra build trees.
