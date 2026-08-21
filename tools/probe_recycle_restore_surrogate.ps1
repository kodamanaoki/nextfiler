# #1785 の実機検証: ごみ箱ビューの行から「復元」を実行して、妥当な UTF-16 でない名前の項目が
# 元の場所へ戻ることを機械判定する。
#
# なぜ実機で測るか: 突き合わせに渡るパスの綴りが**入口で違う**。Undo は削除時に捕捉した生の
# UTF-16 だが、ビューの行は `ShellFileSystem` が `String::from_utf16_lossy` で組むので
# `U+FFFD` へ潰れている（#1789）。単体・ライブテストで捕捉パス側だけを見ていると、実機の
# 主経路が直っていなくても緑になる。
#
# 観測点（キャプチャ判読に頼らない）:
#   - 元のファイルが復元されたか ... `Test-Path` （これが本題）
#   - ステータスバー（ctrl id 3）の WM_GETTEXT ... 対象が 1 件に絞れているか
#   - トップレベル窓のクラス列挙 ... `#32770`（モーダル）/ `NextFilerToast`（失敗トースト）
#
# 「復元」に既定キーは無いので、`target/debug/config.toml` の `[keybindings]` で一時的に
# `F9` へ割り当てる（**メニュー id は宣言順の自動採番なので `WM_COMMAND` へ数値を書かない**、
# #1158/#1440）。元の config は退避して必ず戻す。
#
# 使い方:
#   pwsh -File tools/probe_recycle_restore_surrogate.ps1 -Exe target/debug/nextfiler.exe
#
# #1785 の実測（この開発機）:
#   修正版 + 未対サロゲート名 ... restored=True（`1 項目` → `0 項目`・モーダルもトーストも無し）
#   修正版 + `-AsciiControl`  ... restored=True（通常名の回帰なし）
#   対照ビルド（修正前）      ... restored=False ＋ モーダル
#                                「restore - エラー / ごみ箱から戻せなかった項目があります（1 件）」
param(
    [Parameter(Mandatory = $true)][string]$Exe,
    # 束縛の仕組み自体を確かめるための逃がし（例: new-folder ならダイアログが出る）。
    [string]$BindCommand = "restore",
    # 対照: 通常名（ASCII のみ）で同じ手順を踏む。ここが成功して未対サロゲート側だけ失敗するなら
    # 原因は #1785 に在る。両方失敗するなら原因はこの経路の別の場所に在る。
    [switch]$AsciiControl
)

$ErrorActionPreference = "Stop"
$BIN = "::{645FF040-5081-101B-9F08-00AA002F954E}"
# **タグは実行ごとに一意にする。** 前の回の残骸が検索に混ざると、復元されるのは別の行に
# なりうる（実際にそれで「復元されない」と誤読した）。1 件に絞れていることは
# ステータスバーの件数でも確かめる。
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

# 他セッションのインスタンスが居ると argv が単一インスタンス IPC で転送される。**他人は殺さず
# 空くまで待つ**（別 worktree の検証が走っていることがある）。
for ($i = 0; $i -lt 240; $i++) {
    $existing = @(Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.ProcessName -like 'nextfiler*' })
    if ($existing.Count -eq 0) { break }
    if ($i -eq 0) { Write-Host "  他インスタンス待ち（PID: $($existing.Id -join ','))" }
    Start-Sleep -Seconds 5
}
$existing = @(Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.ProcessName -like 'nextfiler*' })
if ($existing.Count -gt 0) {
    throw "nextfiler が起動したまま空かなかった（PID: $($existing.Id -join ',')）。単一インスタンス転送を避けるため中止します。"
}

# --- 対象を作ってごみ箱へ送る -------------------------------------------------
# 名前の**拡張子**に未対サロゲートを置く。ごみ箱の `$R` 名が元の名前から引き継ぐのはここだけ
# （実測）なので、これ以外の置き方では不正な UTF-16 がごみ箱内パスへ入らない。
$dir = Join-Path $env:TEMP "dir_$TAG"
New-Item -ItemType Directory -Path $dir | Out-Null
$ext = if ($AsciiControl) { "txt" } else { [char]0xD83D + "txt" }
$target = Join-Path $dir "$TAG.$ext"
[System.IO.File]::WriteAllBytes($target, [byte[]](1, 2, 3))
Add-Type -AssemblyName Microsoft.VisualBasic
[Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile($target, 'OnlyErrorDialogs', 'SendToRecycleBin')
if (Test-Path -LiteralPath $target) { throw "ごみ箱へ送れなかった: $target" }
Write-Host "trashed: $target"

# --- 「復元」を F9 へ一時割当 -------------------------------------------------
$exeFull = (Resolve-Path $Exe).Path
$cfg = Join-Path (Split-Path -Parent $exeFull) "config.toml"
$cfgBak = "$cfg.probe1785.bak"
$hadCfg = Test-Path -LiteralPath $cfg
if ($hadCfg) { Copy-Item -LiteralPath $cfg -Destination $cfgBak -Force }
"[keybindings]`n`"F9`" = `"$BindCommand`"`n" | Set-Content -LiteralPath $cfg -Encoding utf8

$restored = $false
$proc = $null
try {
    # 検索で 1 件に絞る（ごみ箱の一覧は外から VK_HOME/VK_UP でカーソルを動かせないため）。
    # 選択が無いときは**フォーカス行 1 件へフォールバック**する（`Pane::get_selected_items`）
    # ので、行を選び直さなくてもこの 1 件が対象になる。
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
    if ($main -eq [IntPtr]::Zero) { throw "メイン窓が出なかった" }

    $pre = Get-TopLevel $proc.Id | Where-Object { $_.Class -eq '#32770' }
    if ($pre) {
        foreach ($d in $pre) { Write-Host "  [先行モーダル] $($d.Title): $(Get-DialogText $d.H)" }
        throw "操作前にモーダルが出ている。手順を中止する。"
    }

    $statusHwnd = Get-Child $main 3 $false
    # 一覧は検索ビューの用意が済むまで現れないことがあるので、出るまで待つ。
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
        Write-Host ("  子コントロール: " + ($script:inv -join " / "))
        throw "一覧（ctrl id 5）が見つからない"
    }

    # 検索が落ち着くまで、ステータスバーが変化しなくなるのを待つ（件数を早取りしない）。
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
    # 対象が 1 件に絞れていないと、復元されるのは別の行になりうる。
    if ($statusBefore -notmatch '(^|\D)1 項目') {
        throw "検索結果が 1 件に絞れていない（status='$statusBefore'）。残骸が混ざっている可能性。"
    }

    # 一覧へ Win32 フォーカスを移してから F9 を Post する。
    $selfTid = [W]::GetCurrentThreadId()
    $appTid = [W]::GetWindowThreadProcessId($main, [ref]$null)
    [void][W]::AttachThreadInput($selfTid, $appTid, $true)
    [void][W]::SetFocus($listHwnd)
    $focus = [W]::GetFocus()
    [void][W]::AttachThreadInput($selfTid, $appTid, $false)
    Write-Host "  focus moved to list: $($focus -eq $listHwnd)"

    [void][W]::PostMessageW($listHwnd, 0x0100, [IntPtr]$VK_F9, [IntPtr]0)   # WM_KEYDOWN
    [void][W]::PostMessageW($listHwnd, 0x0101, [IntPtr]$VK_F9, [IntPtr]0)   # WM_KEYUP

    # 復元は非同期ジョブなので、実体の出現をポーリングで待つ。トーストの寿命は 3000ms。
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
        Write-Host "  !! 復元されなかったので $dir とごみ箱の項目（$TAG）が残っている。手で片付けること。"
    }
}
