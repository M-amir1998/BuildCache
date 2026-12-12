#!/usr/bin/env bash
# Local CI: the same gates the Jenkinsfile runs, without Jenkins.
# Usage: scripts/ci.sh [--quick]
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
export CARGO_TERM_COLOR="${CARGO_TERM_COLOR:-never}"

step() { printf '\n==> %s\n' "$*"; }

step "toolchain"
rustc --version
cargo --version

step "format"
cargo fmt --all -- --check

step "clippy"
cargo clippy --workspace --all-targets --locked -- -D warnings

step "tests"
cargo test --workspace --locked

if [ "${1:-}" != "--quick" ]; then
  step "release build"
  cargo build --release --locked -p cache-cli
fi

step "secret scan"
bash scripts/secret-scan.sh

step "done"
