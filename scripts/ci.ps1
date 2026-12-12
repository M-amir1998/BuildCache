# Local CI for Windows PowerShell: the same gates the Jenkinsfile runs.
# Usage: powershell -File scripts/ci.ps1 [-Quick]
param([switch]$Quick)
$ErrorActionPreference = 'Stop'
Set-Location (git rev-parse --show-toplevel)
if (-not $env:CARGO_BUILD_JOBS) { $env:CARGO_BUILD_JOBS = '2' }

function Invoke-Step([string]$Name, [scriptblock]$Body) {
    Write-Host "`n==> $Name"
    & $Body
    if ($LASTEXITCODE -ne 0) { throw "step '$Name' failed with exit code $LASTEXITCODE" }
}

Invoke-Step 'toolchain' { rustc --version; cargo --version }
Invoke-Step 'format' { cargo fmt --all -- --check }
Invoke-Step 'clippy' { cargo clippy --workspace --all-targets --locked -- -D warnings }
Invoke-Step 'tests' { cargo test --workspace --locked }
if (-not $Quick) {
    Invoke-Step 'release build' { cargo build --release --locked -p cache-cli -p cache-bench }
    Invoke-Step 'benchmark smoke (not a measurement)' {
        & .\target\release\buildcache-bench --quick --reps 1 --out bench-results\ci-smoke
    }
}
Invoke-Step 'secret scan' { & .\scripts\secret-scan.ps1 }
Write-Host "`n==> done"
