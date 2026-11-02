<#
.SYNOPSIS
    Writes out what the running NextFiler exposes to UI Automation (#1223).

.DESCRIPTION
    Walks the UIA native provider of the file list and the folder tree (`NextFilerItemListView`)
    from the client side, and outputs the control type, name, supported patterns and main
    properties. A tool for checking the exposed content on real output and for regression checks,
    without listening to the speech of Narrator.

    **How to choose between this and the MSAA version (`dump_accessibility_tree.ps1`)**: that one
    queries `IAccessible` directly. The two routes coexist (`OBJID_CLIENT` of `WM_GETOBJECT` is
    MSAA, `UiaRootObjectId` is UIA) and what they expose is different, so looking at only one of
    them does not catch a regression. The bars that draw themselves (command bar / tab bar /
    breadcrumb / drive bar) remain MSAA, so use the MSAA version to check them.

    At the time of #802 it was said that "it cannot be verified with a UIA client". That was
    because the MSAA-UIA bridge did not work in this environment, and **even real standard
    controls collapsed into a `Pane` with no children**. The native provider does not go through
    the bridge, so this restriction does not apply (measured 2026-08-02).

.PARAMETER ProcessId
    The target process ID. When omitted, it looks for a running nextfiler process (an error if
    there are several).

.PARAMETER Detail
    Also outputs the rows (and, in the details view, their column cells). The default is only one
    level of the container.

.PARAMETER MaxChildren
    The number of rows to output per container with `-Detail`. The default is 10. When it cuts
    off, it says so (because cutting silently would be misread as "everything is visible").

.PARAMETER Measure
    Measures the cost of the traversal instead of the dump. It checks that the cost per element
    does not change between the head side and the tail side, and that jumping directly to the
    last row takes constant time (run it on a folder of tens of thousands of items). The absolute
    values are dominated by the cross-process COM calls on the client side, so look at the ratio.

.EXAMPLE
    pwsh -NoProfile -File tools/dump_uia_tree.ps1
.EXAMPLE
    pwsh -NoProfile -File tools/dump_uia_tree.ps1 -Detail -MaxChildren 3
.EXAMPLE
    pwsh -NoProfile -File tools/dump_uia_tree.ps1 -Measure
#>
[CmdletBinding()]
param(
    [int]$ProcessId = 0,
    [switch]$Detail,
    [int]$MaxChildren = 10,
    [switch]$Measure
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;

public static class NfWin {
    // To read UIA rectangles as plain values, make the whole process per-monitor DPI aware before querying.
    [DllImport("user32.dll")] public static extern IntPtr SetProcessDpiAwarenessContext(IntPtr value);
    [DllImport("user32.dll")] public static extern bool EnumChildWindows(IntPtr parent, EnumProc cb, IntPtr lparam);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassNameW(IntPtr hwnd, StringBuilder buf, int len);
    [DllImport("user32.dll")] public static extern int GetDlgCtrlID(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    public delegate bool EnumProc(IntPtr hwnd, IntPtr lparam);
}
'@

# DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2
[void][NfWin]::SetProcessDpiAwarenessContext([IntPtr](-4))

Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes

function Get-TargetProcess {
    param([int]$Id)
    if ($Id -gt 0) { return Get-Process -Id $Id }
    $procs = @(Get-Process | Where-Object { $_.ProcessName -like 'nextfiler*' })
    if ($procs.Count -eq 0) { throw 'NextFiler is not running. Start it first.' }
    if ($procs.Count -gt 1) {
        $ids = ($procs | ForEach-Object { $_.Id }) -join ', '
        throw "There are several nextfiler processes ($ids). Specify one with -ProcessId."
    }
    return $procs[0]
}

# Pick up the HWNDs of the self-drawn views (list / tree) together with their ctrl id. Look only at
# the visible ones (invisible leftovers from the single-pane days remain with the same class).
function Get-ItemViews {
    param([IntPtr]$MainWindow)
    $views = New-Object Collections.Generic.List[object]
    $callback = [NfWin+EnumProc] {
        param($hwnd, $lparam)
        $buf = New-Object Text.StringBuilder 128
        [void][NfWin]::GetClassNameW($hwnd, $buf, $buf.Capacity)
        if ($buf.ToString() -eq 'NextFilerItemListView' -and [NfWin]::IsWindowVisible($hwnd)) {
            $views.Add([pscustomobject]@{ Id = [NfWin]::GetDlgCtrlID($hwnd); Hwnd = $hwnd })
        }
        return $true
    }
    [void][NfWin]::EnumChildWindows($MainWindow, $callback, [IntPtr]::Zero)
    return @($views | Sort-Object Id)
}

function Get-PatternNames {
    param($Element)
    # ProgrammaticName has the form "InvokePatternIdentifiers.Pattern". For readability take only
    # the head.
    $names = $Element.GetSupportedPatterns() | ForEach-Object {
        $_.ProgrammaticName -replace 'PatternIdentifiers\.Pattern$', ''
    }
    if ($names) { return ($names -join ' ') }
    return '(none)'
}

# Of the main properties that assistive technology reads, output briefly only those that differ
# from the default.
function Get-StateNotes {
    param($Element)
    $c = $Element.Current
    $notes = @()
    if ($c.IsOffscreen) { $notes += 'offscreen' }
    if ($c.HasKeyboardFocus) { $notes += 'focused' }
    if (-not $c.IsKeyboardFocusable) { $notes += 'not-focusable' }
    $full = $Element.GetCurrentPropertyValue(
        [System.Windows.Automation.AutomationElement]::HelpTextProperty)
    if ($full) { $notes += "help='$full'" }
    if ($notes.Count -eq 0) { return '' }
    return '  {' + ($notes -join ', ') + '}'
}

function Write-Element {
    param($Element, [string]$Indent)
    $c = $Element.Current
    $type = $c.ControlType.ProgrammaticName -replace '^ControlType\.', ''
    "{0}{1} '{2}'  [{3}]{4}" -f $Indent, $type, $c.Name, (Get-PatternNames $Element), (Get-StateNotes $Element)
}

# A summary of the Selection / Grid patterns of the container. If it only claims the pattern while
# the content is empty, it looks like "a list that cannot be selected" to assistive technology, so
# output the actual values as well.
function Write-ContainerSummary {
    param($Element, [string]$Indent)
    $selection = $null
    if ($Element.TryGetCurrentPattern(
            [System.Windows.Automation.SelectionPattern]::Pattern, [ref]$selection)) {
        $sel = $selection.Current
        $names = @($sel.GetSelection() | ForEach-Object { $_.Current.Name })
        $shown = if ($names.Count -le 3) { $names -join ', ' } else { ($names[0..2] -join ', ') + ", ... (total $($names.Count))" }
        "{0}Selection: multi-select={1} required={2} selected=[{3}]" -f $Indent, $sel.CanSelectMultiple, $sel.IsSelectionRequired, $shown
    }
    $grid = $null
    if ($Element.TryGetCurrentPattern(
            [System.Windows.Automation.GridPattern]::Pattern, [ref]$grid)) {
        "{0}Grid: {1} rows x {2} columns" -f $Indent, $grid.Current.RowCount, $grid.Current.ColumnCount
    }
    $table = $null
    if ($Element.TryGetCurrentPattern(
            [System.Windows.Automation.TablePattern]::Pattern, [ref]$table)) {
        $headers = @($table.Current.GetColumnHeaders() | ForEach-Object { $_.Current.Name })
        "{0}Table: column headers=[{1}]" -f $Indent, ($headers -join ', ')
    }
    $scroll = $null
    if ($Element.TryGetCurrentPattern(
            [System.Windows.Automation.ScrollPattern]::Pattern, [ref]$scroll)) {
        $s = $scroll.Current
        "{0}Scroll: vertical={1:F1}% visible={2:F1}% scrollable={3}" -f `
            $Indent, $s.VerticalScrollPercent, $s.VerticalViewSize, $s.VerticallyScrollable
    }
}

$walker = [System.Windows.Automation.TreeWalker]::ControlViewWalker

function Write-Subtree {
    param($Element, [string]$Indent, [int]$Limit)
    $child = $walker.GetFirstChild($Element)
    $shown = 0
    while ($null -ne $child) {
        if ($shown -ge $Limit) {
            "{0}... (the rest is omitted. You can increase it with -MaxChildren)" -f $Indent
            break
        }
        Write-Element $child $Indent
        # Column cells line up under a row (details view only). A cell is a leaf, so descend only
        # one level.
        $grandchild = $walker.GetFirstChild($child)
        while ($null -ne $grandchild) {
            Write-Element $grandchild ($Indent + '  ')
            $grandchild = $walker.GetNextSibling($grandchild)
        }
        $shown++
        $child = $walker.GetNextSibling($child)
    }
}

# Measure whether the traversal fits within a practical speed.
#
# The time to walk all elements is dominated by the cross-process COM calls on the client side, so
# looking only at the absolute values does not tell whether the provider is good or bad. Check
# that **the cost per element does not change between the head side and the tail side**, and that
# **jumping directly to the last row takes constant time**. An implementation that materializes
# all the rows breaks on both here.
function Measure-Traversal {
    param($Container, [int]$Sample = 200)

    $rowCount = 0
    $grid = $null
    if ($Container.TryGetCurrentPattern(
            [System.Windows.Automation.GridPattern]::Pattern, [ref]$grid)) {
        $rowCount = $grid.Current.RowCount
        "Row count (Grid.RowCount): {0}" -f $rowCount
    }

    # Walk the siblings for $Sample rows from the head.
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $child = $walker.GetFirstChild($Container)
    $walked = 0
    while ($null -ne $child -and $walked -lt $Sample) {
        $walked++
        $child = $walker.GetNextSibling($child)
    }
    $sw.Stop()
    "{0} elements from the head: {1:F0} ms ({2:F2} ms/element)" -f `
        $walked, $sw.Elapsed.TotalMilliseconds, ($sw.Elapsed.TotalMilliseconds / [Math]::Max($walked, 1))

    if ($rowCount -le 0) { return }

    # Look up the last $Sample rows with GridPattern and then walk them. If the cost is the same as
    # on the head side, it is not an implementation that is "slower the deeper it goes".
    $start = [Math]::Max(0, $rowCount - $Sample)
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $last = $grid.GetItem($rowCount - 1, 0)
    $sw.Stop()
    "Direct access to the last row (index {0}): {1:F1} ms  name='{2}'" -f `
        ($rowCount - 1), $sw.Elapsed.TotalMilliseconds, $last.Current.Name

    $sw = [Diagnostics.Stopwatch]::StartNew()
    for ($i = $start; $i -lt $rowCount; $i++) {
        [void]$grid.GetItem($i, 0).Current.Name
    }
    $sw.Stop()
    $n = $rowCount - $start
    "Getting the names of the last {0} rows: {1:F0} ms ({2:F2} ms/row)" -f `
        $n, $sw.Elapsed.TotalMilliseconds, ($sw.Elapsed.TotalMilliseconds / [Math]::Max($n, 1))
}

$proc = Get-TargetProcess -Id $ProcessId
if ($proc.MainWindowHandle -eq [IntPtr]::Zero) { throw 'The main window was not found.' }
"Target: PID $($proc.Id)  window 0x$($proc.MainWindowHandle.ToString('X'))"

$views = Get-ItemViews -MainWindow $proc.MainWindowHandle
if ($views.Count -eq 0) { throw 'NextFilerItemListView was not found.' }

foreach ($view in $views) {
    $element = [System.Windows.Automation.AutomationElement]::FromHandle($view.Hwnd)
    ''
    "=== ctrl id $($view.Id) ==="
    if ($Measure) {
        Measure-Traversal -Container $element
        continue
    }
    Write-Element $element ''
    Write-ContainerSummary $element '  '
    if ($Detail) {
        Write-Subtree $element '  ' $MaxChildren
    }
}
