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
| 7a | P0 follow-ups (stdout, clean_env key, docs) | tested | (this commit) |
| 8 | Quotas and safe GC | planned | |
| 9 | Recovery and race tests | planned | |
| 10 | Observability | planned | |
| 11 | Benchmarks | planned | |
| 12 | Jenkins and local CI parity | planned | |
| 13 | Docs and visuals (P1) | planned | |

"Verified remotely" means `git ls-remote origin main` returned the same SHA as the local commit after the push.

## Last validation

- `cargo build --workspace` — success (smoke build of full dependency set).
- `cargo test -p cache-core` — 27 passed (digest vectors, path policy, manifests, action keys, property tests).
- `cargo test -p cache-storage` — 25 passed (round trip, empty blob, mismatch, duplicate, isolation, quotas, reopen + lock, schema refusal, temp cleanup, orphan adoption, repair, 32-way same-digest race, 300 concurrent uploads, cancellation; action reference checks, idempotent republish, 409 conflicts, 16-way publisher race, namespace scoping, TTL with controlled clock, broken-entry invalidation, FK protection, reopen).
- `cargo test -p cache-server` — 11 passed (health/ready, blob PUT/HEAD/GET, digest and size errors, action lifecycle incl. 422/409/413, token scopes and 401/403, metrics gating, overload 503 + Retry-After, transfer deadline, graceful drain + lock release, config fail-closed, 200-request mixed concurrency).
- `cargo test -p cache-client` — 9 passed (verified upload/download, server-side corruption detected with no file written, conflicts not retried, unreachable server bounded by deadline, URL validation); `cargo test -p cache-cli` — 2 passed (put/get/digest/action exit codes 0/2/3/4); `cargo test -p cache-cli --test run` — 3 passed (real rustc builds: cold miss, isolated warm hit, changed input, changed env, failed build not cached, unavailable server bypass, strict exit 4, corrupted blob -> verified rebuild, undeclared-output manifest ignored).
- `bash scripts/demo.sh` — all 5 steps passed with self-test after each; numbers in docs/demo.md.
- Workspace total: 77 tests passed; `cargo clippy --workspace --all-targets -- -D warnings` clean.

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

## Blockers

None. Warning: free disk is close to the 20 GiB threshold; avoid extra build trees.
