# Verification on a real machine for #1785: run "Restore" from a row of the Recycle Bin view, and
# decide mechanically that an item whose name is not valid UTF-16 returns to its original location.
#
# Why measure on a real machine: the spelling of the path handed to the matching **differs at the
# entrance**. The Undo has the raw UTF-16 captured at deletion, but the row of the view is built by
# `ShellFileSystem` with `String::from_utf16_lossy`, so it has collapsed into `U+FFFD` (#1789).
# If unit and live tests look only at the captured-path side, they stay green even when the main
# route on a real machine is not fixed.
#
# Observation points (not relying on reading captures):
#   - Whether the original file was restored ... `Test-Path` (this is the point)
#   - WM_GETTEXT of the status bar (ctrl id 3) ... whether the target is narrowed to 1 item
#   - Enumeration of the classes of top-level windows ... `#32770` (modal) / `NextFilerToast`
#     (failure toast)
#
# "Restore" has no default key, so `[keybindings]` in `target/debug/config.toml` temporarily
# assigns it to `F9` (**menu ids are numbered automatically in declaration order, so do not write
# a number into `WM_COMMAND`**, #1158/#1440). The original config is set aside and always put back.
#
# Usage:
#   pwsh -File tools/probe_recycle_restore_surrogate.ps1 -Exe target/debug/nextfiler.exe
#
# Measurement for #1785 (on this development machine):
#   fixed version + lone surrogate name ... restored=True (status bar 1 item -> 0 items; neither modal nor toast)
#   fixed version + `-AsciiControl`     ... restored=True (no regression for ordinary names)
#   control build (before the fix)      ... restored=False + modal
#                                          (the Japanese error "some items could not be restored from
#                                          the Recycle Bin (1 item)")
param(
    [Parameter(Mandatory = $true)][string]$Exe,
    # An escape hatch to check the binding mechanism itself (e.g. new-folder shows a dialog).
    [string]$BindCommand = "restore",
    # Control: take the same steps with an ordinary name (ASCII only). If this succeeds and only
    # the lone-surrogate side fails, the cause is in #1785. If both fail, the cause is somewhere
    # else on this route.
    [switch]$AsciiControl
)

$ErrorActionPreference = "Stop"
$BIN = "::{645FF040-5081-101B-9F08-00AA002F954E}"
# **Make the tag unique for each run.** If leftovers of a previous run get mixed into the search,
# a different row may be restored (it was in fact misread as "not restored" because of that).
# That it is narrowed to 1 item is also checked with the count in the status bar.
$TAG = "nfprobe1785_" + [guid]::NewGuid().ToString("N").Substring(0, 8)
$VK_F9 = 0x78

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

# --- Make the target and send it to the Recycle Bin ----------------------------
# Put the lone surrogate in the **extension** of the name. That is the only part of the original
# name that the `$R` name in the Recycle Bin carries over (measured), so with any other placement
# invalid UTF-16 does not get into the path inside the Recycle Bin.
$dir = Join-Path $env:TEMP "dir_$TAG"
New-Item -ItemType Directory -Path $dir | Out-Null
$ext = if ($AsciiControl) { "txt" } else { [char]0xD83D + "txt" }
$target = Join-Path $dir "$TAG.$ext"
[System.IO.File]::WriteAllBytes($target, [byte[]](1, 2, 3))
Add-Type -AssemblyName Microsoft.VisualBasic
[Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile($target, 'OnlyErrorDialogs', 'SendToRecycleBin')
if (Test-Path -LiteralPath $target) { throw "could not send it to the Recycle Bin: $target" }
Write-Host "trashed: $target"

# --- Temporarily assign "Restore" to F9 ---------------------------------------
$exeFull = (Resolve-Path $Exe).Path
$cfg = Join-Path (Split-Path -Parent $exeFull) "config.toml"
$cfgBak = "$cfg.probe1785.bak"
$hadCfg = Test-Path -LiteralPath $cfg
if ($hadCfg) { Copy-Item -LiteralPath $cfg -Destination $cfgBak -Force }
"[keybindings]`n`"F9`" = `"$BindCommand`"`n" | Set-Content -LiteralPath $cfg -Encoding utf8

$restored = $false
$proc = $null
try {
    # Narrow to 1 item with a search (because the cursor in the Recycle Bin listing cannot be moved
    # from outside with VK_HOME/VK_UP). When nothing is selected, it **falls back to the single
    # focused row** (`Pane::get_selected_items`), so this 1 item is the target even without
    # selecting a row again.
    $argv = "search://shell://$BIN`?q=$TAG"
    $log = Join-Path $env:TEMP "probe1785.log"
    Write-Host "argv: $argv"
    $proc = Start-Process -FilePath $exeFull -ArgumentList $argv -PassThru `
        -RedirectStandardOutput $log -RedirectStandardError "$log.err"

    $main = [IntPtr]::Zero
    for ($i = 0; $i -lt 100; $i++) {
        Start-Sleep -Milliseconds 200
        $w = Get-TopLevel $proc.Id | Where-Object { $_.Class -eq 'NextFilerMainWindow' } | Select-Object -First 1
        if ($w) { $main = $w.H; break }
    }
    if ($main -eq [IntPtr]::Zero) { throw "the main window did not appear" }

    $pre = Get-TopLevel $proc.Id | Where-Object { $_.Class -eq '#32770' }
    if ($pre) {
        foreach ($d in $pre) { Write-Host "  [preceding modal] $($d.Title): $(Get-DialogText $d.H)" }
        throw "a modal is showing before the operation. Aborting the procedure."
    }

    $statusHwnd = Get-Child $main 3 $false
    # The listing may not appear until the search view is ready, so wait until it does.
    $listHwnd = [IntPtr]::Zero
    for ($i = 0; $i -lt 100; $i++) {
        $listHwnd = Get-Child $main 5 $true
        if ($listHwnd -ne [IntPtr]::Zero) { break }
        Start-Sleep -Milliseconds 200
    }
    if ($listHwnd -eq [IntPtr]::Zero) {
        $script:inv = New-Object System.Collections.ArrayList
        $cb = [W+EnumProc] {
            param($h, $l)
            $c = New-Object System.Text.StringBuilder 256
            [void][W]::GetClassNameW($h, $c, 256)
            [void]$script:inv.Add("id=$([W]::GetDlgCtrlID($h)) cls=$($c.ToString()) vis=$([int][W]::IsWindowVisible($h))")
            return $true
        }
        [void][W]::EnumChildWindows($main, $cb, [IntPtr]::Zero)
        Write-Host ("  child controls: " + ($script:inv -join " / "))
        throw "the listing (ctrl id 5) was not found"
    }

    # Until the search settles, wait for the status bar to stop changing (do not take the count
    # early).
    $prev = ""; $stable = 0
    for ($i = 0; $i -lt 75; $i++) {
        Start-Sleep -Milliseconds 400
        $s = Get-Text $statusHwnd
        if ($s -eq $prev -and $s -ne "") { $stable++ } else { $stable = 0; Write-Host "  t+$([math]::Round($i*0.4,1))s status='$s'" }
        $prev = $s
        if ($stable -ge 4) { break }
    }
    $statusBefore = Get-Text $statusHwnd
    Write-Host "  before: status='$statusBefore'"
    # If the target is not narrowed to 1 item, a different row may be restored.
    if ($statusBefore -notmatch '(^|\D)1 \u9805\u76EE') {
        throw "the search results are not narrowed to 1 item (status='$statusBefore'). Leftovers may be mixed in."
    }

    # Move the Win32 focus to the listing, then post F9.
    $selfTid = [W]::GetCurrentThreadId()
    $appTid = [W]::GetWindowThreadProcessId($main, [ref]$null)
    [void][W]::AttachThreadInput($selfTid, $appTid, $true)
    [void][W]::SetFocus($listHwnd)
    $focus = [W]::GetFocus()
    [void][W]::AttachThreadInput($selfTid, $appTid, $false)
    Write-Host "  focus moved to list: $($focus -eq $listHwnd)"

    [void][W]::PostMessageW($listHwnd, 0x0100, [IntPtr]$VK_F9, [IntPtr]0)   # WM_KEYDOWN
    [void][W]::PostMessageW($listHwnd, 0x0101, [IntPtr]$VK_F9, [IntPtr]0)   # WM_KEYUP

    # The restore is an asynchronous job, so wait for the real entity to appear by polling. The life
    # of a toast is 3000ms.
    $sawToast = $false; $modals = @()
    for ($i = 0; $i -lt 40; $i++) {
        Start-Sleep -Milliseconds 250
        if (Test-Path -LiteralPath $target) { $restored = $true; break }
        $tops = Get-TopLevel $proc.Id
        if (@($tops | Where-Object { $_.Class -eq 'NextFilerToast' }).Count -gt 0) { $sawToast = $true }
        $m = @($tops | Where-Object { $_.Class -eq '#32770' })
        if ($m.Count -gt 0) { $modals = $m }
    }

    Write-Host "  after : status='$(Get-Text $statusHwnd)'"
    Write-Host "  toast(NextFilerToast): $sawToast"
    if ($modals.Count -gt 0) {
        foreach ($d in $modals) { Write-Host "  MODAL '$($d.Title)': $(Get-DialogText $d.H)" }
    } else {
        Write-Host "  modal(#32770): none"
    }
    Write-Host "  RESULT restored=$restored toast=$sawToast modal=$($modals.Count -gt 0)"
}
finally {
    if ($proc -and -not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue }
    if ($hadCfg) { Move-Item -LiteralPath $cfgBak -Destination $cfg -Force } else { Remove-Item -LiteralPath $cfg -Force -ErrorAction SilentlyContinue }
    if ($restored) {
        Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue
    } else {
        Write-Host "  !! It was not restored, so $dir and the item in the Recycle Bin ($TAG) are left. Clean them up by hand."
    }
}
