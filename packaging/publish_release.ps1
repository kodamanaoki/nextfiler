<#
.SYNOPSIS
    Uploads a release as a draft, verifies what was uploaded, and publishes it (#3264).

.DESCRIPTION
    Two runs, both from the checkout that package_release.ps1 -Version <tag> built in:

        pwsh packaging/publish_release.ps1 -Version v0.2.0 -NotesFile notes.md
        pwsh packaging/publish_release.ps1 -Version v0.2.0 -Publish

    The first makes a **draft** for the existing tag with the zip and the exe attached. The second
    publishes that draft. Both download the assets and compare their SHA-256 with the values that
    package_release.ps1 recorded, so nothing is published that was not compared. A published
    stable release is visible to the update check (`/releases/latest`, #803) at once.

    Publishing is a run of its own so that the draft can be looked at in between.

.PARAMETER Version
    The tag, as given to package_release.ps1.

.PARAMETER NotesFile
    The release notes (Markdown). Needed when the draft is made.

.PARAMETER Publish
    Publish the draft instead of making it.

.PARAMETER OutDir
    Where package_release.ps1 put the files. When omitted, target/release/package.
#>
[CmdletBinding(DefaultParameterSetName = 'Draft')]
param(
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory, ParameterSetName = 'Draft')][string]$NotesFile,
    [Parameter(Mandatory, ParameterSetName = 'Publish')][switch]$Publish,
    [string]$OutDir
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# A tag of any other form is not announced by the update check, or is announced wrongly.
if ($Version -cnotmatch '^v\d+\.\d+\.\d+(-[A-Za-z0-9.-]+)?$') { throw "not a release tag: $Version" }

# Named explicitly: without it, `gh` picks a remote of the current directory.
$repository = 'kodamanaoki/nextfiler'
if (-not $OutDir) {
    $OutDir = Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path 'target\release\package'
}
if (-not $Publish) { $NotesFile = (Resolve-Path -LiteralPath $NotesFile).Path }

$zipName = "nextfiler-$Version-x64.zip"
$exeName = 'nextfiler.exe'
$assetNames = @($zipName, $exeName)

# The values package_release.ps1 recorded when it made the files. The commit is recorded too, so a
# tag that moved after the build is noticed. A trial build has no record, which is what keeps it
# from being published.
$record = Join-Path $OutDir "nextfiler-$Version-x64.sha256"
if (-not (Test-Path -LiteralPath $record -PathType Leaf)) {
    throw "there is no $record; build first with package_release.ps1 -Version $Version"
}
$recorded = @{}
foreach ($line in Get-Content -LiteralPath $record) {
    if ($line -cnotmatch '^([0-9a-f]{40,64})  (\S+)$') { throw "cannot read this line of ${record}: $line" }
    $recorded[$Matches[2]] = $Matches[1]
}
foreach ($name in $assetNames + 'commit') {
    if (-not $recorded.ContainsKey($name)) { throw "$record does not record $name" }
}

function Assert-Digests([string]$Directory) {
    foreach ($name in $assetNames) {
        $file = Join-Path $Directory $name
        if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "there is no $name in $Directory" }
        $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($hash -cne $recorded[$name]) {
            throw "the SHA-256 of $file is $hash, but package_release.ps1 recorded $($recorded[$name])"
        }
        Write-Host "SHA-256 $hash  $name"
    }
}

# The tag users see is the one on GitHub, not the local one. The commits endpoint peels an
# annotated tag to its commit.
function Assert-RemoteTag {
    $remote = @(& gh api "repos/$repository/commits/refs/tags/$Version" --jq '.sha')
    if ($LASTEXITCODE -ne 0 -or $remote.Count -ne 1) { throw "cannot read the tag $Version on GitHub; push it first" }
    if ($remote[0].Trim() -cne $recorded['commit']) {
        throw "the tag $Version on GitHub is at $($remote[0]), but the files were built from $($recorded['commit'])"
    }
}
Assert-RemoteTag

# Drafts are in the list too.
$listing = & gh release list --repo $repository --limit 1000 --json 'tagName,isDraft' | Out-String
if ($LASTEXITCODE -ne 0) { throw 'gh release list failed' }
$existing = @($listing | ConvertFrom-Json | Where-Object { $_.tagName -ceq $Version })

if (-not $Publish) {
    if ($existing.Count -gt 0) {
        throw "a release for $Version already exists; a draft can be deleted and made again, a published one must not be replaced"
    }
    Assert-Digests $OutDir
    $create = @('release', 'create', $Version, (Join-Path $OutDir $zipName), (Join-Path $OutDir $exeName),
        '--repo', $repository, '--draft', '--verify-tag', '--title', $Version, '--notes-file', $NotesFile)
    if ($Version.Contains('-')) { $create += '--prerelease' }
    & gh @create
    if ($LASTEXITCODE -ne 0) { throw "gh release create failed (exit code $LASTEXITCODE); look for a draft that was left behind" }
}
elseif ($existing.Count -ne 1 -or -not $existing[0].isDraft) {
    throw "there is not exactly one draft release for $Version"
}

$viewed = & gh release view $Version --repo $repository --json 'isDraft,assets' | Out-String
if ($LASTEXITCODE -ne 0) { throw 'gh release view failed' }
$release = $viewed | ConvertFrom-Json
if (-not $release.isDraft) { throw "the release $Version is not a draft" }
$attached = @($release.assets | ForEach-Object { $_.name } | Sort-Object)
if (($attached -join '|') -cne (($assetNames | Sort-Object) -join '|')) {
    throw "the draft must have exactly $($assetNames -join ' and '), but has: $($attached -join ', ')"
}

$download = Join-Path ([IO.Path]::GetTempPath()) "nextfiler-verify-$([guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $download | Out-Null
try {
    & gh release download $Version --repo $repository --dir $download
    if ($LASTEXITCODE -ne 0) { throw "gh release download failed (exit code $LASTEXITCODE)" }
    Assert-Digests $download
}
finally {
    Remove-Item -LiteralPath $download -Recurse -Force -ErrorAction SilentlyContinue
}
Write-Host 'the downloaded assets are the files that were built'

if ($Publish) {
    # Once more after the download, which takes a while (PR#3267 review). `--verify-tag` would only
    # look at whether a tag exists, and only with `--tag`.
    Assert-RemoteTag
    & gh release edit $Version --repo $repository --draft=false
    if ($LASTEXITCODE -ne 0) { throw "gh release edit failed (exit code $LASTEXITCODE)" }
    Write-Host "Published $Version"
}
else {
    Write-Host "The draft is ready. Publish it with: pwsh packaging/publish_release.ps1 -Version $Version -Publish"
}
