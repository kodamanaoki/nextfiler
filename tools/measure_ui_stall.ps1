<#
.SYNOPSIS
    NextFiler の UI スレッドが応答しなくなる時間を計測する (#1198)。

.DESCRIPTION
    メインウィンドウへ `SendMessageTimeoutW(WM_NULL)` を一定間隔で投げ、返るまでの時間を測る。
    `WM_NULL` はウィンドウプロシージャが何もしないメッセージなので、往復にかかった時間は
    そのまま「UI スレッドが他の仕事で塞がっていた時間」になる。

    ネットワークドライブを表示している間、UI スレッドが周期的に 4 秒以上止まる不具合 (#1198) の
    再現・検証手順として使う。詳細は docs/dev/development/ui_thread_stall_measurement.md。

.PARAMETER Exe
    計測対象の実行ファイル。既定は target/debug/nextfiler.exe。

.PARAMETER StartPath
    起動時に開くフォルダー。ネットワークドライブを指定すると #1198 が再現する。
    対照として C:\Windows を指定すると停止が出ないことを確認できる。

.PARAMETER DurationSec
    ウィンドウが出てから計測を続ける秒数。既定 60。

.PARAMETER IntervalMs
    ping の間隔。既定 120。

.PARAMETER TimeoutMs
    1 回の ping を諦めるまでの時間。これを超えた ping は「返らなかった」として数える。既定 4000。

.PARAMETER AttachPid
    既に起動しているプロセスへ接続して計測する。指定すると起動もプロセス終了も行わない
    （起動時間は測れない）。

.PARAMETER Csv
    各サンプルを CSV へ書き出す先。

.EXAMPLE
    pwsh -NoProfile -File tools/measure_ui_stall.ps1 -StartPath L:\pic
.EXAMPLE
    pwsh -NoProfile -File tools/measure_ui_stall.ps1 -StartPath C:\Windows -DurationSec 30
#>
[CmdletBinding()]
param(
    [string]$Exe = 'target/debug/nextfiler.exe',
    [string]$StartPath,
    [int]$DurationSec = 60,
    [int]$IntervalMs = 120,
    [int]$TimeoutMs = 4000,
    [int]$AttachPid = 0,
    [string]$Csv
)

$ErrorActionPreference = 'Stop'

Add-Type -Namespace NfStall -Name Win32 -MemberDefinition @'
    [DllImport("user32.dll", SetLastError = true)]
    public static extern IntPtr SendMessageTimeout(
        IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam,
        uint fuFlags, uint uTimeout, out IntPtr lpdwResult);

    [DllImport("user32.dll")]
    public static extern bool IsWindow(IntPtr hWnd);
'@

# 「他のインスタンスがいないか」を数えるための共通処理。単一インスタンス IPC (#487) により
# 2 個目の起動は引数を先行インスタンスへ転送して即座に終了するため、計測中に他セッションの
# NextFiler が現れると「起動したのに窓が出ない」「別プロセスの窓を測る」が起きる。
function Get-NextFilerProcesses {
    @(Get-Process -Name nextfiler -ErrorAction SilentlyContinue)
}

# 指定 PID のトップレベルウィンドウを待つ。タイトルではなく PID で引くので、他セッションの
# NextFiler の窓を掴むことがない。
function Wait-MainWindow {
    param([int]$ProcessId, [int]$TimeoutSec = 30)
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSec)
    while ([DateTime]::UtcNow -lt $deadline) {
        $p = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
        if (-not $p) { return [IntPtr]::Zero }
        $p.Refresh()
        if ($p.MainWindowHandle -ne [IntPtr]::Zero) { return $p.MainWindowHandle }
        Start-Sleep -Milliseconds 50
    }
    return [IntPtr]::Zero
}

$launched = $null
$targetPid = $AttachPid
$windowMs = $null

if ($AttachPid -eq 0) {
    if (-not (Test-Path $Exe)) { throw "exe not found: $Exe (run 'cargo build' first)" }

    $existing = Get-NextFilerProcesses
    if ($existing.Count -gt 0) {
        throw ("a NextFiler instance is already running (PID: {0}). " -f ($existing.Id -join ', ') +
               'Launching another would forward its args to that instance and exit. ' +
               'Wait for it, or measure it with -AttachPid.')
    }

    # `StartPath` は自分で引用しない（PR#1204 レビュー指摘）。`Start-Process -ArgumentList` は
    # **生のコマンドライン文字列**を取り何もエスケープしないため、素で渡すと `L:\Team Share` が
    # 2 引数に割れ、素朴に引用すると `"L:\"` の末尾バックスラッシュが閉じ引用符をエスケープして
    # ドライブルートが壊れる。どちらも「指定フォルダーを開かないまま結果だけ取れる」＝誤った
    # A/B を採用しうる。`ProcessStartInfo.ArgumentList` は要素ごとに Win32 の引用規則を適用する
    # ので両方とも `CommandLineToArgvW`（Rust の `env::args`）まで無傷で届く。
    # run-nextfiler の driver.ps1 と同じ形。
    $psi = [System.Diagnostics.ProcessStartInfo]::new((Resolve-Path $Exe).ProviderPath)
    $psi.UseShellExecute = $false
    if ($StartPath) {
        $psi.ArgumentList.Add((Resolve-Path $StartPath).ProviderPath)
    }
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $launched = [System.Diagnostics.Process]::Start($psi)
    $targetPid = $launched.Id
    $hwnd = Wait-MainWindow -ProcessId $targetPid
    $sw.Stop()
    $windowMs = $sw.ElapsedMilliseconds
    if ($hwnd -eq [IntPtr]::Zero) {
        try { Stop-Process -Id $targetPid -Force } catch {}
        throw "no main window within timeout (pid=$targetPid)"
    }
} else {
    $hwnd = Wait-MainWindow -ProcessId $targetPid -TimeoutSec 5
    if ($hwnd -eq [IntPtr]::Zero) { throw "no main window for pid=$targetPid" }
}

Write-Host "pid=$targetPid hwnd=$hwnd start_path=$StartPath"
if ($null -ne $windowMs) { Write-Host "window_shown_ms=$windowMs" }

$samples = [System.Collections.Generic.List[object]]::new()
$deadline = [DateTime]::UtcNow.AddSeconds($DurationSec)
$origin = [Diagnostics.Stopwatch]::StartNew()

while ([DateTime]::UtcNow -lt $deadline) {
    if (-not [NfStall.Win32]::IsWindow($hwnd)) {
        Write-Host 'window disappeared; stopping'
        break
    }
    # 毎サンプルで他インスタンスの不在を確かめる。単一インスタンス IPC の転送が挟まると
    # 「自分が起動したのではないプロセス」を測ることになり、計測が汚染される (#1198)。
    $others = @(Get-NextFilerProcesses | Where-Object { $_.Id -ne $targetPid })

    $atMs = $origin.Elapsed.TotalMilliseconds
    $result = [IntPtr]::Zero
    $sw = [Diagnostics.Stopwatch]::StartNew()
    # fuFlags=0 (SMTO_NORMAL)。SMTO_ABORTIFHUNG を付けると「ハングしている」と判断された
    # 時点で早期に返ってしまい、**測りたいものが測れなくなる**。
    $ret = [NfStall.Win32]::SendMessageTimeout($hwnd, 0, [IntPtr]::Zero, [IntPtr]::Zero, 0, $TimeoutMs, [ref]$result)
    $sw.Stop()

    $samples.Add([pscustomobject]@{
        at_ms         = [math]::Round($atMs, 1)
        rtt_ms        = [math]::Round($sw.Elapsed.TotalMilliseconds, 1)
        responded     = ($ret -ne [IntPtr]::Zero)
        contamination = $others.Count
    })

    $sleep = $IntervalMs - $sw.ElapsedMilliseconds
    if ($sleep -gt 0) { Start-Sleep -Milliseconds $sleep }
}

if ($launched) {
    # 起動した PID だけを止める。名前で止めると並行 worktree の別セッションのアプリを落とす。
    try { Stop-Process -Id $targetPid -Force -ErrorAction SilentlyContinue } catch {}
}

if ($Csv) {
    $samples | Export-Csv -Path $Csv -NoTypeInformation -Encoding UTF8
    Write-Host "csv=$Csv"
}

$stalls = @($samples | Where-Object { -not $_.responded })
$maxRtt = if ($samples.Count) { ($samples | Measure-Object -Property rtt_ms -Maximum).Maximum } else { 0 }
$contaminated = @($samples | Where-Object { $_.contamination -gt 0 }).Count

Write-Host ''
Write-Host '--- summary ---'
Write-Host ("samples          : {0}" -f $samples.Count)
Write-Host ("worst rtt (ms)   : {0}" -f $maxRtt)
Write-Host ("stalls >= {0}ms  : {1}" -f $TimeoutMs, $stalls.Count)
if ($stalls.Count) {
    Write-Host ("stall at (s)     : {0}" -f (($stalls | ForEach-Object { [math]::Round($_.at_ms / 1000, 1) }) -join ' / '))
}
Write-Host ("contaminated     : {0}" -f $contaminated)
if ($contaminated -gt 0) {
    Write-Host 'WARNING: another NextFiler was running during measurement; results are not trustworthy.'
}
