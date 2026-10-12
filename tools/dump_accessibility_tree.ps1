<#
.SYNOPSIS
    起動中の NextFiler が支援技術へ公開しているアクセシビリティ情報を書き出す (#802)。

.DESCRIPTION
    メインウィンドウの各子コントロールについて MSAA (`IAccessible`) を直接問い合わせ、名前・
    ロール・状態・子要素を出す。ナレーターの読み上げ音声を聞かずに、公開内容を実出力で
    確認・回帰チェックするための道具。

    NextFiler のファイル一覧・フォルダーツリー・各バー (コマンドバー / タブバー / パンくず /
    ドライブバー) は自前描画の独自ウィンドウクラスで、行や項目は子ウィンドウを持たない。
    これらは `IAccessible` の child id として公開している (#802 / #1222) ので、`-Detail` を
    付けたときに並ぶ子がそのまま「支援技術から見えているもの」になる。

    **ここで UI Automation クライアントを使わない理由**: .NET の `UIAutomationClient`
    （`AutomationElement`）はこの環境で MSAA ブリッジを適用せず、**本物の `msctls_statusbar32` や
    `ComboBox` ですら `Pane`・子なし**に潰れる。バー類（コマンドバー / タブバー / パンくず /
    ドライブバー）は MSAA だけを持つので、UIA クライアントの出力では良し悪しを判定できない。

    **一覧・ツリーは UIA ネイティブプロバイダーも持つ**（#1223）。そちらの公開内容はこのツールでは
    見えないので `tools/dump_uia_tree.ps1` を使う。2 つの経路は併存していて公開内容も別物なので、
    片方だけ見ても回帰は捕まらない。

.PARAMETER ProcessId
    対象プロセス ID。省略時は実行中の nextfiler プロセスを探す（複数あればエラー）。

.PARAMETER Detail
    各コントロールの子要素（一覧の行・ツリーのノード・バーの項目）も出す。

.PARAMETER WatchEvents
    指定秒数のあいだ、対象プロセスが送る WinEvent（フォーカス移動・選択変化・一覧の差し替え）を
    監視して出す。ダンプの代わりに動作する。公開内容が正しくても通知が出ていなければ読み上げは
    起きないため、フォーカス移動を伴う操作と組み合わせて確認する。

.PARAMETER MaxChildren
    `-Detail` で 1 コントロールあたり出す子の数。既定 10。打ち切った場合はその旨を出す
    （黙って切ると「全部見えている」と誤読するため）。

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

// IAccessible は IDispatch 派生（デュアルインターフェース）。InterfaceIsDual を指定すると
// CLR が IUnknown 3 + IDispatch 4 のスロットを自動で確保するので、ここには IAccessible 自身の
// メソッドだけを **IDL と同じ順で** 並べればよい。順序を崩すと別のスロットを呼ぶ。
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

    // ---- WinEvent の監視 ----
    //
    // 支援技術は「今フォーカスが動いた」「選択が変わった」を WinEvent で知る。公開内容が正しくても
    // 通知が出ていなければ読み上げは起きないので、静的なダンプとは別に観測できるようにする。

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

    /// 対象プロセスから飛ぶ WinEvent を `seconds` 秒ぶん集める。
    public static List<string> WatchEvents(uint pid, int seconds)
    {
        var log = new List<string>();
        var iid = IID_IAccessible;
        // コールバックはネイティブ側から呼ばれるので、フックが外れるまで GC させない。
        WinEventProc cb = (hook, ev, hwnd, idObject, idChild, tid, time) =>
        {
            if (idObject != unchecked((int)OBJID_CLIENT)) return;
            string name = EventNames.ContainsKey(ev) ? EventNames[ev] : string.Format("0x{0:X}", ev);
            string label = "";
            // NAMECHANGE はコンテナ自身（child 0）にも出るので、そのときは新しい名前を読む（#2618）。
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
        if (h == IntPtr.Zero) { log.Add("SetWinEventHook に失敗しました。"); return log; }
        try
        {
            // WinEvent はメッセージとして届くので、この間ずっとポンプを回す。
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

# MSAA のロール番号は読みにくいので、この監査で出てくるぶんだけ名前を添える。
$roleNames = @{
    9  = 'WINDOW'; 10 = 'CLIENT'; 21 = 'DIALOG'; 23 = 'STATUSBAR'; 22 = 'TOOLBAR'
    33 = 'LIST'; 34 = 'LISTITEM'; 35 = 'OUTLINE'; 36 = 'OUTLINEITEM'
    37 = 'PAGETAB'; 60 = 'PAGETABLIST'; 56 = 'BUTTONDROPDOWN'
    42 = 'TEXT'; 43 = 'PUSHBUTTON'; 46 = 'COMBOBOX'
}
# 状態ビットのうち、支援技術の読み上げに直結するものだけを名前で出す。
# ハッシュテーブルではなく配列で持つ: `[ordered]` の OrderedDictionary は整数キーを
# **位置** として解釈するため、ビット値をキーにすると添字外れになる。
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
        throw 'メインウィンドウを持つ nextfiler プロセスが見つかりません。先にアプリを起動してください。'
    }
    if ($candidates.Count -gt 1) {
        $ids = ($candidates | ForEach-Object { $_.Id }) -join ', '
        throw "nextfiler プロセスが複数あります ($ids)。-ProcessId で対象を指定してください。"
    }
    return $candidates[0]
}

$target = Resolve-TargetProcess $ProcessId
Write-Host "対象: PID $($target.Id)  hwnd 0x$('{0:X}' -f [int64]$target.MainWindowHandle)"
Write-Host ''

if ($WatchEvents -gt 0) {
    Write-Host "WinEvent を $WatchEvents 秒監視します..."
    $events = [MsaaDump]::WatchEvents([uint32]$target.Id, $WatchEvents)
    if ($events.Count -eq 0) {
        Write-Host '（イベントはありませんでした）'
    } else {
        $events | ForEach-Object { Write-Host $_ }
        Write-Host ''
        Write-Host "$($events.Count) 件"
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
    Write-Host "※ 子要素は 1 コントロールあたり先頭 $MaxChildren 件までです（children= の値が実際の総数）。"
}
