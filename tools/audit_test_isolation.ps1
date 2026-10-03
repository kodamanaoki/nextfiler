#Requires -Version 7
<#
.SYNOPSIS
    lib テストを 1 本ずつ別プロセスで流し、単独で落ちるテストを列挙する (#2404)。

.DESCRIPTION
    同じプロセスの他テストが先に済ませた初期化（i18n ローダーなどプロセス全体の状態）に
    依存しているテストは、全件実行では緑で、単独実行でだけ落ちる (#2401)。
    各テストを `--exact <name> --test-threads=1` の別プロセスで流して、そのようなテストを
    見つける。全件（約 9,500 本・20 並列）で 2 分弱の手動の監査で、CI では回さない。

    失敗したテストの名前とログは OutDir へ残す。終了コードは失敗があれば 1、無ければ 0。

.PARAMETER OutDir
    ログの出力先。既定は $env:TEMP 配下の新規ディレクトリ。

.PARAMETER ThrottleLimit
    並列に流すプロセス数。既定は論理プロセッサ数。

.PARAMETER TimeoutSec
    1 本あたりの上限秒数。超えたものは kill して timeout として記録する。既定 180。

.PARAMETER Filter
    テスト名の部分一致で絞る。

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
Set-Location (Split-Path -Parent $PSScriptRoot)
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# テストバイナリのパスを得る。
$json = cargo test --lib --no-run --message-format=json 2>$null
if ($LASTEXITCODE -ne 0) { throw 'cargo test --lib --no-run が失敗した' }
$bin = $json |
    ForEach-Object { try { $_ | ConvertFrom-Json } catch { $null } } |
    Where-Object { $_ -and $_.reason -eq 'compiler-artifact' -and $_.profile.test -and $_.executable } |
    Select-Object -Last 1 -ExpandProperty executable
if (-not $bin) { throw 'lib のテストバイナリが見つからない' }

$names = & $bin --list --format terse |
    Where-Object { $_ -like '*: test' } |
    ForEach-Object { $_ -replace ': test$', '' }
if ($Filter) { $names = $names | Where-Object { $_ -like "*$Filter*" } }
$names = @($names)
Write-Host "binary: $bin"
Write-Host "tests : $($names.Count)  throttle: $ThrottleLimit  timeout: ${TimeoutSec}s"
Write-Host "logs  : $OutDir"

$results = $names | ForEach-Object -Parallel {
    $name = $_
    $psi = [System.Diagnostics.ProcessStartInfo]::new($using:bin)
    foreach ($a in @('--exact', $name, '--test-threads=1')) { $psi.ArgumentList.Add($a) }
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.UseShellExecute = $false
    $p = [System.Diagnostics.Process]::Start($psi)
    $out = $p.StandardOutput.ReadToEndAsync()
    $err = $p.StandardError.ReadToEndAsync()
    $status = 'pass'
    if (-not $p.WaitForExit($using:TimeoutSec * 1000)) {
        $p.Kill($true)
        $p.WaitForExit()
        $status = 'timeout'
    } elseif ($p.ExitCode -ne 0) {
        $status = 'fail'
    }
    if ($status -ne 'pass') {
        $safe = $name -replace '[^A-Za-z0-9_.-]', '_'
        $log = Join-Path $using:OutDir "$($status)_$safe.log"
        Set-Content -Path $log -Value ($out.Result + "`n" + $err.Result)
    }
    [pscustomobject]@{ Name = $name; Status = $status }
} -ThrottleLimit $ThrottleLimit

$bad = @($results | Where-Object { $_.Status -ne 'pass' })
Write-Host ''
Write-Host "failed: $($bad.Count) / $($names.Count)"
$bad | Sort-Object Name | ForEach-Object { Write-Host "  [$($_.Status)] $($_.Name)" }
if ($bad.Count -gt 0) { exit 1 }
exit 0
