<#
.SYNOPSIS
    Attaches a second local NTFS volume (a VHDX) for the cross-volume ACL tests (#1589).

.DESCRIPTION
    The tests in src/infrastructure/local_filesystem/acl_tests.rs that transfer across volumes need
    a destination on a local NTFS volume other than the one %TEMP% is on. A machine with only C:
    has none, and a network share does not count (an SMB share may not keep ACLs at all), so this
    script creates a small dynamically expanding VHDX, formats it NTFS and gives it a drive letter.

    Creating the VHDX file runs unelevated. Attaching, partitioning and formatting it need
    administrator rights, so the script elevates itself once for that (one UAC prompt). The check
    of the result runs unelevated again.
    Running it again is safe: an existing VHDX is reused, and an attached one is left as it is.

    A VHDX is detached when Windows restarts. Run the script again after a restart.

    The script does not set NEXTFILER_TEST_SECOND_VOLUME persistently. It prints the value to pass
    to `cargo test`, because a persisted value outlives the attachment and would make every later
    test run fail after a restart.

.PARAMETER VhdxPath
    Where the VHDX file lives. The default is %USERPROFILE%\nextfiler-test\second_volume.vhdx.
    It is deliberately not under %LOCALAPPDATA%: when the script is started from a packaged (MSIX)
    app, writes there are redirected into the package's private LocalCache, and the elevated half,
    which runs outside the package, then cannot find the file ("The system cannot find the path
    specified").

.PARAMETER DriveLetter
    The drive letter to give the volume. The default is V.

.PARAMETER SizeMB
    The maximum size of the VHDX in MiB (used only when it is created). The default is 256.

.PARAMETER Detach
    Detaches the VHDX instead of attaching it. The file is kept.

.EXAMPLE
    pwsh -NoProfile -File tools/mount_test_volume.ps1
    $env:NEXTFILER_TEST_SECOND_VOLUME = 'V:\nextfiler-test'; cargo test --lib acl_tests
.EXAMPLE
    pwsh -NoProfile -File tools/mount_test_volume.ps1 -Detach
#>
param(
    [string]$VhdxPath = (Join-Path $env:USERPROFILE 'nextfiler-test\second_volume.vhdx'),
    [ValidatePattern('^[D-Zd-z]$')]
    [string]$DriveLetter = 'V',
    [ValidateRange(64, 4096)]
    [int]$SizeMB = 256,
    [switch]$Detach,
    # Internal: set when the script re-runs itself elevated.
    [switch]$Elevated,
    [string]$UserSid,
    [string]$LogPath
)

$ErrorActionPreference = 'Stop'
$DriveLetter = $DriveLetter.ToUpperInvariant()
$TestDir = "${DriveLetter}:\nextfiler-test"

function New-VirtualDiskFile([string]$Path, [uint64]$SizeBytes) {
    # Creating the file needs no administrator rights (attaching does), so it is done unelevated
    # with virtdisk directly, and the elevated half only attaches, partitions and formats it.
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class NfVirtDisk {
    [StructLayout(LayoutKind.Sequential)]
    public struct StorageType { public uint DeviceId; public Guid VendorId; }
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    public struct CreateParamsV1 {
        public int Version; public Guid UniqueId; public ulong MaximumSize;
        public uint BlockSizeInBytes; public uint SectorSizeInBytes;
        public string ParentPath; public string SourcePath;
    }
    [DllImport("virtdisk.dll", CharSet = CharSet.Unicode)]
    public static extern uint CreateVirtualDisk(ref StorageType type, string path, uint mask,
        IntPtr sd, uint flags, uint providerFlags, ref CreateParamsV1 p, IntPtr overlapped,
        out IntPtr handle);
    [DllImport("kernel32.dll")]
    public static extern bool CloseHandle(IntPtr h);
}
'@
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Path) | Out-Null
    # VIRTUAL_STORAGE_TYPE_DEVICE_VHDX = 3, VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT.
    $type = [NfVirtDisk+StorageType]@{
        DeviceId = 3; VendorId = [Guid]'ec984aec-a0f9-47e9-901f-71415a66345b'
    }
    $params = [NfVirtDisk+CreateParamsV1]@{
        Version = 1; MaximumSize = $SizeBytes; SectorSizeInBytes = 512
    }
    $handle = [IntPtr]::Zero
    # VIRTUAL_DISK_ACCESS_ALL = 0x003f0000; flags 0 = dynamically expanding.
    $code = [NfVirtDisk]::CreateVirtualDisk([ref]$type, $Path, 0x003f0000, [IntPtr]::Zero, 0, 0,
        [ref]$params, [IntPtr]::Zero, [ref]$handle)
    if ($code -ne 0) { throw "CreateVirtualDisk failed: $code ($Path)" }
    [NfVirtDisk]::CloseHandle($handle) | Out-Null
}

function Get-AttachedImage {
    $image = Get-DiskImage -ImagePath $VhdxPath -ErrorAction SilentlyContinue
    if ($image -and $image.Attached) { $image } else { $null }
}

# ------------------------------------------------------------------ elevated half
if ($Elevated) {
    Start-Transcript -LiteralPath $LogPath -Force | Out-Null
    try {
        if ($Detach) {
            if (Get-AttachedImage) {
                Dismount-DiskImage -ImagePath $VhdxPath | Out-Null
            } else {
                Write-Output "not attached: $VhdxPath"
            }
            Write-Output 'RESULT=OK'
            return
        }

        if (-not (Get-AttachedImage)) {
            Mount-DiskImage -ImagePath $VhdxPath -NoDriveLetter | Out-Null
        }
        $disk = Get-AttachedImage | Get-Disk
        if ($disk.PartitionStyle -eq 'RAW') {
            # A freshly created VHDX. MBR keeps it to one partition (GPT adds a reserved one).
            $disk | Initialize-Disk -PartitionStyle MBR
            $disk | New-Partition -UseMaximumSize |
                Format-Volume -FileSystem NTFS -NewFileSystemLabel NFTEST -Confirm:$false | Out-Null
        }

        # An attached VHDX does not always get its letter back, so it is set from the partition.
        $partition = $disk | Get-Partition | Where-Object { $_.Type -ne 'Reserved' } |
            Select-Object -First 1
        if (-not $partition) { throw "no data partition on $VhdxPath" }
        if ([string]$partition.DriveLetter -ne $DriveLetter) {
            $partition | Set-Partition -NewDriveLetter $DriveLetter
        }

        # The unelevated tests create their TempDir under this folder, so the original user gets
        # full control of it (the root of a new volume lets ordinary users only create folders).
        New-Item -ItemType Directory -Force -Path $TestDir | Out-Null
        & icacls.exe $TestDir /grant "*${UserSid}:(OI)(CI)(F)" | Write-Output
        if ($LASTEXITCODE -ne 0) { throw "icacls failed (exit $LASTEXITCODE)" }
        Write-Output 'RESULT=OK'
    } catch {
        Write-Output "RESULT=FAILED $_"
    } finally {
        Stop-Transcript | Out-Null
    }
    return
}

# ------------------------------------------------------------------ unelevated half
$log = Join-Path ([IO.Path]::GetTempPath()) "nextfiler_mount_test_volume_$PID.log"
$userSid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
# `Start-Process -ArgumentList` joins the elements with spaces and keeps no boundaries, so every
# path is quoted here (a checkout or profile folder with a space would otherwise split it). A
# Windows path cannot contain `"`, and none of these ends with `\`, so plain quoting is enough.
function ConvertTo-Argument([string]$Value) { '"' + $Value + '"' }
$argList = @(
    '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (ConvertTo-Argument $PSCommandPath),
    '-Elevated', '-UserSid', $userSid, '-LogPath', (ConvertTo-Argument $log),
    '-VhdxPath', (ConvertTo-Argument $VhdxPath), '-DriveLetter', $DriveLetter, '-SizeMB', $SizeMB
)
if ($Detach) { $argList += '-Detach' }

if (-not $Detach) {
    $used = Get-PSDrive -PSProvider FileSystem | Where-Object { $_.Name -eq $DriveLetter }
    if ($used -and -not (Test-Path -LiteralPath $TestDir)) {
        # A previous run that failed after formatting leaves this VHDX on the letter without the
        # test folder; -Detach clears that, and the next run finishes it.
        $label = (Get-Volume -DriveLetter $DriveLetter -ErrorAction SilentlyContinue).FileSystemLabel
        if ($label -eq 'NFTEST') {
            throw "$DriveLetter`: holds an unfinished test volume; run with -Detach, then again"
        }
        throw "drive $DriveLetter`: is already used by something else; pass -DriveLetter"
    }
    if (-not (Test-Path -LiteralPath $VhdxPath)) {
        New-VirtualDiskFile -Path $VhdxPath -SizeBytes ([uint64]$SizeMB * 1MB)
    }
}

Write-Host 'Requesting administrator rights (one UAC prompt)...'
Start-Process -FilePath (Get-Process -Id $PID).Path -ArgumentList $argList -Verb RunAs -Wait
$text = if (Test-Path -LiteralPath $log) { Get-Content -LiteralPath $log -Raw } else { '' }
Write-Host $text
if ($text -notmatch 'RESULT=OK') {
    throw "the elevated step did not finish (log: $log)"
}
if ($Detach) { return }

# Check the result unelevated: a different volume from %TEMP%, NTFS, and writable by this user.
$tempVolume = Get-Volume -FilePath ([IO.Path]::GetTempPath())
$testVolume = Get-Volume -DriveLetter $DriveLetter
if ($testVolume.FileSystem -ne 'NTFS') {
    throw "$DriveLetter`: is $($testVolume.FileSystem), not NTFS"
}
if ($testVolume.UniqueId -eq $tempVolume.UniqueId) {
    throw "$DriveLetter`: is the same volume as %TEMP%"
}
$probe = Join-Path $TestDir "probe_$PID"
New-Item -ItemType Directory -Path $probe | Out-Null
Remove-Item -LiteralPath $probe

Write-Host "second volume ready: $TestDir ($($testVolume.UniqueId))"
Write-Host "`$env:NEXTFILER_TEST_SECOND_VOLUME = '$TestDir'"
