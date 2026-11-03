# Verification on a real machine for #1672: decide mechanically what happens when an item in the
# Recycle Bin is opened with Enter.
#
# Observation points (not relying on reading captures):
#   - WM_GETTEXT of the address ComboBox (ctrl id 1) ... whether it navigated
#   - WM_GETTEXT of the status bar (ctrl id 3) ... how many items of the listing it is showing
#   - Enumeration of the classes of top-level windows ... `#32770` (modal) / `NextFilerToast` (toast)
#
# Usage:
#   pwsh -File tools/probe_recycle_open.ps1 -Exe <path> [-Query <name>] [-Label <label>]
#   When -Query is given, it starts with `search://shell://::{645FF040-…}?q=<name>` (the route of
#   #1586. The cursor in the Recycle Bin listing cannot be moved from outside with
#   VK_HOME/VK_UP, so the results are narrowed to 1 item to remove the row-selection problem
#   altogether).
param(
    [Parameter(Mandatory = $true)][string]$Exe,
    [string]$Query = "",
    [string]$Label = "run"
)

$ErrorActionPreference = "Stop"
$BIN = "::{645FF040-5081-101B-9F08-00AA002F954E}"

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class W {
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr v);
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
    [DllImport("user32.dll")] public static extern bool EnumChildWindows(IntPtr p, EnumProc cb, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern int GetDlgCtrlID(IntPtr h);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, StringBuilder l);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool f);
    [DllImport("user32.dll")] public static extern IntPtr SetFocus(IntPtr h);
    [DllImport("user32.dll")] public static extern IntPtr GetFocus();
    [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
}
"@
[void][W]::SetProcessDpiAwarenessContext([IntPtr](-4))

function Get-Text([IntPtr]$h) {
    $sb = New-Object System.Text.StringBuilder 4096
    [void][W]::SendMessageW($h, 0x000D, [IntPtr]4096, $sb)   # WM_GETTEXT
    $sb.ToString()
}
function Get-TopLevel([int]$targetPid) {
    $list = New-Object System.Collections.ArrayList
    $cb = [W+EnumProc] {
        param($h, $l)
        $p = 0
        [void][W]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -eq $script:probePid -and [W]::IsWindowVisible($h)) {
            $c = New-Object System.Text.StringBuilder 256
            [void][W]::GetClassNameW($h, $c, 256)
            $t = New-Object System.Text.StringBuilder 4096
            [void][W]::GetWindowTextW($h, $t, 4096)
            [void]$script:acc.Add([pscustomobject]@{ H = $h; Class = $c.ToString(); Title = $t.ToString() })
        }
        return $true
    }
    $script:probePid = $targetPid
    $script:acc = $list
    [void][W]::EnumWindows($cb, [IntPtr]::Zero)
    return $list
}
# `$RequireVisible` is for the listing (id=5), because there are **invisible leftovers** from the
# single-pane days. Conversely, the address ComboBox (id=1) is invisible in breadcrumb mode but
# follows the current location, so narrowing by visibility cannot grab it and misreads it as "did
# not navigate" (both are '' and so match).
function Get-Child([IntPtr]$main, [int]$id, [bool]$RequireVisible) {
    $script:found = [IntPtr]::Zero
    $script:wantId = $id
    $script:wantVis = $RequireVisible
    $cb = [W+EnumProc] {
        param($h, $l)
        if ([W]::GetDlgCtrlID($h) -eq $script:wantId -and ((-not $script:wantVis) -or [W]::IsWindowVisible($h))) {
            $script:found = $h
            return $false
        }
        return $true
    }
    [void][W]::EnumChildWindows($main, $cb, [IntPtr]::Zero)
    return $script:found
}
# Read all the texts of the static children (Static). The body of a modal is carried here.
function Get-DialogText([IntPtr]$dlg) {
    $script:texts = New-Object System.Collections.ArrayList
    $cb = [W+EnumProc] {
        param($h, $l)
        $t = New-Object System.Text.StringBuilder 4096
        [void][W]::GetWindowTextW($h, $t, 4096)
        if ($t.Length -gt 0) { [void]$script:texts.Add($t.ToString()) }
        return $true
    }
    [void][W]::EnumChildWindows($dlg, $cb, [IntPtr]::Zero)
    return ($script:texts -join " | ")
}

# If an instance of another session exists, argv is forwarded over the single-instance IPC.
# **Do not kill someone else's; wait until it frees up** (a verification in another worktree may be
# running).
for ($i = 0; $i -lt 240; $i++) {
    $existing = @(Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.ProcessName -like 'nextfiler*' })
    if ($existing.Count -eq 0) { break }
    if ($i -eq 0) { Write-Host "  waiting for another instance (PID: $($existing.Id -join ','))" }
    Start-Sleep -Seconds 5
}
$existing = @(Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.ProcessName -like 'nextfiler*' })
if ($existing.Count -gt 0) {
    throw "nextfiler was still running and did not free up (PID: $($existing.Id -join ',')). Aborting to avoid the single-instance forwarding."
}

$argv = if ($Query) { "search://shell://$BIN`?q=$Query" } else { $BIN }
$log = Join-Path $env:TEMP "probe1672-$Label.log"
Write-Host "=== $Label ==="
Write-Host "argv: $argv"

$proc = Start-Process -FilePath $Exe -ArgumentList $argv -PassThru `
    -RedirectStandardOutput $log -RedirectStandardError "$log.err"
try {
    # Wait until the main window appears
    $main = [IntPtr]::Zero
    for ($i = 0; $i -lt 100; $i++) {
        Start-Sleep -Milliseconds 200
        $w = Get-TopLevel $proc.Id | Where-Object { $_.Class -eq 'NextFilerMainWindow' } | Select-Object -First 1
        if ($w) { $main = $w.H; break }
    }
    if ($main -eq [IntPtr]::Zero) { throw "the main window did not appear" }

    # A preceding modal (such as a failed update check) swallows commands, so check for it first
    $pre = Get-TopLevel $proc.Id | Where-Object { $_.Class -eq '#32770' }
    if ($pre) {
        foreach ($d in $pre) { Write-Host "  [preceding modal] $($d.Title): $(Get-DialogText $d.H)" }
        throw "a modal is showing before the operation. Aborting the procedure."
    }

    $addrHwnd = Get-Child $main 1 $false
    $statusHwnd = Get-Child $main 3 $false
    $listHwnd = Get-Child $main 5 $true
    if ($addrHwnd -eq [IntPtr]::Zero) { throw "the address ComboBox (ctrl id 1) was not found" }
    if ($listHwnd -eq [IntPtr]::Zero) { throw "the listing (ctrl id 5) was not found" }

    # Until the enumeration settles, wait for the status bar to stop changing (do not take the
    # count early)
    $prev = ""; $stable = 0
    for ($i = 0; $i -lt 60; $i++) {
        Start-Sleep -Milliseconds 400
        $s = Get-Text $statusHwnd
        if ($s -eq $prev -and $s -ne "") { $stable++ } else { $stable = 0; Write-Host "  t+$([math]::Round($i*0.4,1))s status='$s'" }
        $prev = $s
        if ($stable -ge 3) { break }
    }
    $addrBefore = Get-Text $addrHwnd
    $statusBefore = Get-Text $statusHwnd
    Write-Host "  before: addr='$addrBefore'  status='$statusBefore'"

    # Move the Win32 focus to the listing, then post Enter
    $selfTid = [W]::GetCurrentThreadId()
    $appTid = [W]::GetWindowThreadProcessId($main, [ref]$null)
    [void][W]::AttachThreadInput($selfTid, $appTid, $true)
    [void][W]::SetFocus($listHwnd)
    $focus = [W]::GetFocus()
    [void][W]::AttachThreadInput($selfTid, $appTid, $false)
    Write-Host "  focus moved to list: $($focus -eq $listHwnd)"

    [void][W]::PostMessageW($listHwnd, 0x0100, [IntPtr]0x0D, [IntPtr]0)   # WM_KEYDOWN VK_RETURN
    [void][W]::PostMessageW($listHwnd, 0x0101, [IntPtr]0x0D, [IntPtr]0)   # WM_KEYUP

    # The life of a toast is 3000ms. Take the window enumeration early and many times.
    $sawToast = $false; $modals = @(); $shot = ""
    for ($i = 0; $i -lt 12; $i++) {
        Start-Sleep -Milliseconds 250
        $tops = Get-TopLevel $proc.Id
        $t = @($tops | Where-Object { $_.Class -eq 'NextFilerToast' })
        if ($t.Count -gt 0) {
            $sawToast = $true
            # The text cannot be read across processes, so capture only the toast window (about 480x84).
            if (-not $shot) {
                $r = New-Object W+RECT
                if ([W]::GetWindowRect($t[0].H, [ref]$r)) {
                    $bmp = New-Object System.Drawing.Bitmap (($r.R - $r.L), ($r.B - $r.T))
                    $g = [System.Drawing.Graphics]::FromImage($bmp)
                    $hdc = $g.GetHdc()
                    [void][W]::PrintWindow($t[0].H, $hdc, 2)
                    $g.ReleaseHdc($hdc); $g.Dispose()
                    $shot = Join-Path $env:TEMP "probe1672-$Label-toast.png"
                    $bmp.Save($shot, [System.Drawing.Imaging.ImageFormat]::Png)
                    $bmp.Dispose()
                }
            }
        }
        $m = @($tops | Where-Object { $_.Class -eq '#32770' })
        if ($m.Count -gt 0) { $modals = $m }
    }
    if ($shot) { Write-Host "  toast capture: $shot" }
    Start-Sleep -Milliseconds 800
    $addrAfter = Get-Text $addrHwnd
    $statusAfter = Get-Text $statusHwnd

    Write-Host "  after : addr='$addrAfter'  status='$statusAfter'"
    Write-Host "  toast(NextFilerToast): $sawToast"
    if ($modals.Count -gt 0) {
        foreach ($d in $modals) { Write-Host "  MODAL '$($d.Title)': $(Get-DialogText $d.H)" }
    } else {
        Write-Host "  modal(#32770): none"
    }
    Write-Host "  RESULT navigated=$($addrAfter -ne $addrBefore) modal=$($modals.Count -gt 0) toast=$sawToast"
}
finally {
    if ($proc -and -not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue }
}
