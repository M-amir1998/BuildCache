# CI, Jenkins and containers

BuildCache has one list of CI steps. `scripts/ci.sh` (bash) and
`scripts/ci.ps1` (Windows PowerShell) both implement it, and the
`Jenkinsfile` runs it one step per stage. A developer who runs the script
locally executes the same commands Jenkins would.

## What has actually been run

| Artifact | Status |
|---|---|
| `scripts/ci.sh` | **Run locally** in Git Bash on Windows 11: every default step passed (see PROJECT_STATUS.md for the date and commit). Never run on Linux. |
| `scripts/ci.ps1` | **Run locally** in Windows PowerShell 5.1: every default step passed. |
| `Jenkinsfile` | **Supplied.** It has not been run on, or checked by, a Jenkins controller; none was available. The `parity` step checks that every step it names exists in both scripts. |
| `Dockerfile`, `compose.yaml` | **Supplied, not built.** No Docker daemon was available. `compose.yaml` parses as YAML, and tests validate the image's two server configurations with the real loader. Building the image would also be the project's first Linux build. |
| `deny.toml` | **Supplied, not run.** cargo-deny is not installed locally. The licence list was derived from `cargo metadata` for the locked dependency tree. |

## Steps

```sh
scripts/ci.sh                  # every default step
scripts/ci.sh --quick          # no release build, audit, demo or benchmark
scripts/ci.sh fmt clippy       # selected steps, in order
powershell -File scripts/ci.ps1 [-Quick] [-Steps fmt,clippy]
```

| Step | Commands | Jenkins stage |
|---|---|---|
| `toolchain` | print `rustc`/`cargo` versions; fail below Rust 1.95 | Toolchain |
| `parity` | every step the Jenkinsfile names exists in ci.sh and ci.ps1 | CI parity |
| `fmt` | `cargo fmt --all -- --check` | Format |
| `clippy` | `cargo clippy --workspace --all-targets --locked -- -D warnings` | Lint |
| `unit-tests` | library, binary and doc tests (crash harness excluded) | Unit tests |
| `integration-tests` | fault-injection crash recovery, then every `tests/` target: hard kills of a real server, CLI, build runner, access log, shipped configs | Integration and recovery tests |
| `release` | `cargo build --release --locked -p cache-cli -p cache-bench` | Release build |
| `secret-scan` | pattern scan of the index for keys, tokens and private paths; files over 1 MiB; databases and binaries | Secret scan and audit |
| `audit` | `cargo deny check` (advisories, licences, bans, sources); skipped with a message when cargo-deny is missing, unless `CI_REQUIRE_AUDIT=1` | Secret scan and audit |
| `demo` | `scripts/demo.sh` with the release binary: cold, warm, changed input, corruption, server down | Cold/warm demo |
| `bench-smoke` | `buildcache-bench --quick --reps 1` into `target/bench-smoke` (a smoke test, not a measurement) | Benchmark smoke |
| `docker` | build the image, start it, run its healthcheck command inside, check it runs as uid 10001 (not a default step) | Container image (when `BUILD_IMAGE`) |

`CARGO_BUILD_JOBS` defaults to 2 to fit a 16 GB machine. With `CI_LOG_DIR`
set, ci.sh also writes each step's output to `<dir>/<step>.log`; Jenkins
archives those logs. On Windows, ci.ps1 runs the demo with Git Bash found
next to `git` (or named by `BUILDCACHE_BASH`), because a plain `bash` there
may be the WSL launcher.

## Jenkins

The pipeline is declarative and needs the Pipeline, Git and Credentials
Binding plugins. It times out after 60 minutes, never runs two builds of the
job at once, and keeps 30 builds.

**Agent** (label `linux`): bash, git, a C compiler (the bundled SQLite), Rust
1.95+ with rustfmt and clippy, cargo-deny (the audit stage requires it), and
Docker only when `BUILD_IMAGE` is set. The demo uses port 18080 on the agent
(`DEMO_PORT`).

**Parameters**

| Parameter | Default | Effect |
|---|---|---|
| `BUILD_IMAGE` | false | build and smoke-test the container image |
| `CACHE_URL` | empty | when set, build the example fixture through that BuildCache server |
| `CACHE_NAMESPACE` | `main` | namespace on that server |
| `CACHE_CREDENTIALS_ID` | `buildcache-ci-token` | secret-text credential holding the token |

**Artifacts.** Always: `ci-logs/` (one log per step). On success: the release
binary (fingerprinted), the benchmark smoke summary, and the demo's summary
and reports. Test results are kept as logs; `cargo test` has no stable JUnit
output.

**Credentials.** The pipeline needs none for its own build. The optional
cache-enabled stage binds the token with `withCredentials` into
`BUILDCACHE_TOKEN`. The shell step is single-quoted, so the token is never part
of a Groovy string, and the CLI reads it from the environment and never prints
it.

## Using BuildCache from your own pipeline

```groovy
stage('Build through the cache') {
    steps {
        withCredentials([string(credentialsId: 'buildcache-ci-token', variable: 'BUILDCACHE_TOKEN')]) {
            sh '''
                buildcache --server "$BUILDCACHE_URL" --namespace main \
                    run --config build/buildcache.toml
            '''
        }
    }
}
```

- Give jobs that build untrusted changes (pull requests) a **read-only**
  token. They still get hits; their publish is reported as `failed` and the
  build succeeds.
- If the server is unreachable, `run` builds locally after two 1 s connect
  attempts (`bypass`). Add `--strict` to fail the build instead.
- One namespace per trust domain: a token for `main` cannot read or write
  `release`.

## Container image

```sh
docker build -t buildcache:local .
docker run --rm buildcache:local       # loopback inside the container: reachable by nothing outside
```

The image is a two-stage build: `rust:1.95.0-slim-bookworm` compiles the
binary, then `debian:bookworm-slim` runs it. It runs as the unprivileged user
`buildcache` (uid and gid 10001), keeps its data in the volume
`/var/lib/buildcache`, stops on `SIGTERM` (the server drains in-flight
requests), and checks its health with `buildcache --server
http://127.0.0.1:8080 doctor`, which calls `/healthz` and needs no token. The
image contains no secrets.

**Networked, with token auth (compose).** `compose.yaml` runs the image with
`server.network.toml`: it listens on all container interfaces, so the server
requires tokens and refuses to start without them. Each token is a Docker
secret read from a git-ignored file, and the port is published on the host's
loopback address only:

```sh
mkdir -p deploy/docker/secrets
openssl rand -hex 32 > deploy/docker/secrets/ci.token
openssl rand -hex 32 > deploy/docker/secrets/admin.token
docker compose up -d
```

The container user must be able to read the two files (on Linux,
`chown 10001` or a suitable mode). The service also has a read-only root
filesystem, all capabilities dropped, `no-new-privileges`, and a 1 GiB memory
limit.

To expose the server beyond the host, change the published address
deliberately and put TLS in front of it: the server speaks plain HTTP.
