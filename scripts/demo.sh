#!/usr/bin/env bash
# Cold/warm build-cache demo with the examples/fixture program.
#
#   1. cold build in workspace ws1 (miss: compile + upload)
#   2. warm build in an isolated workspace ws2 (hit: verified restore)
#   3. changed input in ws2 (miss: new key)
#   4. corrupted blob on the server (verified miss -> server re-check
#      quarantines it -> local rebuild -> republish)
#   5. warm hit again in a fresh workspace (the cache repaired itself)
#   6. server stopped (bypass -> local build)
#
# The downstream self-test runs after every step, hit or miss.
# Requires bash (Git Bash on Windows), rustc and cargo. Everything is written
# under demo-work/ (git-ignored); nothing else is modified.
set -euo pipefail
ROOT="$(git rev-parse --show-toplevel)"
WORK="${DEMO_WORK:-$ROOT/demo-work}"
PORT="${DEMO_PORT:-18080}"
URL="http://127.0.0.1:$PORT"

EXE=""
case "$(uname -s)" in MINGW* | MSYS* | CYGWIN*) EXE=".exe" ;; esac
native() { if command -v cygpath >/dev/null 2>&1; then cygpath -m "$1"; else printf '%s' "$1"; fi; }

if [ -z "${BUILDCACHE_BIN:-}" ]; then
  (cd "$ROOT" && cargo build -q -p cache-cli)
  BIN="$ROOT/target/debug/buildcache$EXE"
else
  BIN="$BUILDCACHE_BIN"
fi

# Only ever delete a directory this script created.
if [ -d "$WORK" ]; then
  if [ -f "$WORK/.buildcache-demo" ]; then rm -rf "$WORK"; else
    echo "refusing to reuse $WORK: not created by this script" >&2; exit 1
  fi
fi
mkdir -p "$WORK"
touch "$WORK/.buildcache-demo"

cat >"$WORK/server.toml" <<EOF
listen = "127.0.0.1:$PORT"
[storage]
root = "$(native "$WORK/store")"
capacity_bytes = 268435456
EOF

"$BIN" serve --config "$(native "$WORK/server.toml")" >"$WORK/server.log" 2>&1 &
SERVER_PID=$!
cleanup() { kill "$SERVER_PID" 2>/dev/null || true; }
trap cleanup EXIT
for _ in $(seq 1 100); do
  if "$BIN" --server "$URL" doctor >/dev/null 2>&1; then break; fi
  sleep 0.1
done

workspace() {
  local ws="$WORK/$1"
  mkdir -p "$ws"
  cp -r "$ROOT/examples/fixture/src" "$ROOT/examples/fixture/buildcache.toml" "$ws/"
  printf '%s' "$ws"
}

field() { sed -n "s/.*\"$2\":\(\"[^\"]*\"\|[0-9.]*\).*/\1/p" "$1" | tr -d '"'; }

: >"$WORK/reports.jsonl"
printf '%-28s %-7s %10s %10s %10s %10s %s\n' step result total_ms build_ms restore_ms down_bytes published | tee "$WORK/summary.txt"
step() {
  local name="$1" ws="$2"
  shift 2
  local report="$WORK/$name.json"
  "$BIN" --server "$URL" --json run --config "$(native "$ws/buildcache.toml")" "$@" >"$report"
  # Downstream test: always run, regardless of hit or miss.
  local test_out
  test_out="$("$ws/out/fixture$EXE" --self-test)"
  [ "$test_out" = "self-test ok" ] || { echo "self-test failed in $name" >&2; exit 1; }
  printf '{"step":"%s",%s\n' "$name" "$(tail -c +2 "$report")" >>"$WORK/reports.jsonl"
  printf '%-28s %-7s %10.1f %10.1f %10.1f %10s %s\n' "$name" "$(field "$report" result)" \
    "$(field "$report" total_ms)" "$(field "$report" build_ms)" "$(field "$report" restore_ms)" \
    "$(field "$report" downloaded_bytes)" "$(field "$report" published)" | tee -a "$WORK/summary.txt"
}

WS1="$(workspace ws1)"
WS2="$(workspace ws2)"
WS3="$(workspace ws3)"
WS4="$(workspace ws4)"

step 1-cold-ws1 "$WS1"
step 2-warm-isolated-ws2 "$WS2"
printf '\n// demo: changed input\n' >>"$WS2/src/crc.rs"
step 3-changed-input-ws2 "$WS2"

# Corrupt the cached executable on the server's disk (same length).
HASH="$("$BIN" --json digest "$(native "$WS1/out/fixture$EXE")" | sed -n 's/.*"hash":"\([0-9a-f]*\)".*/\1/p')"
BLOB="$WORK/store/cas/1/${HASH:0:2}/${HASH:2:2}/$HASH"
printf 'X' | dd of="$BLOB" bs=1 seek=4096 conv=notrunc status=none
step 4-corrupt-blob-ws3 "$WS3"
step 5-repaired-hit-ws4 "$WS4"

kill "$SERVER_PID"
wait "$SERVER_PID" 2>/dev/null || true
step 6-server-down-ws1 "$WS1"

echo
echo "reports: $WORK/reports.jsonl"
