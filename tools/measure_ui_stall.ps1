<#
.SYNOPSIS
    Measures how long the UI thread of NextFiler stops responding (#1198).

.DESCRIPTION
    Throws `SendMessageTimeoutW(WM_NULL)` at the main window at a fixed interval and measures the
    time until it returns. `WM_NULL` is a message for which the window procedure does nothing, so
    the time a round trip takes is, as it is, "the time the UI thread was blocked by other work".

    Used as the reproduction and verification procedure for the bug (#1198) in which, while a
    network drive is displayed, the UI thread periodically stops for 4 seconds or more. For
    details see docs/dev/development/ui_thread_stall_measurement.md.

.PARAMETER Exe
    The executable to measure. The default is target/debug/nextfiler.exe.

.PARAMETER StartPath
    The folder to open at startup. Specifying a network drive reproduces #1198. As a control,
    specifying C:\Windows lets you confirm that no stall appears.

.PARAMETER DurationSec
    The number of seconds to keep measuring after the window appears. The default is 60.

.PARAMETER IntervalMs
    The interval of the ping. The default is 120.

.PARAMETER TimeoutMs
    The time before giving up on one ping. A ping that exceeds it is counted as "did not return".
    The default is 4000.

.PARAMETER AttachPid
    Attaches to an already running process and measures it. When specified, it neither starts
    nor terminates the process (the startup time cannot be measured).

.PARAMETER Csv
    Where to write each sample as CSV.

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

# Common code for counting "whether there are other instances". Because of the single-instance
# IPC (#487), a second launch forwards its arguments to the earlier instance and exits at once,
# so if another NextFiler appears during the measurement, "it was launched but no window appears"
# and "the window of another process is measured" happen. The pipe name carries the Windows sign-in
# session (#3221), so a NextFiler in another Windows session receives nothing and is not counted.
function Get-NextFilerProcesses {
    $session = (Get-Process -Id $PID).SessionId
    @(Get-Process -Name nextfiler -ErrorAction SilentlyContinue |
        Where-Object { $_.SessionId -eq $session })
}

# Wait for the top-level window of the given PID. It is looked up by PID, not by title, so it never
# grabs the window of a NextFiler of another session.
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

    # Do not quote `StartPath` yourself (pointed out in the PR#1204 review). `Start-Process
    # -ArgumentList` takes a **raw command-line string** and escapes nothing, so passing it bare
    # splits `L:\Team Share` into 2 arguments, and quoting it naively makes the trailing backslash
    # of `"L:\"` escape the closing quote and breaks the drive root. In both cases "a result can
    # be obtained without the specified folder being opened" = a wrong A/B could be adopted.
    # `ProcessStartInfo.ArgumentList` applies the Win32 quoting rules per element, so both reach
    # `CommandLineToArgvW` (Rust's `env::args`) intact.
    # The same form as driver.ps1 of run-nextfiler.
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
    # Confirm the absence of other instances at every sample. If the forwarding of the
    # single-instance IPC comes in between, "a process that I did not launch" gets measured and
    # the measurement is contaminated (#1198).
    $others = @(Get-NextFilerProcesses | Where-Object { $_.Id -ne $targetPid })

    $atMs = $origin.Elapsed.TotalMilliseconds
    $result = [IntPtr]::Zero
    $sw = [Diagnostics.Stopwatch]::StartNew()
    # fuFlags=0 (SMTO_NORMAL). With SMTO_ABORTIFHUNG it returns early the moment the window is
    # judged to be "hung", and **what we want to measure can no longer be measured**.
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
    # Stop only the PID that was launched. Stopping by name would take down the app of another
    # session in a parallel worktree.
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
