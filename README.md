# BuildCache

[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![Rust 1.95+](https://img.shields.io/badge/rust-1.95%2B-orange)](Cargo.toml)

A single-node remote build cache written in Rust. A build step's declared
inputs are hashed into an action key; the server maps that key to an
immutable manifest of output digests and serves the outputs from
content-addressed storage. Every byte is hashed on the way in and verified
on the way out, so a damaged or missing entry costs a rebuild, never a wrong
output.

**Status: v0.1.0, the first tagged version.** Tested on Windows 11 only;
Linux, a Jenkins controller and the container image have not been run. See
[PROJECT_STATUS.md](PROJECT_STATUS.md) for what is implemented, tested and
verified.

![A build step's inputs are hashed into an action key. On a hit the action cache returns the manifest, its blobs are downloaded from the blob store, verified and moved into place. On a miss the build runs locally and its outputs and manifest are uploaded.](docs/assets/hero.svg)

## Quickstart

Requires Rust 1.95+ (`rustc`, `cargo`). Commands work in PowerShell and bash.

```sh
cargo build -p cache-cli
target/debug/buildcache serve --config configs/server.example.toml     # terminal 1
target/debug/buildcache --server http://127.0.0.1:8080 run --config examples/fixture/buildcache.toml   # terminal 2: miss, then hit
```

Run the last command twice. The first run compiles the fixture and uploads
the result (`miss`); the second restores it after verifying every digest
(`hit`). The server listens on `127.0.0.1` only. To cache your own build
step, see [docs/cli.md](docs/cli.md).

## Demo: cold, warm, broken

`bash scripts/demo.sh` drives six scenarios against a local server, and the
fixture's own test runs after every one of them. One run on the development
machine (debug build, loopback):

| Step | Result | Total ms | What happened |
|---|---|---:|---|
| Cold build | miss | 398 | compiled, outputs uploaded, manifest published |
| Warm build, fresh workspace | hit | 56 | 150 KiB downloaded, verified, moved into place |
| One input changed | miss | 424 | new key, so a rebuild |
| A stored blob corrupted on disk | miss | 465 | client rejects the download; the server re-hashes and quarantines the blob; the client rebuilds and republishes |
| Fresh workspace again | hit | 57 | the entry was repaired without an operator |
| Server stopped | bypass | 2535 | two 1 s connect attempts, then a local build |

The fixture compiles in under half a second, so the absolute saving is
small; it grows with compile time. Details in [docs/demo.md](docs/demo.md).

## Architecture

![Left, the client side: the buildcache command line computes action keys, verifies every download and drives the build in the workspace. Middle, HTTP with a bearer token, loopback by default and without TLS. Right, the server host: buildcache serve handles auth, admission limits, metrics and GC, and the store keeps CAS files and SQLite metadata. Bottom, cache-core, shared by both sides.](docs/assets/architecture.svg)

One server process owns one store directory. Blobs are files named by their
SHA-256 in a per-namespace directory; SQLite in WAL mode holds the blob,
action and namespace rows. An upload is staged, hashed, fsynced and renamed
into place before its row is committed. Quotas, GC and admission limits keep
the store inside its budget without cutting off readers. Lock order, the blob
lifecycle and the message-by-message hit and miss paths are in
[docs/architecture.md](docs/architecture.md).

## Features

"Tested" means the automated tests pass locally on Windows
(`scripts/ci.sh`).

| Feature | Status |
|---|---|
| Content-addressed blobs (SHA-256 + size), re-hashed by the server on upload | tested |
| Immutable action manifests: missing blobs refused (`422`), conflicting rewrite refused (`409`) | tested |
| Atomic publication and startup recovery: fault injection at 8 points, real server killed mid-transfer | tested |
| Namespace quotas and capacity-triggered GC that spares blobs being read and fresh uploads | tested |
| Scrub, verify-on-mismatch and quarantine; reconcile of orphan files and rows | tested |
| Bearer tokens with read, write and admin rights per namespace; a non-loopback bind without auth is refused | tested |
| Admission limits (`503` + `Retry-After`), bounded bodies and transfer deadlines | tested |
| `buildcache run`: a cache-aware build runner that restores only declared outputs | tested |
| Prometheus metrics and a JSON access log | tested; the Grafana dashboard and alert rules are supplied but not loaded |
| Reproducible benchmarks (`buildcache-bench`) | measured on one laptop |
| Local CI scripts for bash and PowerShell | run locally, every step |
| Jenkinsfile, Dockerfile, compose file, cargo-deny policy | supplied, not run |
| Linux | not verified |

## Guarantees and limitations

**Guaranteed**, and covered by tests:

- A restored file has the SHA-256 and size its manifest lists. A file that
  fails the check is never moved into the workspace.
- A blob becomes visible only after it is fully written, hashed and synced,
  and a manifest only after every blob it lists is present in its namespace.
  A stored manifest is never replaced.
- A process crash leaves the store consistent after restart: tested at 8
  injected points and by killing a real server mid-transfer. GC never
  deletes a blob that is being read or that a live manifest uses.
- If the cache is down, `run` builds locally, unless `--strict` is set.

**Not guaranteed:**

- **Correct keys.** A hit is only as correct as the declared inputs. An
  input missing from the configuration, such as an undeclared header or tool,
  can produce a wrong hit ([docs/cache-key.md](docs/cache-key.md)).
- **Honest writers.** The server cannot tell whether a writer built honestly,
  so anyone with write access can publish wrong outputs for a key. Give
  untrusted builds read-only tokens or their own namespace.
- **Power-loss durability.** Files are fsynced and SQLite commits with
  `synchronous=FULL`, but power loss has not been tested.
- **Scale and interoperability.** One node and one disk; plain HTTP without
  TLS; tokens without expiry; a first-party protocol that Bazel and REAPI
  clients do not speak.

## Benchmarks

![Fixture build: compiler alone 445 ms, cache disabled 531 ms, cold cache 504 ms, warm cache 85 ms. Bars are medians of 3 repetitions with min-max whiskers.](docs/assets/bench-build.svg)

![Concurrent 64 KiB downloads: aggregate throughput rises from 82 MiB/s with one client to 421 MiB/s with sixteen, while median latency per request rises from 0.71 ms to 2.21 ms.](docs/assets/bench-concurrency.svg)

A warm hit restores the fixture in 85 ms; the compiler alone takes 445 ms. A
miss adds about 60 ms to a plain compile, mostly to compute the key. Measured
with release builds on one laptop over loopback, 3 repetitions (medians with
min–max whiskers); results varied by up to 1.5× between invocations. Method,
every workload and the caveats: [docs/benchmarks.md](docs/benchmarks.md).

## Security and trust model

Clients are untrusted at the protocol level: the server hashes every upload
and checks every manifest's references. **Write access is the trust
boundary.** Tokens are accepted only in the `Authorization` header, stored as
SHA-256 hashes, compared in constant time and never logged. The server
refuses to bind beyond loopback without authentication and has no TLS, so
remote use needs a TLS-terminating proxy in front. Threat model and known
gaps: [docs/security.md](docs/security.md). To report a vulnerability, see
[SECURITY.md](SECURITY.md).

## CI and deployment

`scripts/ci.sh` (bash) and `scripts/ci.ps1` (PowerShell) run the steps the
Jenkinsfile delegates to: format, Clippy, unit and integration tests, a
release build, a secret scan, a dependency audit (when cargo-deny is
installed), the demo and a benchmark smoke run. A parity check keeps the
three step lists in step. The supplied container image, not yet built, runs
as a non-root user with a loopback-only default configuration.
[docs/ci.md](docs/ci.md) also covers using the cache from your own pipeline.

## Documentation

| Topic | Documents |
|---|---|
| Design | [Architecture](docs/architecture.md) · [Decision records](docs/adr/README.md) · [Cache keys](docs/cache-key.md) · [Storage and durability](docs/storage.md) |
| Use | [CLI and `run` config](docs/cli.md) · [HTTP protocol](docs/protocol.md) · [Demo](docs/demo.md) |
| Operations | [Runbook](docs/runbook.md) · [Observability](docs/observability.md) · [Security](docs/security.md) · [CI and containers](docs/ci.md) |
| Results | [Benchmarks](docs/benchmarks.md) · [Project status](PROJECT_STATUS.md) · [Changelog](CHANGELOG.md) |
| Learning | [Interview guide](docs/interview-guide.md) · [Contributing](CONTRIBUTING.md) |

## References

- [Bazel: Remote Caching](https://bazel.build/remote/caching): the action cache and CAS split this design follows.
- [Remote Execution API](https://github.com/bazelbuild/remote-apis): the standard protocol, which BuildCache does *not* implement.
- [FIPS 180-4, Secure Hash Standard](https://csrc.nist.gov/pubs/fips/180-4/upd1/final): SHA-256.
- [RFC 9110, HTTP Semantics](https://www.rfc-editor.org/rfc/rfc9110) and [RFC 6750, Bearer Token Usage](https://www.rfc-editor.org/rfc/rfc6750).
- SQLite: [Write-Ahead Logging](https://www.sqlite.org/wal.html) and [Transactions](https://www.sqlite.org/lang_transaction.html).

## License

MIT. See [LICENSE](LICENSE).
