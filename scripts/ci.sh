#!/usr/bin/env bash
# Local CI: the steps the Jenkinsfile runs (one stage per step), without
# Jenkins. scripts/ci.ps1 runs the same steps from Windows PowerShell.
#
# Usage: scripts/ci.sh [--quick | STEP...]
#   (no argument)  every default step, in order
#   --quick        toolchain parity fmt clippy unit-tests integration-tests secret-scan
#   STEP...        only these steps, in the order given
#
# Default steps: toolchain parity fmt clippy unit-tests integration-tests
#                release secret-scan audit demo bench-smoke
# Extra step:    docker  (build the container image and smoke-test it)
#
# Environment:
#   CARGO_BUILD_JOBS   parallel jobs (default 2)
#   CI_LOG_DIR         also write each step's output to CI_LOG_DIR/<step>.log
#   CI_REQUIRE_AUDIT   1: fail the audit step when cargo-deny is missing
#   DEMO_PORT          port of the demo's temporary server (default 18080)
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
export CARGO_TERM_COLOR="${CARGO_TERM_COLOR:-never}"

DEFAULT_STEPS="toolchain parity fmt clippy unit-tests integration-tests release secret-scan audit demo bench-smoke"
QUICK_STEPS="toolchain parity fmt clippy unit-tests integration-tests secret-scan"
ALL_STEPS="$DEFAULT_STEPS docker"

EXE=""
case "$(uname -s)" in MINGW* | MSYS* | CYGWIN*) EXE=".exe" ;; esac
BIN="target/release/buildcache$EXE"

need_release() {
  [ -f "$BIN" ] || { echo "missing $BIN: run the release step first" >&2; return 1; }
}

step_toolchain() {
  rustc --version
  cargo --version
  local v major minor
  v="$(rustc --version | awk '{print $2}')"
  IFS=. read -r major minor _ <<<"$v"
  if [ "$major" -lt 1 ] || { [ "$major" -eq 1 ] && [ "$minor" -lt 95 ]; }; then
    echo "rustc $v is older than the required 1.95" >&2
    return 1
  fi
}

# Every step the Jenkinsfile runs exists here and in scripts/ci.ps1.
step_parity() {
  local s bad=0
  for s in $(grep -oE 'scripts/ci\.sh [a-z-]+' Jenkinsfile | awk '{print $2}' | sort -u); do
    case " $ALL_STEPS " in
      *" $s "*) ;;
      *) echo "Jenkinsfile runs a step ci.sh does not have: $s" >&2; bad=1 ;;
    esac
  done
  for s in $ALL_STEPS; do
    grep -q "'$s' *=" scripts/ci.ps1 || { echo "scripts/ci.ps1 lacks the step: $s" >&2; bad=1; }
  done
  [ "$bad" -eq 0 ] && echo "parity: the Jenkinsfile, ci.sh and ci.ps1 agree on: $ALL_STEPS"
  return "$bad"
}

step_fmt() { cargo fmt --all -- --check; }

step_clippy() { cargo clippy --workspace --all-targets --locked -- -D warnings; }

# Library, binary and doc tests. The crash-recovery harness runs in the
# integration step.
step_unit_tests() {
  cargo test --workspace --locked --lib --bins -- --skip crash_tests
  cargo test --workspace --locked --doc
}

# Fault-injection crash recovery (child processes killed at every fault
# point), then every tests/ target: hard kills of a real server, the CLI, the
# build runner and the access log.
step_integration_tests() {
  cargo test -p cache-storage --locked --lib crash_tests
  cargo test --workspace --locked --test '*'
}

step_release() { cargo build --release --locked -p cache-cli -p cache-bench; }

step_secret_scan() { bash scripts/secret-scan.sh; }

step_audit() {
  if cargo deny --version >/dev/null 2>&1; then
    cargo deny check
  elif [ "${CI_REQUIRE_AUDIT:-0}" = "1" ]; then
    echo "cargo-deny is not installed and CI_REQUIRE_AUDIT=1" >&2
    return 1
  else
    echo "SKIPPED: cargo-deny is not installed, so the dependency audit (deny.toml) did not run"
  fi
}

step_demo() {
  need_release
  BUILDCACHE_BIN="$PWD/$BIN" bash scripts/demo.sh
}

# A smoke test of the benchmark harness: its numbers are not measurements.
step_bench_smoke() {
  need_release
  "target/release/buildcache-bench$EXE" --quick --reps 1 --out target/bench-smoke
}

# Build the image, start it with its default (loopback-only) configuration,
# and run the image's own healthcheck command inside it.
step_docker() {
  local tag="buildcache:ci" name="buildcache-ci-smoke" ok=0 user
  docker build -t "$tag" .
  docker rm -f "$name" >/dev/null 2>&1 || true
  docker run -d --name "$name" "$tag" >/dev/null
  for _ in $(seq 1 30); do
    if docker exec "$name" buildcache --server http://127.0.0.1:8080 doctor; then ok=1; break; fi
    sleep 1
  done
  docker logs "$name" 2>&1 | tail -n 20
  docker rm -f "$name" >/dev/null
  user="$(docker image inspect -f '{{.Config.User}}' "$tag")"
  [ "$ok" -eq 1 ] || { echo "the container never became healthy" >&2; return 1; }
  [ "$user" = "10001:10001" ] || { echo "image user is '$user', expected 10001:10001" >&2; return 1; }
  echo "docker: healthy, runs as $user"
}

run_step() {
  local s="$1"
  case " $ALL_STEPS " in
    *" $s "*) ;;
    *) echo "unknown step: $s (steps: $ALL_STEPS)" >&2; exit 2 ;;
  esac
  printf '\n==> %s\n' "$s"
  local fn="step_${s//-/_}"
  if [ -n "${CI_LOG_DIR:-}" ]; then
    mkdir -p "$CI_LOG_DIR"
    "$fn" 2>&1 | tee "$CI_LOG_DIR/$s.log"
  else
    "$fn"
  fi
}

if [ $# -eq 0 ]; then
  steps="$DEFAULT_STEPS"
elif [ "$1" = "--quick" ]; then
  steps="$QUICK_STEPS"
else
  steps="$*"
fi
for s in $steps; do run_step "$s"; done
printf '\n==> done: %s\n' "$steps"
