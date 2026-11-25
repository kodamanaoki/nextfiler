#requires -Version 7
<#
.SYNOPSIS
    Mechanically works out the row coordinates of the tree of NextFiler (ctrl id 4), expands an arbitrary row, and observes the result (#1573).

.DESCRIPTION
    The self-drawn view (`NextFilerItemListView`) has nothing like `TVM_*`, so the only way to hit
    a row from outside is to calculate the client coordinates yourself. This script outputs, in a
    single run, all the base information needed for that calculation.

      1. The window rect / client rect of the main window (screen coordinates), and the gap
         between the two (the non-client frame)
      2. The screen-coordinate rects of the child controls, and the coordinates on the
         PrintWindow image
      3. The DPI of the tree, the row height, the indent width, and the rect of the expand-toggle
         glyph
      4. **The total number of rows of the visible tree** obtained from `GetScrollInfo(SB_VERT)`
         (= the observation point for the result of an expansion)

    The correspondence of the coordinate systems is the following one, and a single subtraction
    does not match (for details see docs/dev/development/view_row_coordinates.md).

        image(ix,iy) -> screen(ix + mainWindowRect.L, iy + mainWindowRect.T)
                     -> ScreenToClient(the target child window)

    With `-Expand`, it expands the target row and outputs the row count, address bar and status
    bar before and after side by side. The decision is made by these numbers, not by reading a
    capture.

.PARAMETER Exe
    The executable to launch. The default is target/debug/nextfiler.exe.

.PARAMETER StartPath
    The folder to open at startup (only an existing local directory).

.PARAMETER AttachPid
    Attaches to an already running process. When specified, it neither starts nor terminates the
    process.

.PARAMETER TreeRow
    The display row of the tree to target (0-based). A negative value counts from the end, and the
    default -1 is the last row (= the Recycle Bin, the last root of the tree.
    src/presentation/windows/main_window_initializer.rs).

.PARAMETER TreeLevel
    The level of the target row (0 = a top-level root). The x of the expand-toggle glyph shifts to
    the right by this value, so with `-Expand click` **always match it to the actual level of the
    target row**. Even the tree right after startup has the items under pinned, drives, cloud and
    WSL (level 1) already expanded and lined up. If the value is off, it presses outside the
    glyph, and that becomes the selection of a row + navigation instead of an expansion.

.PARAMETER Expand
    none  ... only output the coordinates and the row count (the default)
    keys  ... move the focus to the tree, go to the target row with Home/End+Down, and expand
              with Right
    click ... calculate the client coordinates of the expand-toggle glyph of the target row and
              click them

.PARAMETER ExpandWaitSec
    The upper limit in seconds to wait for the completion of the expansion job (Concurrent lane).
    It waits until the row count has increased and the change has stopped.

.PARAMETER Capture
    Where to write the PNG of the PrintWindow capture. When specified, the correspondence of the
    image coordinates can also be cross-checked.

.PARAMETER GroundTruthCsidl
    Counts the number on the OS side to match against the expansion result from the shell folder
    of this CSIDL **at the same timing** (10 = Recycle Bin). The contents of the Recycle Bin change
    by the minute, so numbers taken separately must not be compared.

.PARAMETER SettleMs
    When launching it yourself, the wait from the window appearing until the measurement starts.
    The default is 4000.

.PARAMETER Wait
    If another instance is running, wait for it to exit and then launch (the default is to abort).

.PARAMETER WaitTimeoutSec
    The upper limit in seconds to wait for another instance to exit with `-Wait`. The default is
    300.

.PARAMETER KeepOpen
    Leaves the app running after the measurement. **The calling shell does not return until the
    app exits** (because the app inherits the standard output). If you want to leave it running
    and `-AttachPid` later, start the app separately with `Start-Process -RedirectStandardOutput
    <file> -PassThru` and then attach.

.EXAMPLE
    pwsh -NoProfile -File tools/probe_tree_rows.ps1
.EXAMPLE
    pwsh -NoProfile -File tools/probe_tree_rows.ps1 -Expand keys -Capture tree.png
.EXAMPLE
    pwsh -NoProfile -File tools/probe_tree_rows.ps1 -AttachPid 1234 -TreeRow 0 -Expand click
#>
[CmdletBinding()]
param(
    [string]$Exe = 'target/debug/nextfiler.exe',
    [string]$StartPath,
    [int]$AttachPid = 0,
    [int]$TreeRow = -1,
    [int]$TreeLevel = 0,
    [ValidateSet('none', 'keys', 'click')][string]$Expand = 'none',
    [int]$ExpandWaitSec = 60,
    [string]$Capture,
    [int]$GroundTruthCsidl = -1,
    [int]$SettleMs = 4000,
    [switch]$Wait,
    [int]$WaitTimeoutSec = 300,
    [switch]$KeepOpen
)

$ErrorActionPreference = 'Stop'

# ---------------------------------------------------------------------------
# P/Invoke
# ---------------------------------------------------------------------------
# Have PowerShell load System.Drawing first and hand its actual assembly to Add-Type (because the
# references are needed in a chain: Drawing.Common -> Primitives -> GdiPlus. The same remedy as
# driver.ps1).
$null = New-Object System.Drawing.Bitmap 1, 1
$refs = @([System.Drawing.Bitmap].Assembly.Location) + (
    [System.Drawing.Bitmap].Assembly.GetReferencedAssemblies() | ForEach-Object {
        try { [System.Reflection.Assembly]::Load($_).Location } catch {}
    } | Where-Object { $_ }
)

Add-Type -ReferencedAssemblies $refs -TypeDefinition @'
using System;
using System.Text;
using System.Runtime.InteropServices;
using System.Drawing;
using System.Drawing.Imaging;

public static class NfProbe {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
  [StructLayout(LayoutKind.Sequential)] public struct SCROLLINFO {
    public uint cbSize; public uint fMask; public int nMin, nMax; public uint nPage; public int nPos, nTrackPos;
  }

  [DllImport("user32.dll")] static extern IntPtr SetProcessDpiAwarenessContext(IntPtr v);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
  [DllImport("user32.dll")] public static extern bool ScreenToClient(IntPtr h, ref POINT p);
  [DllImport("user32.dll")] static extern int GetDlgCtrlID(IntPtr h);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetScrollInfo(IntPtr h, int bar, ref SCROLLINFO si);
  [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint msg, IntPtr w, IntPtr l);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr SendMessageW(IntPtr h, uint msg, IntPtr w, StringBuilder l);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, IntPtr pid);
  [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
  [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint from, uint to, bool attach);
  [DllImport("user32.dll")] public static extern IntPtr SetFocus(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr GetFocus();

  delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr h, EnumProc p, IntPtr l);

  // PER_MONITOR_AWARE_V2. Call it first so GetWindowRect does not return virtualized coordinates.
  public static void Dpi() { SetProcessDpiAwarenessContext((IntPtr)(-4)); }

  // The list of child controls. 1 line = "id|class|visible|L|T|R|B" (screen coordinates).
  // A value cannot be carried out of the callback, so accumulate it in a static StringBuilder, return it later.
  static StringBuilder _rows;
  public static string Children(IntPtr root) {
    _rows = new StringBuilder();
    EnumChildWindows(root, (h, l) => {
      var sb = new StringBuilder(128); GetClassNameW(h, sb, 128);
      RECT r; GetWindowRect(h, out r);
      _rows.AppendLine(string.Format("{0}|{1}|{2}|{3}|{4}|{5}|{6}|{7}",
        (long)h, GetDlgCtrlID(h), sb.ToString(), IsWindowVisible(h) ? 1 : 0, r.L, r.T, r.R, r.B));
      return true;
    }, IntPtr.Zero);
    return _rows.ToString();
  }

  // WM_GETTEXT. GetWindowTextW does not work on a control across processes, but this one goes
  // through because USER32 marshals it.
  public static string TextOf(IntPtr h) {
    var sb = new StringBuilder(4096);
    SendMessageW(h, 0x000D, (IntPtr)sb.Capacity, sb);
    return sb.ToString();
  }

  // PrintWindow(PW_RENDERFULLCONTENT). A screen capture (BitBlt) comes out completely black in
  // this environment and contaminates even the later PrintWindow, so it is not used.
  public static bool CaptureTo(IntPtr hwnd, string path) {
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
}
'@

[NfProbe]::Dpi()

# --- Constants to match the source (src/presentation/itemviews/item_list_view.rs:96-108) --------
# Logical values at 96 DPI. The point is to derive them from the constants in the source rather
# than from measurement; since no image is read, the "it looks right so it is right" kind of
# misreading cannot occur.
$ROW_HEIGHT       = 20   # scaled
$INDENT_PER_LEVEL = 16   # scaled
$CHECKBOX_SIZE    = 13   # scaled (the expand-toggle glyph is the same rect as the checkbox)
$CELL_PADDING     = 4    # ★ not scaled in checkbox_rect / name_cell_geometry
$ICON_SIZE        = 16   # scaled (the icon of the name cell)
$COL_MIN_WIDTH    = 40   # scaled (the minimum width left for the name text = the basis of the cap, #1907)
$TREE_HEADER_H    = 0    # build_tree_metrics has header_height = 0

$WM_KEYDOWN = 0x0100; $WM_KEYUP = 0x0101
$WM_LBUTTONDOWN = 0x0201; $WM_LBUTTONUP = 0x0202
$MK_LBUTTON = 1
$VK_HOME = 0x24; $VK_END = 0x23; $VK_DOWN = 0x28; $VK_RIGHT = 0x27
$WM_VSCROLL = 0x0115
$SB_LINEUP = 0; $SB_LINEDOWN = 1
$SB_VERT = 1; $SIF_ALL = 0x17

$ID_ADDRESS_BAR = 1; $ID_STATUS_BAR = 3; $ID_TREE_VIEW = 4

function Get-NfInstances {
    # A NextFiler in another Windows session does not receive our launch (#3221).
    $session = (Get-Process -Id $PID).SessionId
    @(Get-CimInstance Win32_Process -Filter "Name='nextfiler.exe' AND SessionId=$session" | Select-Object ProcessId, ExecutablePath)
}

function Get-Children([IntPtr]$root) {
    $out = @()
    foreach ($line in ([NfProbe]::Children($root) -split "`r?`n")) {
        if (-not $line) { continue }
        $f = $line -split '\|'
        $out += [pscustomobject]@{
            Hwnd = [IntPtr][long]$f[0]; Id = [int]$f[1]; Class = $f[2]
            Visible = ($f[3] -eq '1')
            L = [int]$f[4]; T = [int]$f[5]; R = [int]$f[6]; B = [int]$f[7]
        }
    }
    $out
}

# The total number of rows of the visible tree. The view puts nMax = content_height() = total rows
# × row height in update_scrollbar (src/presentation/itemviews/item_list_view.rs / layouter.rs).
# GetScrollInfo carries no pointer, so it can be read across processes too.
function Get-TreeRowCount([IntPtr]$tree, [int]$rowH) {
    $si = New-Object NfProbe+SCROLLINFO
    $si.cbSize = [System.Runtime.InteropServices.Marshal]::SizeOf([type]'NfProbe+SCROLLINFO')
    $si.fMask = $SIF_ALL
    if (-not [NfProbe]::GetScrollInfo($tree, $SB_VERT, [ref]$si)) { return $null }
    [pscustomobject]@{
        Rows = if ($rowH -gt 0) { [int][math]::Round($si.nMax / $rowH) } else { $null }
        NMax = $si.nMax; NPage = $si.nPage; NPos = $si.nPos
    }
}

function Send-Key([IntPtr]$hwnd, [int]$vk) {
    [void][NfProbe]::PostMessageW($hwnd, $WM_KEYDOWN, [IntPtr]$vk, [IntPtr]0)
    [void][NfProbe]::PostMessageW($hwnd, $WM_KEYUP, [IntPtr]$vk, [IntPtr]0)
    Start-Sleep -Milliseconds 120
}

function Send-Click([IntPtr]$hwnd, [int]$x, [int]$y) {
    $lp = [IntPtr](($y -shl 16) -bor ($x -band 0xFFFF))
    [void][NfProbe]::PostMessageW($hwnd, $WM_LBUTTONDOWN, [IntPtr]$MK_LBUTTON, $lp)
    [void][NfProbe]::PostMessageW($hwnd, $WM_LBUTTONUP, [IntPtr]0, $lp)
    Start-Sleep -Milliseconds 200
}

# Bring the target row into the visible range.
#
# `row_rect` is allowed by contract to return a y outside the screen, so clicking `row * row_h -
# nPos` as it is **presses outside the window and becomes a no-op**. A no-op moves neither the
# address bar nor the row count, so it is caught by none of the later checks and only an output
# that looks like "an arbitrary row could be expanded" remains. Always make it visible here.
#
# Scrolling is done with `SB_LINEUP`/`SB_LINEDOWN` of `WM_VSCROLL` (`handle_vscroll` moves exactly
# one row height per message). Post the required number of steps together, read again, and repeat
# until it converges.
#
# **Do not use `nPage` for the viewport height.** `SetScrollInfo` rounds `nPage` to the range
# size + 1, so when the content is shorter than the window, a value smaller than the actual client
# height is returned (measured: nPage=451 for a client of 528px). Take the real size from
# `GetClientRect` (the tree has no header).
function Set-RowVisible([IntPtr]$tree, [int]$rowIndex, [int]$rowH, [int]$clientH) {
    for ($attempt = 0; $attempt -lt 8; $attempt++) {
        $si = Get-TreeRowCount $tree $rowH
        if (-not $si) { throw "GetScrollInfo failed" }
        $rowY = $rowIndex * $rowH - $si.NPos
        if ($rowY -ge 0 -and ($rowY + $rowH) -le $clientH) { return $si }

        $maxScroll = [math]::Max($si.NMax - $clientH, 0)
        $target = [math]::Min($rowIndex * $rowH, $maxScroll)
        $delta = $target - $si.NPos
        $steps = [int][math]::Ceiling([math]::Abs($delta) / $rowH)
        if ($steps -le 0) { break }
        $cmd = if ($delta -gt 0) { $SB_LINEDOWN } else { $SB_LINEUP }
        for ($i = 0; $i -lt $steps; $i++) {
            [void][NfProbe]::PostMessageW($tree, $WM_VSCROLL, [IntPtr]$cmd, [IntPtr]0)
        }
        Start-Sleep -Milliseconds 400
    }
    $si = Get-TreeRowCount $tree $rowH
    $rowY = $rowIndex * $rowH - $si.NPos
    throw ("could not bring row $rowIndex into the visible range (row_y=$rowY client_h=$clientH nPos=$($si.NPos)). " +
        "Sending a click outside the window becomes a no-op and looks like a success although nothing happened.")
}

# An independent observation point on the OS side. Take a number that does not depend at all on
# the app's reading, at the same moment the app was measured. Only `is_dir()` items appear in the
# tree, so what it is matched against is the count of IsFolder.
function Get-ShellFolderCounts([int]$csidl) {
    $shell = New-Object -ComObject Shell.Application
    $items = $shell.NameSpace($csidl).Items()
    $folders = @($items | Where-Object { $_.IsFolder })
    [pscustomobject]@{ Total = $items.Count; Folders = $folders.Count }
}

# Move the Win32 focus to the target child window. Throwing WM_KEYDOWN without moving it gets no
# reaction.
function Set-Win32Focus([IntPtr]$hwnd) {
    $tid = [NfProbe]::GetWindowThreadProcessId($hwnd, [IntPtr]::Zero)
    $me = [NfProbe]::GetCurrentThreadId()
    [void][NfProbe]::AttachThreadInput($me, $tid, $true)
    [void][NfProbe]::SetFocus($hwnd)
    $got = [NfProbe]::GetFocus()
    [void][NfProbe]::AttachThreadInput($me, $tid, $false)
    $got
}

# ---------------------------------------------------------------------------
# Launch / attach
# ---------------------------------------------------------------------------
$proc = $null
$startedByUs = $false

if ($AttachPid -gt 0) {
    $proc = Get-Process -Id $AttachPid -ErrorAction Stop
    if ($proc.ProcessName -notlike 'nextfiler*') {
        throw "pid=$AttachPid is not NextFiler (name=$($proc.ProcessName))"
    }
} else {
    if (-not (Test-Path $Exe)) { throw "exe not found: $Exe  (run cargo build first)" }
    $exeFull = (Resolve-Path $Exe).ProviderPath

    # Single-instance IPC (#487). If an earlier instance exists, the launch forwards its arguments
    # and exits at once, which results in no window appearing / measuring someone else's window.
    # Do not kill someone else's.
    $existing = Get-NfInstances
    if ($existing.Count -gt 0) {
        $lines = ($existing | ForEach-Object { "  pid=$($_.ProcessId) $($_.ExecutablePath)" }) -join "`n"
        if (-not $Wait) {
            throw "NextFiler is already running. Wait for it to exit with -Wait, or attach with -AttachPid.`n$lines"
        }
        Write-Output "waiting for existing instance(s) to exit (timeout ${WaitTimeoutSec}s)...`n$lines"
        $deadline = [DateTime]::UtcNow.AddSeconds($WaitTimeoutSec)
        while ($existing.Count -gt 0 -and [DateTime]::UtcNow -lt $deadline) {
            Start-Sleep -Seconds 2
            $existing = Get-NfInstances
        }
        if ($existing.Count -gt 0) { throw "timed out waiting for other NextFiler instance(s)" }
    }

    $psi = [System.Diagnostics.ProcessStartInfo]::new($exeFull)
    $psi.UseShellExecute = $false
    $psi.WorkingDirectory = (Get-Location -PSProvider FileSystem).ProviderPath
    if ($StartPath) {
        $resolved = Resolve-Path $StartPath
        if ($resolved.Provider.Name -ne 'FileSystem') { throw "StartPath must be an existing local directory: $StartPath" }
        $psi.ArgumentList.Add($resolved.ProviderPath)
    }
    $proc = [System.Diagnostics.Process]::Start($psi)
    $startedByUs = $true
    Write-Output "launched pid=$($proc.Id)"
}

try {
    # --- Main window --------------------------------------------------------
    $main = [IntPtr]::Zero
    $deadline = [DateTime]::UtcNow.AddSeconds(20)
    while ([DateTime]::UtcNow -lt $deadline) {
        Start-Sleep -Milliseconds 200
        $proc.Refresh()
        if ($startedByUs -and $proc.HasExited) {
            throw "the process exited before the window appeared (exit=$($proc.ExitCode)). Suspect the single-instance forwarding or a panic at startup."
        }
        if ($proc.MainWindowHandle -ne [IntPtr]::Zero) { $main = $proc.MainWindowHandle; break }
    }
    if ($main -eq [IntPtr]::Zero) { throw "no main window within timeout" }
    if ($startedByUs) { Start-Sleep -Milliseconds $SettleMs }

    # --- Correspondence of the coordinate systems ---------------------------
    # The image of PrintWindow shows the window rect (including the non-client area). So the origin
    # of the image coordinates is the top left of the window rect, not of the client rect. If this
    # is mixed up, it shifts vertically by the frame + the title bar.
    $wr = New-Object NfProbe+RECT; [void][NfProbe]::GetWindowRect($main, [ref]$wr)
    $cr = New-Object NfProbe+RECT; [void][NfProbe]::GetClientRect($main, [ref]$cr)
    $origin = New-Object NfProbe+POINT
    [void][NfProbe]::ClientToScreen($main, [ref]$origin)

    Write-Output "main_hwnd=$([long]$main)"
    Write-Output "main_window_rect=($($wr.L),$($wr.T))-($($wr.R),$($wr.B))"
    Write-Output "main_client_size=$($cr.R - $cr.L)x$($cr.B - $cr.T)"
    Write-Output "main_client_origin_screen=($($origin.X),$($origin.Y))"
    Write-Output ("nonclient_offset=({0},{1})  # client coordinates -> image coordinates are shifted by this amount" -f `
        ($origin.X - $wr.L), ($origin.Y - $wr.T))

    $children = Get-Children $main
    Write-Output "--- children (screen rect / image rect) ---"
    foreach ($c in $children) {
        Write-Output ("id={0,-3} cls={1,-26} vis={2} screen=({3},{4})-({5},{6}) image=({7},{8})" -f `
            $c.Id, $c.Class, [int]$c.Visible, $c.L, $c.T, $c.R, $c.B, ($c.L - $wr.L), ($c.T - $wr.T))
    }

    $tree = ($children | Where-Object { $_.Id -eq $ID_TREE_VIEW -and $_.Visible } | Select-Object -First 1)
    if (-not $tree) { throw "the tree (ctrl id $ID_TREE_VIEW) was not found" }
    $treeHwnd = $tree.Hwnd
    $addr = ($children | Where-Object { $_.Id -eq $ID_ADDRESS_BAR } | Select-Object -First 1)
    $status = ($children | Where-Object { $_.Id -eq $ID_STATUS_BAR } | Select-Object -First 1)

    # --- Geometry of the tree -----------------------------------------------
    $dpi = [NfProbe]::GetDpiForWindow($treeHwnd)
    $scale = { param($v) [int]([math]::Floor($v * $dpi / 96)) }
    $rowH = & $scale $ROW_HEIGHT
    $indentPer = & $scale $INDENT_PER_LEVEL
    $glyph = [math]::Max((& $scale $CHECKBOX_SIZE), 1)

    Write-Output "--- tree geometry ---"
    Write-Output "tree_hwnd=$([long]$treeHwnd) dpi=$dpi"
    Write-Output "row_height=$rowH header_height=$TREE_HEADER_H indent_per_level=$indentPer glyph_size=$glyph"
    Write-Output ("tree_client_origin_in_image=({0},{1})" -f ($tree.L - $wr.L), ($tree.T - $wr.T))

    $tcr = New-Object NfProbe+RECT; [void][NfProbe]::GetClientRect($treeHwnd, [ref]$tcr)
    $treeClientH = $tcr.B - $tcr.T
    $treeClientW = $tcr.R - $tcr.L
    Write-Output "tree_client_size=${treeClientW}x$treeClientH visible_rows=$([int][math]::Floor($treeClientH / $rowH))"

    $before = Get-TreeRowCount $treeHwnd $rowH
    if (-not $before) { throw "GetScrollInfo failed (cannot read the row count of the tree)" }
    Write-Output "rows_before=$($before.Rows) (nMax=$($before.NMax) nPage=$($before.NPage) nPos=$($before.NPos))"

    # The target row. A negative value counts from the end.
    $rowIndex = if ($TreeRow -lt 0) { $before.Rows + $TreeRow } else { $TreeRow }
    if ($rowIndex -lt 0 -or $rowIndex -ge $before.Rows) {
        throw "TreeRow=$TreeRow is out of range (rows=$($before.Rows))"
    }

    # Even within the total row count, depending on the scroll position it may be outside the
    # window. Make it visible and then take nPos again.
    $before = Set-RowVisible $treeHwnd $rowIndex $rowH $treeClientH
    Write-Output "scroll_pos=$($before.NPos) (after bringing row $rowIndex into the visible range)"

    # The rect of the expand-toggle glyph. x depends on the level (`click_in_expander` passes the
    # `roles.level` of the row to `name_cell_geometry`), so always match the level of the target
    # row with `-TreeLevel`. If it is off, the press lands outside the glyph = on the row body, and
    # that becomes selection + navigation instead of an expansion.
    #   left = col_x(0) + CELL_PADDING + indent            * CELL_PADDING is not DPI-scaled
    #   top  = row_y + (row_h - glyph) / 2
    #
    # **The indent is capped (#1907).** It stops at the position that leaves the minimum width for
    # the name text, so at a deep level, using `level * indent_per_level` as it is presses to the
    # right of the glyph.
    #   indent    = min(level * indent_per_level, max_indent)
    #   max_indent = col_width - CELL_PADDING - fixed - min_text
    #   fixed      = CELL_PADDING + glyph + CELL_PADDING + icon + CELL_PADDING
    #   min_text   = COL_MIN_WIDTH(40) * dpi / 96
    # The col_width of the tree is the client width (`sync_tree_column_width`).
    $icon = & $scale $ICON_SIZE
    $fixed = $CELL_PADDING + $glyph + $CELL_PADDING + $icon + $CELL_PADDING
    $minText = & $scale $COL_MIN_WIDTH
    $maxIndent = [math]::Max($treeClientW - $CELL_PADDING - $fixed - $minText, 0)
    $indent = [math]::Min($TreeLevel * $indentPer, $maxIndent)
    if ($indent -lt $TreeLevel * $indentPer) {
        Write-Output "note: the indent of level $TreeLevel is capped ($($TreeLevel * $indentPer) -> $indent, #1907)"
    }
    $rowY = $TREE_HEADER_H + $rowIndex * $rowH - $before.NPos
    $glyphL = 0 + $CELL_PADDING + $indent
    $glyphT = $rowY + [int](($rowH - $glyph) / 2)
    $glyphCx = $glyphL + [int]($glyph / 2)
    $glyphCy = $glyphT + [int]($glyph / 2)

    Write-Output "--- target row ---"
    Write-Output "row_index=$rowIndex tree_level=$TreeLevel indent=$indent"
    Write-Output "row_y_client=$rowY row_center_client=($($indent + [int]($rowH/2)),$($rowY + [int]($rowH/2)))"
    Write-Output "expander_rect_client=($glyphL,$glyphT)-($($glyphL+$glyph),$($glyphT+$glyph)) center=($glyphCx,$glyphCy)"
    # For cross-checking: map the same point to image coordinates (it can be matched against the
    # capture)
    $p = New-Object NfProbe+POINT; $p.X = $glyphCx; $p.Y = $glyphCy
    [void][NfProbe]::ClientToScreen($treeHwnd, [ref]$p)
    Write-Output ("expander_center_screen=($($p.X),$($p.Y)) image=({0},{1})" -f ($p.X - $wr.L), ($p.Y - $wr.T))

    $addrBefore = if ($addr) { [NfProbe]::TextOf($addr.Hwnd) } else { $null }
    if ($addr) { Write-Output "address_before=$addrBefore" }
    if ($status) { Write-Output "status_before=$([NfProbe]::TextOf($status.Hwnd))" }

    # --- Expansion ----------------------------------------------------------
    if ($Expand -ne 'none') {
        Write-Output "--- expand ($Expand) ---"
        # **Sandwich** the ground truth **just before and just after** the expansion. The moment the
        # app enumerated and the moment the OS was counted are offset, so if the target moves in
        # between, even a correct implementation mismatches, and a change in the opposite direction
        # hides a bug. Decide only when both ends agree.
        $gtBefore = if ($GroundTruthCsidl -ge 0) { Get-ShellFolderCounts $GroundTruthCsidl } else { $null }
        if ($gtBefore) { Write-Output "ground_truth_before=$($gtBefore.Folders) (total=$($gtBefore.Total))" }
        if ($Expand -eq 'keys') {
            $focused = Set-Win32Focus $treeHwnd
            Write-Output "focus_hwnd=$([long]$focused) (tree=$([long]$treeHwnd))"
            if ($focused -ne $treeHwnd) { throw "the focus did not move to the tree. Keys do not arrive." }
            if ($TreeRow -eq -1) {
                Send-Key $treeHwnd $VK_END      # to the last node
            } else {
                Send-Key $treeHwnd $VK_HOME
                for ($i = 0; $i -lt $rowIndex; $i++) { Send-Key $treeHwnd $VK_DOWN }
            }
            # Selection -> navigation is asynchronous (ILVN_TREE_SELECTION_CHANGED ->
            # navigate_to_path). Reading right after the key returns the previous location.
            Start-Sleep -Milliseconds 2000
            if ($addr) { Write-Output "address_on_target=$([NfProbe]::TextOf($addr.Hwnd))" }
            Send-Key $treeHwnd $VK_RIGHT        # expand if not expanded (tree_expand_or_child)
        } else {
            Send-Click $treeHwnd $glyphCx $glyphCy
        }

        # The expansion job runs on a worker of the Concurrent lane. Instead of a fixed sleep, poll
        # until it "has increased and the change has stopped".
        $limit = [DateTime]::UtcNow.AddSeconds($ExpandWaitSec)
        $last = $before.Rows; $stable = 0
        while ([DateTime]::UtcNow -lt $limit) {
            Start-Sleep -Milliseconds 700
            $now = Get-TreeRowCount $treeHwnd $rowH
            if (-not $now) { continue }
            Write-Output ("  t+{0,5:N1}s rows={1}" -f `
                ($ExpandWaitSec - ($limit - [DateTime]::UtcNow).TotalSeconds), $now.Rows)
            if ($now.Rows -eq $last) { $stable++ } else { $stable = 0; $last = $now.Rows }
            if ($stable -ge 3 -and $last -ne $before.Rows) { break }
        }

        $after = Get-TreeRowCount $treeHwnd $rowH
        Write-Output "rows_after=$($after.Rows) (nMax=$($after.NMax) nPos=$($after.NPos))"
        Write-Output "rows_delta=$($after.Rows - $before.Rows)"

        # If a coordinate click misses the glyph, it does not get no reaction but becomes **a click
        # on the row body**. The row body is selection + navigation, and the navigation following
        # (sync_tree_with_current_path) expands the same node, so **looking only at the row count
        # cannot distinguish it from a success** (measured). A click on the toggle does not move the
        # selection (select=false of on_tree_toggle), so **the address bar not having changed** is
        # the condition for judging "the glyph was hit".
        if ($Expand -eq 'click' -and $addr) {
            $addrNow = [NfProbe]::TextOf($addr.Hwnd)
            Write-Output "address_after=$addrNow"
            if ($addrNow -ne $addrBefore) {
                Write-Output "WARNING: missed the glyph and clicked the row body (address: $addrBefore -> $addrNow)."
                Write-Output "         Even if the row count increased, the toggle was not pressed. Match -TreeLevel to the level of the target row."
            }
        }

        if ($gtBefore) {
            $gtAfter = Get-ShellFolderCounts $GroundTruthCsidl
            Write-Output "ground_truth_after=$($gtAfter.Folders) (total=$($gtAfter.Total))"
            if ($gtBefore.Folders -ne $gtAfter.Folders) {
                # Do not pretend to be able to decide. The Recycle Bin moves by the minute, so this
                # happens normally.
                Write-Output ("match=INDETERMINATE  # the ground truth changed {0} -> {1} during the expansion." -f `
                    $gtBefore.Folders, $gtAfter.Folders)
                Write-Output "         Re-run while the target is at rest."
            } else {
                Write-Output ("match={0}" -f (($after.Rows - $before.Rows) -eq $gtAfter.Folders))
            }
        }

        if ($Expand -eq 'keys') {
            # Right after the expansion the target node is still selected. One more Right moves to
            # the first child, and we see whether the address bar returns the path of the child (a
            # second observation point, independent of the count).
            Send-Key $treeHwnd $VK_RIGHT
            Start-Sleep -Milliseconds 1500
            if ($addr) { Write-Output "address_first_child=$([NfProbe]::TextOf($addr.Hwnd))" }
            if ($status) { Write-Output "status_first_child=$([NfProbe]::TextOf($status.Hwnd))" }
        }
    }

    if ($Capture) {
        # Resolve only a relative path from the current directory (Join-Path would concatenate an
        # absolute path).
        $capturePath = [System.IO.Path]::GetFullPath($Capture, (Get-Location -PSProvider FileSystem).ProviderPath)
        $ok = [NfProbe]::CaptureTo($main, $capturePath)
        Write-Output "printwindow_ok=$ok capture=$capturePath"
    }
}
finally {
    # Kill only the PID that we launched. Never take it down when attached (it would wreck the
    # verification of another session).
    if ($startedByUs) {
        if ($KeepOpen) {
            Write-Output "left running pid=$($proc.Id) (stop later: Stop-Process -Id $($proc.Id))"
        } else {
            Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
            Write-Output "stopped pid=$($proc.Id)"
        }
    }
}
