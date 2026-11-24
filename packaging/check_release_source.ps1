<#
.SYNOPSIS
    Refuses to build a release from anything but a clean checkout of its tag (#3264).

.DESCRIPTION
    Requires all of:

    - `-Version` is `v` followed by the version in Cargo.toml;
    - the tag of that name exists and points at HEAD (lightweight or annotated);
    - the working tree has no change and no untracked file, and no file is marked so that Git
      does not look at it;
    - docs/user/, which is packed as a whole folder, holds no untracked file at all, ignored
      files included. Other ignored files (target/, config.toml, ...) are allowed: they are
      not packed.

    package_release.ps1 calls it before anything else; it is a script of its own so that
    tests/release_publish_test.rs can run it on throwaway repositories.

.OUTPUTS
    The commit id of HEAD.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$RepoRoot
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$line = Select-String -LiteralPath (Join-Path $RepoRoot 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' |
    Select-Object -First 1
if (-not $line) { throw 'cannot read the version from Cargo.toml' }
$expected = 'v' + $line.Matches[0].Groups[1].Value
if ($Version -cne $expected) {
    throw "the release version $Version does not match the version in Cargo.toml ($expected)"
}

$head = (& git -C $RepoRoot rev-parse --verify HEAD | Out-String).Trim()
if ($LASTEXITCODE -ne 0 -or -not $head) { throw "cannot read HEAD of $RepoRoot" }
$tagged = (& git -C $RepoRoot rev-parse --verify --quiet "refs/tags/$Version^{commit}" | Out-String).Trim()
if ($LASTEXITCODE -ne 0 -or -not $tagged) { throw "there is no tag $Version in this checkout" }
if ($tagged -ne $head) { throw "the tag $Version points at $tagged, but HEAD is $head" }

# The flags are given explicitly: status.showUntrackedFiles=no in a Git config would hide files.
$changes = @(& git -C $RepoRoot status --porcelain --untracked-files=all)
if ($LASTEXITCODE -ne 0) { throw 'git status failed' }
if ($changes.Count -gt 0) { throw "the working tree is not clean:`n$($changes -join "`n")" }
# `git status` does not look at a file marked assume-unchanged or skip-worktree (`ls-files -v` shows
# a lowercase letter or `S`), so an edit to one would go into the zip unseen (PR#3267 review).
$hidden = @(& git -C $RepoRoot ls-files -v | Where-Object { $_ -cmatch '^([a-z]|S) ' })
if ($LASTEXITCODE -ne 0) { throw 'git ls-files failed' }
if ($hidden.Count -gt 0) {
    throw "files are marked assume-unchanged or skip-worktree, so changes to them are not seen:`n$($hidden -join "`n")"
}
$unpublished = @(& git -C $RepoRoot status --porcelain --untracked-files=all --ignored -- docs/user)
if ($LASTEXITCODE -ne 0) { throw 'git status failed' }
if ($unpublished.Count -gt 0) {
    throw "docs/user holds files that are not in the repository and would be packed:`n$($unpublished -join "`n")"
}

Write-Host "confirmed a clean checkout of the tag $Version ($head)"
$head
