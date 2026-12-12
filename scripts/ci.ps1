# Local CI for Windows PowerShell: the same steps as scripts/ci.sh and the
# Jenkinsfile.
#
# Usage: powershell -File scripts/ci.ps1 [-Quick] [-Steps step1,step2,...]
#   (no argument)  every default step, in order
#   -Quick         toolchain parity fmt clippy unit-tests integration-tests secret-scan
#   -Steps         only these steps, in the order given
#
# Steps and environment variables are described in scripts/ci.sh (CI_LOG_DIR
# is honoured by ci.sh only). The demo step runs scripts/demo.sh with Git Bash,
# found next to git or named by BUILDCACHE_BASH; plain `bash` is not used
# because on Windows it may be the WSL launcher.
param([switch]$Quick, [string[]]$Steps)
$ErrorActionPreference = 'Stop'
Set-Location (git rev-parse --show-toplevel)
if (-not $env:CARGO_BUILD_JOBS) { $env:CARGO_BUILD_JOBS = '2' }
if (-not $env:CARGO_TERM_COLOR) { $env:CARGO_TERM_COLOR = 'never' }

$DefaultSteps = @('toolchain', 'parity', 'fmt', 'clippy', 'unit-tests', 'integration-tests',
    'release', 'secret-scan', 'audit', 'demo', 'bench-smoke')
$QuickSteps = @('toolchain', 'parity', 'fmt', 'clippy', 'unit-tests', 'integration-tests', 'secret-scan')
$Bin = 'target\release\buildcache.exe'

# Run a native command; throw if it exits non-zero.
function Invoke-Native([string]$Exe, [string[]]$Arguments) {
    & $Exe @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Exe $($Arguments -join ' ') failed with exit code $LASTEXITCODE" }
}

function Assert-Release {
    if (-not (Test-Path -LiteralPath $Bin)) { throw "missing $Bin; run the release step first" }
}

function Find-GitBash {
    if ($env:BUILDCACHE_BASH) { return $env:BUILDCACHE_BASH }
    $git = Get-Command git -ErrorAction SilentlyContinue
    if ($git) {
        $dir = Split-Path -Parent $git.Source
        for ($i = 0; $i -lt 3; $i++) {
            $candidate = Join-Path $dir 'bin\bash.exe'
            if (Test-Path -LiteralPath $candidate) { return $candidate }
            $dir = Split-Path -Parent $dir
        }
    }
    return $null
}

$StepTable = [ordered]@{
    'toolchain' = {
        Invoke-Native rustc @('--version')
        Invoke-Native cargo @('--version')
        $v = [version](((rustc --version) -split ' ')[1] -replace '-.*$', '')
        if ($v -lt [version]'1.95.0') { throw "rustc $v is older than the required 1.95" }
    }
    'parity' = {
        $bad = $false
        $known = @($StepTable.Keys)
        $used = Select-String -Path Jenkinsfile -Pattern 'scripts/ci\.sh ([a-z-]+)' -AllMatches |
            ForEach-Object { $_.Matches } | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique
        foreach ($s in $used) {
            if ($known -notcontains $s) { Write-Host "Jenkinsfile runs a step ci.ps1 does not have: $s"; $bad = $true }
        }
        $sh = Get-Content -Raw scripts/ci.sh
        foreach ($s in $known) {
            if ($sh -notmatch ('step_' + ($s -replace '-', '_') + '\(\)')) { Write-Host "scripts/ci.sh lacks the step: $s"; $bad = $true }
        }
        if ($bad) { throw 'parity check failed' }
        Write-Host "parity: the Jenkinsfile, ci.sh and ci.ps1 agree on: $($known -join ' ')"
    }
    'fmt' = { Invoke-Native cargo @('fmt', '--all', '--', '--check') }
    'clippy' = { Invoke-Native cargo @('clippy', '--workspace', '--all-targets', '--locked', '--', '-D', 'warnings') }
    'unit-tests' = {
        Invoke-Native cargo @('test', '--workspace', '--locked', '--lib', '--bins', '--', '--skip', 'crash_tests')
        Invoke-Native cargo @('test', '--workspace', '--locked', '--doc')
    }
    'integration-tests' = {
        Invoke-Native cargo @('test', '-p', 'cache-storage', '--locked', '--lib', 'crash_tests')
        Invoke-Native cargo @('test', '--workspace', '--locked', '--test', '*')
    }
    'release' = { Invoke-Native cargo @('build', '--release', '--locked', '-p', 'cache-cli', '-p', 'cache-bench') }
    'secret-scan' = { & .\scripts\secret-scan.ps1; if ($LASTEXITCODE -ne 0) { throw "secret scan exited $LASTEXITCODE" } }
    'audit' = {
        if (Get-Command cargo-deny -ErrorAction SilentlyContinue) {
            Invoke-Native cargo @('deny', 'check')
        } elseif ($env:CI_REQUIRE_AUDIT -eq '1') {
            throw 'cargo-deny is not installed and CI_REQUIRE_AUDIT=1'
        } else {
            Write-Host 'SKIPPED: cargo-deny is not installed, so the dependency audit (deny.toml) did not run'
        }
    }
    'demo' = {
        Assert-Release
        $bash = Find-GitBash
        if (-not $bash) { throw 'Git Bash not found: install Git for Windows, set BUILDCACHE_BASH, or leave out the demo step' }
        $env:BUILDCACHE_BIN = (Resolve-Path -LiteralPath $Bin).Path -replace '\\', '/'
        try { Invoke-Native $bash @('scripts/demo.sh') } finally { Remove-Item Env:BUILDCACHE_BIN }
    }
    'bench-smoke' = {
        Assert-Release
        Invoke-Native '.\target\release\buildcache-bench.exe' @('--quick', '--reps', '1', '--out', 'target\bench-smoke')
    }
    'docker' = {
        $tag = 'buildcache:ci'; $name = 'buildcache-ci-smoke'
        Invoke-Native docker @('build', '-t', $tag, '.')
        try { & docker rm -f $name *> $null } catch { }  # best effort: there may be no old container
        Invoke-Native docker @('run', '-d', '--name', $name, $tag)
        $ok = $false
        for ($i = 0; $i -lt 30 -and -not $ok; $i++) {
            & docker exec $name buildcache --server http://127.0.0.1:8080 doctor
            if ($LASTEXITCODE -eq 0) { $ok = $true } else { Start-Sleep -Seconds 1 }
        }
        & docker logs --tail 20 $name
        try { & docker rm -f $name *> $null } catch { }
        $user = (& docker image inspect -f '{{.Config.User}}' $tag)
        if (-not $ok) { throw 'the container never became healthy' }
        if ($user -ne '10001:10001') { throw "image user is '$user', expected 10001:10001" }
        Write-Host "docker: healthy, runs as $user"
    }
}

# With -File, "-Steps a,b" arrives as one string: split on commas and spaces.
if ($Steps) { $run = @($Steps | ForEach-Object { $_ -split '[, ]+' } | Where-Object { $_ }) } elseif ($Quick) { $run = $QuickSteps } else { $run = $DefaultSteps }
foreach ($s in $run) {
    if (-not $StepTable.Contains($s)) { throw "unknown step: $s (steps: $(@($StepTable.Keys) -join ' '))" }
    Write-Host "`n==> $s"
    & $StepTable[$s]
}
Write-Host "`n==> done: $($run -join ' ')"
