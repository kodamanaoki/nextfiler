#Requires -Version 7
<#
.SYNOPSIS
    lib テストを 1 本ずつ別プロセスで流し、単独で落ちるテストを列挙する (#2404)。

.DESCRIPTION
    同じプロセスの他テストが先に済ませた初期化（i18n ローダーなどプロセス全体の状態）に
    依存しているテストは、全件実行では緑で、単独実行でだけ落ちる (#2401)。
    各テストを `--exact <name> --test-threads=1` の別プロセスで流して、そのようなテストを
    見つける。全件（約 9,500 本・20 並列）で 2 分弱の手動の監査で、CI では回さない。

    並列の別プロセスどうしではプロセス内のロック（実ごみ箱などの OS 共有資源を直列にする
    `static` の Mutex 等）が効かないので、互いの割り込みで落ちることがある。そこで並列で
    落ちたものだけを 1 本ずつ直列に流し直し、直列でも落ちたものを「単独で落ちる」として
    確定させる（直列で通ったものは「並列でのみ」として別に表示する）。

    確定した失敗の名前とログは OutDir へ残す（何も残らなければ OutDir は消す）。終了コードは
    確定した失敗があれば 1、無ければ 0。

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

# 1 本を別プロセスで流して 'pass' / 'fail' / 'timeout' とログを返す。並列側へは文字列で渡す
# （ForEach-Object -Parallel の runspace からは呼び出し側の関数が見えない）。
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

    $parallel = $names | ForEach-Object -Parallel {
        $run = [scriptblock]::Create($using:runOneText)
        $r = & $run $using:bin $_ $using:TimeoutSec
        [pscustomobject]@{ Name = $r.Name; Status = $r.Status }
    } -ThrottleLimit $ThrottleLimit
    $suspects = @($parallel | Where-Object { $_.Status -ne 'pass' } | Sort-Object Name)

    # 並列で落ちたものを直列で流し直して確定させる。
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
        Write-Host "parallel only (直列では通った): $($parallelOnly.Count)"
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
