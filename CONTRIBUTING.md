# Contributing

## Setup

Rust 1.95 or newer (`rustup` reads `rust-toolchain.toml`) and a C compiler
for the bundled SQLite. Git Bash is needed on Windows for the shell scripts.
Builds use two jobs by default (`.cargo/config.toml`) to fit a 16 GB machine.

## Before you open a pull request

```sh
scripts/ci.sh --quick          # or: powershell -File scripts/ci.ps1 -Quick
scripts/ci.sh                  # the full set: release build, demo, benchmark smoke
```

These are the same steps the Jenkinsfile runs ([docs/ci.md](docs/ci.md)).
Formatting (`cargo fmt`), Clippy with warnings as errors, and all tests must
pass. The secret scan must report no findings.

- **Tests with changes.** A bug fix comes with a test that fails without it.
  Storage changes that affect crash consistency need a case in
  `crates/cache-storage/src/crash_tests.rs`.
- **No secrets or private data.** No tokens, credentials, personal paths,
  databases, build outputs or raw benchmark results in commits. Raw results
  belong in the git-ignored `bench-results/`.
- **Docs follow behaviour.** Update the relevant document in `docs/` with
  the change. When something is supplied but not executed (a Jenkins stage, a
  container change), say so. A new metric needs a row in
  `docs/observability.md`; a test enforces it.
- **Numbers are measured.** Benchmark figures and plots come from
  `buildcache-bench` output and `scripts/plot_bench.py`, never by hand.

## Commits

Small, focused commits with conventional prefixes (`feat`, `fix`, `perf`,
`test`, `docs`, `ci`, `chore`) and a body that explains why. Do not rewrite
history on `main`.

## Design changes

Changes to the protocol, the storage format or the trust model need an
architecture decision record in [docs/adr](docs/adr). A storage format change
needs a migration in `crates/cache-storage/src/db.rs`.

## Reporting security issues

See [SECURITY.md](SECURITY.md). Please do not open public issues for
vulnerabilities.
