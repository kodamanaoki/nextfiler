<#
.SYNOPSIS
    Writes out the accessibility information that the running NextFiler exposes to assistive
    technology (#802).

.DESCRIPTION
    Queries MSAA (`IAccessible`) directly for each child control of the main window and outputs
    the name, role, state and children. A tool for checking the exposed content on real output and
    for regression checks, without listening to the speech of Narrator.

    The file list, the folder tree and the bars of NextFiler (command bar / tab bar / breadcrumb /
    drive bar) are custom window classes that draw themselves, and their rows and items have no
    child windows. They are exposed as child ids of `IAccessible` (#802 / #1222), so the children
    lined up when `-Detail` is given are, as they are, "what is visible to assistive technology".

    **Why a UI Automation client is not used here**: the .NET `UIAutomationClient`
    (`AutomationElement`) does not apply the MSAA bridge in this environment, and **even a real
    `msctls_statusbar32` or `ComboBox` collapses into a `Pane` with no children**. The bars
    (command bar / tab bar / breadcrumb / drive bar) have only MSAA, so the output of a UIA client
    cannot tell whether they are good or bad.

    **The list and the tree also have a UIA native provider** (#1223). Its exposed content cannot
    be seen with this tool, so use `tools/dump_uia_tree.ps1`. The 2 routes coexist and what they
    expose is different, so looking at only one of them does not catch a regression.

.PARAMETER ProcessId
    The target process ID. When omitted, it looks for a running nextfiler process (an error if
    there are several).

.PARAMETER Detail
    Also outputs the children of each control (the rows of the list, the nodes of the tree, the
    items of a bar).

.PARAMETER WatchEvents
    For the given number of seconds, watches and outputs the WinEvents that the target process
    sends (focus moves, selection changes, replacement of the list). It works instead of the dump.
    Even if the exposed content is correct, nothing is read aloud unless notifications are fired,
    so check it in combination with an operation that moves the focus.

.PARAMETER MaxChildren
    The number of children to output per control with `-Detail`. The default is 10. When it cuts
    off, it says so (because cutting silently would be misread as "everything is visible").

.EXAMPLE
    pwsh -NoProfile -File tools/dump_accessibility_tree.ps1
.EXAMPLE
    pwsh -NoProfile -File tools/dump_accessibility_tree.ps1 -Detail -MaxChildren 5
.EXAMPLE
    pwsh -NoProfile -File tools/dump_accessibility_tree.ps1 -WatchEvents 10
#>
[CmdletBinding()]
param(
    [int]$ProcessId = 0,
    [switch]$Detail,
    [int]$MaxChildren = 10,
    [int]$WatchEvents = 0
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

// IAccessible derives from IDispatch (a dual interface). When InterfaceIsDual is specified, the
// CLR allocates the slots of IUnknown 3 + IDispatch 4 automatically, so only the methods of IAccessible itself
// need to be lined up here **in the same order as the IDL**. If the order is broken, a different slot is called.
[ComImport, Guid("618736e0-3c3d-11cf-810c-00aa00389b71"), InterfaceType(ComInterfaceType.InterfaceIsDual)]
public interface IAccessibleLite
{
    [return: MarshalAs(UnmanagedType.IDispatch)] object get_accParent();
    int get_accChildCount();
    [return: MarshalAs(UnmanagedType.IDispatch)] object get_accChild(object varChild);
    string get_accName(object varChild);
    string get_accValue(object varChild);
    string get_accDescription(object varChild);
    object get_accRole(object varChild);
    object get_accState(object varChild);
    string get_accHelp(object varChild);
    int get_accHelpTopic(out string helpFile, object varChild);
    string get_accKeyboardShortcut(object varChild);
    object get_accFocus();
    object get_accSelection();
    string get_accDefaultAction(object varChild);
}

public sealed class AccNode
{
    public string Kind;       // "control" / "child"
    public IntPtr Hwnd;
    public string ClassName;
    public string Name;
    public int Role;
    public int State;
    public int ChildCount;
    public string Description;
    public string DefaultAction;
    public string Focus;
    public string Selection;
    public string Error;
}

public static class MsaaDump
{
    [DllImport("oleacc.dll")]
    static extern int AccessibleObjectFromWindow(IntPtr hwnd, uint id, ref Guid iid,
        [MarshalAs(UnmanagedType.Interface)] out IAccessibleLite ppv);

    [DllImport("user32.dll")]
    static extern bool EnumChildWindows(IntPtr parent, EnumProc cb, IntPtr lp);
    delegate bool EnumProc(IntPtr hwnd, IntPtr lp);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern int GetClassNameW(IntPtr hwnd, StringBuilder buf, int max);

    const uint OBJID_CLIENT = 0xFFFFFFFCu;
    static Guid IID_IAccessible = new Guid("618736e0-3c3d-11cf-810c-00aa00389b71");

    public static List<AccNode> Dump(IntPtr main, bool detail, int maxChildren)
    {
        var result = new List<AccNode>();
        var windows = new List<IntPtr>();
        EnumChildWindows(main, (h, l) => { windows.Add(h); return true; }, IntPtr.Zero);

        foreach (var hwnd in windows)
        {
            var cls = new StringBuilder(128);
            GetClassNameW(hwnd, cls, cls.Capacity);
            var node = new AccNode { Kind = "control", Hwnd = hwnd, ClassName = cls.ToString(), Role = -1, ChildCount = -1 };
            IAccessibleLite acc;
            int hr = AccessibleObjectFromWindow(hwnd, OBJID_CLIENT, ref IID_IAccessible, out acc);
            if (hr != 0 || acc == null)
            {
                node.Error = string.Format("AccessibleObjectFromWindow hr=0x{0:X8}", hr);
                result.Add(node);
                continue;
            }
            try
            {
                node.Name = acc.get_accName(0);
                node.Role = ToInt(acc.get_accRole(0));
                node.State = ToInt(acc.get_accState(0));
                node.ChildCount = acc.get_accChildCount();
                node.Focus = Fmt(acc.get_accFocus());
                node.Selection = Fmt(acc.get_accSelection());
            }
            catch (Exception e) { node.Error = e.Message; }
            result.Add(node);

            if (!detail || node.ChildCount <= 0) continue;
            int take = Math.Min(node.ChildCount, maxChildren);
            for (int i = 1; i <= take; i++)
            {
                var child = new AccNode { Kind = "child", Hwnd = hwnd, ClassName = node.ClassName, Role = -1 };
                try
                {
                    child.Name = acc.get_accName(i);
                    child.Role = ToInt(acc.get_accRole(i));
                    child.State = ToInt(acc.get_accState(i));
                    child.Description = Safe(() => acc.get_accDescription(i));
                    child.DefaultAction = Safe(() => acc.get_accDefaultAction(i));
                }
                catch (Exception e) { child.Error = e.Message; }
                result.Add(child);
            }
        }
        return result;
    }

    static int ToInt(object v) { try { return Convert.ToInt32(v); } catch { return -1; } }
    static string Fmt(object v) { return v == null ? "-" : Convert.ToString(v); }
    static string Safe(Func<string> f) { try { return f(); } catch { return ""; } }

    // ---- Watching WinEvents ----
    //
    // Assistive technology learns that "the focus has just moved" or "the selection has changed" through WinEvents.
    // Even if the exposed content is correct, nothing is read aloud unless notifications are fired, so make them observable separately from the static dump.

    [DllImport("user32.dll")]
    static extern IntPtr SetWinEventHook(uint min, uint max, IntPtr dll, WinEventProc cb,
        uint pid, uint tid, uint flags);
    [DllImport("user32.dll")]
    static extern bool UnhookWinEvent(IntPtr hook);
    [DllImport("user32.dll")]
    static extern int GetMessageW(out MSG msg, IntPtr hwnd, uint min, uint max);
    [DllImport("user32.dll")]
    static extern bool TranslateMessage(ref MSG msg);
    [DllImport("user32.dll")]
    static extern IntPtr DispatchMessageW(ref MSG msg);
    [DllImport("user32.dll")]
    static extern IntPtr SetTimer(IntPtr hwnd, IntPtr id, uint ms, IntPtr proc);
    [StructLayout(LayoutKind.Sequential)]
    struct MSG { public IntPtr hwnd; public uint message; public IntPtr w; public IntPtr l; public uint time; public int x; public int y; }

    delegate void WinEventProc(IntPtr hook, uint ev, IntPtr hwnd, int idObject, int idChild, uint tid, uint time);

    static readonly Dictionary<uint, string> EventNames = new Dictionary<uint, string> {
        { 0x8004, "REORDER" }, { 0x8005, "FOCUS" }, { 0x8006, "SELECTION" },
        { 0x8008, "SELECTIONADD" }, { 0x8009, "SELECTIONWITHIN" }, { 0x800A, "STATECHANGE" },
        { 0x800C, "NAMECHANGE" },
    };

    /// Collects the WinEvents fired by the target process for `seconds` seconds.
    public static List<string> WatchEvents(uint pid, int seconds)
    {
        var log = new List<string>();
        var iid = IID_IAccessible;
        // The callback is called from the native side, so do not let the GC collect it until the hook is removed.
        WinEventProc cb = (hook, ev, hwnd, idObject, idChild, tid, time) =>
        {
            if (idObject != unchecked((int)OBJID_CLIENT)) return;
            string name = EventNames.ContainsKey(ev) ? EventNames[ev] : string.Format("0x{0:X}", ev);
            string label = "";
            // NAMECHANGE is also fired for the container itself (child 0), so in that case read the new name (#2618).
            if (idChild > 0 || ev == 0x800C)
            {
                IAccessibleLite acc;
                if (AccessibleObjectFromWindow(hwnd, OBJID_CLIENT, ref iid, out acc) == 0 && acc != null)
                {
                    label = Safe(() => acc.get_accName(idChild));
                }
            }
            var cls = new StringBuilder(128);
            GetClassNameW(hwnd, cls, cls.Capacity);
            log.Add(string.Format("{0,-16} hwnd=0x{1:X6} {2,-24} child={3} name=\"{4}\"",
                name, (long)hwnd, cls.ToString(), idChild, label));
        };

        IntPtr h = SetWinEventHook(0x8000, 0x80FF, IntPtr.Zero, cb, pid, 0, 0x0000 /* OUTOFCONTEXT */);
        if (h == IntPtr.Zero) { log.Add("SetWinEventHook failed."); return log; }
        try
        {
            // WinEvents arrive as messages, so keep the pump running all this time.
            SetTimer(IntPtr.Zero, IntPtr.Zero, (uint)(seconds * 1000), IntPtr.Zero);
            var until = DateTime.UtcNow.AddSeconds(seconds);
            MSG msg;
            while (DateTime.UtcNow < until && GetMessageW(out msg, IntPtr.Zero, 0, 0) > 0)
            {
                TranslateMessage(ref msg);
                DispatchMessageW(ref msg);
            }
        }
        finally { UnhookWinEvent(h); GC.KeepAlive(cb); }
        return log;
    }
}
'@

# MSAA role numbers are hard to read, so attach names only for those that appear in this audit.
$roleNames = @{
    9  = 'WINDOW'; 10 = 'CLIENT'; 21 = 'DIALOG'; 23 = 'STATUSBAR'; 22 = 'TOOLBAR'
    33 = 'LIST'; 34 = 'LISTITEM'; 35 = 'OUTLINE'; 36 = 'OUTLINEITEM'
    37 = 'PAGETAB'; 60 = 'PAGETABLIST'; 56 = 'BUTTONDROPDOWN'
    42 = 'TEXT'; 43 = 'PUSHBUTTON'; 46 = 'COMBOBOX'
}
# Of the state bits, output by name only those directly tied to what assistive technology reads
# aloud. Held in an array rather than a hash table: the `[ordered]` OrderedDictionary interprets
# an integer key as a **position**, so using the bit values as keys goes out of range.
$stateBits = @(
    @(0x00000001, 'UNAVAILABLE'), @(0x00000002, 'SELECTED'), @(0x00000004, 'FOCUSED'),
    @(0x00000008, 'PRESSED'), @(0x00000010, 'CHECKED'),
    @(0x00000040, 'READONLY'), @(0x00000200, 'EXPANDED'), @(0x00000400, 'COLLAPSED'),
    @(0x00008000, 'INVISIBLE'), @(0x00010000, 'OFFSCREEN'), @(0x00100000, 'FOCUSABLE'),
    @(0x00200000, 'SELECTABLE'), @(0x01000000, 'MULTISELECTABLE'), @(0x02000000, 'EXTSELECTABLE'),
    @(0x40000000, 'HASPOPUP')
)

function Format-Role([int]$Role) {
    if ($Role -lt 0) { return '?' }
    if ($roleNames.Contains($Role)) { return "$($roleNames[$Role])($Role)" }
    return "role$Role"
}

function Format-State([int]$State) {
    $names = @()
    foreach ($pair in $stateBits) {
        if (($State -band $pair[0]) -ne 0) { $names += $pair[1] }
    }
    if ($names.Count -eq 0) { return '-' }
    return ($names -join '|')
}

function Resolve-TargetProcess([int]$Requested) {
    if ($Requested -gt 0) { return Get-Process -Id $Requested }
    $candidates = @(Get-Process -Name 'nextfiler' -ErrorAction SilentlyContinue |
        Where-Object { $_.MainWindowHandle -ne 0 })
    if ($candidates.Count -eq 0) {
        throw 'No nextfiler process with a main window was found. Start the app first.'
    }
    if ($candidates.Count -gt 1) {
        $ids = ($candidates | ForEach-Object { $_.Id }) -join ', '
        throw "There are several nextfiler processes ($ids). Specify the target with -ProcessId."
    }
    return $candidates[0]
}

$target = Resolve-TargetProcess $ProcessId
Write-Host "Target: PID $($target.Id)  hwnd 0x$('{0:X}' -f [int64]$target.MainWindowHandle)"
Write-Host ''

if ($WatchEvents -gt 0) {
    Write-Host "Watching WinEvents for $WatchEvents seconds..."
    $events = [MsaaDump]::WatchEvents([uint32]$target.Id, $WatchEvents)
    if ($events.Count -eq 0) {
        Write-Host '(There were no events)'
    } else {
        $events | ForEach-Object { Write-Host $_ }
        Write-Host ''
        Write-Host "$($events.Count) events"
    }
    return
}

foreach ($node in [MsaaDump]::Dump($target.MainWindowHandle, $Detail.IsPresent, $MaxChildren)) {
    if ($node.Kind -eq 'control') {
        $line = '0x{0:X6} {1,-24} {2,-16} name="{3}" state={4}' -f `
            [int64]$node.Hwnd, $node.ClassName, (Format-Role $node.Role), $node.Name, (Format-State $node.State)
        if ($node.ChildCount -ge 0) { $line += " children=$($node.ChildCount)" }
        if ($node.ChildCount -gt 0) { $line += " focus=$($node.Focus) selection=$($node.Selection)" }
        if ($node.Error) { $line += "  [$($node.Error)]" }
        Write-Host $line
    }
    else {
        $line = '    {0,-16} name="{1}" state={2}' -f (Format-Role $node.Role), $node.Name, (Format-State $node.State)
        if ($node.Description) { $line += " desc=""$($node.Description)""" }
        if ($node.DefaultAction) { $line += " action=""$($node.DefaultAction)""" }
        if ($node.Error) { $line += "  [$($node.Error)]" }
        Write-Host $line
    }
}

if ($Detail) {
    Write-Host ''
    Write-Host "Note: only the first $MaxChildren children are shown per control (the value of children= is the actual total)."
}
