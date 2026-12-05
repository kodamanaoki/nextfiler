# Release Procedure

A document describing the NextFiler release flow.

---

## 1. Version numbering policy

The version number is managed in one place, the `version` field of [Cargo.toml](../../../Cargo.toml).

```toml
[package]
version = "1.2.3"
```

Version numbers follow [Semantic Versioning](https://semver.org/).

| Kind | Change | Example |
|------|----------|----|
| MAJOR | Breaking changes, API changes that are not compatible | `1.0.0` → `2.0.0` |
| MINOR | Backward-compatible feature additions | `1.0.0` → `1.1.0` |
| PATCH | Backward-compatible bug fixes | `1.0.0` → `1.0.1` |

> **Relationship to the update check (#803)**
> The user's application detects a published release at startup by looking at
> `https://api.github.com/repos/kodamanaoki/nextfiler/releases/latest`, and if it is a newer version,
> guides the user to the release page with a toast. The decision compares the `version` in `Cargo.toml` with the
> `major.minor.patch` of the release tag. Therefore:
>
> - Use the `v1.2.3` form for tags, and make it match the `version` in `Cargo.toml`
>   (a mismatch could make the app announce itself as a newer version).
> - **A tag that does not have all three components `MAJOR.MINOR.PATCH` (`v1` / `v1.2`) is not announced.**
>   If a missing component were treated as 0 and announced, every tagging mistake would
>   guide users to the wrong release, so the comparison side rejects it.
> - **A prerelease tag (one that contains a `-`, such as `v1.2.3-rc.1`) is not announced.**
>   In addition to `/releases/latest` not returning prereleases, the comparison side rejects them too.
> - A release that is still a draft is not announced (it appears in `/releases/latest` only once published).
>
> For the destination, the timing, and the opt-out setting, see
> [Settings and Configuration Detailed Specification 1.4](../specs/operations/configuration.md#14-update-check-update_check).

---

## 2. Release procedure

Releases are built and uploaded by hand from a local Windows machine, with two scripts:
`packaging/package_release.ps1` builds and packs, `packaging/publish_release.ps1` uploads, verifies
and publishes. GitHub Actions is not used (#3264).

> **Prerequisites:** PowerShell 7 (`pwsh`), `cargo-deny`, the `gh` CLI with `gh auth login` done, and the
> [values file of the publishing check](publishing.md#personal-values).

### Step 1: Pre-checks

Before releasing, run the five CI steps ([Developer Guide 3. CI workflow](guide.md#3-ci-workflow)) locally on an up-to-date `main` and confirm that they all pass. There is no CI workflow on GitHub to check (#2992).

Also run the supply-chain gate that the packaging script runs (#3203):

```powershell
cargo deny check advisories bans sources
```

Running it here finds a new RustSec advisory before the version PR, not after the tag has been
pushed. A failure is either fixed (usually a `cargo update -p <crate>` in its own Issue) or
accepted in `deny.toml` with a reason — see [Supply-Chain Audit](supply_chain.md). Use the version of
cargo-deny that `packaging/package_release.ps1` pins (`$CargoDenyVersion`); the script refuses another
one and prints the install command.

### Step 2: Update the version in `Cargo.toml`

Create a PR against the `main` branch and update the version in `Cargo.toml`.

```toml
# before
version = "0.1.0"

# after (example: a minor release)
version = "0.2.0"
```

> **Note:** Changing `Cargo.toml` also updates `Cargo.lock` automatically. Include both files in the commit.

### Step 3: Update the CHANGELOG

[CHANGELOG.md](../../../CHANGELOG.md) is the record of every release, in the
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) style, and the GitHub release notes are
made from it (Step 7). Its `Unreleased` section holds the changes merged since the last release.
An ordinary PR does not have to edit it: the section is brought up to date at release time.

In the same version-update PR:

1. Check `Unreleased` against the merged PRs since the last tag
   (`git log --oneline v<last>..origin/main`) and add what is missing. A change is listed when a
   user can see it: features (`Added`), changed behavior or updated dependencies (`Changed`), bug
   fixes (`Fixed`), and fixes of a security weakness (`Security`), with the Issue number. Changes
   that only touch the developer documentation, the tests or the workflow are left out, and a
   breaking change (a MAJOR version bump) is said first in its group.
2. Rename `## [Unreleased]` to `## [0.2.0] - <date>` and put an empty `## [Unreleased]` above it.
3. At the bottom, point `[Unreleased]` at `compare/v0.2.0...HEAD` and add
   `[0.2.0]: .../compare/v<last>...v0.2.0`.

`tests/changelog_test.rs` fails while the version in `Cargo.toml` has no section or a section has
no link. A release whose downloads are withdrawn later keeps its section and gets `[YANKED]` after
its date, with one line saying so.

### Step 4: Merge into `main`

After review, merge the version-update PR into the `main` branch.

### Step 5: Create and push the tag

With the `main` branch at the commit to be released, run the five CI steps on that commit, then create a tag with the `v` prefix and push it. Other PRs may have been merged since Step 1, and nothing runs the tests later, so this is the only check of the commit that is actually released.

For the same reason, compare `git log --oneline v<last>..HEAD` with the version's section of
`CHANGELOG.md` before tagging. A user-visible change merged after the version-update PR would
otherwise be in the release but in no section (the next release reads the log from this tag on).
If one is missing, add it in a PR and start this step again.

```bash
git checkout main
git pull
cargo fmt -- --check
cargo check
cargo clippy --all-targets -- -D warnings
cargo test
cargo test --test publishing_test -- --include-ignored
cargo deny check advisories bans sources
git tag v0.2.0
git push origin v0.2.0
```

### Step 6: Build from a clean checkout of the tag

Make a worktree of the tag **outside the repository folder** (inside it, Cargo would also read the
`.cargo/config.toml` of the surrounding checkout), and build there:

```powershell
git worktree add --detach ..\nextfiler-v0.2.0 v0.2.0
cd ..\nextfiler-v0.2.0
pwsh packaging/package_release.ps1 -Version v0.2.0
```

With `-Version`, the script first requires that the tag matches `Cargo.toml` and points at `HEAD`,
and that the tree is clean, untracked files included (`packaging/check_release_source.ps1`; ignored
files are allowed except under `docs/user/`, which is packed whole). It then runs the gate, the
build and the checks of section 3. Only when all of them pass does it write the `.sha256` record,
without which `publish_release.ps1` does not upload anything. On success
`target\release\package\` holds:

| File | Use |
| --- | --- |
| `nextfiler-v0.2.0-x64.zip` | Attached to the release |
| `nextfiler.exe` | Attached to the release (a copy of the exe from the same build) |
| `nextfiler-v0.2.0-x64.sha256` | The two SHA-256 values the script prints and the commit, read in the next steps; not attached |

Never upload an executable from another build.

**If the script fails at a gate here** (an advisory published after Step 5, for example), nothing
has been published yet. The gate reads `deny.toml` from the tagged commit, so running it again cannot
pick up a fix. If a draft was already made, delete it first (Step 7). Go back to the main checkout,
remove the worktree and the tag, fix the problem on `main` in its own Issue (an update, or an
acceptance in `deny.toml` with a reason), then do Step 5 again as a whole, checks included:

```bash
cd ../nextfiler
git worktree remove --force ../nextfiler-v0.2.0
git push origin :refs/tags/v0.2.0
git tag -d v0.2.0
```

Moving the tag is safe only because no release was published from it. Once a release is published, ship the fix as the next PATCH version instead.

### Step 7: Make the draft release

Write the release notes to a file outside the worktree: copy the body of this version's section of
`CHANGELOG.md` (the groups below its heading) as it is, so that the two never disagree. Then:

```powershell
pwsh packaging/publish_release.ps1 -Version v0.2.0 -NotesFile ..\notes.md
```

The script checks that the tag on GitHub is the commit that was built and that no release exists
for it, makes a **draft** release with the zip and the exe attached, **downloads both** and compares
their SHA-256 with the recorded values. It publishes nothing. If it fails after the draft was made,
delete the draft (`gh release delete v0.2.0`, without `--cleanup-tag`) and run it again.

### Step 8: Publish

Look at the draft on the Releases page (section 4), then:

```powershell
pwsh packaging/publish_release.ps1 -Version v0.2.0 -Publish
```

It downloads and compares the assets once more, and publishes only when they match. A stable release
is visible to the update check (`/releases/latest`, #803) from that moment, so **never publish in
another way**. A tag with a `-` is made a prerelease. Afterwards remove the worktree:
`git worktree remove --force ..\nextfiler-v0.2.0` (from the main checkout).

---

## 3. Release build

```
packaging/package_release.ps1
  ├ Release only (-Version): require a clean checkout of the tag (#3264)
  ├ Require the pinned cargo-deny, and run cargo deny check advisories bans sources (fail on an advisory that deny.toml does not accept, #3203)
  ├ Release only (-Version): run the search for personal values (publishing.md, #3266; fail without the values file)
  ├ Run cargo build --release --locked --target x86_64-pc-windows-msvc (the package is x64 only): nextfiler.exe and gen_third_party_licenses.exe, at the paths Cargo reports
  │ (the same --target is passed to gen_third_party_licenses below, so a build.target in a Cargo config cannot split them, #3209)
  │ (with --remap-path-prefix for CARGO_HOME and the sysroot's rust-src, and /d1trimfile for C/C++, #3239)
  │ (gen_app_icon.exe is also built, but it is a tool for regenerating the .ico during development and is not part of the distribution)
  ├ Run packaging/check_release_exe.ps1 on nextfiler.exe: CRT, mitigations, manifest, build-machine paths
  │ (release_hardening.md section 6)
  ├ Pack as listed in packaging/contents.txt
  ├ Generate THIRD-PARTY-LICENSES.md with gen_third_party_licenses, and SBOM.cdx.json (CycloneDX 1.6) from the same collection of crates
  │ (the crates of that --target; THIRD-PARTY-NOTICES.md counts every platform)
  ├ List and inspect the contents of the zip (fail if developer-only files are mixed in)
  └ Print the SHA-256 of both files; for a release, check the checkout again and record them
```

### Static linking of the C runtime (#2824)

[.cargo/config.toml](../../../.cargo/config.toml) specifies `-C target-feature=+crt-static`,
statically linking the MSVC C runtime into the exe. As a result, the distributed exe does not import `VCRUNTIME140.dll` /
`api-ms-win-crt-*.dll` and does not ask users to install the Visual C++ Redistributable
(the "Additional runtime: not required" in the [requirements for users](../../user/installation.md) presupposes this).

- The setting also applies to debug builds and tests. That it has not come off is checked by `tests/crt_static_test.rs`
  (the debug `nextfiler.exe` and the test's own exe) and by the packaging script (the exe that is distributed).
- If you set the environment variable `RUSTFLAGS` / `CARGO_ENCODED_RUSTFLAGS`, the rustflags of
  `.cargo/config.toml` are not added to them but **ignored entirely**. If you make a release build locally with those set,
  it stops at the packaging check. Also, `[target.…] rustflags` in `.cargo/config.toml` takes precedence over
  `[build] rustflags`, so a `[build] rustflags` written in a per-user config has no effect.

### Mitigations (#3204)

[.cargo/config.toml](../../../.cargo/config.toml) also turns on Control Flow Guard (`-C control-flow-guard`
plus `/guard:cf` in `CFLAGS_x86_64_pc_windows_msvc` / `CXXFLAGS_x86_64_pc_windows_msvc` for the C/C++ code
of the dependencies) and, on x86-64, CET shadow stack compatibility (`-C link-arg=/CETCOMPAT`). A plain
`CFLAGS` / `CXXFLAGS` in the environment adds to these; a variable of the same target-specific name replaces
them, and `tests/binary_hardening_test.rs` then fails. The measurements, what is accepted and how to
re-measure are in [Release Binary Hardening](release_hardening.md).

### Build-machine paths (#3239)

Panic locations of the dependencies and of std generics carry the absolute path of their source,
which on a releaser's machine is under `%USERPROFILE%\.cargo` and `%USERPROFILE%\.rustup`. The
packaging script therefore builds with `--remap-path-prefix` (CARGO_HOME → `/cargo`, the
sysroot's `lib\rustlib\src\rust` → `/rustc/<commit-hash>`), passed through `cargo build --config`
so that the rustflags of `.cargo/config.toml` are kept. The C/C++ dependencies get MSVC's
`/d1trimfile:<CARGO_HOME>\` through `CFLAGS` / `CXXFLAGS`, because a C `assert` embeds
`__FILE__` as UTF-16 (the former `lzma-sys` did); `aws-lc-sys` compiles by 8.3 short path, so the
short form of CARGO_HOME is trimmed too, and the exe check looks for the short forms of CARGO_HOME
and the profile as well (#3353). It stops if `RUSTFLAGS` /
`CARGO_ENCODED_RUSTFLAGS` is set (remove it and run again), and if the built exe still contains
the CARGO_HOME path, the sysroot or a rust-src path. **Build the release with the script, not
with a plain `cargo build --release`**: only the script's build is remapped. Details and the
measurement are in [Release Binary Hardening](release_hardening.md) section 2.

### Contents of the distribution (#1513)

The zip has exactly one `nextfiler-<tag>-x64/` folder at the top level, and the bundled items below are packed into it
(the packaging script checks that every path in the zip is under this folder).

| Bundled item (inside `nextfiler-<tag>-x64/`) | Source |
| --- | --- |
| `nextfiler.exe` | The release build made by the packaging script (the path Cargo reports for it) |
| `README.md` | [packaging/README.dist.md](../../../packaging/README.dist.md) |
| `config.toml.example` | The repository root |
| `CHANGELOG.md` | The repository root (as of the tag, so it holds the section of the release; it lets a user who replaces the exe read what changed offline) |
| `docs/` | The contents of `docs/user/` |
| `LICENSE` | The repository root |
| `THIRD-PARTY-NOTICES.md` | The repository root (items with their own terms and items that require the full text to be reproduced) |
| `THIRD-PARTY-LICENSES.md` | Generated at release time (the copyright notice of each crate) |
| `SBOM.cdx.json` | Generated at release time: the CycloneDX 1.6 SBOM of the same crates as `THIRD-PARTY-LICENSES.md` (#3209) |

The list has a single source, [packaging/contents.txt](../../../packaging/contents.txt),
and both the packaging script and `tests/release_package_test.rs` read it. **When you change
the bundled items, fix that file** — adding a name on the script side is not followed by the checks.
The table above and the contents table of [Installation and launch](../../user/installation.md)
("Getting NextFiler") are hand-written copies of the same list; the test also checks that each
names exactly the entries of `contents.txt` (#3312, #3319), so update both with it.

`THIRD-PARTY-LICENSES.md` is not committed and is generated at every release (it is about 400 KB, and
the whole file is rewritten every time dependencies are bumped). That the generation is not broken is
measured on every PR by `tests/third_party_licenses_test.rs` — it looks at **whether the materials (the license files
placed in the source of each crate) are all there**, so it fails without waiting for a release.

`SBOM.cdx.json` is generated in the same call and likewise not committed. The same test file checks on every PR
that the SBOM lists exactly the crates of the notice, that it is valid against the official CycloneDX
schema (vendored in `tests/fixtures/cyclonedx/`), and that every reference in its dependency graph points at a listed component.

You can also make a trial zip at any time. Without `-Version` no tag and no clean tree are needed,
but `cargo-deny` and network access are (the script runs the supply-chain gate first, and the
advisory database is fetched), and the zip is not made while the gate fails. A trial is named
`nextfiler-v<version>-trial-x64.zip` and goes to `target\release\package-trial\`, and
`publish_release.ps1` does not take it. Either way the script builds the release itself
(`cargo build --release --locked`) and packs only that build's output, at the path Cargo reports
(so `CARGO_TARGET_DIR` and `build.target-dir` are followed); an executable left in
`target\release` from an earlier build is never packed on its own.

```powershell
pwsh packaging/package_release.ps1
```

---

## 4. How to check the artifacts

### Check from GitHub Releases

1. Open the **Releases** page of the repository (a draft is shown to the owner)
2. Select the release of the target version
3. Confirm that `nextfiler-<tag>-x64.zip` and `nextfiler.exe` are shown in the **Assets** section
4. Download and extract the zip, and confirm that `nextfiler.exe` starts and that copying the bundled
   `config.toml.example` to `config.toml` makes the settings get read
5. Compare the **SHA-256 digest** that GitHub shows for each asset with the downloaded file:
   `(Get-FileHash .\<file> -Algorithm SHA256).Hash` must equal the digest (compare without case)
   — `publish_release.ps1` has done this for the uploaded files; here it checks the download of a user
   (no separate checksum file is published; see [Checksums](release_hardening.md#4-checksums))

`nextfiler.exe` is listed on its own so as not to break the practice in which users who already use the app
replace only the executable ([Installation and launch](../../user/installation.md#replacing-with-a-newer-version)).

---

## 5. Hotfix release procedure

To urgently fix a production bug, follow the steps below.

### Step 1: Create a hotfix branch

```bash
git checkout main
git pull
git checkout -b hotfix/v0.2.1
```

### Step 2: Fix the bug and update the version

Fix the bug and increment the PATCH version in `Cargo.toml`.

```toml
# before
version = "0.2.0"

# after
version = "0.2.1"
```

### Step 3: Check CI

```bash
cargo fmt
cargo check
cargo clippy --all-targets -- -D warnings
cargo test --verbose
cargo test --test publishing_test -- --include-ignored
cargo deny check advisories bans sources
```

### Step 4: Merge into `main`

Create a PR and, after review, merge it into `main`.

### Step 5: Tag, build and publish

From here on it is the same as a normal release: follow [section 2](#2-release-procedure) from
"Step 5: Create and push the tag" with `v0.2.1`.

---

## 6. Release checklist

```
[ ] The five CI steps pass locally on the main commit that is tagged
[ ] cargo deny check advisories bans sources passes (or every failure is accepted in deny.toml with a reason)
[ ] The version in Cargo.toml has been updated correctly
[ ] Cargo.lock has been updated to match the change to Cargo.toml
[ ] CHANGELOG.md has the section of this version with its date and compare link, and an empty Unreleased
[ ] The release notes are the body of that section
[ ] The version-update PR has been merged into main
[ ] The tag has been created and pushed in the v<version number> form
[ ] package_release.ps1 -Version <tag> completed in a clean checkout of the tag
[ ] The contents of the zip printed by the script contain no developer documents
[ ] publish_release.ps1 made the draft with nextfiler-<tag>-x64.zip and nextfiler.exe and the SHA-256 of both downloads matched
[ ] The release executable keeps its mitigations (release_hardening.md §6, §8)
[ ] Operation has been confirmed with the nextfiler.exe from the extracted zip
[ ] Copying the bundled config.toml.example to config.toml makes the settings get read
[ ] publish_release.ps1 -Publish published the draft
```
