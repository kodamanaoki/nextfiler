#requires -Version 7
<#
.SYNOPSIS
    NextFiler のツリー（ctrl id 4）の行座標を機械的に割り出し、任意の行を展開して結果を観測する (#1573)。

.DESCRIPTION
    自前描画ビュー（`NextFilerItemListView`）には `TVM_*` の類が無いため、外から行を叩くには
    クライアント座標を自分で計算するしかない。このスクリプトはその計算に必要な地の情報を
    すべて 1 回の実行で出す。

      1. メイン窓の window rect / client rect（スクリーン座標）と、両者のズレ（非クライアント枠）
      2. 子コントロールのスクリーン座標 rect と、PrintWindow 画像上の座標
      3. ツリーの DPI・行高・インデント幅・展開トグル glyph の矩形
      4. `GetScrollInfo(SB_VERT)` から求めた**可視ツリーの総行数**（＝展開結果の観測点）

    座標系の対応は次の 1 本で、引き算 1 回では合わない（詳細は
    docs/dev/development/view_row_coordinates.md）。

        画像(ix,iy) → スクリーン(ix + mainWindowRect.L, iy + mainWindowRect.T)
                     → ScreenToClient(対象の子窓)

    `-Expand` を付けると対象行を展開し、展開前後の行数・アドレスバー・ステータスバーを
    並べて出す。判定はキャプチャの判読ではなくこの数値で行う。

.PARAMETER Exe
    起動する実行ファイル。既定は target/debug/nextfiler.exe。

.PARAMETER StartPath
    起動時に開くフォルダー（実在するローカルディレクトリのみ）。

.PARAMETER AttachPid
    既に起動しているプロセスへ接続する。指定すると起動もプロセス終了も行わない。

.PARAMETER TreeRow
    対象にするツリーの表示行（0 始まり）。負値は末尾からの指定で、既定の -1 は最終行
    （＝ツリー最後のルートであるごみ箱。src/presentation/windows/main_window_initializer.rs）。

.PARAMETER TreeLevel
    対象行の階層（0 = トップレベルのルート）。展開トグル glyph の x はこの値だけ右へずれるため、
    `-Expand click` では**必ず対象行の実際の階層に合わせる**こと。起動直後のツリーにも
    ピン留め・ドライブ・クラウド・WSL の配下（level 1）が展開済みで並んでいる。値がずれると
    glyph の外を押すことになり、展開ではなく行の選択＋ナビゲーションになる。

.PARAMETER Expand
    none  … 座標と行数を出すだけ（既定）
    keys  … ツリーへフォーカスを移し Home/End+↓ で対象行へ、→ で展開する
    click … 対象行の展開トグル glyph のクライアント座標を計算してクリックする

.PARAMETER ExpandWaitSec
    展開ジョブ（Concurrent レーン）の完了を待つ上限秒。行数が増え、かつ変化が止まるまで待つ。

.PARAMETER Capture
    PrintWindow のキャプチャ PNG の書き出し先。指定すると画像座標の対応も検算できる。

.PARAMETER GroundTruthCsidl
    展開結果と突き合わせる OS 側の件数を、この CSIDL のシェルフォルダーから**同じタイミングで**
    数える（10 = ごみ箱）。ごみ箱の中身は分単位で変わるので、別々に採った数字を比べてはいけない。

.PARAMETER SettleMs
    自分で起動したときに、窓が出てから測り始めるまでの待ち時間。既定 4000。

.PARAMETER Wait
    他インスタンスが動いていたら終了を待ってから起動する（既定は中止）。

.PARAMETER WaitTimeoutSec
    `-Wait` で他インスタンスの終了を待つ上限秒。既定 300。

.PARAMETER KeepOpen
    計測後もアプリを起動したままにする。**呼び出し元のシェルはアプリが終了するまで戻らない**
    （アプリが標準出力を継承するため）。起動しっぱなしにして後から `-AttachPid` したいなら、
    アプリ側を `Start-Process -RedirectStandardOutput <file> -PassThru` で別に起こしてから attach する。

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
# System.Drawing は PowerShell 側で先に読み込ませ、その実体を Add-Type へ渡す
# （Drawing.Common → Primitives → GdiPlus と参照が芋づるで要るため。driver.ps1 と同じ手当て）。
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

  // PER_MONITOR_AWARE_V2。GetWindowRect が仮想化された座標を返さないよう最初に呼ぶ。
  public static void Dpi() { SetProcessDpiAwarenessContext((IntPtr)(-4)); }

  // 子コントロール一覧。1 行 = "id|class|visible|L|T|R|B"（スクリーン座標）。
  // コールバックから外へ値を持ち出せないので、静的な StringBuilder へ溜めて後で返す。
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

  // WM_GETTEXT。GetWindowTextW はプロセス跨ぎのコントロールに効かないが、こちらは USER32 が
  // マーシャルするので通る。
  public static string TextOf(IntPtr h) {
    var sb = new StringBuilder(4096);
    SendMessageW(h, 0x000D, (IntPtr)sb.Capacity, sb);
    return sb.ToString();
  }

  // PrintWindow(PW_RENDERFULLCONTENT)。画面キャプチャ（BitBlt）はこの環境では真っ黒になり、
  // 以後の PrintWindow まで汚染するので使わない。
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

# --- ソースと一致させる定数（src/presentation/itemviews/item_list_view.rs:96-108） -------------
# 96 DPI 基準の論理値。ここを実測ではなくソースの定数から起こすのが要点で、
# 画像を判読しないぶん「見えているから合っている」型の誤読が起こらない。
$ROW_HEIGHT       = 20   # scale される
$INDENT_PER_LEVEL = 16   # scale される
$CHECKBOX_SIZE    = 13   # scale される（展開トグル glyph はチェックボックスと同じ矩形）
$CELL_PADDING     = 4    # ★ checkbox_rect / name_cell_geometry では scale されない
$ICON_SIZE        = 16   # scale される（名前セルのアイコン）
$COL_MIN_WIDTH    = 40   # scale される（名前テキストへ残す最小幅 = 頭打ちの根拠, #1907）
$TREE_HEADER_H    = 0    # build_tree_metrics は header_height = 0

$WM_KEYDOWN = 0x0100; $WM_KEYUP = 0x0101
$WM_LBUTTONDOWN = 0x0201; $WM_LBUTTONUP = 0x0202
$MK_LBUTTON = 1
$VK_HOME = 0x24; $VK_END = 0x23; $VK_DOWN = 0x28; $VK_RIGHT = 0x27
$WM_VSCROLL = 0x0115
$SB_LINEUP = 0; $SB_LINEDOWN = 1
$SB_VERT = 1; $SIF_ALL = 0x17

$ID_ADDRESS_BAR = 1; $ID_STATUS_BAR = 3; $ID_TREE_VIEW = 4

function Get-NfInstances {
    @(Get-CimInstance Win32_Process -Filter "Name='nextfiler.exe'" | Select-Object ProcessId, ExecutablePath)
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

# 可視ツリーの総行数。ビューは update_scrollbar で nMax = content_height() = 総行数 × 行高 を
# 入れている（src/presentation/itemviews/item_list_view.rs / layouter.rs）。GetScrollInfo は
# ポインタを運ばないのでクロスプロセスでも読める。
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

# 対象行を可視範囲へ入れる。
#
# `row_rect` は画面外の y を返し得る契約なので、`row * row_h - nPos` をそのままクリックすると
# **窓の外を押して no-op になる**。no-op はアドレスバーも行数も動かさないため、後段のどの
# 判定にも引っかからず「任意の行を展開できた」ような出力だけが残る。ここで必ず可視化する。
#
# スクロールは `WM_VSCROLL` の `SB_LINEUP`/`SB_LINEDOWN`（`handle_vscroll` が 1 通ごとに
# ちょうど行高ぶん動かす）で行う。必要段数をまとめて Post してから読み直し、収束するまで繰り返す。
#
# **ビューポート高に `nPage` を使ってはいけない。** `SetScrollInfo` は `nPage` を範囲サイズ+1 へ
# 丸めるので、内容が窓より短いときは実際のクライアント高より小さい値が返る（実測: クライアント
# 528px に対し nPage=451）。実寸は `GetClientRect` から採る（ツリーはヘッダー無し）。
function Set-RowVisible([IntPtr]$tree, [int]$rowIndex, [int]$rowH, [int]$clientH) {
    for ($attempt = 0; $attempt -lt 8; $attempt++) {
        $si = Get-TreeRowCount $tree $rowH
        if (-not $si) { throw "GetScrollInfo が失敗した" }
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
    throw ("行 $rowIndex を可視範囲へ入れられなかった (row_y=$rowY client_h=$clientH nPos=$($si.NPos))。" +
        "窓の外へクリックを送ると no-op になり、何も起きていないのに成功に見える。")
}

# OS 側の独立した観測点。アプリの読みに一切依存しない数を、アプリを測ったのと同じ瞬間に採る。
# ツリーに出るのは `is_dir()` の項目だけなので、突き合わせる相手は IsFolder の件数。
function Get-ShellFolderCounts([int]$csidl) {
    $shell = New-Object -ComObject Shell.Application
    $items = $shell.NameSpace($csidl).Items()
    $folders = @($items | Where-Object { $_.IsFolder })
    [pscustomobject]@{ Total = $items.Count; Folders = $folders.Count }
}

# Win32 のフォーカスを対象の子窓へ移す。移さずに WM_KEYDOWN を投げても無反応になる。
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
# 起動 / attach
# ---------------------------------------------------------------------------
$proc = $null
$startedByUs = $false

if ($AttachPid -gt 0) {
    $proc = Get-Process -Id $AttachPid -ErrorAction Stop
    if ($proc.ProcessName -notlike 'nextfiler*') {
        throw "pid=$AttachPid は NextFiler ではない (name=$($proc.ProcessName))"
    }
} else {
    if (-not (Test-Path $Exe)) { throw "exe not found: $Exe  (cargo build してから実行する)" }
    $exeFull = (Resolve-Path $Exe).ProviderPath

    # 単一インスタンス IPC (#487)。先行インスタンスが居ると起動は引数を転送して即終了し、
    # 窓が出ない／他人の窓を測る、になる。他人を kill はしない。
    $existing = Get-NfInstances
    if ($existing.Count -gt 0) {
        $lines = ($existing | ForEach-Object { "  pid=$($_.ProcessId) $($_.ExecutablePath)" }) -join "`n"
        if (-not $Wait) {
            throw "NextFiler が既に起動している。-Wait で終了を待つか、-AttachPid で接続する。`n$lines"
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
        if ($resolved.Provider.Name -ne 'FileSystem') { throw "StartPath はローカルの実ディレクトリのみ: $StartPath" }
        $psi.ArgumentList.Add($resolved.ProviderPath)
    }
    $proc = [System.Diagnostics.Process]::Start($psi)
    $startedByUs = $true
    Write-Output "launched pid=$($proc.Id)"
}

try {
    # --- メイン窓 -----------------------------------------------------------
    $main = [IntPtr]::Zero
    $deadline = [DateTime]::UtcNow.AddSeconds(20)
    while ([DateTime]::UtcNow -lt $deadline) {
        Start-Sleep -Milliseconds 200
        $proc.Refresh()
        if ($startedByUs -and $proc.HasExited) {
            throw "window が出る前にプロセスが終了した (exit=$($proc.ExitCode))。単一インスタンス転送か起動時 panic を疑う。"
        }
        if ($proc.MainWindowHandle -ne [IntPtr]::Zero) { $main = $proc.MainWindowHandle; break }
    }
    if ($main -eq [IntPtr]::Zero) { throw "no main window within timeout" }
    if ($startedByUs) { Start-Sleep -Milliseconds $SettleMs }

    # --- 座標系の対応 -------------------------------------------------------
    # PrintWindow の画像は window rect（非クライアント込み）を写す。したがって画像座標の
    # 原点は client rect ではなく window rect の左上。ここを取り違えると枠 + タイトルバー
    # のぶんだけ縦にズレる。
    $wr = New-Object NfProbe+RECT; [void][NfProbe]::GetWindowRect($main, [ref]$wr)
    $cr = New-Object NfProbe+RECT; [void][NfProbe]::GetClientRect($main, [ref]$cr)
    $origin = New-Object NfProbe+POINT
    [void][NfProbe]::ClientToScreen($main, [ref]$origin)

    Write-Output "main_hwnd=$([long]$main)"
    Write-Output "main_window_rect=($($wr.L),$($wr.T))-($($wr.R),$($wr.B))"
    Write-Output "main_client_size=$($cr.R - $cr.L)x$($cr.B - $cr.T)"
    Write-Output "main_client_origin_screen=($($origin.X),$($origin.Y))"
    Write-Output ("nonclient_offset=({0},{1})  # client 座標 → 画像座標はこの分だけずれる" -f `
        ($origin.X - $wr.L), ($origin.Y - $wr.T))

    $children = Get-Children $main
    Write-Output "--- children (screen rect / image rect) ---"
    foreach ($c in $children) {
        Write-Output ("id={0,-3} cls={1,-26} vis={2} screen=({3},{4})-({5},{6}) image=({7},{8})" -f `
            $c.Id, $c.Class, [int]$c.Visible, $c.L, $c.T, $c.R, $c.B, ($c.L - $wr.L), ($c.T - $wr.T))
    }

    $tree = ($children | Where-Object { $_.Id -eq $ID_TREE_VIEW -and $_.Visible } | Select-Object -First 1)
    if (-not $tree) { throw "ツリー(ctrl id $ID_TREE_VIEW)が見つからない" }
    $treeHwnd = $tree.Hwnd
    $addr = ($children | Where-Object { $_.Id -eq $ID_ADDRESS_BAR } | Select-Object -First 1)
    $status = ($children | Where-Object { $_.Id -eq $ID_STATUS_BAR } | Select-Object -First 1)

    # --- ツリーの幾何 -------------------------------------------------------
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
    if (-not $before) { throw "GetScrollInfo が失敗した（ツリーの行数を読めない）" }
    Write-Output "rows_before=$($before.Rows) (nMax=$($before.NMax) nPage=$($before.NPage) nPos=$($before.NPos))"

    # 対象行。負値は末尾から。
    $rowIndex = if ($TreeRow -lt 0) { $before.Rows + $TreeRow } else { $TreeRow }
    if ($rowIndex -lt 0 -or $rowIndex -ge $before.Rows) {
        throw "TreeRow=$TreeRow は範囲外 (rows=$($before.Rows))"
    }

    # 総行数の範囲内でも、スクロール位置によっては窓の外にある。可視化してから nPos を採り直す。
    $before = Set-RowVisible $treeHwnd $rowIndex $rowH $treeClientH
    Write-Output "scroll_pos=$($before.NPos) (行 $rowIndex を可視範囲へ入れた後)"

    # 展開トグル glyph の矩形。x は階層に依存する（`click_in_expander` は行の `roles.level` を
    # `name_cell_geometry` へ渡す）ので、対象行の階層を `-TreeLevel` で必ず合わせること。ずれると
    # glyph の外＝行本体を押すことになり、展開ではなく選択＋ナビゲーションになる。
    #   left = col_x(0) + CELL_PADDING + indent            ※ CELL_PADDING は DPI 非スケール
    #   top  = row_y + (row_h - glyph) / 2
    #
    # **インデントは頭打ちになる（#1907）。** 名前テキストへ最小幅を残す位置で止まるので、
    # 深い階層では `level * indent_per_level` をそのまま使うと glyph より右を押す。
    #   indent    = min(level * indent_per_level, max_indent)
    #   max_indent = col_width - CELL_PADDING - fixed - min_text
    #   fixed      = CELL_PADDING + glyph + CELL_PADDING + icon + CELL_PADDING
    #   min_text   = COL_MIN_WIDTH(40) * dpi / 96
    # ツリーの col_width はクライアント幅（`sync_tree_column_width`）。
    $icon = & $scale $ICON_SIZE
    $fixed = $CELL_PADDING + $glyph + $CELL_PADDING + $icon + $CELL_PADDING
    $minText = & $scale $COL_MIN_WIDTH
    $maxIndent = [math]::Max($treeClientW - $CELL_PADDING - $fixed - $minText, 0)
    $indent = [math]::Min($TreeLevel * $indentPer, $maxIndent)
    if ($indent -lt $TreeLevel * $indentPer) {
        Write-Output "note: level $TreeLevel のインデントは頭打ち（$($TreeLevel * $indentPer) -> $indent, #1907）"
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
    # 検算用: 同じ点を画像座標へ写す（キャプチャと突き合わせられる）
    $p = New-Object NfProbe+POINT; $p.X = $glyphCx; $p.Y = $glyphCy
    [void][NfProbe]::ClientToScreen($treeHwnd, [ref]$p)
    Write-Output ("expander_center_screen=($($p.X),$($p.Y)) image=({0},{1})" -f ($p.X - $wr.L), ($p.Y - $wr.T))

    $addrBefore = if ($addr) { [NfProbe]::TextOf($addr.Hwnd) } else { $null }
    if ($addr) { Write-Output "address_before=$addrBefore" }
    if ($status) { Write-Output "status_before=$([NfProbe]::TextOf($status.Hwnd))" }

    # --- 展開 ---------------------------------------------------------------
    if ($Expand -ne 'none') {
        Write-Output "--- expand ($Expand) ---"
        # ground truth は展開の**直前と直後で挟む**。アプリが列挙した瞬間と OS を数えた瞬間は
        # ずれるので、その間に対象が動くと正しい実装でも不一致になり、逆向きの変化なら不具合を
        # 隠す。両端が一致したときだけ判定する。
        $gtBefore = if ($GroundTruthCsidl -ge 0) { Get-ShellFolderCounts $GroundTruthCsidl } else { $null }
        if ($gtBefore) { Write-Output "ground_truth_before=$($gtBefore.Folders) (total=$($gtBefore.Total))" }
        if ($Expand -eq 'keys') {
            $focused = Set-Win32Focus $treeHwnd
            Write-Output "focus_hwnd=$([long]$focused) (tree=$([long]$treeHwnd))"
            if ($focused -ne $treeHwnd) { throw "ツリーへフォーカスが移っていない。キーは届かない。" }
            if ($TreeRow -eq -1) {
                Send-Key $treeHwnd $VK_END      # 末尾ノードへ
            } else {
                Send-Key $treeHwnd $VK_HOME
                for ($i = 0; $i -lt $rowIndex; $i++) { Send-Key $treeHwnd $VK_DOWN }
            }
            # 選択 → ナビゲーションは非同期（ILVN_TREE_SELECTION_CHANGED → navigate_to_path）。
            # キー直後に読むと前の場所が返る。
            Start-Sleep -Milliseconds 2000
            if ($addr) { Write-Output "address_on_target=$([NfProbe]::TextOf($addr.Hwnd))" }
            Send-Key $treeHwnd $VK_RIGHT        # 未展開なら展開（tree_expand_or_child）
        } else {
            Send-Click $treeHwnd $glyphCx $glyphCy
        }

        # 展開ジョブは Concurrent レーンのワーカーで走る。固定 sleep ではなく
        # 「増えて、かつ変化が止まる」までポーリングする。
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

        # 座標クリックで glyph を外すと、無反応にはならず**行本体のクリック**になる。行本体は
        # 選択＋ナビゲーションで、ナビゲーション追随（sync_tree_with_current_path）が同じノードを
        # 展開するため、**行数だけ見ると成功と見分けが付かない**（実測）。
        # トグルのクリックは選択を動かさない（on_tree_toggle の select=false）ので、
        # **アドレスバーが変わっていないこと**が「glyph に当たった」の判定条件になる。
        if ($Expand -eq 'click' -and $addr) {
            $addrNow = [NfProbe]::TextOf($addr.Hwnd)
            Write-Output "address_after=$addrNow"
            if ($addrNow -ne $addrBefore) {
                Write-Output "WARNING: glyph を外して行本体をクリックした（address: $addrBefore -> $addrNow）。"
                Write-Output "         行数が増えていてもトグルは押せていない。-TreeLevel を対象行の階層に合わせる。"
            }
        }

        if ($gtBefore) {
            $gtAfter = Get-ShellFolderCounts $GroundTruthCsidl
            Write-Output "ground_truth_after=$($gtAfter.Folders) (total=$($gtAfter.Total))"
            if ($gtBefore.Folders -ne $gtAfter.Folders) {
                # 判定できるふりをしない。ごみ箱は分単位で動くので、これは普通に起こる。
                Write-Output ("match=INDETERMINATE  # ground truth が展開中に {0} -> {1} と変化した。" -f `
                    $gtBefore.Folders, $gtAfter.Folders)
                Write-Output "         対象が静止している状態で再実行する。"
            } else {
                Write-Output ("match={0}" -f (($after.Rows - $before.Rows) -eq $gtAfter.Folders))
            }
        }

        if ($Expand -eq 'keys') {
            # 展開直後は対象ノードが選択のまま。→ をもう 1 度で先頭の子へ移り、
            # アドレスバーが子のパスを返すかを見る（件数とは独立の 2 本目の観測点）。
            Send-Key $treeHwnd $VK_RIGHT
            Start-Sleep -Milliseconds 1500
            if ($addr) { Write-Output "address_first_child=$([NfProbe]::TextOf($addr.Hwnd))" }
            if ($status) { Write-Output "status_first_child=$([NfProbe]::TextOf($status.Hwnd))" }
        }
    }

    if ($Capture) {
        # 相対パスだけカレントから解決する（Join-Path は絶対パスを連結してしまう）。
        $capturePath = [System.IO.Path]::GetFullPath($Capture, (Get-Location -PSProvider FileSystem).ProviderPath)
        $ok = [NfProbe]::CaptureTo($main, $capturePath)
        Write-Output "printwindow_ok=$ok capture=$capturePath"
    }
}
finally {
    # kill は自分が起動した PID だけ。attach 時は決して落とさない（他セッションの検証を潰す）。
    if ($startedByUs) {
        if ($KeepOpen) {
            Write-Output "left running pid=$($proc.Id) (stop later: Stop-Process -Id $($proc.Id))"
        } else {
            Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
            Write-Output "stopped pid=$($proc.Id)"
        }
    }
}
