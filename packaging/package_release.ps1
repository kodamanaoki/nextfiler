<#
.SYNOPSIS
    リリース成果物の zip を組む（#1513）。

.DESCRIPTION
    `nextfiler-<タグ>-x64.zip` を作る。同梱物の一覧は packaging/contents.txt にあり、
    このスクリプトと tests/release_package_test.rs の両方がそれを読む。

    ワークフロー（.github/workflows/release.yml）から呼ぶが、ローカルでも同じものを
    作れる——**タグを打たないと確かめられない形にすると、実機で確認できるのが
    「配ったあと」だけになる。**

        cargo build --release
        pwsh packaging/package_release.ps1

.PARAMETER Version
    zip の名前に入るバージョン。省略すると Cargo.toml の version に `v` を付けたもの。

.PARAMETER ExePath
    同梱する実行ファイル。省略すると target/release/nextfiler.exe。

.PARAMETER GeneratorPath
    ライセンス告知の生成器。省略すると target/release/gen_third_party_licenses.exe を探し、
    無ければ `cargo run` で作る。

.PARAMETER OutDir
    zip と作業用ディレクトリの置き場所。省略すると target/release/package。
#>
[CmdletBinding()]
param(
    [string]$Version,
    [string]$ExePath,
    [string]$GeneratorPath,
    [string]$OutDir
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

if (-not $Version) {
    $line = Select-String -Path (Join-Path $repoRoot 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' |
        Select-Object -First 1
    if (-not $line) { throw 'Cargo.toml から version を読めない' }
    $Version = 'v' + $line.Matches[0].Groups[1].Value
}
# タグ名がそのままファイル名になる。git のタグは `/` を含められるので、ここで弾かないと
# 「zip ができない」ではなく「別の場所へ作られる」という分かりにくい壊れ方をする。
if ($Version -notmatch '^[A-Za-z0-9._-]+$') {
    throw "zip の名前に使えないバージョン: $Version（英数字と . _ - だけ）"
}
if (-not $ExePath) { $ExePath = Join-Path $repoRoot 'target\release\nextfiler.exe' }
if (-not $OutDir) { $OutDir = Join-Path $repoRoot 'target\release\package' }
if (-not $GeneratorPath) { $GeneratorPath = Join-Path $repoRoot 'target\release\gen_third_party_licenses.exe' }

if (-not (Test-Path -LiteralPath $ExePath)) {
    throw "実行ファイルが無い: $ExePath（先に cargo build --release を実行すること）"
}

# --- C ランタイムが静的リンクされていること（#2824） -----------------------------
#
# 動的リンクの exe は Visual C++ 再頒布可能パッケージが無い環境で起動しない。開発機には
# 大抵入っているので、配る前に気付く機会がここしか無い。zip の中の exe と単体で添付する
# exe は同じファイル（release.yml）なので、1 回見れば両方を守れる。
# 判定の規則は tests/crt_static_test.rs と同じ。

function Get-ImportedDlls {
    param([byte[]]$Bytes)
    $pe = [BitConverter]::ToInt32($Bytes, 0x3C)
    if ([BitConverter]::ToUInt32($Bytes, $pe) -ne 0x00004550) { throw 'PE シグネチャが無い' }
    $coff = $pe + 4
    $sectionCount = [BitConverter]::ToUInt16($Bytes, $coff + 2)
    $optional = $coff + 20
    if ([BitConverter]::ToUInt16($Bytes, $optional) -ne 0x20B) { throw 'PE32+ ではない' }
    $sections = $optional + [BitConverter]::ToUInt16($Bytes, $coff + 16)
    $dataDirectory = $optional + 112

    $toOffset = {
        param([long]$Rva)
        for ($i = 0; $i -lt $sectionCount; $i++) {
            $header = $sections + $i * 40
            $virtualSize = [BitConverter]::ToUInt32($Bytes, $header + 8)
            $virtualAddress = [BitConverter]::ToUInt32($Bytes, $header + 12)
            $rawSize = [BitConverter]::ToUInt32($Bytes, $header + 16)
            $rawPointer = [BitConverter]::ToUInt32($Bytes, $header + 20)
            if ($Rva -ge $virtualAddress -and $Rva -lt $virtualAddress + [Math]::Max($virtualSize, $rawSize)) {
                return [int]($Rva - $virtualAddress + $rawPointer)
            }
        }
        throw "RVA $Rva がどのセクションにも入っていない"
    }

    $names = @()
    # (データディレクトリの番号, 記述子の大きさ, 記述子の中の名前 RVA の位置)。import と遅延 import。
    foreach ($kind in @(@(1, 20, 12), @(13, 32, 4))) {
        $rva = [BitConverter]::ToUInt32($Bytes, $dataDirectory + $kind[0] * 8)
        if ($rva -eq 0) { continue }
        $descriptor = & $toOffset $rva
        while ($true) {
            $nameRva = [BitConverter]::ToUInt32($Bytes, $descriptor + $kind[2])
            if ($nameRva -eq 0) { break }
            $start = & $toOffset $nameRva
            $end = [Array]::IndexOf($Bytes, [byte]0, $start)
            $names += [Text.Encoding]::ASCII.GetString($Bytes, $start, $end - $start).ToLowerInvariant()
            $descriptor += $kind[1]
        }
    }
    return $names
}

$imports = @(Get-ImportedDlls -Bytes ([IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $ExePath).Path)))
# 読み方が壊れて 0 件になると、下の検査は無内容に通る。
if ($imports -notcontains 'kernel32.dll') {
    throw "実行ファイルの import 表を読めていない（kernel32.dll が見つからない）: $ExePath"
}
$dynamicCrt = @($imports | Where-Object { $_ -match '^(vcruntime|msvcp|ucrtbase|api-ms-win-crt-)' })
if ($dynamicCrt.Count -gt 0) {
    throw "C ランタイムが動的リンクされている: $($dynamicCrt -join ', ')（.cargo/config.toml の +crt-static が外れたか、環境変数 RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS がそれを上書きしている）"
}
Write-Host "C ランタイムの静的リンクを確認した（import $($imports.Count) 件に CRT の DLL なし）"

$stageName = "nextfiler-$Version-x64"
$stageRoot = Join-Path $OutDir $stageName
$zipPath = Join-Path $OutDir "$stageName.zip"

if (Test-Path -LiteralPath $stageRoot) { Remove-Item -LiteralPath $stageRoot -Recurse -Force }
if (Test-Path -LiteralPath $zipPath) { Remove-Item -LiteralPath $zipPath -Force }
New-Item -ItemType Directory -Path $stageRoot -Force | Out-Null

# --- 同梱物の一覧を読む ---------------------------------------------------------

$manifest = @()
foreach ($raw in Get-Content -LiteralPath (Join-Path $PSScriptRoot 'contents.txt') -Encoding UTF8) {
    $line = $raw.Trim()
    if ($line -eq '' -or $line.StartsWith('#')) { continue }
    # 区切りは ` -> `（前後に空白 1 つずつ）。**tests/release_package_test.rs と同じ規則に
    # 揃えてある**——片方だけ空白の揺れを許すと、通る書き方と通らない書き方ができる。
    $parts = $line -split ' -> ', 2
    if ($parts.Count -ne 2) { throw "contents.txt の行を読めない: $raw" }
    $manifest += [pscustomobject]@{ From = $parts[0].Trim(); To = $parts[1].Trim() }
}
if ($manifest.Count -eq 0) { throw 'contents.txt に同梱物が 1 つも書かれていない' }

# もとの側を先に見る。**行き先の綴りを変えれば通る形にしない**——`docs/dev/ -> docs-dev/`
# のような 1 行で、開発者向けドキュメントがまるごと配布物へ入る。
$developerOnly = @('docs/dev', '.claude', 'CLAUDE.md', '.github', 'src/', 'tests/', '.rs', 'Cargo.toml', 'Cargo.lock')
foreach ($item in $manifest) {
    if ($item.From -in @('(build)', '(generated)')) { continue }
    if ($item.From.StartsWith('docs/') -and -not $item.From.StartsWith('docs/user/')) {
        throw "利用者向けではないものを同梱しようとしている: $($item.From)"
    }
    if ($item.From.StartsWith('packaging/') -and $item.From -ne 'packaging/README.dist.md') {
        throw "梱包の道具を同梱しようとしている: $($item.From)"
    }
    foreach ($part in $developerOnly) {
        if ($item.From -like "*$part*") {
            throw "開発者向けのものを同梱しようとしている: $($item.From)（$part）"
        }
    }
}

# zip に入るはずのパス（zip 内のルートからの相対、区切りは /）。
$expected = New-Object System.Collections.Generic.List[string]

function Copy-Into {
    param([string]$Source, [string]$Destination)
    $full = Join-Path $stageRoot $Destination
    $parent = Split-Path -Parent $full
    if ($parent -and -not (Test-Path -LiteralPath $parent)) {
        New-Item -ItemType Directory -Path $parent -Force | Out-Null
    }
    Copy-Item -LiteralPath $Source -Destination $full -Force
    $expected.Add($Destination) | Out-Null
}

foreach ($item in $manifest) {
    switch ($item.From) {
        '(build)' {
            # ビルド成果物。今のところ実行ファイル 1 つだけ。
            if ($item.To -ne 'nextfiler.exe') { throw "見覚えのないビルド成果物: $($item.To)" }
            Copy-Into -Source $ExePath -Destination $item.To
        }
        '(generated)' {
            # 生成物。中身は下で作る（ここでは一覧にだけ載せる）。
            if ($item.To -ne 'THIRD-PARTY-LICENSES.md') { throw "見覚えのない生成物: $($item.To)" }
            $expected.Add($item.To) | Out-Null
        }
        default {
            $source = Join-Path $repoRoot ($item.From -replace '/', '\')
            if ($item.From.EndsWith('/')) {
                if (-not (Test-Path -LiteralPath $source -PathType Container)) {
                    throw "同梱するディレクトリが無い: $($item.From)"
                }
                $prefix = $item.To.TrimEnd('/')
                Get-ChildItem -LiteralPath $source -Recurse -File | ForEach-Object {
                    $relative = $_.FullName.Substring($source.TrimEnd('\').Length + 1) -replace '\\', '/'
                    Copy-Into -Source $_.FullName -Destination "$prefix/$relative"
                }
            }
            else {
                if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
                    throw "同梱するファイルが無い: $($item.From)"
                }
                Copy-Into -Source $source -Destination $item.To
            }
        }
    }
}

# 2 つのもとが同じ場所へ着地していないこと。**後から詰めたほうが前を上書きする**のに、
# 下の突き合わせは包含で見るので（同じ文字列が 2 つあっても「入っている」）気付けない。
# contents.txt に宣言した同梱物が黙ってリリースから消える形なので、ここで落とす。
# 展開後の一覧で見るのは、`docs/user/ -> docs/` のようなディレクトリの中身と、
# 直接指定したファイルがぶつかる場合も同じ事故になるため。
$collisions = @($expected | Group-Object | Where-Object { $_.Count -gt 1 })
if ($collisions.Count -gt 0) {
    throw "zip 内の同じ場所へ 2 つ以上のもとが着地する: $(($collisions | ForEach-Object { $_.Name }) -join ', ')"
}

# --- サードパーティーのライセンス告知を生成 -------------------------------------

$noticePath = Join-Path $stageRoot 'THIRD-PARTY-LICENSES.md'
if (Test-Path -LiteralPath $GeneratorPath) {
    & $GeneratorPath $noticePath $repoRoot
}
else {
    Write-Host "生成器が無いので cargo run で作る: $GeneratorPath"
    & cargo run --quiet --release --bin gen_third_party_licenses -- $noticePath $repoRoot
}
if ($LASTEXITCODE -ne 0) { throw "ライセンス告知の生成に失敗した（終了コード $LASTEXITCODE）" }
if (-not (Test-Path -LiteralPath $noticePath)) { throw 'ライセンス告知が生成されていない' }

# --- 詰める ---------------------------------------------------------------------

Compress-Archive -Path $stageRoot -DestinationPath $zipPath -CompressionLevel Optimal

# --- 中身を数える ---------------------------------------------------------------
#
# 「入るはずのものが入っている」（等式）と「入ってはいけないものが無い」（否定）の
# 両方を見る。等式だけだと contents.txt に開発者向けを足した瞬間に素通りし、否定だけだと
# 利用者向けドキュメントが丸ごと落ちても気付けない。

Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [System.IO.Compression.ZipFile]::OpenRead($zipPath)
try {
    $entries = @($archive.Entries |
        ForEach-Object { $_.FullName } |
        Where-Object { -not $_.EndsWith('/') })
}
finally {
    $archive.Dispose()
}

$prefix = "$stageName/"
$actual = @($entries | ForEach-Object {
    if (-not $_.StartsWith($prefix)) { throw "zip の直下が $stageName になっていない: $_" }
    $_.Substring($prefix.Length)
})

Write-Host ''
Write-Host "$zipPath の中身（$($actual.Count) 件）:"
$actual | Sort-Object | ForEach-Object { Write-Host "  $stageName/$_" }
Write-Host ''

$missing = @($expected | Where-Object { $actual -notcontains $_ })
$extra = @($actual | Where-Object { $expected -notcontains $_ })
if ($missing.Count -gt 0) { throw "zip に入っていない同梱物がある: $($missing -join ', ')" }
if ($extra.Count -gt 0) { throw "contents.txt に無いものが zip に入っている: $($extra -join ', ')" }

# 開発者向けのものとエージェント設定。contents.txt を書き換えても、ここは独立に落ちる。
$forbiddenParts = $developerOnly + @('packaging/')
$forbiddenNames = @('config.toml', 'gen_third_party_licenses.exe')
foreach ($entry in $actual) {
    foreach ($part in $forbiddenParts) {
        if ($entry -like "*$part*") { throw "開発者向けのものが zip に入っている: $entry（$part）" }
    }
    $leaf = $entry.Split('/')[-1]
    if ($forbiddenNames -contains $leaf) { throw "同梱してはいけないファイルが zip に入っている: $entry" }
    # zip の中にフォルダーは docs/ 1 つだけ。行き先の名前を変えても形が崩れる。
    if ($entry.Contains('/') -and -not $entry.StartsWith('docs/')) {
        throw "zip に docs/ 以外のフォルダーができている: $entry"
    }
}

# 利用者向けドキュメントが 1 本残らず入っていること。数が合っていても中身が別物では
# 意味が無いので、名前の集合で見る。
$userDocs = @(Get-ChildItem -LiteralPath (Join-Path $repoRoot 'docs\user') -Recurse -File |
    ForEach-Object { 'docs/' + ($_.FullName.Substring((Join-Path $repoRoot 'docs\user').Length + 1) -replace '\\', '/') })
$docsMissing = @($userDocs | Where-Object { $actual -notcontains $_ })
if ($docsMissing.Count -gt 0) {
    throw "利用者向けドキュメントが zip に入っていない: $($docsMissing -join ', ')"
}
$docsInZip = @($actual | Where-Object { $_.StartsWith('docs/') })
if ($docsInZip.Count -ne $userDocs.Count) {
    throw "zip の docs/ が $($docsInZip.Count) 件、docs/user/ が $($userDocs.Count) 件で食い違う"
}

Write-Host "同梱物の検査を通過した（$($actual.Count) 件、うち docs/ が $($docsInZip.Count) 件）"
Write-Host "できあがり: $zipPath"
