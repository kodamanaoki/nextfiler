//! The release scripts refuse what they are meant to refuse (#3264).
//!
//! `packaging/publish_release.ps1` uploads a draft, downloads it back, compares the digests and
//! publishes; `packaging/check_release_source.ps1` lets a release be built only from a clean
//! checkout of its tag. Both run only at release time, so here they are run for real:
//!
//! - the first against a **fake `gh`** in front of `PATH`, which keeps its "GitHub" in a temporary
//!   folder and logs its calls. Nothing reaches the network;
//! - the second against throwaway Git repositories.
//!
//! They need `pwsh` and `git` on `PATH` and fail (not skip) when one is missing: a skipped gate
//! test would look the same as a passing one.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sha2::{Digest, Sha256};
use tempfile::TempDir;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const ZIP: &str = "nextfiler-v1.2.3-x64.zip";

/// The fake: `state.json` is the release on "GitHub", `assets/` its files, `tag` the tagged commit.
/// An unknown call fails, so a new `gh` call in the script cannot pass unnoticed.
const FAKE_GH: &str = r#"
$ErrorActionPreference = 'Stop'
$root = $env:NF_FAKE_GH
Add-Content -LiteralPath "$root\calls.log" -Value ($args -join ' ')
$state = "$root\state.json"
$global:LASTEXITCODE = 0
switch ("$($args[0]) $($args[1])") {
    'release list' { if (Test-Path $state) { "[$(Get-Content -Raw $state)]" } else { '[]' }; exit 0 }
    'release view' {
        $names = @(Get-ChildItem "$root\assets" -File | ForEach-Object { @{ name = $_.Name } })
        $draft = (Get-Content -Raw $state | ConvertFrom-Json).isDraft
        @{ isDraft = $draft; assets = $names } | ConvertTo-Json -Depth 4
        exit 0
    }
    'release create' {
        foreach ($a in $args) {
            if ($a -match '[\\/]' -and $a -match '\.(zip|exe)$') { Copy-Item -LiteralPath $a "$root\assets" }
        }
        $draft = ($args -contains '--draft').ToString().ToLowerInvariant()
        Set-Content $state "{`"tagName`":`"$($args[2])`",`"isDraft`":$draft}"
        if (Test-Path "$root\corrupt") { Add-Content "$root\assets\$(Get-Content "$root\corrupt")" 'x' }
        if (Test-Path "$root\drop") { Remove-Item "$root\assets\$(Get-Content "$root\drop")" }
        exit 0
    }
    'release download' {
        $dir = $args[[Array]::IndexOf($args, '--dir') + 1]
        Copy-Item "$root\assets\*" $dir
        if (Test-Path "$root\move") { Copy-Item "$root\move" "$root\tag" -Force }
        exit 0
    }
    'release edit' { exit 0 }
}
if ($args[0] -eq 'api') { Get-Content "$root\tag"; exit 0 }
Write-Error "unexpected gh call: $args"
exit 1
"#;

struct Github {
    dir: TempDir,
}

impl Github {
    /// The files of a build with their record, and a "GitHub" with the tag but no release.
    fn new() -> Github {
        Github::of("v1.2.3")
    }

    fn of(version: &str) -> Github {
        let zip = format!("nextfiler-{version}-x64.zip");
        let dir = TempDir::new().unwrap();
        let g = Github { dir };
        for sub in ["bin", "out", "gh/assets"] {
            fs::create_dir_all(g.path(sub)).unwrap();
        }
        fs::write(g.path("bin/gh.ps1"), FAKE_GH).unwrap();
        fs::write(g.path("gh/tag"), COMMIT).unwrap();
        fs::write(g.path("notes.md"), "notes").unwrap();
        fs::write(g.path("out").join(&zip), b"the zip").unwrap();
        fs::write(g.path("out/nextfiler.exe"), b"the exe").unwrap();
        let hash = |bytes: &[u8]| {
            Sha256::digest(bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        fs::write(
            g.path(&format!("out/nextfiler-{version}-x64.sha256")),
            format!(
                "{}  {zip}\n{}  nextfiler.exe\n{COMMIT}  commit\n",
                hash(b"the zip"),
                hash(b"the exe")
            ),
        )
        .unwrap();
        g
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn run(&self, version: &str, args: &[&str]) -> (bool, String) {
        let path = std::env::var_os("PATH").unwrap();
        let path = std::env::join_paths(
            std::iter::once(self.path("bin")).chain(std::env::split_paths(&path)),
        )
        .unwrap();
        let script = common::repo_root().join("packaging/publish_release.ps1");
        let output = pwsh(&script)
            .args(["-Version", version])
            .args(args)
            .arg("-OutDir")
            .arg(self.path("out"))
            .env("PATH", path)
            .env("NF_FAKE_GH", self.path("gh"))
            .output()
            .expect("cannot run pwsh");
        result(output)
    }

    fn draft(&self) -> (bool, String) {
        self.draft_of("v1.2.3")
    }

    fn draft_of(&self, version: &str) -> (bool, String) {
        let notes = self.path("notes.md");
        self.run(version, &["-NotesFile", notes.to_str().unwrap()])
    }

    fn publish(&self) -> (bool, String) {
        self.run("v1.2.3", &["-Publish"])
    }

    /// The logged calls that start with `prefix`.
    fn calls(&self, prefix: &str) -> Vec<String> {
        fs::read_to_string(self.path("gh/calls.log"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.starts_with(prefix))
            .map(str::to_string)
            .collect()
    }
}

fn pwsh(script: &Path) -> Command {
    let mut command = Command::new("pwsh");
    detach_from_git(&mut command)
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(script)
        .env("NO_COLOR", "1");
    command
}

/// `git -C` loses to these variables, which Git sets for its hooks: run from a hook, the commands
/// below would write to the real repository.
fn detach_from_git(command: &mut Command) -> &mut Command {
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
    ] {
        command.env_remove(name);
    }
    command
}

/// Whether it succeeded, and everything it printed with white space removed: PowerShell wraps its
/// error messages, and a message would otherwise not be found across the break.
fn result(output: Output) -> (bool, String) {
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let text = text.chars().filter(|c| !c.is_whitespace() && *c != '|');
    (output.status.success(), text.collect())
}

#[track_caller]
fn refused(outcome: (bool, String), message: &str) {
    let needle: String = message.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(!outcome.0, "accepted, expected `{message}`: {}", outcome.1);
    assert!(
        outcome.1.contains(&needle),
        "refused for another reason than `{message}`: {}",
        outcome.1
    );
}

#[test]
fn a_draft_is_made_verified_and_only_then_published() {
    let g = Github::new();
    let (ok, text) = g.draft();
    assert!(ok, "{text}");
    let create = g.calls("release create");
    assert_eq!(create.len(), 1);
    for part in [
        "release create v1.2.3 ",
        ZIP,
        "nextfiler.exe",
        " --draft",
        " --verify-tag",
    ] {
        assert!(create[0].contains(part), "no `{part}` in {}", create[0]);
    }
    assert!(!create[0].contains("--prerelease"), "{}", create[0]);
    assert_eq!(g.calls("release download").len(), 1);
    assert!(
        g.calls("release edit").is_empty(),
        "the draft run published"
    );

    let (ok, text) = g.publish();
    assert!(ok, "{text}");
    assert_eq!(g.calls("release create").len(), 1);
    assert_eq!(
        g.calls("release download").len(),
        2,
        "published without comparing again"
    );
    let edit = g.calls("release edit");
    assert_eq!(edit.len(), 1);
    assert!(edit[0].contains("v1.2.3") && edit[0].contains("--draft=false"));
}

/// Without `--prerelease`, `/releases/latest` would return the rc, and the update check, which
/// rejects such a tag, would announce nothing to anyone.
#[test]
fn a_tag_with_a_hyphen_is_made_a_prerelease() {
    let g = Github::of("v1.2.3-rc.1");
    let (ok, text) = g.draft_of("v1.2.3-rc.1");
    assert!(ok, "{text}");
    let create = g.calls("release create");
    assert!(
        create.len() == 1 && create[0].contains("--prerelease"),
        "{create:?}"
    );
}

/// A trial build leaves files of this name but no record.
#[test]
fn a_trial_build_is_not_uploaded() {
    let g = Github::of("v1.2.3-trial");
    fs::remove_file(g.path("out/nextfiler-v1.2.3-trial-x64.sha256")).unwrap();
    refused(
        g.draft_of("v1.2.3-trial"),
        "build first with package_release.ps1",
    );
    assert!(g.calls("").is_empty());
}

#[test]
fn a_changed_download_is_never_published() {
    for asset in [ZIP, "nextfiler.exe"] {
        let g = Github::new();
        fs::write(g.path("gh/corrupt"), asset).unwrap();
        refused(g.draft(), "but package_release.ps1 recorded");
        refused(g.publish(), "but package_release.ps1 recorded");
        assert!(g.calls("release edit").is_empty());
    }
}

#[test]
fn a_draft_without_exactly_both_assets_is_never_published() {
    for asset in [ZIP, "nextfiler.exe"] {
        let g = Github::new();
        fs::write(g.path("gh/drop"), asset).unwrap();
        refused(g.draft(), "the draft must have exactly");
        refused(g.publish(), "the draft must have exactly");
        assert!(g.calls("release edit").is_empty());
    }
    let g = Github::new();
    assert!(g.draft().0);
    fs::write(g.path("gh/assets/extra.txt"), "x").unwrap();
    refused(g.publish(), "the draft must have exactly");
    assert!(g.calls("release edit").is_empty());
}

#[test]
fn an_existing_release_is_not_touched() {
    for draft in ["true", "false"] {
        let g = Github::new();
        let state = format!(r#"{{"tagName":"v1.2.3","isDraft":{draft}}}"#);
        fs::write(g.path("gh/state.json"), state).unwrap();
        refused(g.draft(), "already exists");
        assert!(g.calls("release create").is_empty());
    }
}

#[test]
fn only_a_draft_can_be_published() {
    let g = Github::new();
    refused(g.publish(), "there is not exactly one draft");
    let state = r#"{"tagName":"v1.2.3","isDraft":false}"#;
    fs::write(g.path("gh/state.json"), state).unwrap();
    refused(g.publish(), "there is not exactly one draft");
    assert!(g.calls("release edit").is_empty());
}

#[test]
fn a_tag_that_is_not_the_built_commit_is_refused() {
    let g = Github::new();
    assert!(g.draft().0);
    fs::write(g.path("gh/tag"), COMMIT.replace('0', "f")).unwrap();
    refused(g.publish(), "but the files were built from");
    refused(g.draft(), "but the files were built from");
    assert_eq!(g.calls("release create").len(), 1);
    assert!(g.calls("release edit").is_empty());
}

#[test]
fn a_tag_that_moves_during_the_verification_is_not_published() {
    let g = Github::new();
    assert!(g.draft().0);
    fs::write(g.path("gh/move"), COMMIT.replace('0', "f")).unwrap();
    refused(g.publish(), "but the files were built from");
    assert_eq!(g.calls("release download").len(), 2);
    assert!(g.calls("release edit").is_empty());
}

/// A run that a gate stops must not leave the earlier run's files publishable (PR#3267 review).
/// The version here is not the one in Cargo.toml, so the first gate stops the script.
#[test]
fn a_refused_build_leaves_no_earlier_digest_record() {
    let dir = TempDir::new().unwrap();
    let record = dir.path().join("nextfiler-v0.0.0-none-x64.sha256");
    fs::write(&record, "old").unwrap();
    let script = common::repo_root().join("packaging/package_release.ps1");
    let output = pwsh(&script)
        .args(["-Version", "v0.0.0-none", "-OutDir"])
        .arg(dir.path())
        .output()
        .expect("cannot run pwsh");
    refused(result(output), "does not match the version in Cargo.toml");
    assert!(!record.exists(), "the earlier digest record was kept");
}

#[test]
fn files_other_than_the_recorded_build_are_not_uploaded() {
    for asset in [ZIP, "nextfiler.exe"] {
        let g = Github::new();
        fs::write(g.path("out").join(asset), b"rebuilt").unwrap();
        refused(g.draft(), "but package_release.ps1 recorded");
        assert!(g.calls("release create").is_empty());
    }
    let g = Github::new();
    fs::remove_file(g.path("out/nextfiler-v1.2.3-x64.sha256")).unwrap();
    refused(g.draft(), "build first with package_release.ps1");
    assert!(g.calls("").is_empty());
}

#[test]
fn versions_that_are_not_release_tags_are_refused() {
    for version in ["1.2.3", "v1.2", "v1.2.3/x"] {
        let g = Github::new();
        refused(g.run(version, &["-Publish"]), "not a release tag");
        assert!(g.calls("").is_empty());
    }
}

/// A repository with a commit and, when `tag` is given, a tag made with those arguments.
fn repository(tag: &[&str]) -> TempDir {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("docs/user")).unwrap();
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nversion = \"1.2.3\"\n",
    )
    .unwrap();
    fs::write(dir.path().join("docs/user/a.md"), "a\n").unwrap();
    fs::write(dir.path().join(".gitignore"), "*.log\n").unwrap();
    git(&dir, &["init", "-q"]);
    commit(&dir);
    if !tag.is_empty() {
        git(&dir, tag);
    }
    dir
}

fn git(dir: &TempDir, args: &[&str]) {
    let output = detach_from_git(&mut Command::new("git"))
        .arg("-C")
        .arg(dir.path())
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
        .args(["-c", "core.autocrlf=false", "-c", "core.hooksPath=none"])
        .args(args)
        .output()
        .expect("cannot run git");
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

fn commit(dir: &TempDir) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", "c"]);
}

fn check_source(dir: &TempDir, version: &str) -> (bool, String) {
    let script = common::repo_root().join("packaging/check_release_source.ps1");
    let output = pwsh(&script)
        .args(["-Version", version, "-RepoRoot"])
        .arg(dir.path())
        .output()
        .expect("cannot run pwsh");
    result(output)
}

#[test]
fn a_clean_checkout_of_the_tag_is_accepted() {
    for tag in [&["tag", "v1.2.3"][..], &["tag", "-a", "-m", "m", "v1.2.3"]] {
        let dir = repository(tag);
        // An ignored file outside docs/user, such as target/ or config.toml, is not packed.
        fs::write(dir.path().join("build.log"), "x").unwrap();
        let (ok, text) = check_source(&dir, "v1.2.3");
        assert!(ok, "{text}");
    }
}

#[test]
fn a_version_other_than_cargo_toml_is_refused() {
    let dir = repository(&["tag", "v1.2.4"]);
    refused(
        check_source(&dir, "v1.2.4"),
        "does not match the version in Cargo.toml",
    );
}

#[test]
fn a_missing_tag_or_one_on_another_commit_is_refused() {
    refused(
        check_source(&repository(&[]), "v1.2.3"),
        "there is no tag v1.2.3",
    );
    // A branch of that name is not a tag.
    refused(
        check_source(&repository(&["branch", "v1.2.3"]), "v1.2.3"),
        "there is no tag v1.2.3",
    );
    let dir = repository(&["tag", "v1.2.3"]);
    commit(&dir);
    refused(check_source(&dir, "v1.2.3"), "but HEAD is");
}

#[test]
fn a_tree_with_changes_is_refused() {
    let dir = repository(&["tag", "v1.2.3"]);
    fs::write(dir.path().join("docs/user/a.md"), "changed\n").unwrap();
    refused(
        check_source(&dir, "v1.2.3"),
        "the working tree is not clean",
    );

    let dir = repository(&["tag", "v1.2.3"]);
    git(&dir, &["config", "status.showUntrackedFiles", "no"]);
    fs::write(dir.path().join("untracked.txt"), "x").unwrap();
    refused(
        check_source(&dir, "v1.2.3"),
        "the working tree is not clean",
    );
}

#[test]
fn a_file_git_does_not_look_at_is_refused() {
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let dir = repository(&["tag", "v1.2.3"]);
        git(&dir, &["update-index", flag, "docs/user/a.md"]);
        fs::write(dir.path().join("docs/user/a.md"), "changed\n").unwrap();
        refused(
            check_source(&dir, "v1.2.3"),
            "marked assume-unchanged or skip-worktree",
        );
    }
}

#[test]
fn an_ignored_file_that_would_be_packed_is_refused() {
    let dir = repository(&["tag", "v1.2.3"]);
    fs::write(dir.path().join("docs/user/notes.log"), "x").unwrap();
    refused(
        check_source(&dir, "v1.2.3"),
        "docs/user holds files that are not in the repository",
    );
}
