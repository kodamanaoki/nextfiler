# #1672 の実機検証: ごみ箱の項目を Enter で開いたときに何が起きるかを機械判定する。
#
# 観測点（キャプチャ判読に頼らない）:
#   - アドレス ComboBox（ctrl id 1）の WM_GETTEXT ... 遷移したか
#   - ステータスバー（ctrl id 3）の WM_GETTEXT ... 何件の一覧を見ているか
#   - トップレベル窓のクラス列挙 ... `#32770`（モーダル）/ `NextFilerToast`（トースト）
#
# 使い方:
#   pwsh -File tools/probe_recycle_open.ps1 -Exe <path> [-Query <名前>] [-Label <見出し>]
#   -Query を渡すと `search://shell://::{645FF040-…}?q=<名前>` で起動する（#1586 の経路。
#   ごみ箱の一覧は外から VK_HOME/VK_UP でカーソルを動かせないので、結果を 1 件に絞って
#   行選択の問題ごと消す）。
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
# `$RequireVisible` は一覧（id=5）用。単一ペイン時代の**非可視の残骸**があるため。
# 逆にアドレス ComboBox（id=1）はパンくずモードでは非可視だが現在地に追随するので、
# 可視性で絞ると掴めず「遷移していない」と誤読する（両方 '' で一致してしまう）。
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
# 静的子（Static）の文言を全部読む。モーダルの本文はここに載る。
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

$argv = if ($Query) { "search://shell://$BIN`?q=$Query" } else { $BIN }
$log = Join-Path $env:TEMP "probe1672-$Label.log"
Write-Host "=== $Label ==="
Write-Host "argv: $argv"

$proc = Start-Process -FilePath $Exe -ArgumentList $argv -PassThru `
    -RedirectStandardOutput $log -RedirectStandardError "$log.err"
try {
    # メイン窓が出るまで待つ
    $main = [IntPtr]::Zero
    for ($i = 0; $i -lt 100; $i++) {
        Start-Sleep -Milliseconds 200
        $w = Get-TopLevel $proc.Id | Where-Object { $_.Class -eq 'NextFilerMainWindow' } | Select-Object -First 1
        if ($w) { $main = $w.H; break }
    }
    if ($main -eq [IntPtr]::Zero) { throw "メイン窓が出なかった" }

    # 先行モーダル（更新チェックの失敗など）はコマンドを飲むので先に確認する
    $pre = Get-TopLevel $proc.Id | Where-Object { $_.Class -eq '#32770' }
    if ($pre) {
        foreach ($d in $pre) { Write-Host "  [先行モーダル] $($d.Title): $(Get-DialogText $d.H)" }
        throw "操作前にモーダルが出ている。手順を中止する。"
    }

    $addrHwnd = Get-Child $main 1 $false
    $statusHwnd = Get-Child $main 3 $false
    $listHwnd = Get-Child $main 5 $true
    if ($addrHwnd -eq [IntPtr]::Zero) { throw "アドレス ComboBox（ctrl id 1）が見つからない" }
    if ($listHwnd -eq [IntPtr]::Zero) { throw "一覧（ctrl id 5）が見つからない" }

    # 列挙が落ち着くまで、ステータスバーが変化しなくなるのを待つ（件数を早取りしない）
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

    # 一覧へ Win32 フォーカスを移してから Enter を Post する
    $selfTid = [W]::GetCurrentThreadId()
    $appTid = [W]::GetWindowThreadProcessId($main, [ref]$null)
    [void][W]::AttachThreadInput($selfTid, $appTid, $true)
    [void][W]::SetFocus($listHwnd)
    $focus = [W]::GetFocus()
    [void][W]::AttachThreadInput($selfTid, $appTid, $false)
    Write-Host "  focus moved to list: $($focus -eq $listHwnd)"

    [void][W]::PostMessageW($listHwnd, 0x0100, [IntPtr]0x0D, [IntPtr]0)   # WM_KEYDOWN VK_RETURN
    [void][W]::PostMessageW($listHwnd, 0x0101, [IntPtr]0x0D, [IntPtr]0)   # WM_KEYUP

    # トーストの寿命は 3000ms。窓の列挙は早めに何度も取る。
    $sawToast = $false; $modals = @(); $shot = ""
    for ($i = 0; $i -lt 12; $i++) {
        Start-Sleep -Milliseconds 250
        $tops = Get-TopLevel $proc.Id
        $t = @($tops | Where-Object { $_.Class -eq 'NextFilerToast' })
        if ($t.Count -gt 0) {
            $sawToast = $true
            # 文言はクロスプロセスでは読めないので、トースト窓だけを撮る（480x84 程度）。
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
