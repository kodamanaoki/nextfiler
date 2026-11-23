<#
.SYNOPSIS
    Assembles the zip of the release artifacts (#1513).

.DESCRIPTION
    Makes `nextfiler-<tag>-x64.zip`. The list of bundled items is in packaging/contents.txt,
    and both this script and tests/release_package_test.rs read it.

    It is called from the workflow (.github/workflows/release.yml), but the same thing can be
    made locally — **if it could be checked only by pushing a tag, the only time it could be
    confirmed on a real machine would be "after it has been handed out".**

        pwsh packaging/package_release.ps1

    It first runs the supply-chain gate (`cargo deny check`, #3203), so cargo-deny and network
    access (for the advisory database) are required, and no zip is made while the gate fails.
    It then builds the release itself (`cargo build --release --locked`) from the same checkout and
    packs only what that build produced, so the zip cannot carry an executable built from a
    different Cargo.lock than the one that was checked.

.PARAMETER Version
    The version that goes into the name of the zip. When omitted, the version in Cargo.toml
    with `v` in front of it.

.PARAMETER OutDir
    Where to put the zip and the working directory. When omitted, target/release/package.
#>
[CmdletBinding()]
param(
    [string]$Version,
    [string]$OutDir
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

if (-not $Version) {
    $line = Select-String -Path (Join-Path $repoRoot 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' |
        Select-Object -First 1
    if (-not $line) { throw 'cannot read the version from Cargo.toml' }
    $Version = 'v' + $line.Matches[0].Groups[1].Value
}
# The tag name becomes the file name as it is. A git tag can contain `/`, so unless it is rejected
# here, the failure is not "the zip is not made" but the confusing "it is made somewhere else".
if ($Version -notmatch '^[A-Za-z0-9._-]+$') {
    throw "a version that cannot be used in the name of the zip: $Version (only alphanumerics and . _ - are allowed)"
}
# --- Supply-chain gate (#3203) ---------------------------------------------------
#
# RustSec advisories, yanked crates and non-crates.io sources, with the policy in deny.toml. It is
# here and not in the workflow so that the manual release (release.md §6) is stopped by the same
# check: the gate travels with the script that makes the artifact. There is no switch to skip it —
# an advisory that has to ship anyway is accepted in deny.toml with a reason, which is the record.
if (-not (Get-Command cargo-deny -ErrorAction SilentlyContinue)) {
    throw 'cargo-deny is not installed (cargo install --locked cargo-deny); the release cannot be checked for advisories without it'
}
& cargo deny --manifest-path (Join-Path $repoRoot 'Cargo.toml') --locked check advisories bans sources
if ($LASTEXITCODE -ne 0) {
    throw "cargo deny check failed (exit code $LASTEXITCODE): fix the advisory, or accept it in deny.toml with a reason (docs/dev/development/supply_chain.md)"
}
Write-Host 'the supply-chain check (cargo deny: advisories, bans, sources) passed'

# --- Build from the checked Cargo.lock --------------------------------------------
#
# The gate checks this checkout's Cargo.lock, so the artifacts must come from a build of the same
# checkout, made here. Packing whatever exe happens to be in target/release would let a stale
# binary through: a dependency fix lands, the rebuild fails, and the old exe — built with the
# vulnerable crate — is packed after a gate that passed on the fixed lock. `--locked` refuses a
# build that would change Cargo.lock, and a failed build stops here before anything is packed.
#
# **The paths of the artifacts are the ones Cargo reports for this build**, not a guess at
# target\release: CARGO_TARGET_DIR, build.target-dir or build.target move the output elsewhere,
# and then a guessed path would find the previous build's exe still sitting there (PR#3210
# review). Cargo prints a `compiler-artifact` message for every unit, fresh or rebuilt, so the
# paths are there even when nothing had to be compiled.
#
# **The build machine's paths are remapped out of the executable (#3239).** Panic locations of the
# dependencies and of std generics monomorphized in our crate carry the absolute path of their
# source: `<CARGO_HOME>\registry\src\...` and `<sysroot>\lib\rustlib\src\rust\library\...`. Both
# usually sit under %USERPROFILE%, so a release built by hand (release.md §6) would publish the
# releaser's user name and directory layout (492 places in v0.1.1). Our own sources are already
# relative. CARGO_HOME becomes `/cargo`, and rust-src becomes `/rustc/<commit-hash>` — the
# spelling the precompiled std already uses for the same files.
#
# The flags go through `--config` into a `target.'cfg(windows)'` table, not through RUSTFLAGS:
# Cargo joins the rustflags of every matching `target` table, so `+crt-static` and the mitigations
# of .cargo/config.toml are kept, whereas the environment variable would replace them all. For the
# same reason a RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS already in the environment stops the release:
# Cargo would ignore every table, this remap included, and an inherited `+crt-static` would still
# satisfy the CRT check below (PR#3253 review).
foreach ($name in @('RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS')) {
    if (Test-Path -LiteralPath "Env:$name") {
        throw "the environment variable $name is set, which makes Cargo ignore the rustflags of .cargo/config.toml and the path remap; remove it (Remove-Item Env:$name) and run again"
    }
}
# The sysroot comes from the compiler Cargo builds with: RUSTC or CARGO_BUILD_RUSTC when set
# (PR#3253 review). A `build.rustc` in a Cargo config file cannot be read on stable; a toolchain
# that differs from this one leaves its rust-src paths unremapped, and the check of the executable
# below stops the release in that case.
$rustc = if ($env:RUSTC) { $env:RUSTC } elseif ($env:CARGO_BUILD_RUSTC) { $env:CARGO_BUILD_RUSTC } else { 'rustc' }
# A trailing separator would leave the next component glued to `/cargo`, and a relative
# CARGO_HOME is relative to the current location, as Cargo resolves it.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$cargoHome = [IO.Path]::GetFullPath($cargoHome, (Get-Location).ProviderPath).TrimEnd('\', '/')
$sysroot = (& $rustc --print sysroot | Out-String).Trim()
if ($LASTEXITCODE -ne 0 -or -not $sysroot) { throw "cannot read the sysroot from $rustc --print sysroot" }
$sysroot = $sysroot.TrimEnd('\', '/')
$commitLine = & $rustc -vV | Where-Object { $_ -match '^commit-hash:\s*(\S+)' } | Select-Object -First 1
if (-not $commitLine) { throw "cannot read the commit hash from $rustc -vV" }
$commitHash = ($commitLine -replace '^commit-hash:\s*', '').Trim()
$remaps = @(
    "--remap-path-prefix=$cargoHome=/cargo",
    "--remap-path-prefix=$(Join-Path $sysroot 'lib\rustlib\src\rust')=/rustc/$commitHash"
)
# The table is written to a temporary .toml file and `--config` gets its path, so no quote has to
# survive native argument passing (it does not under PowerShell's Legacy mode, PR#3253 review).
# The values are TOML basic strings made by ConvertTo-Json (whose escapes are valid TOML), so a
# path with a quote or a backslash cannot break the file.
$remapToml = "[target.'cfg(windows)']`nrustflags = [" + (($remaps | ForEach-Object { ConvertTo-Json -InputObject $_ -Compress }) -join ', ') + "]`n"
# The C/C++ code of the `-sys` crates is out of rustc's reach: xz's `assert` in lzma-sys puts
# `__FILE__` into the image as a UTF-16 string, `<CARGO_HOME>\registry\src\...\lzma_common.h` and
# `...\index.h` (measured; the trial of #3204 looked at ASCII only). MSVC's `/d1trimfile:<prefix>`
# strips the prefix from `__FILE__`, leaving `registry\src\...`. It is undocumented but long-lived
# (Chromium uses it); if a toolset dropped it, the check of the executable below fails. `cc` adds a
# plain CFLAGS / CXXFLAGS to the target-specific `/guard:cf` of .cargo/config.toml, so the
# releaser's own flags are kept: the value is appended, and restored after the build.
#
# How `cc` reads these variables decides the spelling. By default it splits on spaces, so a
# CARGO_HOME with a space cannot pass. With CC_SHELL_ESCAPED_FLAGS (true unless empty, `0`,
# `false` or `no`, compared case-sensitively as cc's `env_value_is_true` does — so `False` is true) it parses them as shell words, where a bare `\` is
# an escape — so the flag is single-quoted (no escape processing inside) whenever that mode is on,
# inherited or not (PR#3253 review). The script turns the mode on itself only for a CARGO_HOME with
# a space and only when the releaser's CFLAGS / CXXFLAGS are empty: their backslashes would
# otherwise be read as escapes. Everything here is decided before the temporary file is written
# or the environment is touched, so a refusal leaves nothing behind.
$trimFlag = "/d1trimfile:$cargoHome\"
$savedCcEnv = @{}
foreach ($name in @('CFLAGS', 'CXXFLAGS', 'CC_SHELL_ESCAPED_FLAGS')) {
    $savedCcEnv[$name] = [Environment]::GetEnvironmentVariable($name)
}
$shellEscaped = $savedCcEnv['CC_SHELL_ESCAPED_FLAGS'] -and ($savedCcEnv['CC_SHELL_ESCAPED_FLAGS'] -cnotin @('0', 'false', 'no'))
$enableShellEscaped = $false
if (-not $shellEscaped -and $trimFlag -match '\s') {
    if ($savedCcEnv['CFLAGS'] -or $savedCcEnv['CXXFLAGS']) {
        throw "CARGO_HOME contains a space ($cargoHome) and CFLAGS / CXXFLAGS is set, so /d1trimfile cannot be passed to the C compiler; clear those variables or use a CARGO_HOME without spaces"
    }
    $enableShellEscaped = $true
}
if ($shellEscaped -or $enableShellEscaped) {
    if ($trimFlag.Contains("'")) {
        throw "CARGO_HOME contains a single quote ($cargoHome), which cannot be passed to the C compiler as a shell-escaped flag; use a CARGO_HOME without one"
    }
    $trimFlag = "'$trimFlag'"
}
$remapConfig = Join-Path ([IO.Path]::GetTempPath()) "nextfiler-remap-$([guid]::NewGuid().ToString('N')).toml"
try {
    [IO.File]::WriteAllText($remapConfig, $remapToml, [Text.UTF8Encoding]::new($false))
    if ($enableShellEscaped) { $env:CC_SHELL_ESCAPED_FLAGS = '1' }
    $env:CFLAGS = (@($savedCcEnv['CFLAGS'], $trimFlag) | Where-Object { $_ }) -join ' '
    $env:CXXFLAGS = (@($savedCcEnv['CXXFLAGS'], $trimFlag) | Where-Object { $_ }) -join ' '
    $buildMessages = & cargo build --manifest-path (Join-Path $repoRoot 'Cargo.toml') --release --locked --config $remapConfig --message-format=json-render-diagnostics
}
finally {
    Remove-Item -LiteralPath $remapConfig -Force -ErrorAction SilentlyContinue
    foreach ($name in $savedCcEnv.Keys) {
        [Environment]::SetEnvironmentVariable($name, $savedCcEnv[$name])
    }
}
if ($LASTEXITCODE -ne 0) {
    throw "cargo build --release --locked failed (exit code $LASTEXITCODE); nothing is packed from an older build"
}
$executables = @{}
foreach ($message in $buildMessages) {
    if (-not $message.StartsWith('{')) { continue }
    $parsed = $message | ConvertFrom-Json
    if ($parsed.reason -eq 'compiler-artifact' -and $parsed.PSObject.Properties['executable'] -and $parsed.executable) {
        $executables[$parsed.target.name] = $parsed.executable
    }
}
foreach ($bin in @('nextfiler', 'gen_third_party_licenses')) {
    if (-not $executables.ContainsKey($bin)) { throw "cargo build did not report the executable of $bin" }
}
$ExePath = $executables['nextfiler']
$GeneratorPath = $executables['gen_third_party_licenses']
Write-Host "packing the executable of this build: $ExePath"
if (-not $OutDir) { $OutDir = Join-Path $repoRoot 'target\release\package' }

# --- The C runtime must be statically linked (#2824) ----------------------------
#
# An exe that links it dynamically does not start on a machine without the Visual C++
# Redistributable. Development machines usually have it, so this is the only chance to notice
# before it is handed out. The exe inside the zip and the exe attached on its own are the same
# file (release.yml), so checking once protects both.
# The rule of the check is the same as tests/crt_static_test.rs.

function Get-ImportedDlls {
    param([byte[]]$Bytes)
    $pe = [BitConverter]::ToInt32($Bytes, 0x3C)
    if ([BitConverter]::ToUInt32($Bytes, $pe) -ne 0x00004550) { throw 'no PE signature' }
    $coff = $pe + 4
    $sectionCount = [BitConverter]::ToUInt16($Bytes, $coff + 2)
    $optional = $coff + 20
    if ([BitConverter]::ToUInt16($Bytes, $optional) -ne 0x20B) { throw 'not PE32+' }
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
        throw "RVA $Rva is not inside any section"
    }

    $names = @()
    # (index of the data directory, size of a descriptor, position of the name RVA inside a
    # descriptor). Import and delay import.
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

$exeBytes = [IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $ExePath).Path)

# --- The executable must be x64 (PR#3210 review) ------------------------------------
#
# The zip is named `-x64`, but the artifact paths come from Cargo, so a `build.target` in the
# releasing machine's Cargo config (an ARM64 Windows machine with aarch64-pc-windows-msvc, say)
# would hand over an ARM64 build. PE32+ and the CRT check below accept ARM64 as well, so look at
# the COFF `Machine` field: IMAGE_FILE_MACHINE_AMD64 = 0x8664.
$peOffset = [BitConverter]::ToInt32($exeBytes, 0x3C)
$machine = [BitConverter]::ToUInt16($exeBytes, $peOffset + 4)
if ($machine -ne 0x8664) {
    throw ("the executable is not x64 (COFF Machine 0x{0:X4}, expected 0x8664): $ExePath — check build.target in the Cargo config" -f $machine)
}
Write-Host 'confirmed that the executable is x64 (COFF Machine 0x8664)'

$imports = @(Get-ImportedDlls -Bytes $exeBytes)
# If the reading breaks and yields 0 entries, the check below passes vacuously.
if ($imports -notcontains 'kernel32.dll') {
    throw "cannot read the import table of the executable (kernel32.dll was not found): $ExePath"
}
$dynamicCrt = @($imports | Where-Object { $_ -match '^(vcruntime|msvcp|ucrtbase|api-ms-win-crt-)' })
if ($dynamicCrt.Count -gt 0) {
    throw "the C runtime is linked dynamically: $($dynamicCrt -join ', ') (either +crt-static in .cargo/config.toml was dropped, or the environment variable RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS overrides it)"
}
Write-Host "confirmed that the C runtime is statically linked (no CRT DLL among the $($imports.Count) imports)"

# --- The remap must have taken effect (#3239) ---------------------------------------
#
# Only what this build's remap was meant to remove: the CARGO_HOME path, this sysroot, and any
# rust-src path at all (`lib\rustlib\src\rust` stays in the image only when the compiler Cargo used
# is not the one whose sysroot was remapped above, e.g. a `build.rustc` in a Cargo config file).
# ASCII and UTF-16, ignoring case. The wider gate on path strings is #3242.
$exeText = @(
    [Text.Encoding]::Latin1.GetString($exeBytes),
    [Text.Encoding]::Unicode.GetString($exeBytes),
    [Text.Encoding]::Unicode.GetString($exeBytes, 1, $exeBytes.Length - 1)
)
foreach ($leak in @($cargoHome, $sysroot, 'lib\rustlib\src\rust')) {
    # rustc joins the sysroot with `lib/rustlib/src/rust` (measured:
    # `...\stable-x86_64-pc-windows-msvc\lib/rustlib/src/rust\library\...`), so both separators.
    foreach ($text in $exeText) {
        if ($text.IndexOf(($leak -replace '\\', '/'), [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            throw "the executable still contains a build-machine path ($leak): the path remap did not take effect — check RUSTC / build.rustc against the rustc on PATH"
        }
        if ($text.IndexOf($leak, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            throw "the executable still contains a build-machine path ($leak): the path remap did not take effect — check RUSTC / build.rustc against the rustc on PATH"
        }
    }
}
Write-Host 'confirmed that the executable holds no CARGO_HOME, sysroot or rust-src path'

$stageName = "nextfiler-$Version-x64"
$stageRoot = Join-Path $OutDir $stageName
$zipPath = Join-Path $OutDir "$stageName.zip"
# The exe attached to the release on its own. It is written here, next to the zip, from the same
# build, so whoever uploads takes both from $OutDir and never from a cargo output directory.
$standaloneExe = Join-Path $OutDir 'nextfiler.exe'

if (Test-Path -LiteralPath $stageRoot) { Remove-Item -LiteralPath $stageRoot -Recurse -Force }
if (Test-Path -LiteralPath $zipPath) { Remove-Item -LiteralPath $zipPath -Force }
if (Test-Path -LiteralPath $standaloneExe) { Remove-Item -LiteralPath $standaloneExe -Force }
New-Item -ItemType Directory -Path $stageRoot -Force | Out-Null

# --- Read the list of bundled items ---------------------------------------------

$manifest = @()
foreach ($raw in Get-Content -LiteralPath (Join-Path $PSScriptRoot 'contents.txt') -Encoding UTF8) {
    $line = $raw.Trim()
    if ($line -eq '' -or $line.StartsWith('#')) { continue }
    # The separator is ` -> ` (one space before and after). **It is aligned with the same rule as
    # tests/release_package_test.rs** — if only one side tolerated variation in the spaces, there
    # would be spellings that pass on one side and fail on the other.
    $parts = $line -split ' -> ', 2
    if ($parts.Count -ne 2) { throw "cannot read this line of contents.txt: $raw" }
    $manifest += [pscustomobject]@{ From = $parts[0].Trim(); To = $parts[1].Trim() }
}
if ($manifest.Count -eq 0) { throw 'contents.txt lists no bundled item at all' }

# Look at the source side first. **Do not allow a form that passes by changing the spelling of the
# destination** — one line such as `docs/dev/ -> docs-dev/` would put the whole of the developer
# documentation into the distribution.
$developerOnly = @('docs/dev', '.claude', 'CLAUDE.md', '.github', 'src/', 'tests/', '.rs', 'Cargo.toml', 'Cargo.lock')
foreach ($item in $manifest) {
    if ($item.From -in @('(build)', '(generated)')) { continue }
    if ($item.From.StartsWith('docs/') -and -not $item.From.StartsWith('docs/user/')) {
        throw "trying to bundle something that is not for users: $($item.From)"
    }
    if ($item.From.StartsWith('packaging/') -and $item.From -ne 'packaging/README.dist.md') {
        throw "trying to bundle a packaging tool: $($item.From)"
    }
    foreach ($part in $developerOnly) {
        if ($item.From -like "*$part*") {
            throw "trying to bundle something for developers: $($item.From) ($part)"
        }
    }
}

# The paths that should end up in the zip (relative to the root inside the zip, separated by /).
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
            # A build artifact. For now only one: the executable.
            if ($item.To -ne 'nextfiler.exe') { throw "an unrecognized build artifact: $($item.To)" }
            Copy-Into -Source $ExePath -Destination $item.To
        }
        '(generated)' {
            # A generated file. Its content is made below (here it is only put on the list).
            if ($item.To -ne 'THIRD-PARTY-LICENSES.md') { throw "an unrecognized generated file: $($item.To)" }
            $expected.Add($item.To) | Out-Null
        }
        default {
            $source = Join-Path $repoRoot ($item.From -replace '/', '\')
            if ($item.From.EndsWith('/')) {
                if (-not (Test-Path -LiteralPath $source -PathType Container)) {
                    throw "the directory to bundle is missing: $($item.From)"
                }
                $prefix = $item.To.TrimEnd('/')
                Get-ChildItem -LiteralPath $source -Recurse -File | ForEach-Object {
                    $relative = $_.FullName.Substring($source.TrimEnd('\').Length + 1) -replace '\\', '/'
                    Copy-Into -Source $_.FullName -Destination "$prefix/$relative"
                }
            }
            else {
                if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
                    throw "the file to bundle is missing: $($item.From)"
                }
                Copy-Into -Source $source -Destination $item.To
            }
        }
    }
}

# Two sources must not land in the same place. **The one packed later overwrites the earlier one**,
# yet the matching below looks at containment (even with the same string twice, it is "contained"),
# so it cannot notice. This is a form in which a bundled item declared in contents.txt silently
# disappears from the release, so fail here. The check is made on the expanded list because the
# contents of a directory such as `docs/user/ -> docs/` colliding with a file named directly is
# the same accident.
$collisions = @($expected | Group-Object | Where-Object { $_.Count -gt 1 })
if ($collisions.Count -gt 0) {
    throw "two or more sources land in the same place in the zip: $(($collisions | ForEach-Object { $_.Name }) -join ', ')"
}

# --- Generate the third-party license notice ------------------------------------

$noticePath = Join-Path $stageRoot 'THIRD-PARTY-LICENSES.md'
& $GeneratorPath $noticePath $repoRoot
if ($LASTEXITCODE -ne 0) { throw "generating the license notice failed (exit code $LASTEXITCODE)" }
if (-not (Test-Path -LiteralPath $noticePath)) { throw 'the license notice was not generated' }

# --- Pack -----------------------------------------------------------------------

Compress-Archive -Path $stageRoot -DestinationPath $zipPath -CompressionLevel Optimal

# --- Count the contents ---------------------------------------------------------
#
# Look at both "what should be in is in" (equality) and "nothing that must not be in is in"
# (negation). With equality alone, the moment something for developers is added to contents.txt
# it passes through, and with negation alone, the user documentation dropping out entirely goes
# unnoticed.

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
    if (-not $_.StartsWith($prefix)) { throw "the top level of the zip is not $stageName (entry: $_)" }
    $_.Substring($prefix.Length)
})

Write-Host ''
Write-Host "Contents of $zipPath ($($actual.Count) entries):"
$actual | Sort-Object | ForEach-Object { Write-Host "  $stageName/$_" }
Write-Host ''

$missing = @($expected | Where-Object { $actual -notcontains $_ })
$extra = @($actual | Where-Object { $expected -notcontains $_ })
if ($missing.Count -gt 0) { throw "there are bundled items that are not in the zip: $($missing -join ', ')" }
if ($extra.Count -gt 0) { throw "there are things in the zip that are not in contents.txt: $($extra -join ', ')" }

# Things for developers and the agent settings. Even if contents.txt is rewritten, this fails
# independently.
$forbiddenParts = $developerOnly + @('packaging/')
$forbiddenNames = @('config.toml', 'gen_third_party_licenses.exe')
foreach ($entry in $actual) {
    foreach ($part in $forbiddenParts) {
        if ($entry -like "*$part*") { throw "something for developers is in the zip: $entry ($part)" }
    }
    $leaf = $entry.Split('/')[-1]
    if ($forbiddenNames -contains $leaf) { throw "a file that must not be bundled is in the zip: $entry" }
    # The only folder in the zip is docs/. Renaming the destination breaks the shape as well.
    if ($entry.Contains('/') -and -not $entry.StartsWith('docs/')) {
        throw "a folder other than docs/ was made in the zip: $entry"
    }
}

# Every one of the user documents must be in. Matching counts are meaningless if the contents
# are different things, so look at the set of names.
$userDocs = @(Get-ChildItem -LiteralPath (Join-Path $repoRoot 'docs\user') -Recurse -File |
    ForEach-Object { 'docs/' + ($_.FullName.Substring((Join-Path $repoRoot 'docs\user').Length + 1) -replace '\\', '/') })
$docsMissing = @($userDocs | Where-Object { $actual -notcontains $_ })
if ($docsMissing.Count -gt 0) {
    throw "user documents are not in the zip: $($docsMissing -join ', ')"
}
$docsInZip = @($actual | Where-Object { $_.StartsWith('docs/') })
if ($docsInZip.Count -ne $userDocs.Count) {
    throw "docs/ in the zip has $($docsInZip.Count) entries but docs/user/ has $($userDocs.Count), which do not match"
}

Write-Host "the check of the bundled items passed ($($actual.Count) entries, of which $($docsInZip.Count) are under docs/)"

Copy-Item -LiteralPath $ExePath -Destination $standaloneExe -Force
Write-Host "Done: $zipPath"
Write-Host "Done: $standaloneExe"
