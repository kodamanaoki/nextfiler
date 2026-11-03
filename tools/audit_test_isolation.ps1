#Requires -Version 7
<#
.SYNOPSIS
    Runs the lib tests one at a time, each in its own process, and lists the tests that fail when
    run alone (#2404).

.DESCRIPTION
    A test that depends on initialization that another test in the same process finished first
    (state of the whole process, such as the i18n loader) is green in a full run and fails only
    when run alone (#2401). This script runs each test in a separate process with
    `--exact <name> --test-threads=1` and finds such tests. It is a manual audit that takes just
    under 2 minutes for all tests (about 9,500, 20 in parallel), and is not run in CI.

    Between parallel separate processes, in-process locks (such as a `static` Mutex that
    serializes an OS-shared resource like the real Recycle Bin) do not work, so tests can fail by
    interrupting each other. So only the tests that failed in parallel are re-run one at a time
    in series, and those that fail in series as well are confirmed as "failed alone" (those that
    pass in series are shown separately as "parallel only").

    The names and logs of the confirmed failures are kept in OutDir (if nothing is left, OutDir is
    removed). The exit code is 1 if there is a confirmed failure, otherwise 0.

.PARAMETER OutDir
    Where to write the logs. The default is a new directory under $env:TEMP.

.PARAMETER ThrottleLimit
    The number of processes to run in parallel. The default is the number of logical processors.

.PARAMETER TimeoutSec
    The upper limit in seconds per test. One that exceeds it is killed and recorded as a timeout.
    The default is 180.

.PARAMETER Filter
    Narrows by a substring match of the test name.

.EXAMPLE
    pwsh -NoProfile -File tools/audit_test_isolation.ps1
.EXAMPLE
    pwsh -NoProfile -File tools/audit_test_isolation.ps1 -Filter user_command -ThrottleLimit 4
#>
param(
    [string]$OutDir = (Join-Path $env:TEMP ("nf_isolation_" + (Get-Date -Format 'yyyyMMdd_HHmmss'))),
    [int]$ThrottleLimit = [Environment]::ProcessorCount,
    [int]$TimeoutSec = 180,
    [string]$Filter = ''
)

$ErrorActionPreference = 'Stop'

# Runs one test in a separate process and returns 'pass' / 'fail' / 'timeout' and the log. It is
# handed to the parallel side as a string (the caller's functions are not visible from the
# runspace of ForEach-Object -Parallel).
$runOneText = {
    param($bin, $name, $timeoutSec)
    $psi = [System.Diagnostics.ProcessStartInfo]::new($bin)
    foreach ($a in @('--exact', $name, '--test-threads=1')) { $psi.ArgumentList.Add($a) }
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.UseShellExecute = $false
    $p = [System.Diagnostics.Process]::Start($psi)
    $out = $p.StandardOutput.ReadToEndAsync()
    $err = $p.StandardError.ReadToEndAsync()
    $status = 'pass'
    if (-not $p.WaitForExit($timeoutSec * 1000)) {
        $p.Kill($true)
        $p.WaitForExit()
        $status = 'timeout'
    } elseif ($p.ExitCode -ne 0) {
        $status = 'fail'
    }
    [pscustomobject]@{ Name = $name; Status = $status; Log = ($out.Result + "`n" + $err.Result) }
}.ToString()
$runOne = [scriptblock]::Create($runOneText)

Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

    # Get the path of the test binary.
    $json = cargo test --lib --no-run --message-format=json 2>$null
    if ($LASTEXITCODE -ne 0) { throw 'cargo test --lib --no-run failed' }
    $bin = $json |
        ForEach-Object { try { $_ | ConvertFrom-Json } catch { $null } } |
        Where-Object { $_ -and $_.reason -eq 'compiler-artifact' -and $_.profile.test -and $_.executable } |
        Select-Object -Last 1 -ExpandProperty executable
    if (-not $bin) { throw 'the test binary of the lib was not found' }

    $names = & $bin --list --format terse |
        Where-Object { $_ -like '*: test' } |
        ForEach-Object { $_ -replace ': test$', '' }
    if ($Filter) { $names = $names | Where-Object { $_ -like "*$Filter*" } }
    $names = @($names)
    Write-Host "binary: $bin"
    Write-Host "tests : $($names.Count)  throttle: $ThrottleLimit  timeout: ${TimeoutSec}s"
    Write-Host "logs  : $OutDir"

    $parallel = $names | ForEach-Object -Parallel {
        $run = [scriptblock]::Create($using:runOneText)
        $r = & $run $using:bin $_ $using:TimeoutSec
        [pscustomobject]@{ Name = $r.Name; Status = $r.Status }
    } -ThrottleLimit $ThrottleLimit
    $suspects = @($parallel | Where-Object { $_.Status -ne 'pass' } | Sort-Object Name)

    # Re-run those that failed in parallel in series to confirm them.
    $confirmed = @()
    $parallelOnly = @()
    foreach ($s in $suspects) {
        $r = & $runOne $bin $s.Name $TimeoutSec
        if ($r.Status -eq 'pass') {
            $parallelOnly += $s
            continue
        }
        $confirmed += $r
        $safe = $r.Name -replace '[^A-Za-z0-9_.-]', '_'
        Set-Content -Path (Join-Path $OutDir "$($r.Status)_$safe.log") -Value $r.Log
    }

    Write-Host ''
    if ($parallelOnly.Count -gt 0) {
        Write-Host "parallel only (passed in series): $($parallelOnly.Count)"
        $parallelOnly | ForEach-Object { Write-Host "  [$($_.Status)] $($_.Name)" }
    }
    Write-Host "failed alone: $($confirmed.Count) / $($names.Count)"
    $confirmed | ForEach-Object { Write-Host "  [$($_.Status)] $($_.Name)" }
    if (-not (Get-ChildItem -LiteralPath $OutDir -Force | Select-Object -First 1)) {
        Remove-Item -LiteralPath $OutDir
    }
    $code = if ($confirmed.Count -gt 0) { 1 } else { 0 }
} finally {
    Pop-Location
}
exit $code
