<#
.SYNOPSIS
    Refuses a release executable that lacks a hardening property (#3242).

.DESCRIPTION
    Reads the executable once and throws on the first failed check, with a message that names it.
    It is called by packaging/package_release.ps1 right after the release build, before anything
    is packed, and by tests/release_exe_gate_test.rs, which feeds it deliberately broken copies of
    the debug executable. The checks follow the same rules as the tests that run on every PR
    (tests/crt_static_test.rs, binary_hardening_test.rs, dll_search_order_test.rs,
    app_manifest_test.rs); here they run on the exe that is actually handed out, which is built
    with a different command line (`--config` remap, `--release`).

    In order: x64, static C runtime, ASLR / high-entropy / DEP / CFG flags, a populated CFG function
    table, DependentLoadFlags, CET shadow stack compatibility, the embedded manifest's
    `asInvoker`, and the absence of build-machine paths.

.PARAMETER ExePath
    The executable to check.

.PARAMETER ForbiddenPath
    Paths that must not appear anywhere in the image, as UTF-8, Latin-1 or UTF-16LE, with any mix
    of separators, ignoring case. Null and empty entries are skipped.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ExePath,
    [string[]]$ForbiddenPath = @()
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$exeBytes = [IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $ExePath).Path)

# Bounds-checked readers: a truncated or mangled image must throw, never pass by reading nothing.
function Assert-Range {
    param([long]$Offset, [long]$Length)
    if ($Offset -lt 0 -or $Offset + $Length -gt $exeBytes.Length) {
        throw "the executable is malformed: $Length bytes at offset $Offset are outside the file ($ExePath)"
    }
}
function Get-U16 { param([long]$Offset) Assert-Range $Offset 2; return [BitConverter]::ToUInt16($exeBytes, [int]$Offset) }
function Get-U32 { param([long]$Offset) Assert-Range $Offset 4; return [BitConverter]::ToUInt32($exeBytes, [int]$Offset) }
function Get-U64 { param([long]$Offset) Assert-Range $Offset 8; return [BitConverter]::ToUInt64($exeBytes, [int]$Offset) }

# --- The PE headers -------------------------------------------------------------------

$pe = [long](Get-U32 0x3C)
if ((Get-U32 $pe) -ne 0x00004550) { throw "the executable has no PE signature: $ExePath" }
$coff = $pe + 4
$sectionCount = Get-U16 ($coff + 2)
$optional = $coff + 20
if ((Get-U16 $optional) -ne 0x20B) { throw "the executable is not PE32+: $ExePath" }
$sections = $optional + (Get-U16 ($coff + 16))
$dataDirectory = $optional + 112

function ConvertTo-FileOffset {
    param([long]$Rva)
    for ($i = 0; $i -lt $sectionCount; $i++) {
        $header = $sections + $i * 40
        $virtualSize = Get-U32 ($header + 8)
        $virtualAddress = Get-U32 ($header + 12)
        $rawSize = Get-U32 ($header + 16)
        $rawPointer = Get-U32 ($header + 20)
        if ($Rva -ge $virtualAddress -and $Rva -lt $virtualAddress + [Math]::Max($virtualSize, $rawSize)) {
            return [long]($Rva - $virtualAddress + $rawPointer)
        }
    }
    throw "RVA $Rva is not inside any section of the executable"
}

# --- The executable must be x64 (PR#3210 review) ------------------------------------
#
# The zip is named `-x64`, but the artifact paths come from Cargo, so a `build.target` in the
# releasing machine's Cargo config (an ARM64 Windows machine with aarch64-pc-windows-msvc, say)
# would hand over an ARM64 build. PE32+ and the CRT check below accept ARM64 as well, so look at
# the COFF `Machine` field: IMAGE_FILE_MACHINE_AMD64 = 0x8664.
$machine = Get-U16 $coff
if ($machine -ne 0x8664) {
    throw ("the executable is not x64 (COFF Machine 0x{0:X4}, expected 0x8664): $ExePath - check build.target in the Cargo config" -f $machine)
}
Write-Host 'confirmed that the executable is x64 (COFF Machine 0x8664)'

# --- The C runtime must be statically linked (#2824) ----------------------------
#
# An exe that links it dynamically does not start on a machine without the Visual C++
# Redistributable. Development machines usually have it, so this is the only chance to notice
# before it is handed out. The exe inside the zip and the exe attached on its own are the same
# file (release.yml), so checking once protects both.
# The rule of the check is the same as tests/crt_static_test.rs.

function Get-ImportedDlls {
    $names = @()
    # (index of the data directory, size of a descriptor, position of the name RVA inside a
    # descriptor). Import and delay import.
    foreach ($kind in @(@(1, 20, 12), @(13, 32, 4))) {
        $rva = Get-U32 ($dataDirectory + $kind[0] * 8)
        if ($rva -eq 0) { continue }
        $descriptor = ConvertTo-FileOffset $rva
        while ($true) {
            $nameRva = Get-U32 ($descriptor + $kind[2])
            if ($nameRva -eq 0) { break }
            $start = ConvertTo-FileOffset $nameRva
            $end = [Array]::IndexOf($exeBytes, [byte]0, [int]$start)
            if ($end -lt 0) { throw "an import name is not terminated: $ExePath" }
            $names += [Text.Encoding]::ASCII.GetString($exeBytes, [int]$start, [int]($end - $start)).ToLowerInvariant()
            $descriptor += $kind[1]
        }
    }
    return $names
}

$imports = @(Get-ImportedDlls)
# If the reading breaks and yields 0 entries, the check below passes vacuously.
if ($imports -notcontains 'kernel32.dll') {
    throw "cannot read the import table of the executable (kernel32.dll was not found): $ExePath"
}
$dynamicCrt = @($imports | Where-Object { $_ -match '^(vcruntime|msvcp|ucrtbase|api-ms-win-crt-)' })
if ($dynamicCrt.Count -gt 0) {
    throw "the C runtime is linked dynamically: $($dynamicCrt -join ', ') (either +crt-static in .cargo/config.toml was dropped, or the environment variable RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS overrides it)"
}
Write-Host "confirmed that the C runtime is statically linked (no CRT DLL among the $($imports.Count) imports)"

# --- DllCharacteristics: ASLR, high-entropy ASLR, DEP, CFG (#3204) ----------------------
#
# Same rule as tests/binary_hardening_test.rs. The linker defaults give the first three and
# `-C control-flow-guard` gives the last; a RUSTFLAGS that replaces the configured rustflags can
# drop any of them without a build error.
$dllCharacteristics = Get-U16 ($optional + 70)
foreach ($flag in @(
        @(0x0040, 'DYNAMIC_BASE (ASLR)'),
        @(0x0020, 'HIGH_ENTROPY_VA'),
        @(0x0100, 'NX_COMPAT (DEP)'),
        @(0x4000, 'GUARD_CF'))) {
    if (($dllCharacteristics -band $flag[0]) -eq 0) {
        throw ("the executable is not marked $($flag[1]) (DllCharacteristics 0x{0:X4}): the linker flags of .cargo/config.toml were dropped, or RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS overrode them" -f $dllCharacteristics)
    }
}
Write-Host 'confirmed DYNAMIC_BASE, HIGH_ENTROPY_VA, NX_COMPAT and GUARD_CF in DllCharacteristics'

# --- Load configuration: CFG table and DependentLoadFlags (#3204, #3216) ------------------
#
# IMAGE_LOAD_CONFIG_DIRECTORY64: Size at 0, DependentLoadFlags at 0x4E, GuardCFFunctionCount at
# 0x88, GuardFlags at 0x90. The CRT's guard check stub sets CF_INSTRUMENTED even in an image built
# without the flag, so the image bit and a non-empty function table are what tell the two apart
# (measured on v0.1.1: GuardFlags 0x100, 0 functions, no GUARD_CF).
$loadConfigRva = Get-U32 ($dataDirectory + 10 * 8)
if ($loadConfigRva -eq 0) { throw "the executable has no load configuration directory: $ExePath" }
$loadConfig = ConvertTo-FileOffset $loadConfigRva
if ((Get-U32 $loadConfig) -lt 0x94) {
    throw "the load configuration of the executable is too short to hold GuardFlags: $ExePath"
}
$guardFlags = Get-U32 ($loadConfig + 0x90)
if (($guardFlags -band 0x500) -ne 0x500) {
    throw ("the executable has GuardFlags 0x{0:X} without an instrumented CFG function table: $ExePath" -f $guardFlags)
}
if ((Get-U64 ($loadConfig + 0x88)) -eq 0) {
    throw "the executable has an empty CFG function table: $ExePath"
}
Write-Host 'confirmed an instrumented, non-empty CFG function table'

# `/DEPENDENTLOADFLAG:0x800` (build.rs) is LOAD_LIBRARY_SEARCH_SYSTEM32 for the static imports.
$dependentLoadFlags = Get-U16 ($loadConfig + 0x4E)
if ($dependentLoadFlags -ne 0x800) {
    throw ("DependentLoadFlags of the executable is 0x{0:X}, expected LOAD_LIBRARY_SEARCH_SYSTEM32 (0x800): /DEPENDENTLOADFLAG:0x800 in build.rs was dropped or overridden ($ExePath)" -f $dependentLoadFlags)
}
Write-Host 'confirmed DependentLoadFlags 0x800'

# --- CET shadow stack compatibility (#3204) ---------------------------------------------
#
# IMAGE_DEBUG_DIRECTORY entries are 28 bytes: Type at 12, SizeOfData at 16, PointerToRawData at
# 24. The entry of type 20 (EX_DLLCHARACTERISTICS) holds the extended flags; bit 0 is CET_COMPAT.
$debugRva = Get-U32 ($dataDirectory + 6 * 8)
$debugSize = Get-U32 ($dataDirectory + 6 * 8 + 4)
$cetFlags = $null
if ($debugRva -ne 0) {
    $debug = ConvertTo-FileOffset $debugRva
    for ($entry = $debug; $entry + 28 -le $debug + $debugSize; $entry += 28) {
        if ((Get-U32 ($entry + 12)) -eq 20 -and (Get-U32 ($entry + 16)) -ge 4) {
            $cetFlags = Get-U32 (Get-U32 ($entry + 24))
        }
    }
}
if ($null -eq $cetFlags) {
    throw "the executable has no EX_DLLCHARACTERISTICS debug entry, so it is not marked CET_COMPAT: /CETCOMPAT in .cargo/config.toml was dropped, or RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS overrode it ($ExePath)"
}
if (($cetFlags -band 1) -eq 0) {
    throw ("the executable is not marked CET_COMPAT (extended DllCharacteristics 0x{0:X}): $ExePath" -f $cetFlags)
}
Write-Host 'confirmed CET_COMPAT'

# --- The embedded manifest declares asInvoker (#3240) ---------------------------------
#
# Same rule as tests/app_manifest_test.rs: names are compared after namespace resolution, because
# an element that only looks right as text is not a declaration to the loader. The manifest is
# found by walking the resource tree: RT_MANIFEST (24) -> id 1 -> first language.
# IMAGE_RESOURCE_DIRECTORY is 16 bytes (named entry count at 12, id entry count at 14) followed
# by 8-byte entries: a name or id, and an offset from the resource root whose high bit marks a
# subdirectory.
function Get-ResourceEntries {
    param([long]$Directory)
    $named = Get-U16 ($Directory + 12)
    $ids = Get-U16 ($Directory + 14)
    $entries = @()
    for ($i = 0; $i -lt $named + $ids; $i++) {
        $entry = $Directory + 16 + $i * 8
        $entries += [pscustomobject]@{
            IsId   = ($i -ge $named)
            Name   = Get-U32 $entry
            Target = Get-U32 ($entry + 4)
        }
    }
    return $entries
}

$resourceRva = Get-U32 ($dataDirectory + 2 * 8)
if ($resourceRva -eq 0) { throw "the executable has no embedded manifest (no resource directory): $ExePath" }
$resourceRoot = ConvertTo-FileOffset $resourceRva
function Get-SubDirectory {
    param([long]$Directory, [long]$Id)
    $hit = @(Get-ResourceEntries $Directory | Where-Object { $_.IsId -and $_.Name -eq $Id }) | Select-Object -First 1
    if (-not $hit -or ($hit.Target -band 0x80000000) -eq 0) { return $null }
    return [long]($resourceRoot + ($hit.Target -band 0x7FFFFFFF))
}
$typeDirectory = Get-SubDirectory $resourceRoot 24
$nameDirectory = if ($null -ne $typeDirectory) { Get-SubDirectory $typeDirectory 1 } else { $null }
if ($null -eq $nameDirectory) { throw "the executable has no embedded manifest (no RT_MANIFEST resource #1): $ExePath" }
$language = @(Get-ResourceEntries $nameDirectory) | Select-Object -First 1
if (-not $language -or ($language.Target -band 0x80000000) -ne 0) {
    throw "the executable has no embedded manifest (RT_MANIFEST #1 has no data entry): $ExePath"
}
$dataEntry = $resourceRoot + $language.Target
$manifestOffset = ConvertTo-FileOffset (Get-U32 $dataEntry)
$manifestSize = Get-U32 ($dataEntry + 4)
Assert-Range $manifestOffset $manifestSize
$manifestText = [Text.Encoding]::UTF8.GetString($exeBytes, [int]$manifestOffset, [int]$manifestSize).TrimEnd([char]0).TrimStart([char]0xFEFF)
$manifestXml = New-Object Xml.XmlDocument
$manifestXml.XmlResolver = $null
try { $manifestXml.LoadXml($manifestText) }
catch { throw "the manifest embedded in the executable is not well-formed XML: $($_.Exception.Message)" }

$asmV1 = 'urn:schemas-microsoft-com:asm.v1'
$trustNamespaces = @('urn:schemas-microsoft-com:asm.v3', 'urn:schemas-microsoft-com:asm.v2')
# Any namespace and any depth, so a misplaced or re-namespaced copy is reported, not skipped.
$levels = @($manifestXml.SelectNodes("//*[local-name()='requestedExecutionLevel']"))
if ($levels.Count -ne 1) {
    throw "the manifest embedded in the executable must carry exactly one requestedExecutionLevel (found $($levels.Count)); see trustInfo in nextfiler.exe.manifest"
}
$declared = $levels[0]
$ancestors = @()
for ($node = $declared.ParentNode; $node -is [Xml.XmlElement]; $node = $node.ParentNode) {
    $ancestors = @($node) + $ancestors
}
$ancestorNames = ($ancestors | ForEach-Object { $_.LocalName }) -join '/'
if ($ancestorNames -cne 'assembly/trustInfo/security/requestedPrivileges') {
    throw "the manifest has requestedExecutionLevel in '$ancestorNames', not assembly/trustInfo/security/requestedPrivileges, so the loader ignores it"
}
if ($ancestors[0].NamespaceURI -cne $asmV1) {
    throw "the manifest's root assembly is not in $asmV1"
}
foreach ($element in @($ancestors[1], $ancestors[2], $ancestors[3], $declared)) {
    if ($element.NamespaceURI -cnotin $trustNamespaces) {
        throw "the manifest has $($element.LocalName) in namespace '$($element.NamespaceURI)', not asm.v3/asm.v2, so the loader ignores the declaration"
    }
}
if (-not $declared.HasAttribute('level') -or $declared.GetAttribute('level') -cne 'asInvoker') {
    throw "the manifest's requestedExecutionLevel is not level=""asInvoker"" (level is '$($declared.GetAttribute('level'))')"
}
if ($declared.HasAttribute('uiAccess') -and $declared.GetAttribute('uiAccess') -cne 'false') {
    throw "the manifest's requestedExecutionLevel has uiAccess='$($declared.GetAttribute('uiAccess'))', expected false"
}
Write-Host 'confirmed that the manifest requests asInvoker without uiAccess'

# --- No build-machine path may remain (#3239, #3242) --------------------------------------
#
# The remap of package_release.ps1 removes the CARGO_HOME path and the sysroot; this is the check
# that it took effect, for whatever paths the caller names. UTF-8 (Rust strings; a profile such as
# `C:\Users\<non-ASCII name>` would not match a byte-per-character reading, PR#3256 review), Latin-1
# (a byte per character; other single-byte code pages such as Windows-1252 are not decoded) and
# UTF-16LE (at both alignments, since a string need not start at an even offset), ignoring case.
#
# rustc joins path components with either separator (measured:
# `...\stable-x86_64-pc-windows-msvc\lib/rustlib/src/rust\library\...`), so every separator is
# made `/` in the image text and in the path before comparing: a spelling that mixes them still
# matches.
$exeText = @(
    [Text.Encoding]::UTF8.GetString($exeBytes),
    [Text.Encoding]::Latin1.GetString($exeBytes),
    [Text.Encoding]::Unicode.GetString($exeBytes),
    [Text.Encoding]::Unicode.GetString($exeBytes, 1, $exeBytes.Length - 1)
) | ForEach-Object { $_.Replace('\', '/') }
$checkedPaths = 0
foreach ($raw in $ForbiddenPath) {
    if ([string]::IsNullOrWhiteSpace($raw)) { continue }
    $leak = $raw.TrimEnd('\', '/')
    if (-not $leak) { continue }
    $checkedPaths++
    $spelling = $leak.Replace('\', '/')
    foreach ($text in $exeText) {
        if ($text.IndexOf($spelling, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            throw "the executable still contains a build-machine path ($leak): for the CARGO_HOME, sysroot or rust-src path the remap did not take effect (check RUSTC / build.rustc against the rustc on PATH); any other path, such as one under %USERPROFILE%, is outside the remap and was embedded by the build itself (an absolute path from a build script, or a macro such as file!() or env!()), so find that string in the exe and remove it at its source"
        }
    }
}
Write-Host "confirmed that the executable holds none of the $checkedPaths build-machine paths"
