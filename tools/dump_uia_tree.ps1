<#
.SYNOPSIS
    起動中の NextFiler が UI Automation へ公開している内容を書き出す (#1223)。

.DESCRIPTION
    ファイル一覧・フォルダーツリー (`NextFilerItemListView`) の UIA ネイティブプロバイダーを
    クライアント側から辿り、コントロール型・名前・対応パターン・主要プロパティを出す。
    ナレーターの読み上げ音声を聞かずに、公開内容を実出力で確認・回帰チェックするための道具。

    **MSAA 版 (`dump_accessibility_tree.ps1`) との使い分け**: あちらは `IAccessible` を直接
    問い合わせる。両方の経路は併存していて (`WM_GETOBJECT` の `OBJID_CLIENT` が MSAA、
    `UiaRootObjectId` が UIA)、公開内容も別物なので、片方だけ見ても回帰は捕まらない。
    自前描画のバー類 (コマンドバー / タブバー / パンくず / ドライブバー) は MSAA のままなので、
    そちらの確認には MSAA 版を使う。

    #802 の時点では「UIA クライアントでは検証できない」としていた。これは MSAA-UIA ブリッジが
    この環境で効かず、**本物の標準コントロールですら `Pane`・子なしに潰れていた**ため。
    ネイティブプロバイダーはブリッジを通らないので、この制約は掛からない (2026-08-02 実測)。

.PARAMETER ProcessId
    対象プロセス ID。省略時は実行中の nextfiler プロセスを探す (複数あればエラー)。

.PARAMETER Detail
    行 (と詳細表示ではその列セル) も出す。既定はコンテナ 1 段だけ。

.PARAMETER MaxChildren
    `-Detail` で 1 コンテナあたり出す行数。既定 10。打ち切った場合はその旨を出す
    (黙って切ると「全部見えている」と誤読するため)。

.PARAMETER Measure
    ダンプの代わりに走査の費用を測る。先頭側と末尾側で 1 要素あたりの費用が変わらないこと、
    末尾の行へ直接飛ぶのが一定時間であることを見る (数万件のフォルダーで実行すること)。
    絶対値はクライアント側のプロセス間 COM 呼び出しが支配的なので、比のほうを見る。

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
    // UIA の矩形を素の値で読むため、プロセス全体を per-monitor DPI aware にしてから問い合わせる。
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
    if ($procs.Count -eq 0) { throw 'NextFiler が起動していません。先に起動してください。' }
    if ($procs.Count -gt 1) {
        $ids = ($procs | ForEach-Object { $_.Id }) -join ', '
        throw "nextfiler プロセスが複数あります ($ids)。-ProcessId で指定してください。"
    }
    return $procs[0]
}

# 自前描画ビュー (一覧 / ツリー) の HWND を ctrl id 付きで拾う。可視のものだけを見る
# (単一ペイン時代の不可視な残骸が同じクラスで残っている)。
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
    # ProgrammaticName は "InvokePatternIdentifiers.Pattern" 形式。読みやすさのため頭だけ取る。
    $names = $Element.GetSupportedPatterns() | ForEach-Object {
        $_.ProgrammaticName -replace 'PatternIdentifiers\.Pattern$', ''
    }
    if ($names) { return ($names -join ' ') }
    return '(なし)'
}

# 支援技術が読む主要プロパティのうち、既定と違うものだけを短く出す。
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

# コンテナの Selection / Grid パターンの要約。パターンを名乗るだけで中身が空だと
# 支援技術からは「選択できない一覧」に見えるので、実際の値まで出す。
function Write-ContainerSummary {
    param($Element, [string]$Indent)
    $selection = $null
    if ($Element.TryGetCurrentPattern(
            [System.Windows.Automation.SelectionPattern]::Pattern, [ref]$selection)) {
        $sel = $selection.Current
        $names = @($sel.GetSelection() | ForEach-Object { $_.Current.Name })
        $shown = if ($names.Count -le 3) { $names -join ', ' } else { ($names[0..2] -join ', ') + ", ... (計 $($names.Count) 件)" }
        "{0}Selection: 複数選択={1} 必須={2} 選択中=[{3}]" -f $Indent, $sel.CanSelectMultiple, $sel.IsSelectionRequired, $shown
    }
    $grid = $null
    if ($Element.TryGetCurrentPattern(
            [System.Windows.Automation.GridPattern]::Pattern, [ref]$grid)) {
        "{0}Grid: {1} 行 x {2} 列" -f $Indent, $grid.Current.RowCount, $grid.Current.ColumnCount
    }
    $table = $null
    if ($Element.TryGetCurrentPattern(
            [System.Windows.Automation.TablePattern]::Pattern, [ref]$table)) {
        $headers = @($table.Current.GetColumnHeaders() | ForEach-Object { $_.Current.Name })
        "{0}Table: 列ヘッダー=[{1}]" -f $Indent, ($headers -join ', ')
    }
    $scroll = $null
    if ($Element.TryGetCurrentPattern(
            [System.Windows.Automation.ScrollPattern]::Pattern, [ref]$scroll)) {
        $s = $scroll.Current
        "{0}Scroll: 縦={1:F1}% 可視={2:F1}% スクロール可={3}" -f `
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
            "{0}... (残りは省略。-MaxChildren で増やせます)" -f $Indent
            break
        }
        Write-Element $child $Indent
        # 行の下には列セルが並ぶ (詳細表示のみ)。セルは末端なので 1 段だけ降りる。
        $grandchild = $walker.GetFirstChild($child)
        while ($null -ne $grandchild) {
            Write-Element $grandchild ($Indent + '  ')
            $grandchild = $walker.GetNextSibling($grandchild)
        }
        $shown++
        $child = $walker.GetNextSibling($child)
    }
}

# 走査が実用速度に収まるかを測る。
#
# 全要素を辿る時間はクライアント側のプロセス間 COM 呼び出しが支配的なので、絶対値だけを見ても
# プロバイダーの良し悪しは分からない。**先頭側と末尾側で 1 要素あたりの費用が変わらないこと**と、
# **末尾の行へ直接飛ぶのが一定時間であること**を見る。行を全件 materialize する実装なら、
# どちらもここで崩れる。
function Measure-Traversal {
    param($Container, [int]$Sample = 200)

    $rowCount = 0
    $grid = $null
    if ($Container.TryGetCurrentPattern(
            [System.Windows.Automation.GridPattern]::Pattern, [ref]$grid)) {
        $rowCount = $grid.Current.RowCount
        "行数 (Grid.RowCount): {0}" -f $rowCount
    }

    # 先頭から $Sample 行ぶん兄弟を辿る。
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $child = $walker.GetFirstChild($Container)
    $walked = 0
    while ($null -ne $child -and $walked -lt $Sample) {
        $walked++
        $child = $walker.GetNextSibling($child)
    }
    $sw.Stop()
    "先頭から {0} 要素: {1:F0} ms ({2:F2} ms/要素)" -f `
        $walked, $sw.Elapsed.TotalMilliseconds, ($sw.Elapsed.TotalMilliseconds / [Math]::Max($walked, 1))

    if ($rowCount -le 0) { return }

    # 末尾側の $Sample 行を GridPattern で引き当ててから辿る。先頭側と同じ費用なら、
    # 「深いところほど遅い」実装ではない。
    $start = [Math]::Max(0, $rowCount - $Sample)
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $last = $grid.GetItem($rowCount - 1, 0)
    $sw.Stop()
    "末尾行 (index {0}) への直接アクセス: {1:F1} ms  名前='{2}'" -f `
        ($rowCount - 1), $sw.Elapsed.TotalMilliseconds, $last.Current.Name

    $sw = [Diagnostics.Stopwatch]::StartNew()
    for ($i = $start; $i -lt $rowCount; $i++) {
        [void]$grid.GetItem($i, 0).Current.Name
    }
    $sw.Stop()
    $n = $rowCount - $start
    "末尾 {0} 行の名前取得: {1:F0} ms ({2:F2} ms/行)" -f `
        $n, $sw.Elapsed.TotalMilliseconds, ($sw.Elapsed.TotalMilliseconds / [Math]::Max($n, 1))
}

$proc = Get-TargetProcess -Id $ProcessId
if ($proc.MainWindowHandle -eq [IntPtr]::Zero) { throw 'メインウィンドウが見つかりません。' }
"対象: PID $($proc.Id)  ウィンドウ 0x$($proc.MainWindowHandle.ToString('X'))"

$views = Get-ItemViews -MainWindow $proc.MainWindowHandle
if ($views.Count -eq 0) { throw 'NextFilerItemListView が見つかりません。' }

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
