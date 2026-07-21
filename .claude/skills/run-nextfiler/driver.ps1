#requires -Version 7
<#
.SYNOPSIS
  Launch NextFiler (a Win32-native GUI file manager), capture its window as a PNG via
  PrintWindow, and print an inventory of its child controls. This is the programmatic
  handle a headless agent uses to see the running app.

.DESCRIPTION
  ONE-SHOT BY DESIGN. The entire launch -> wait-for-window -> settle -> capture -> kill
  lifecycle runs inside a single PowerShell process. In this environment child processes
  are reaped when the shell that spawned them exits, so a NextFiler launched in one tool
  call is already dead by the next call. Never split launch and capture across calls.

  Screen capture (CopyFromScreen / BitBlt) returns an all-black image here (sandboxed
  desktop isolation + HDR/capture protection), and BitBlt(CAPTUREBLT) additionally
  poisons the window so later PrintWindow calls also go black. This driver uses ONLY
  PrintWindow(hwnd, hdc, PW_RENDERFULLCONTENT=2), which works even when the window is
  covered or off-screen.

  The measuring PowerShell is made DPI-aware first (SetProcessDpiAwarenessContext(-4)),
  otherwise GetWindowRect returns virtualized coordinates on a >96dpi monitor.

  NextFiler enforces single-instance via a machine-global named pipe (\\.\pipe\nextfiler-<user>).
  If ANY nextfiler.exe is already running for this user, a new launch forwards its command
  to that instance and exits without showing a window. The driver detects pre-existing
  instances up front and aborts with guidance rather than silently capturing nothing, and
  it only ever kills the PID it started (never another session's app).

.PARAMETER Exe
  Path to nextfiler.exe. Default: target/debug/nextfiler.exe (relative to the current dir).

.PARAMETER Out
  Path to write the PNG screenshot. Default: nextfiler-shot.png in the system temp dir.

.PARAMETER StartPath
  Optional folder to open on launch. Passed as argv; the app opens it (single-instance
  ShowFolders). Must be an existing directory.

.PARAMETER WaitMs
  Milliseconds to wait after the window appears before capturing (settle time). Default 3500.

.PARAMETER KeepOpen
  Leave the app running after capture instead of killing it. Prints the PID so a later
  call can stop it. Off by default (the driver kills the PID it started).

.PARAMETER Wait
  If another NextFiler instance is already running, poll until it exits and then launch,
  instead of aborting immediately. Used to serialize concurrent verification across sessions
  without killing anyone. Never kills another instance. Times out per -WaitTimeoutSec.

.PARAMETER WaitTimeoutSec
  Maximum seconds to wait when -Wait is set. Default 300.

.EXAMPLE
  pwsh -File .claude/skills/run-nextfiler/driver.ps1 -Out shot.png

.EXAMPLE
  pwsh -File .claude/skills/run-nextfiler/driver.ps1 -StartPath C:\Windows -Out win.png
#>
param(
  [string]$Exe = "target/debug/nextfiler.exe",
  [string]$Out = (Join-Path $env:TEMP "nextfiler-shot.png"),
  [string]$StartPath,
  [int]$WaitMs = 3500,
  [switch]$KeepOpen,
  [switch]$Wait,
  [int]$WaitTimeoutSec = 300
)
$ErrorActionPreference = "Stop"

if (-not (Test-Path $Exe)) {
  throw "exe not found: $Exe  (build it first: cargo build)"
}
# .ProviderPath, not .Path -- see the launch block below: a PSDrive-qualified path is not
# resolvable by ProcessStartInfo, which is what consumes this.
$exeFull = (Resolve-Path $Exe).ProviderPath

# --- single-instance guard -------------------------------------------------
# The pipe name is keyed only by USERNAME, so ANY running nextfiler.exe for this user
# will swallow our launch. Never kill another instance (it may be another session's
# verification): with -Wait, poll until it exits; otherwise abort with guidance so the
# agent can ask the user whether to wait or stop it.
function Get-NfInstances {
  @(Get-CimInstance Win32_Process -Filter "Name='nextfiler.exe'" |
    Select-Object ProcessId, ExecutablePath)
}
$existing = Get-NfInstances
if ($existing.Count -gt 0) {
  $lines = ($existing | ForEach-Object { "  pid=$($_.ProcessId) $($_.ExecutablePath)" }) -join "`n"
  if ($Wait) {
    Write-Output "waiting for $($existing.Count) existing NextFiler instance(s) to exit (timeout ${WaitTimeoutSec}s)...`n$lines"
    $waitDeadline = [DateTime]::UtcNow.AddSeconds($WaitTimeoutSec)
    while ($existing.Count -gt 0 -and [DateTime]::UtcNow -lt $waitDeadline) {
      Start-Sleep -Seconds 2
      $existing = Get-NfInstances
    }
    if ($existing.Count -gt 0) {
      $lines = ($existing | ForEach-Object { "  pid=$($_.ProcessId) $($_.ExecutablePath)" }) -join "`n"
      throw "timed out after ${WaitTimeoutSec}s waiting for other NextFiler instance(s) to exit:`n$lines"
    }
    Write-Output "other instance(s) exited; proceeding."
  } else {
    throw ("a NextFiler instance is already running for this user; single-instance IPC would" +
      " forward this launch and exit without a window.`nRunning:`n$lines`n" +
      "Another session may be verifying. Ask the user whether to WAIT for it to exit (re-run" +
      " with -Wait) or STOP that instance (Stop-Process -Id <pid>). Never kill another" +
      " session's app without the user's explicit OK.")
  }
}

# --- native helpers (P/Invoke) ---------------------------------------------
# Force System.Drawing to load so Add-Type can reference the loaded assemblies.
$null = New-Object System.Drawing.Bitmap 1, 1
$refs = @([System.Drawing.Bitmap].Assembly.Location) + (
  [System.Drawing.Bitmap].Assembly.GetReferencedAssemblies() | ForEach-Object {
    try { [System.Reflection.Assembly]::Load($_).Location } catch {}
  } | Where-Object { $_ }
)

# NOTE (pwsh Add-Type quirks): keep C# comments in English; do NOT use System.Collections
# generics (List<> is type-forwarded and not referenced here) — use StringBuilder instead;
# [DllImport] is valid only on methods, never on a delegate declaration.
Add-Type -ReferencedAssemblies $refs -TypeDefinition @'
using System;
using System.Text;
using System.Runtime.InteropServices;
using System.Drawing;
using System.Drawing.Imaging;

public static class NfDriver {
  [DllImport("user32.dll")] static extern IntPtr SetProcessDpiAwarenessContext(IntPtr v);
  [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
  [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] static extern int GetDlgCtrlID(IntPtr h);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr h, EnumProc p, IntPtr l);

  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L,T,R,B; }

  // PER_MONITOR_AWARE_V2 — call before any GetWindowRect so coordinates are not virtualized.
  public static void Dpi() { SetProcessDpiAwarenessContext((IntPtr)(-4)); }

  // Capture via PrintWindow with PW_RENDERFULLCONTENT (2). Never BitBlt (goes black + poisons window).
  public static bool Capture(IntPtr hwnd, string path) {
    RECT r; if (!GetWindowRect(hwnd, out r)) return false;
    int w = r.R - r.L, h = r.B - r.T;
    if (w <= 0 || h <= 0) return false;
    using (var bmp = new Bitmap(w, h))
    using (var g = Graphics.FromImage(bmp)) {
      IntPtr hdc = g.GetHdc();
      bool ok = PrintWindow(hwnd, hdc, 2);
      g.ReleaseHdc(hdc);
      bmp.Save(path, ImageFormat.Png);
      return ok;
    }
  }

  // Child inventory. Tree/list are the custom class NextFilerItemListView (id 4=tree, 5=list) —
  // SysListView32/SysTreeView32 filters would match nothing.
  static StringBuilder _rows;
  public static string Inspect(IntPtr root) {
    _rows = new StringBuilder();
    EnumChildWindows(root, (h,l) => {
      var sb = new StringBuilder(128); GetClassNameW(h, sb, 128);
      RECT r; GetWindowRect(h, out r);
      _rows.AppendLine(string.Format("id={0,-5} cls={1,-24} vis={2} rect=({3},{4})-({5},{6})",
        GetDlgCtrlID(h), sb.ToString(), IsWindowVisible(h)?1:0, r.L, r.T, r.R, r.B));
      return true;
    }, IntPtr.Zero);
    return _rows.ToString();
  }
}
'@

[NfDriver]::Dpi()

# --- launch ----------------------------------------------------------------
# Let .NET build the command line; never hand-quote StartPath. Start-Process -ArgumentList
# takes a RAW command-line string and escapes nothing, so both naive forms are wrong:
# passing the path bare splits "C:\Program Files" into two argv entries, while wrapping it
# in quotes makes a trailing backslash escape the closing quote ("W:\" -> argv W:" -- the
# drive-root bug). ProcessStartInfo.ArgumentList applies the full Win32 quoting rules per
# element, so spaces and trailing backslashes both survive CommandLineToArgvW on the Rust
# side.
#
# Use .ProviderPath, never .Path, in all three places a path reaches .NET here -- the exe
# (resolved way above), the working directory, and the argument. .Path is PSDrive-qualified,
# so under a custom drive it reads "NfT:\System32", which neither .NET nor the app can
# resolve; Process.Start throws outright on such a FileName or WorkingDirectory.
#
# ArgumentList requires UseShellExecute=false, which has two further consequences:
#   - WorkingDirectory no longer defaults to the shell's location, so it is set explicitly to
#     match what Start-Process used to do.
#   - The app inherits our stdout/stderr, so its log lines interleave with this script's own
#     output. That is deliberate: it is what makes a startup panic visible to the caller.
#     Do NOT "fix" it with RedirectStandardOutput unless you also drain the pipe -- measured:
#     the app stalls after ~4KB of log output once nobody is reading the other end.
$psi = [System.Diagnostics.ProcessStartInfo]::new($exeFull)
$psi.UseShellExecute = $false
$psi.WorkingDirectory = (Get-Location -PSProvider FileSystem).ProviderPath
if ($StartPath) {
  if (-not (Test-Path $StartPath -PathType Container)) { throw "StartPath is not a directory: $StartPath" }
  # -PathType Container is true for non-filesystem containers too (registry keys and the
  # like), so check the provider before handing the path to the app.
  $startResolved = Resolve-Path $StartPath
  if ($startResolved.Provider.Name -ne "FileSystem") {
    throw "StartPath is not a filesystem directory: $StartPath (provider: $($startResolved.Provider.Name))"
  }
  $psi.ArgumentList.Add($startResolved.ProviderPath)
}
$p = [System.Diagnostics.Process]::Start($psi)
Write-Output "launched pid=$($p.Id) exe=$exeFull"

try {
  # --- wait for the main window --------------------------------------------
  $hwnd = [IntPtr]::Zero
  $deadline = [DateTime]::UtcNow.AddSeconds(20)
  while ([DateTime]::UtcNow -lt $deadline) {
    Start-Sleep -Milliseconds 200
    $p.Refresh()
    if ($p.HasExited) {
      throw "process exited before showing a window (exit=$($p.ExitCode)); likely single-instance forward or a startup panic — check the log."
    }
    if ($p.MainWindowHandle -ne [IntPtr]::Zero) { $hwnd = $p.MainWindowHandle; break }
  }
  if ($hwnd -eq [IntPtr]::Zero) { throw "no main window within timeout" }
  Write-Output "hwnd=$hwnd title=$($p.MainWindowTitle)"

  Start-Sleep -Milliseconds $WaitMs

  # --- capture + inspect ---------------------------------------------------
  $ok = [NfDriver]::Capture($hwnd, $Out)
  Write-Output "printwindow_ok=$ok screenshot=$Out"
  Write-Output "--- child controls ---"
  Write-Output ([NfDriver]::Inspect($hwnd))
}
finally {
  # Always stop the PID we started — even if window-wait/capture/inspect threw — so we never
  # orphan an instance that would then block every later run via the single-instance guard.
  # -KeepOpen is the only opt-out (the caller explicitly asked to leave it running).
  if ($KeepOpen) {
    Write-Output "left running pid=$($p.Id) (stop later: Stop-Process -Id $($p.Id))"
  } else {
    Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
    Write-Output "stopped pid=$($p.Id)"
  }
}