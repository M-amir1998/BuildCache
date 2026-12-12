# Lightweight secret and large-file scan over the index (what would be committed).
# PowerShell port of scripts/secret-scan.sh with the same patterns and checks,
# for Windows hosts where `bash` may resolve to the WSL launcher instead of
# Git Bash. This is a pattern scan, not a replacement for a dedicated tool such
# as gitleaks. Exit code 1 means a finding that must be reviewed before
# committing; 2 means the scan itself failed.
# Usage: powershell -File scripts/secret-scan.ps1
Set-Location (git rev-parse --show-toplevel)

$status = 0
$patterns = @(
    '-----BEGIN [A-Z ]*PRIVATE KEY-----',
    'AKIA[0-9A-Z]{16}',
    'gh[pousr]_[A-Za-z0-9]{30,}',
    'github_pat_[A-Za-z0-9_]{40,}',
    'xox[baprs]-[A-Za-z0-9-]{10,}',
    'sk-[A-Za-z0-9]{32,}',
    '[Cc]:[\\/]+Users[\\/]+[A-Za-z]',
    '/home/[a-z][a-z0-9_-]+/'
)

foreach ($p in $patterns) {
    $hits = & git grep --cached -n -I -E -e $p -- ':!scripts/secret-scan.sh' ':!scripts/secret-scan.ps1'
    if ($LASTEXITCODE -eq 0) {
        Write-Output "possible secret or private path matching: $p"
        $hits | ForEach-Object { Write-Output "  $_" }
        $status = 1
    } elseif ($LASTEXITCODE -ne 1) {
        Write-Output "git grep failed (exit $LASTEXITCODE) for pattern: $p"
        exit 2
    }
}

# Files larger than 1 MiB in the index.
$files = @(& git ls-files --cached)
foreach ($f in $files) {
    if (Test-Path -LiteralPath $f -PathType Leaf) {
        $size = (Get-Item -LiteralPath $f).Length
        if ($size -gt 1048576) {
            Write-Output "large file staged/tracked: $f ($size bytes)"
            $status = 1
        }
    }
}

# Forbidden artifact types.
$bad = @($files | Where-Object { $_ -cmatch '\.(db|db-wal|db-shm|sqlite3?|pdb|exe|part)$' })
if ($bad.Count -gt 0) {
    $bad | ForEach-Object { Write-Output $_ }
    Write-Output 'binary/database artifact is tracked'
    $status = 1
}

if ($status -eq 0) {
    Write-Output 'secret-scan: no findings'
}
exit $status
