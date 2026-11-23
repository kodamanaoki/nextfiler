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

## 2. Normal release procedure

### Step 1: Pre-checks

Before releasing, run the four CI steps ([Developer Guide 3. CI workflow](guide.md#3-ci-workflow)) locally on an up-to-date `main` and confirm that they all pass. There is no CI workflow on GitHub to check (#2992).

Also run the supply-chain gate that the packaging script runs (#3203):

```powershell
cargo deny check advisories bans sources
```

Running it here finds a new RustSec advisory before the version PR, not after the tag has been
pushed. A failure is either fixed (usually a `cargo update -p <crate>` in its own Issue) or
accepted in `deny.toml` with a reason — see [Supply-Chain Audit](supply_chain.md). The tool is
installed with `cargo install --locked cargo-deny --version 0.22.0` (the version pinned in `release.yml`; keep the two in step).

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

Add the contents of this release to `CHANGELOG.md` (if it exists). A guide to what to include:

- Features added
- Bugs fixed
- Breaking changes (for a MAJOR version bump)

### Step 4: Merge into `main`

After review, merge the version-update PR into the `main` branch.

### Step 5: Create and push the tag

With the `main` branch at the commit to be released, run the four CI steps on that commit, then create a tag with the `v` prefix and push it. Other PRs may have been merged since Step 1, and neither GitHub nor the release workflow runs the tests, so this is the only check of the commit that is actually released.

```bash
git checkout main
git pull
cargo fmt -- --check
cargo check
cargo clippy --all-targets -- -D warnings
cargo test
cargo deny check advisories bans sources
git tag v0.2.0
git push origin v0.2.0
```

Pushing the tag automatically triggers the GitHub Actions release workflow.

**If the release workflow fails at the supply-chain gate after the tag was pushed** (an advisory
published between the check above and the workflow run), nothing has been published yet: the
gate runs before the zip is made and the upload is the last step. The gate reads `deny.toml` from
the tagged commit, so re-running the workflow cannot pick up a fix. Fix it on `main` in its own
Issue (an update, or an acceptance in `deny.toml` with a reason), then move the tag to the new
commit and push it again:

```bash
git push origin :refs/tags/v0.2.0
git tag -d v0.2.0
git checkout main
git pull
git tag v0.2.0
git push origin v0.2.0
```

Moving the tag is safe only because no release was created from it; once a release is
published, ship the fix as the next PATCH version instead.

---

## 3. Flow of the GitHub Actions release build

When a tag of the form `v*` is pushed, [.github/workflows/release.yml](../../../.github/workflows/release.yml) starts.

```
Tag push (v*)
    ↓
[release.yml]
    ↓
Install cargo-deny (pinned version) on a windows-latest runner
    ↓
packaging/package_release.ps1
  ├ Run cargo deny check advisories bans sources (fail on an advisory that deny.toml does not accept, #3203)
  ├ Run cargo build --release --locked: nextfiler.exe and gen_third_party_licenses.exe, at the paths Cargo reports
  │ (with --remap-path-prefix for CARGO_HOME and the sysroot's rust-src, and /d1trimfile for C/C++, #3239)
  │ (gen_app_icon.exe is also built, but it is a tool for regenerating the .ico during development and is not part of the distribution)
  ├ Inspect the import table of nextfiler.exe (fail if the C runtime is dynamically linked)
  ├ Fail if nextfiler.exe still holds the CARGO_HOME, sysroot or rust-src path (#3239)
  ├ Pack as listed in packaging/contents.txt
  ├ Generate THIRD-PARTY-LICENSES.md with gen_third_party_licenses
  └ List and inspect the contents of the zip (fail if developer-only files are mixed in)
    ↓
Attach nextfiler-<tag>-x64.zip and nextfiler.exe to GitHub Releases
```

You can check the progress and result of the build on the Actions tab.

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
`/d1trimfile:<CARGO_HOME>\` through `CFLAGS` / `CXXFLAGS`, because `assert` in `lzma-sys` embeds
`__FILE__` as UTF-16. It stops if `RUSTFLAGS` /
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
| `docs/` | The contents of `docs/user/` |
| `LICENSE` | The repository root |
| `THIRD-PARTY-NOTICES.md` | The repository root (items with their own terms and items that require the full text to be reproduced) |
| `THIRD-PARTY-LICENSES.md` | Generated at release time (the copyright notice of each crate) |

The list has a single source, [packaging/contents.txt](../../../packaging/contents.txt),
and both the packaging script and `tests/release_package_test.rs` read it. **When you change
the bundled items, fix that file** — adding a name on the script side is not followed by the checks.

`THIRD-PARTY-LICENSES.md` is not committed and is generated at every release (it is about 400 KB, and
the whole file is rewritten every time dependencies are bumped). That the generation is not broken is
measured on every PR by `tests/third_party_licenses_test.rs` — it looks at **whether the materials (the license files
placed in the source of each crate) are all there**, so it fails without waiting for a release.

You can also build the same zip locally. A tag is not needed, but `cargo-deny` and network
access are (the script runs the supply-chain gate first, and the advisory database is fetched),
and the zip is not made while the gate fails. The script builds the release itself
(`cargo build --release --locked`) and packs only that build's output, so the checked
`Cargo.lock` and the packed executable always come from the same checkout; an executable left in
`target\release` from an earlier build is never packed on its own.

```powershell
pwsh packaging/package_release.ps1
```

---

## 4. How to check the artifacts

### Check from GitHub Releases

1. Open the **Releases** page of the repository
2. Select the release of the target version
3. Confirm that `nextfiler-<tag>-x64.zip` and `nextfiler.exe` are shown in the **Assets** section
4. Download and extract the zip, and confirm that `nextfiler.exe` starts and that copying the bundled
   `config.toml.example` to `config.toml` makes the settings get read
5. Compare the **SHA-256 digest** that GitHub shows for each asset with the downloaded file:
   `(Get-FileHash .\<file> -Algorithm SHA256).Hash` must equal the digest (compare without case)
   (no separate checksum file is published; see [Checksums](release_hardening.md#4-checksums))

`nextfiler.exe` is listed on its own so as not to break the practice in which users who already use the app
replace only the executable ([Installation and launch](../../user/installation.md#replacing-with-a-newer-version)).

### Check from the Actions log

The release workflow (`.github/workflows/release.yml`) does not save intermediate artifacts as artifacts (it does not use `upload-artifact`). To see the contents of the zip before it is attached to the release, open the relevant workflow on the Actions tab and check the log of the packaging step. The log prints the contents of the zip one line at a time.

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
cargo deny check advisories bans sources
```

### Step 4: Merge into `main`

Create a PR and, after review, merge it into `main`.

### Step 5: Push the tag

As in a normal release, run the four CI steps on the commit you tag.

```bash
git checkout main
git pull
cargo fmt -- --check
cargo check
cargo clippy --all-targets -- -D warnings
cargo test
cargo deny check advisories bans sources
git tag v0.2.1
git push origin v0.2.1
```

As with a normal release, GitHub Actions starts automatically, and the zip and `nextfiler.exe` are published to Releases.

---

## 6. Manual release procedure (when GitHub Actions is unavailable)

If the automatic build fails because of GitHub Actions usage limits or the like, release from your local machine with the following steps.

> **Prerequisite:** the `gh` CLI is installed and `gh auth login` authentication is complete, and
> `cargo-deny` is installed (`cargo install --locked cargo-deny --version 0.22.0` (the version pinned in `release.yml`; keep the two in step)) — the packaging script refuses
> to run without it.

### Step 1: Run the release build and packaging locally

Build on a Windows environment (PowerShell) and assemble the zip with the same script as the workflow.
The script runs the gate, then `cargo build --release --locked`, then packs that build's output —
do not build separately and do not upload an executable from another build.

```powershell
pwsh packaging/package_release.ps1 -Version v0.2.0
```

On success you get `target\release\package\nextfiler-v0.2.0-x64.zip` and
`target\release\package\nextfiler.exe` (a copy of the exe from the same build). Upload only these
two: the script takes the executable from the path Cargo reports for its own build, so it is
correct even when `CARGO_TARGET_DIR` or `build.target-dir` moves Cargo's output, while
`target\release\nextfiler.exe` may then be a leftover. If you omit `-Version`, it uses
the version in `Cargo.toml` with `v` prepended.

Before packing, the script runs the release gate on the exe (`packaging/check_release_exe.ps1`:
mitigations, `DependentLoadFlags`, the `asInvoker` manifest, build-machine paths;
[Release Binary Hardening](release_hardening.md#6-the-release-gate)) and makes no zip when it
fails. Its last two lines are the SHA-256 of the zip and of the exe: keep them, and after the
upload compare them with the digests GitHub shows for the assets (section 4).

### Step 2: Create the tag if it does not exist

```bash
git checkout main
git pull
git tag v0.2.0
git push origin v0.2.0
```

If the tag has already been pushed (for example, when Actions failed partway), skip this step.

### Step 3: Create the GitHub Release and upload the artifacts

```bash
gh release create v0.2.0 \
  target/release/package/nextfiler-v0.2.0-x64.zip \
  target/release/package/nextfiler.exe \
  --title "v0.2.0" \
  --notes "Write the release notes here"
```

If the release has already been created and you only need to upload, use `upload`.

```bash
gh release upload v0.2.0 target/release/package/nextfiler-v0.2.0-x64.zip target/release/package/nextfiler.exe
```

### Step 4: Check the artifacts

```bash
gh release view v0.2.0
```

You are done when the zip and `nextfiler.exe` are shown in Assets.

---

## 7. Release checklist

```
[ ] The four CI steps pass locally on the main commit that is tagged
[ ] cargo deny check advisories bans sources passes (or every failure is accepted in deny.toml with a reason)
[ ] The version in Cargo.toml has been updated correctly
[ ] Cargo.lock has been updated to match the change to Cargo.toml
[ ] The CHANGELOG describes the changes in this release
[ ] The version-update PR has been merged into main
[ ] The tag has been created and pushed in the v<version number> form
[ ] release.yml in GitHub Actions completed normally
[ ] The contents of the zip shown in the packaging step log contain no developer documents
[ ] nextfiler-<tag>-x64.zip and nextfiler.exe are attached to GitHub Releases
[ ] The release executable keeps its mitigations (release_hardening.md §6, §8)
[ ] The SHA-256 of each downloaded asset equals the digest shown on the Releases page
[ ] Operation has been confirmed with the nextfiler.exe from the extracted zip
[ ] Copying the bundled config.toml.example to config.toml makes the settings get read
```
