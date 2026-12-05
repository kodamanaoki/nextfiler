<#
.SYNOPSIS
    Assembles the zip of the release artifacts (#1513).

.DESCRIPTION
    Makes `nextfiler-<tag>-x64.zip`. The list of bundled items is in packaging/contents.txt,
    and both this script and tests/release_package_test.rs read it.

    A release is made from a clean checkout of its tag, which is checked before anything is built
    and again before the digests are recorded (check_release_source.ps1, #3264):

        pwsh packaging/package_release.ps1 -Version v0.2.0

    Without -Version it makes a trial zip, with no tag needed and neither such check nor
    the search for personal values — **if it could be
    checked only by pushing a tag, the only time it could be confirmed on a real machine would be
    "after it has been handed out".** A trial has another name and another folder, and
    publish_release.ps1 does not take it.

        pwsh packaging/package_release.ps1

    It first runs the supply-chain gate (`cargo deny check`, #3203), so cargo-deny and network
    access (for the advisory database) are required, and no zip is made while the gate fails.
    It then builds the release itself (`cargo build --release --locked`) from the same checkout and
    packs only what that build produced, so the zip cannot carry an executable built from a
    different Cargo.lock than the one that was checked. Before packing, the executable goes
    through packaging/check_release_exe.ps1 (mitigations, manifest, build-machine paths, #3242).

.PARAMETER Version
    The tag of the release; it goes into the name of the zip. When omitted, a trial zip is made,
    named after the version in Cargo.toml with `-trial` after it.

.PARAMETER OutDir
    Where to put the zip and the working directory. When omitted, target/release/package, or
    target/release/package-trial for a trial.
#>
[CmdletBinding()]
param(
    [string]$Version,
    [string]$OutDir
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

$trial = -not $Version
if ($trial) {
    $line = Select-String -Path (Join-Path $repoRoot 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' |
        Select-Object -First 1
    if (-not $line) { throw 'cannot read the version from Cargo.toml' }
    $Version = 'v' + $line.Matches[0].Groups[1].Value + '-trial'
}
# The tag name becomes the file name as it is. A git tag can contain `/`, so unless it is rejected
# here, the failure is not "the zip is not made" but the confusing "it is made somewhere else".
if ($Version -notmatch '^[A-Za-z0-9._-]+$') {
    throw "a version that cannot be used in the name of the zip: $Version (only alphanumerics and . _ - are allowed)"
}
$stageName = "nextfiler-$Version-x64"
if (-not $OutDir) { $OutDir = Join-Path $repoRoot ($trial ? 'target\release\package-trial' : 'target\release\package') }
# The digests that publish_release.ps1 compares the upload with. It is not attached to the release.
# **A record left by an earlier run is removed before any gate runs** (PR#3267 review): if a gate
# then fails, the earlier zip and exe must not be publishable either.
$digestRecord = Join-Path $OutDir "$stageName.sha256"
if (Test-Path -LiteralPath $digestRecord) { Remove-Item -LiteralPath $digestRecord -Force }

# --- A release comes from a clean checkout of its tag (#3264) -----------------------
if (-not $trial) {
    $commit = & (Join-Path $PSScriptRoot 'check_release_source.ps1') -Version $Version -RepoRoot $repoRoot
}

# --- Supply-chain gate (#3203) ---------------------------------------------------
#
# RustSec advisories, yanked crates and non-crates.io sources, with the policy in deny.toml. It is
# here so that the gate travels with the script that makes the artifact. There is no switch to skip it —
# an advisory that has to ship anyway is accepted in deny.toml with a reason, which is the record.
#
# This is the one place that pins the version (tests/release_package_test.rs keeps the documents
# from repeating it). Another version is refused, so that a new cargo-deny release cannot change
# what the gate accepts without a commit that says so.
$CargoDenyVersion = '0.22.0'
$installHint = "cargo install --locked cargo-deny --version $CargoDenyVersion"
if (-not (Get-Command cargo-deny -ErrorAction SilentlyContinue)) {
    throw "cargo-deny is not installed ($installHint); the release cannot be checked for advisories without it"
}
$installed = (& cargo deny --version | Out-String).Trim()
if ($LASTEXITCODE -ne 0 -or $installed -cne "cargo-deny $CargoDenyVersion") {
    throw "the release gate needs cargo-deny $CargoDenyVersion, but found '$installed' ($installHint)"
}
& cargo deny --manifest-path (Join-Path $repoRoot 'Cargo.toml') --locked check advisories bans sources
if ($LASTEXITCODE -ne 0) {
    throw "cargo deny check failed (exit code $LASTEXITCODE): fix the advisory, or accept it in deny.toml with a reason (docs/dev/development/supply_chain.md)"
}
Write-Host 'the supply-chain check (cargo deny: advisories, bans, sources) passed'

# --- Search for personal values (#3266) ---------------------------------------------
#
# The values are in a file outside the repository, and the check fails without it
# (docs/dev/development/publishing.md). No test is named, so a rename cannot make it run nothing.
# Only a release requires it: a trial zip can be made without the values.
if (-not $trial) {
    & cargo test --manifest-path (Join-Path $repoRoot 'Cargo.toml') --locked --test publishing_test -- --include-ignored | Out-Host
    if ($LASTEXITCODE -ne 0) {
        throw "the publishing check failed (exit code $LASTEXITCODE); see docs/dev/development/publishing.md"
    }
    Write-Host 'the publishing check (personal values, licenses) passed'
}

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
# usually sit under %USERPROFILE%, so a release would publish the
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
# The target is named on the command line of both the build and the license generator (#3209,
# PR#3302 review): `build.target` in a Cargo config file or CARGO_BUILD_TARGET would otherwise
# move the build to another target while the notice and the SBOM describe a different one. An
# explicit --target overrides both. The package is x64 only (`-x64` in its name, and
# check_release_exe.ps1 requires COFF machine 0x8664), so the target is the x64 MSVC triple
# itself, not the rustc host: an ARM64 Windows host cross-building for x64 keeps working.
$buildTarget = 'x86_64-pc-windows-msvc'
$remaps = @(
    "--remap-path-prefix=$cargoHome=/cargo",
    "--remap-path-prefix=$(Join-Path $sysroot 'lib\rustlib\src\rust')=/rustc/$commitHash"
)
# The table is written to a temporary .toml file and `--config` gets its path, so no quote has to
# survive native argument passing (it does not under PowerShell's Legacy mode, PR#3253 review).
# The values are TOML basic strings made by ConvertTo-Json (whose escapes are valid TOML), so a
# path with a quote or a backslash cannot break the file.
$remapToml = "[target.'cfg(windows)']`nrustflags = [" + (($remaps | ForEach-Object { ConvertTo-Json -InputObject $_ -Compress }) -join ', ') + "]`n"
# The C/C++ code of the `-sys` crates is out of rustc's reach: xz's `assert` in the former lzma-sys
# put `__FILE__` into the image as a UTF-16 string, `<CARGO_HOME>\registry\src\...\lzma_common.h`
# and `...\index.h` (measured; the trial of #3204 looked at ASCII only). Its successor liblzma-sys
# defines NDEBUG in release builds and left 0 such strings (#3208), but the trim stays so that any
# C dependency with an `assert` is covered too. MSVC's `/d1trimfile:<prefix>`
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
#
# aws-lc-sys hands its sources to `cc` by their 8.3 short path (`GetShortPathNameW`, against
# MAX_PATH), so its `__FILE__` reads `<short CARGO_HOME>\registry\src\...` and the long prefix
# does not match it (#3353, measured: 32 such strings). The short form gets its own flag; on a
# volume without 8.3 names it equals the long one and only one flag is passed. The short forms of
# CARGO_HOME and of the profile also go to the executable gate below, because every element is
# shortened (a user folder named `ExampleUser` reads `EXAMPL~1`) and the long forms would not catch it. A short form
# that cannot be read stops the script rather than leaving that gap.
$fso = New-Object -ComObject Scripting.FileSystemObject
$cargoHomeShort = $fso.GetFolder($cargoHome).ShortPath
$userProfileShort = $fso.GetFolder($env:USERPROFILE).ShortPath
if (-not $cargoHomeShort -or -not $userProfileShort) {
    throw "could not read the 8.3 short form of CARGO_HOME ($cargoHome) or USERPROFILE ($env:USERPROFILE), which the C build of aws-lc-sys embeds"
}
$trimPrefixes = @($cargoHome) + @($cargoHomeShort | Where-Object { $_ -and $_ -ne $cargoHome })
$trimFlags = @($trimPrefixes | ForEach-Object { "/d1trimfile:$_\" })
$savedCcEnv = @{}
foreach ($name in @('CFLAGS', 'CXXFLAGS', 'CC_SHELL_ESCAPED_FLAGS')) {
    $savedCcEnv[$name] = [Environment]::GetEnvironmentVariable($name)
}
$shellEscaped = $savedCcEnv['CC_SHELL_ESCAPED_FLAGS'] -and ($savedCcEnv['CC_SHELL_ESCAPED_FLAGS'] -cnotin @('0', 'false', 'no'))
$enableShellEscaped = $false
if (-not $shellEscaped -and ($trimFlags -match '\s')) {
    if ($savedCcEnv['CFLAGS'] -or $savedCcEnv['CXXFLAGS']) {
        throw "CARGO_HOME contains a space ($cargoHome) and CFLAGS / CXXFLAGS is set, so /d1trimfile cannot be passed to the C compiler; clear those variables or use a CARGO_HOME without spaces"
    }
    $enableShellEscaped = $true
}
if ($shellEscaped -or $enableShellEscaped) {
    if ($trimFlags -match "'") {
        throw "CARGO_HOME contains a single quote ($cargoHome), which cannot be passed to the C compiler as a shell-escaped flag; use a CARGO_HOME without one"
    }
    $trimFlags = @($trimFlags | ForEach-Object { "'$_'" })
}
$trimFlag = $trimFlags -join ' '
$remapConfig = Join-Path ([IO.Path]::GetTempPath()) "nextfiler-remap-$([guid]::NewGuid().ToString('N')).toml"
try {
    [IO.File]::WriteAllText($remapConfig, $remapToml, [Text.UTF8Encoding]::new($false))
    if ($enableShellEscaped) { $env:CC_SHELL_ESCAPED_FLAGS = '1' }
    $env:CFLAGS = (@($savedCcEnv['CFLAGS'], $trimFlag) | Where-Object { $_ }) -join ' '
    $env:CXXFLAGS = (@($savedCcEnv['CXXFLAGS'], $trimFlag) | Where-Object { $_ }) -join ' '
    $buildMessages = & cargo build --manifest-path (Join-Path $repoRoot 'Cargo.toml') --release --locked --target $buildTarget --config $remapConfig --message-format=json-render-diagnostics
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

# --- Gate on the executable before anything is packed (#3242) -----------------------
#
# The exe that is handed out is checked for what the tests of every PR check on the debug build:
# x64 (PR#3210 review), a statically linked C runtime (#2824), ASLR / high-entropy ASLR / DEP /
# CFG / CET shadow stack and a populated CFG function table (#3204), DependentLoadFlags 0x800
# (#3216), and `asInvoker` in the embedded manifest (#3240). It is checked here because this build
# has its own command line (`--release`, `--config` remap) and a RUSTFLAGS or a config change can
# drop any of those without a build error.
#
# It also checks that the path remap took effect (#3239): the CARGO_HOME path, this sysroot, any
# rust-src path at all (`lib\rustlib\src\rust` stays in the image only when the compiler Cargo used
# is not the one whose sysroot was remapped above, e.g. a `build.rustc` in a Cargo config file)
# and %USERPROFILE%, which covers a path under the profile that is neither CARGO_HOME nor the
# sysroot. The exe inside the zip and the exe attached on its own are the same file,
# so checking once protects both. The rules live in check_release_exe.ps1 so that
# tests/release_exe_gate_test.rs can run them against deliberately broken copies.
& (Join-Path $PSScriptRoot 'check_release_exe.ps1') -ExePath $ExePath -ForbiddenPath @($cargoHome, $sysroot, 'lib\rustlib\src\rust', $env:USERPROFILE, $cargoHomeShort, $userProfileShort)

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
            # These two names must match the `(generated)` lines of contents.txt, and the
            # generation step below.
            if ($item.To -notin @('THIRD-PARTY-LICENSES.md', 'SBOM.cdx.json')) { throw "an unrecognized generated file: $($item.To)" }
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

# --- Generate the third-party license notice and the SBOM -----------------------
#
# One call makes both, from the same collection of crates (#3209). The file names are the
# `(generated)` lines of contents.txt. Both list the crates of $buildTarget, the --target the
# executable above was built with, so a crate of another platform does not appear in this zip.

$noticePath = Join-Path $stageRoot 'THIRD-PARTY-LICENSES.md'
$sbomPath = Join-Path $stageRoot 'SBOM.cdx.json'
& $GeneratorPath $noticePath $repoRoot --sbom $sbomPath --target $buildTarget
if ($LASTEXITCODE -ne 0) { throw "generating the license notice and the SBOM failed (exit code $LASTEXITCODE)" }
if (-not (Test-Path -LiteralPath $noticePath)) { throw 'the license notice was not generated' }
if (-not (Test-Path -LiteralPath $sbomPath)) { throw 'the SBOM was not generated' }
try {
    $sbom = Get-Content -LiteralPath $sbomPath -Raw -Encoding UTF8 | ConvertFrom-Json
} catch {
    throw "the generated SBOM is not readable as JSON: $($_.Exception.Message)"
}
if ($sbom.bomFormat -ne 'CycloneDX') { throw "the generated SBOM is not a CycloneDX document (bomFormat: $($sbom.bomFormat))" }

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

# The digests of what is handed out. publish_release.ps1 compares them with the files it downloads
# back from GitHub (release.md §2), which is how a swapped or truncated upload is noticed. The
# checkout is looked at once more: the build takes minutes, and a file edited meanwhile would be
# in the zip.
$digests = foreach ($asset in @($zipPath, $standaloneExe)) {
    $hash = (Get-FileHash -LiteralPath $asset -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Host "SHA-256 $hash  $asset"
    "$hash  $(Split-Path -Leaf $asset)"
}
# A trial gets no record, so publish_release.ps1 cannot take it.
if ($trial) {
    Write-Host 'This is a trial: it was not checked against a tag and cannot be published.'
}
else {
    $commitAfter = & (Join-Path $PSScriptRoot 'check_release_source.ps1') -Version $Version -RepoRoot $repoRoot
    if ($commitAfter -cne $commit) { throw "the checkout moved from $commit to $commitAfter during the build" }
    Set-Content -LiteralPath $digestRecord -Value (@($digests) + "$commit  commit") -Encoding utf8
}
