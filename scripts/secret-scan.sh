#!/usr/bin/env bash
# Lightweight secret and large-file scan over tracked + staged files.
# This is a pattern scan, not a replacement for a dedicated tool such as gitleaks.
# Exit code 1 means a finding that must be reviewed before committing.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

status=0
patterns=(
  '-----BEGIN [A-Z ]*PRIVATE KEY-----'
  'AKIA[0-9A-Z]{16}'
  'gh[pousr]_[A-Za-z0-9]{30,}'
  'github_pat_[A-Za-z0-9_]{40,}'
  'xox[baprs]-[A-Za-z0-9-]{10,}'
  'sk-[A-Za-z0-9]{32,}'
  '[Cc]:[\\/]+Users[\\/]+[A-Za-z]'
  '/home/[a-z][a-z0-9_-]+/'
)

for p in "${patterns[@]}"; do
  # --cached scans the index (what would be committed); exclude this script itself.
  if git grep --cached -n -I -E -e "$p" -- ':!scripts/secret-scan.sh' ':!scripts/secret-scan.ps1' >/tmp/buildcache-scan.$$ 2>/dev/null; then
    echo "possible secret or private path matching: $p"
    sed 's/^/  /' /tmp/buildcache-scan.$$
    status=1
  fi
done
rm -f /tmp/buildcache-scan.$$

# Files larger than 1 MiB in the index.
while IFS= read -r f; do
  [ -f "$f" ] || continue
  size=$(wc -c <"$f")
  if [ "$size" -gt 1048576 ]; then
    echo "large file staged/tracked: $f ($size bytes)"
    status=1
  fi
done < <(git ls-files --cached)

# Forbidden artifact types.
if git ls-files --cached | grep -E '\.(db|db-wal|db-shm|sqlite3?|pdb|exe|part)$'; then
  echo "binary/database artifact is tracked"
  status=1
fi

if [ "$status" -eq 0 ]; then
  echo "secret-scan: no findings"
fi
exit "$status"
