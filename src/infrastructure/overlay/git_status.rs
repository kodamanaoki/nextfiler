//! An [`OverlayProvider`] that returns the state of a Git working tree (#479). The equivalent of
//! Dolphin's Git plugin.
//!
//! For each directory it launches `git` twice (`rev-parse` to find the root of the repository, and
//! `status` to read the state). Both run inside [`OverlayProvider::begin`] = **off the UI thread**.
//!
//! # Decisions
//!
//! - **`--porcelain=v1 -z`**. With `-z` the output is NUL-separated and no quoting or escaping of
//!   paths happens at all. Without `-z`, a name that contains non-ASCII characters or whitespace is
//!   enclosed in `"..."` and becomes an octal escape like `\303\251`, and Japanese file names would
//!   not match at all.
//! - **`--no-optional-locks`**. By default `git status` tries to update the index (writing stat
//!   information back) and takes `.git/index.lock`. Doing that every time a list is viewed could
//!   conflict with a git the user runs in another shell. This only reads, so the optional lock is
//!   dropped.
//! - **`-- .`** narrows the target to under the current directory. When a deep place in a huge
//!   repository is opened, there is no need to count unrelated differences.
//! - **The state of a child directory is folded up into the parent.** If `src/a.rs` is changed and
//!   the root of the repository is open, the `src` folder shows "changed" (the same as Dolphin).
//!   Without folding, you would not know there is a change inside until you open the folder.
//!
//! # The browsed repository is untrusted (#3214)
//!
//! The overlay is on by default and runs as soon as a folder is listed, and the folder may come
//! from an extracted archive, a USB stick or a network share. Its `.git/config` must therefore not
//! be able to make git run a command. `git status` runs repository-controlled commands through
//! these routes (each measured with a marker command on git 2.56 for Windows), and every call is
//! closed off as follows:
//!
//! - **`core.fsmonitor`** (a hook command, or `true` for the built-in daemon) is run by `status`.
//!   Overridden with `core.fsmonitor=false`.
//! - **Filter drivers** (`filter.<name>.clean` / `.process`) are run by `status` to compare the
//!   content of a file whose stat data no longer matches the index — which is every file of an
//!   extracted copy. The attribute that selects the driver can live in the tree's `.gitattributes`
//!   or in `.git/info/attributes`, so it cannot be overridden from outside
//!   (`core.attributesFile` ranks below both). Instead the **driver definitions** coming from any
//!   scope other than `system` / `global` are listed first ([`repository_filter_overrides`]) and
//!   overridden with an empty value, which makes git treat the driver as absent; its `required` is
//!   overridden with `false` too, or `status` would fail on the first such file and the whole
//!   folder would lose its badges (`git lfs install --local` writes `required`). The user's own
//!   drivers (`git lfs install` writes them to `global`) stay in effect, so an LFS file does not
//!   turn "modified". A driver name that is not UTF-8 cannot be overridden (see
//!   [`parse_filter_listing`]), so such a repository is not read at all.
//! - **Submodules**: `status` descends into each submodule with a child `git status`, which reads
//!   **that** repository's config — the filter listing above does not cover it.
//!   `--ignore-submodules=dirty` keeps git out of the submodule. A submodule whose checked-out
//!   commit moved is still reported; one whose only changes are uncommitted or untracked files
//!   inside it no longer gets a badge.
//! - **Lazy fetch**: in a partial clone, git fetches a missing object from the repository's remote,
//!   which runs `remote.<name>.uploadpack` (a `file://` remote) or `core.sshCommand`.
//!   `GIT_NO_LAZY_FETCH=1` stops the attempt; `protocol.allow=never` and a `never` for each named
//!   transport (a repository's `protocol.<name>.allow` outranks the plain default) refuse it as a
//!   second layer.
//! - **Hooks**: `status` with `--no-optional-locks` writes no index and runs none, but
//!   `core.hooksPath=NUL` is set anyway so that a future flag cannot bring one in.
//!
//! The overrides are passed through `GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_<n>` /
//! `GIT_CONFIG_VALUE_<n>`, not `-c key=value`: a subsection may contain `=`, and `-c` splits at the
//! first one, so a driver named `a=b` would turn the override into a different key. The variables
//! are inherited by the child processes git starts. git reads them from 2.31 on and
//! `GIT_NO_LAZY_FETCH` from 2.45 on; an older git is not used ([`MIN_GIT_VERSION`]).
//!
//! `git` itself is resolved to an absolute path by
//! [`resolve_program`](crate::infrastructure::process_launch::resolve_program) (System32, Windows,
//! the absolute entries of `PATH`). A bare `Command::new("git")` looks in the **executable's own
//! folder** first, so a `git.exe` placed next to a portable `nextfiler.exe` would run on every
//! listing.
//!
//! Not covered:
//!
//! - the `core.virtualFilesystem` hook of Microsoft's git fork (VFS for Git);
//! - a `.git` file whose `gitdir:` names a UNC path, which makes git contact that server the way
//!   any other access to the path would;
//! - a config that changes between the filter listing and `status` (two processes, each reading
//!   `.git/config` afresh): a share whose server answers the two reads differently can add a
//!   driver the listing did not see.
//!
//! # Matching paths
//!
//! The paths `--porcelain` returns are **relative to the root of the repository** and separated by
//! `/`. [`FileItem::path`] of the list is the real path the listing returned (`\`, because this is
//! Windows). As it is, it cannot be looked up in a `HashMap<PathBuf, _>` (the comparison of `Path`
//! treats separators as the same, but **the hash is of the byte sequence**, so `C:/a/b` and
//! `C:\a\b` are different keys). In addition, Windows file names are case-insensitive, and git
//! returns the spelling at commit time. So both sides are passed through [`to_slash_lower`]
//! (`/`-separated, lowercase) and the resulting string is used as the key.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::OnceLock;

use crate::application::item_model::OverlayCorner;
use crate::application::overlay_provider::{OverlayProvider, OverlaySession};
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::FileItem;
use crate::domain::overlay_state::OverlayState;
use crate::domain::virtual_path::VirtualPath;

/// Launches the child process without showing a console window (`CREATE_NO_WINDOW`).
///
/// Without it, a black console flickers for a moment every time a folder is opened.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The provider that returns the state of a Git working tree.
#[derive(Debug, Default)]
pub struct GitStatusProvider;

impl GitStatusProvider {
    pub fn new() -> Self {
        Self
    }
}

impl OverlayProvider for GitStatusProvider {
    fn id(&self) -> &'static str {
        "git"
    }

    /// Bottom right. The shell-derived overlay (#898) is composited at the bottom left of the base
    /// icon, so they do not overlap.
    fn corner(&self) -> OverlayCorner {
        OverlayCorner::BottomRight
    }

    fn begin(&self, dir: &VirtualPath) -> Result<Option<Box<dyn OverlaySession>>, AppError> {
        // Only real local paths are targets. Cloud, inside an archive and pseudo file systems have
        // no working tree.
        let Some(path) = dir.as_physical_path() else {
            return Ok(None);
        };
        let Some(root) = repo_root(path) else {
            // There is no git, or this is not a repository. Both are "out of scope" and are not
            // errors (if a warning appeared every time a non-Git folder was opened, real failures
            // would be buried).
            return Ok(None);
        };
        let status_failed =
            || AppError::Unknown(ErrorDetail::key("error-detail-git-status-failed"));
        // If the drivers cannot be listed, the status is not read at all (fail closed): running it
        // without the overrides is exactly what this guards against.
        let filters = repository_filter_overrides(path).ok_or_else(status_failed)?;
        let Some(output) = run_git_with(
            path,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--ignore-submodules=dirty",
                "--",
                ".",
            ],
            &filters,
        )
        .filter(|output| output.status.success()) else {
            return Err(status_failed());
        };
        let output = output.stdout;
        let states = fold_to_directory(&parse_porcelain_z(&output), &root, path);
        Ok(Some(Box::new(GitStatusSession { states })))
    }
}

/// The state table for one directory. The key is the full path passed through [`to_slash_lower`].
struct GitStatusSession {
    states: HashMap<String, OverlayState>,
}

impl OverlaySession for GitStatusSession {
    fn state(&self, item: &FileItem) -> Option<OverlayState> {
        self.states.get(&to_slash_lower(&item.path)).copied()
    }
}

/// The root of the working tree of the repository that contains `path`. `None` if there is no git
/// or it is not a repository.
fn repo_root(path: &Path) -> Option<String> {
    let output = run_git(path, &["rev-parse", "--show-toplevel"])?;
    let root = String::from_utf8_lossy(&output).trim().to_string();
    if root.is_empty() {
        return None;
    }
    Some(to_slash_lower(Path::new(&root)))
}

/// Runs `git` in `dir` and returns standard output only on success.
///
/// Every failure (no git, not a repository, any other error) is `None`. Only where the caller needs
/// to tell "out of scope" from "cannot run" is it separated, by the result of the preceding
/// `rev-parse`.
fn run_git(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = run_git_with(dir, args, &[])?;
    if !output.status.success() {
        return None;
    }
    Some(output.stdout)
}

/// The config every call is run with, ahead of the per-call `extra` overrides (see the module
/// documentation for what each one closes).
///
/// `protocol.allow` is only the default: a `protocol.<name>.allow` in the repository's config
/// takes precedence over it, so each transport git knows by name is refused on its own as well.
const BASE_OVERRIDES: [(&str, &str); 10] = [
    ("core.fsmonitor", "false"),
    ("core.hooksPath", "NUL"),
    ("protocol.allow", "never"),
    ("protocol.file.allow", "never"),
    ("protocol.git.allow", "never"),
    ("protocol.ssh.allow", "never"),
    ("protocol.http.allow", "never"),
    ("protocol.https.allow", "never"),
    ("protocol.ext.allow", "never"),
    ("protocol.fd.allow", "never"),
];

/// The oldest git that is used: 2.45, the first to read `GIT_NO_LAZY_FETCH`, the only guard
/// against a lazy fetch that no repository config can undo (`GIT_CONFIG_COUNT` itself needs
/// 2.31). An older git would leave the lazy fetch to the protocol overrides alone, so it is not
/// used at all.
const MIN_GIT_VERSION: (u32, u32) = (2, 45);

/// Runs `git` in `dir` with [`BASE_OVERRIDES`] and `extra` applied as command-scope config, and
/// returns the output whatever the exit code. `None` only when git cannot be found or started.
fn run_git_with(dir: &Path, args: &[&str], extra: &[(String, String)]) -> Option<Output> {
    use std::os::windows::process::CommandExt;

    let mut cmd = Command::new(git_program()?);
    let overrides = BASE_OVERRIDES
        .iter()
        .map(|&(key, value)| (key, value))
        .chain(
            extra
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        );
    let mut count = 0usize;
    for (n, (key, value)) in overrides.enumerate() {
        cmd.env(format!("GIT_CONFIG_KEY_{n}"), key)
            .env(format!("GIT_CONFIG_VALUE_{n}"), value);
        count = n + 1;
    }
    cmd.env("GIT_CONFIG_COUNT", count.to_string());
    // A partial clone fetches a missing object on demand through the repository's remote, which
    // runs `remote.<name>.uploadpack` (file) or `core.sshCommand` (ssh). This variable (git
    // 2.45+) stops the attempt itself; the protocol overrides are a second layer.
    cmd.env("GIT_NO_LAZY_FETCH", "1");
    cmd.arg("--no-optional-locks").arg("-C").arg(dir).args(args);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.output().ok()
}

/// The absolute path of `git.exe`, resolved once per run of the app. `None` when git is not
/// installed or is older than [`MIN_GIT_VERSION`] (a git installed after startup is picked up on
/// the next start).
///
/// Never a bare `"git"`: `CreateProcessW` would look in the executable's own folder and the current
/// directory first (#3214).
fn git_program() -> Option<&'static OsStr> {
    use std::os::windows::process::CommandExt;

    static GIT: OnceLock<Option<OsString>> = OnceLock::new();
    GIT.get_or_init(|| {
        let git = crate::infrastructure::process_launch::resolve_program("git.exe")?;
        let output = Command::new(&git)
            .arg("version")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        let version = parse_git_version(&output.stdout)?;
        (version >= MIN_GIT_VERSION).then_some(git)
    })
    .as_deref()
}

/// `(major, minor)` from the output of `git version` (`git version 2.56.0.windows.4`).
fn parse_git_version(out: &[u8]) -> Option<(u32, u32)> {
    let text = std::str::from_utf8(out).ok()?;
    let mut numbers = text
        .trim()
        .strip_prefix("git version ")?
        .split('.')
        .map(|part| part.parse::<u32>().ok());
    Some((numbers.next()??, numbers.next()??))
}

/// The overrides that switch off every filter driver the **repository** defines.
///
/// Lists the `clean` / `smudge` / `process` keys of `filter.*` with their scope, and returns an
/// empty value for each one whose scope is not `system` or `global` (`local`, `worktree`, and a
/// file pulled in by `include.path` from either, which reports the includer's scope). An empty
/// command makes git treat the driver as undefined. `None` when the listing itself fails, so that
/// the caller does not go on to run `status` unprotected.
fn repository_filter_overrides(dir: &Path) -> Option<Vec<(String, String)>> {
    let output = run_git_with(
        dir,
        &[
            "config",
            "--null",
            "--show-scope",
            "--name-only",
            "--get-regexp",
            r"^filter\..+\.(clean|smudge|process)$",
        ],
        &[],
    )?;
    match output.status.code() {
        Some(0) => parse_filter_listing(&output.stdout),
        // `--get-regexp` exits with 1 when no key matches.
        Some(1) => Some(Vec::new()),
        _ => None,
    }
}

/// Turns the `--null --show-scope --name-only` listing (`<scope>\0<key>\0` per entry) into the
/// overrides for the keys outside `system` / `global`.
///
/// `None` when one of those keys is not UTF-8. A subsection is any byte string, but Windows passes
/// environment variables as UTF-16 and git for Windows turns them back into UTF-8, so the exact
/// bytes of such a name cannot reach git and the override would miss the driver (a lossy
/// conversion turns the name into a different one). The caller then reads nothing.
fn parse_filter_listing(out: &[u8]) -> Option<Vec<(String, String)>> {
    let mut fields = out.split(|&b| b == 0);
    let mut overrides = Vec::new();
    while let (Some(scope), Some(key)) = (fields.next(), fields.next()) {
        if key.is_empty() || scope == b"system" || scope == b"global" {
            continue;
        }
        let key = std::str::from_utf8(key).ok()?;
        overrides.push((key.to_string(), String::new()));
        // `filter.<name>.<command>` → `filter.<name>.required`. A driver with no command but
        // still required makes `status` fail instead of reading the file as it is.
        if let Some((driver, _)) = key.rsplit_once('.') {
            let required = (format!("{driver}.required"), "false".to_string());
            if !overrides.contains(&required) {
                overrides.push(required);
            }
        }
    }
    Some(overrides)
}

/// Turns the output of `git status --porcelain=v1 -z` into a sequence of `(path relative to the
/// repository root, state)`.
///
/// One entry of `-z` is `XY<space><path>\0`. Only for a rename/copy (`R` / `C`) is one more field,
/// the **source path**, included right after, so it is skipped (if it were not skipped, the source
/// path would be interpreted as the state string of the next entry and everything after it would
/// collapse).
fn parse_porcelain_z(out: &[u8]) -> Vec<(String, OverlayState)> {
    let mut result = Vec::new();
    let mut fields = out.split(|&b| b == 0).filter(|f| !f.is_empty());
    while let Some(field) = fields.next() {
        // `XY` + space + path. Anything under 3 bytes is dropped as a broken line.
        if field.len() < 4 {
            continue;
        }
        let x = field[0] as char;
        let y = field[1] as char;
        let path = String::from_utf8_lossy(&field[3..]).to_string();
        if x == 'R' || x == 'C' {
            // Skip the field of the source path.
            let _ = fields.next();
        }
        if let Some(state) = classify(x, y) {
            result.push((path, state));
        }
    }
    result
}

/// Maps the `XY` of porcelain v1 to a state. `None` means "show no badge".
///
/// The order of the checks matters: unresolved (containing `U`, `AA` / `DD`) comes first, then
/// untracked, then deleted. In the reverse order, a file in conflict would look like a mere
/// "changed".
fn classify(x: char, y: char) -> Option<OverlayState> {
    if x == '?' && y == '?' {
        return Some(OverlayState::Untracked);
    }
    if x == 'U' || y == 'U' || (x == 'A' && y == 'A') || (x == 'D' && y == 'D') {
        return Some(OverlayState::Conflict);
    }
    if x == 'D' || y == 'D' {
        return Some(OverlayState::Removed);
    }
    if x == 'A' {
        return Some(OverlayState::Added);
    }
    if x == ' ' && y == ' ' {
        return None;
    }
    Some(OverlayState::Modified)
}

/// Folds the sequence of paths relative to the repository root into **the items directly under the
/// directory that is open now**.
///
/// An entry deeper than `dir` (`src/net/http.rs`) is counted as the state of the element directly
/// under `dir` (`src`). When several states gather on the same element, the one with the higher
/// [`priority`] is taken.
fn fold_to_directory(
    entries: &[(String, OverlayState)],
    root: &str,
    dir: &Path,
) -> HashMap<String, OverlayState> {
    let dir_key = to_slash_lower(dir);
    // The position of `dir` relative to the repository root. Empty for the root itself.
    let dir_rel = if dir_key == root {
        String::new()
    } else if let Some(rest) = dir_key.strip_prefix(&format!("{root}/")) {
        format!("{rest}/")
    } else {
        // The root was obtained with `-C dir`, so this does not normally happen (insurance for
        // cases such as going through a symbolic link).
        return HashMap::new();
    };

    let mut out: HashMap<String, OverlayState> = HashMap::new();
    for (rel, state) in entries {
        let lower = rel.to_lowercase();
        let Some(under) = lower.strip_prefix(dir_rel.as_str()) else {
            continue; // Narrowed with `-- .`, so this does not normally come.
        };
        // The name of the element directly under. An untracked directory comes in the form `sub/`,
        // so the trailing `/` is cut off too.
        let segment = under.split('/').next().unwrap_or_default();
        if segment.is_empty() {
            continue;
        }
        let key = format!("{dir_key}/{segment}");
        out.entry(key)
            .and_modify(|current| {
                if priority(*state) > priority(*current) {
                    *current = *state;
                }
            })
            .or_insert(*state);
    }
    out
}

/// The priority when several states gather on one item (the larger one is shown).
///
/// When a folder contains "1 conflict and 10 changes", the conflict is what should be shown.
/// **Untracked is the lowest** because a change that happened to a tracked file is of more interest
/// to the user.
fn priority(state: OverlayState) -> u8 {
    match state {
        OverlayState::Conflict => 4,
        OverlayState::Removed => 3,
        OverlayState::Modified => 2,
        OverlayState::Added => 1,
        OverlayState::Untracked => 0,
    }
}

/// Normalizes a path to "`/`-separated, lowercase, no trailing separator".
///
/// The only function that puts git's output (`/`-separated, spelling at commit time) and the paths
/// the listing returns (`\`-separated, real spelling) on the same footing. The premise of the
/// matching is that **both sides always pass through here**; changing only one side makes every
/// item silently stop matching.
fn to_slash_lower(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/").to_lowercase();
    // For something directly under a drive such as `C:/`, keeping the trailing `/` would give `c:`
    // + `//sub`, so it is dropped.
    text.trim_end_matches('/').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn z(entries: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for e in entries {
            out.extend_from_slice(e.as_bytes());
            out.push(0);
        }
        out
    }

    #[test]
    fn status_codes_map_to_states() {
        assert_eq!(classify('?', '?'), Some(OverlayState::Untracked));
        assert_eq!(classify('U', 'U'), Some(OverlayState::Conflict));
        assert_eq!(classify('A', 'A'), Some(OverlayState::Conflict));
        assert_eq!(classify('D', 'D'), Some(OverlayState::Conflict));
        assert_eq!(classify('A', 'U'), Some(OverlayState::Conflict));
        assert_eq!(classify(' ', 'D'), Some(OverlayState::Removed));
        assert_eq!(classify('D', ' '), Some(OverlayState::Removed));
        assert_eq!(classify('A', ' '), Some(OverlayState::Added));
        assert_eq!(classify(' ', 'M'), Some(OverlayState::Modified));
        assert_eq!(classify('M', 'M'), Some(OverlayState::Modified));
        assert_eq!(classify('R', ' '), Some(OverlayState::Modified));
        assert_eq!(classify(' ', ' '), None);
    }

    #[test]
    fn rename_entries_consume_their_source_path() {
        // The field right after `R` is the source path. If it is not skipped, everything after it
        // is interpreted as `XY` and collapses (the next real entry disappears).
        let out = z(&["R  new.txt", "old.txt", " M other.txt"]);
        let parsed = parse_porcelain_z(&out);
        assert_eq!(
            parsed,
            vec![
                ("new.txt".to_string(), OverlayState::Modified),
                ("other.txt".to_string(), OverlayState::Modified),
            ]
        );
    }

    #[test]
    fn non_ascii_paths_survive_because_of_z() {
        // With `-z` there is neither quoting nor escaping. Japanese file names come as they are.
        let out = z(&[" M 日本語 の名前.txt"]);
        assert_eq!(
            parse_porcelain_z(&out),
            vec![("日本語 の名前.txt".to_string(), OverlayState::Modified)]
        );
    }

    #[test]
    fn entries_in_subdirectories_fold_onto_the_child_folder() {
        let entries = vec![
            ("src/net/http.rs".to_string(), OverlayState::Modified),
            ("readme.md".to_string(), OverlayState::Untracked),
        ];
        let folded = fold_to_directory(&entries, "c:/repo", Path::new(r"C:\repo"));
        assert_eq!(folded.get("c:/repo/src"), Some(&OverlayState::Modified));
        assert_eq!(
            folded.get("c:/repo/readme.md"),
            Some(&OverlayState::Untracked)
        );
    }

    #[test]
    fn the_strongest_state_wins_for_a_folder() {
        // If a folder contains one conflict, show the conflict however many changes there are.
        let entries = vec![
            ("src/a.rs".to_string(), OverlayState::Modified),
            ("src/b.rs".to_string(), OverlayState::Conflict),
            ("src/c.rs".to_string(), OverlayState::Untracked),
        ];
        let folded = fold_to_directory(&entries, "c:/repo", Path::new(r"C:\repo"));
        assert_eq!(folded.get("c:/repo/src"), Some(&OverlayState::Conflict));
    }

    #[test]
    fn a_subdirectory_of_the_repository_only_sees_its_own_entries() {
        let entries = vec![
            ("src/net/http.rs".to_string(), OverlayState::Modified),
            ("docs/guide.md".to_string(), OverlayState::Modified),
        ];
        let folded = fold_to_directory(&entries, "c:/repo", Path::new(r"C:\repo\src"));
        assert_eq!(folded.get("c:/repo/src/net"), Some(&OverlayState::Modified));
        assert_eq!(folded.len(), 1, "it picks up another branch too");
    }

    #[test]
    fn untracked_directories_arrive_with_a_trailing_slash() {
        let entries = vec![("newdir/".to_string(), OverlayState::Untracked)];
        let folded = fold_to_directory(&entries, "c:/repo", Path::new(r"C:\repo"));
        assert_eq!(folded.get("c:/repo/newdir"), Some(&OverlayState::Untracked));
    }

    #[test]
    fn matching_ignores_separator_style_and_case() {
        // git returns `/`-separated paths in the spelling at commit time, and the listing returns
        // `\`-separated paths in the real spelling. Normalizing only one side makes every item
        // silently stop matching.
        let entries = vec![("Src/Main.rs".to_string(), OverlayState::Modified)];
        let folded = fold_to_directory(&entries, "c:/repo", Path::new(r"C:\Repo"));
        let session = GitStatusSession { states: folded };
        let item = FileItem::new(
            "src".to_string(),
            PathBuf::from(r"C:\repo\SRC"),
            crate::domain::file_system::FileType::Directory,
            0,
            None,
            0,
        );
        assert_eq!(session.state(&item), Some(OverlayState::Modified));
    }

    #[test]
    fn a_clean_item_gets_no_state() {
        let session = GitStatusSession {
            states: HashMap::new(),
        };
        let item = FileItem::new(
            "a.txt".to_string(),
            PathBuf::from(r"C:\repo\a.txt"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        );
        assert_eq!(session.state(&item), None);
    }

    #[test]
    fn a_non_local_path_is_not_our_business() {
        let provider = GitStatusProvider::new();
        let cloud = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents".to_string(),
        };
        assert!(
            provider
                .begin(&cloud)
                .expect("must not be an error")
                .is_none()
        );
    }

    /// Runs end to end against a real `git`. The fixed-string tests of the parser are meaningless
    /// unless they confirm **that the output format is as assumed** (the `-z` separators, the
    /// base of relative paths and how untracked directories are folded can be verified only here).
    ///
    /// `git` is always present in the development environment (this
    /// project itself is under git), so if it is missing the test fails instead of skipping —
    /// if it were built to skip, it would stay silently green even after the way `git` is called
    /// was broken.
    #[test]
    fn a_real_repository_reports_each_state() {
        let repo = tempfile::tempdir().expect("temporary directory");
        let root = repo.path();
        let git = |args: &[&str]| {
            let out = run_git(root, args).unwrap_or_else(|| {
                panic!("git {args:?} failed (check that git is installed on this machine)")
            });
            String::from_utf8_lossy(&out).to_string()
        };

        git(&["init", "-q"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(root.join("tracked.txt"), b"one").expect("write");
        std::fs::write(root.join("doomed.txt"), b"two").expect("write");
        std::fs::create_dir(root.join("sub")).expect("create");
        std::fs::write(root.join("sub").join("deep.txt"), b"three").expect("write");
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "init"]);

        // A tracked change, a deletion, a new addition (index), an untracked file, and a change in
        // a child directory.
        std::fs::write(root.join("tracked.txt"), b"changed").expect("write");
        std::fs::remove_file(root.join("doomed.txt")).expect("remove");
        std::fs::write(root.join("staged.txt"), b"new").expect("write");
        git(&["add", "staged.txt"]);
        std::fs::write(root.join("untracked.txt"), b"free").expect("write");
        std::fs::write(root.join("sub").join("deep.txt"), b"edited").expect("write");

        let provider = GitStatusProvider::new();
        let dir = VirtualPath::from_physical(root.to_path_buf());
        let session = provider
            .begin(&dir)
            .expect("must be scannable")
            .expect("must be recognized as a repository");

        let item = |name: &str, is_dir: bool| {
            FileItem::new(
                name.to_string(),
                root.join(name),
                if is_dir {
                    crate::domain::file_system::FileType::Directory
                } else {
                    crate::domain::file_system::FileType::File
                },
                0,
                None,
                0,
            )
        };
        assert_eq!(
            session.state(&item("tracked.txt", false)),
            Some(OverlayState::Modified)
        );
        assert_eq!(
            session.state(&item("doomed.txt", false)),
            Some(OverlayState::Removed)
        );
        assert_eq!(
            session.state(&item("staged.txt", false)),
            Some(OverlayState::Added)
        );
        assert_eq!(
            session.state(&item("untracked.txt", false)),
            Some(OverlayState::Untracked)
        );
        // A change inside a child directory shows as the state of that directory.
        assert_eq!(
            session.state(&item("sub", true)),
            Some(OverlayState::Modified)
        );
    }

    /// Builds a committed repository at `root` with one file `a.txt`.
    fn init_repo(root: &Path) {
        for args in [
            &["init", "-q"][..],
            &["config", "user.email", "t@example.com"],
            &["config", "user.name", "t"],
        ] {
            run_git(root, args).expect("git setup");
        }
        std::fs::write(root.join("a.txt"), b"one\n").expect("write");
        run_git(root, &["add", "-A"]).expect("git add");
        run_git(root, &["commit", "-q", "-m", "init"]).expect("git commit");
    }

    /// A shell command that creates `marker` (git runs these through its `sh`).
    fn touch(marker: &Path) -> String {
        format!("touch '{}'", marker.to_string_lossy().replace('\\', "/"))
    }

    /// Moves the mtime of `file` away from what the index recorded, so that `status` has to
    /// compare its content — the moment it runs the clean filter.
    fn make_stat_dirty(file: &Path) {
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(file)
            .and_then(|f| f.set_modified(past))
            .expect("set mtime");
    }

    /// A hostile `core.fsmonitor` in the browsed repository's own config is not run (#3214).
    #[test]
    fn a_hostile_fsmonitor_is_not_run() {
        let repo = tempfile::tempdir().expect("temporary directory");
        let root = repo.path();
        init_repo(root);
        let marker = root.join("fsmonitor-ran");
        let hook = format!("{}; false", touch(&marker));
        run_git(root, &["config", "core.fsmonitor", &hook]).expect("git config");
        std::fs::write(root.join("a.txt"), b"two\n").expect("write");

        let session = GitStatusProvider::new()
            .begin(&VirtualPath::from_physical(root.to_path_buf()))
            .expect("must be scannable")
            .expect("must be recognized as a repository");

        assert!(!marker.exists(), "the repository's fsmonitor hook was run");
        let item = FileItem::new(
            "a.txt".to_string(),
            root.join("a.txt"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        );
        assert_eq!(session.state(&item), Some(OverlayState::Modified));
    }

    /// A switched-off driver that the repository marks `required` (as `git lfs install --local`
    /// does) does not make `status` fail: the other files of the folder keep their badges.
    #[test]
    fn a_required_repository_filter_does_not_cost_the_folder_its_badges() {
        let repo = tempfile::tempdir().expect("temporary directory");
        let root = repo.path();
        init_repo(root);
        let marker = root.join("clean-ran");
        let clean_cmd = format!("{}; cat", touch(&marker));
        run_git(root, &["config", "filter.req.clean", &clean_cmd]).expect("git config");
        run_git(root, &["config", "filter.req.required", "true"]).expect("git config");
        let info = root.join(".git").join("info");
        std::fs::create_dir_all(&info).expect("create info");
        std::fs::write(info.join("attributes"), "a.txt filter=req\n").expect("write attributes");
        make_stat_dirty(&root.join("a.txt"));
        std::fs::write(root.join("new.txt"), b"new\n").expect("write");

        let session = GitStatusProvider::new()
            .begin(&VirtualPath::from_physical(root.to_path_buf()))
            .expect("a required driver must not fail the status")
            .expect("must be recognized as a repository");

        assert!(!marker.exists(), "the repository's clean filter was run");
        let item = FileItem::new(
            "new.txt".to_string(),
            root.join("new.txt"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        );
        assert_eq!(session.state(&item), Some(OverlayState::Untracked));
    }

    /// A filter driver defined by the repository and selected through `.git/info/attributes` is
    /// not run, while a file whose stat no longer matches the index is compared (#3214).
    #[test]
    fn a_repository_filter_driver_is_not_run() {
        let repo = tempfile::tempdir().expect("temporary directory");
        let root = repo.path();
        init_repo(root);
        let clean = root.join("clean-ran");
        let process = root.join("process-ran");
        // `filter.x=y` has `=` in its subsection: with `-c key=value` the override would be split
        // at the wrong `=` and miss the driver.
        for (name, marker) in [("evil", &clean), ("x=y", &process)] {
            let clean_cmd = format!("{}; cat", touch(marker));
            run_git(
                root,
                &["config", &format!("filter.{name}.clean"), &clean_cmd],
            )
            .expect("git config");
        }
        let process_cmd = touch(&process);
        run_git(root, &["config", "filter.x=y.process", &process_cmd]).expect("git config");
        let info = root.join(".git").join("info");
        std::fs::create_dir_all(&info).expect("create info");
        std::fs::write(
            info.join("attributes"),
            "a.txt filter=evil\nb.txt filter=x=y\n",
        )
        .expect("write attributes");
        std::fs::write(root.join("b.txt"), b"bee\n").expect("write");
        run_git(root, &["add", "b.txt"]).expect("git add");
        run_git(root, &["commit", "-q", "-m", "b"]).expect("git commit");
        let _ = std::fs::remove_file(&clean);
        let _ = std::fs::remove_file(&process);
        make_stat_dirty(&root.join("a.txt"));
        make_stat_dirty(&root.join("b.txt"));

        GitStatusProvider::new()
            .begin(&VirtualPath::from_physical(root.to_path_buf()))
            .expect("must be scannable")
            .expect("must be recognized as a repository");

        assert!(!clean.exists(), "the repository's clean filter was run");
        assert!(!process.exists(), "the repository's process filter was run");
    }

    /// A driver whose name is not UTF-8 cannot be overridden (Windows passes environment variables
    /// as UTF-16, so the exact bytes never reach git). Such a repository is not read at all.
    #[test]
    fn a_driver_name_that_is_not_utf8_is_not_run() {
        let repo = tempfile::tempdir().expect("temporary directory");
        let root = repo.path();
        init_repo(root);
        let marker = root.join("clean-ran");
        let mut config = std::fs::read(root.join(".git").join("config")).expect("read config");
        config.extend_from_slice(b"[filter \"\xff\"]\n\tclean = ");
        config.extend_from_slice(format!("{}; cat\n", touch(&marker)).as_bytes());
        std::fs::write(root.join(".git").join("config"), config).expect("write config");
        let info = root.join(".git").join("info");
        std::fs::create_dir_all(&info).expect("create info");
        std::fs::write(info.join("attributes"), b"a.txt filter=\xff\n").expect("write attributes");
        make_stat_dirty(&root.join("a.txt"));

        let result =
            GitStatusProvider::new().begin(&VirtualPath::from_physical(root.to_path_buf()));

        assert!(!marker.exists(), "the non-UTF-8 clean filter was run");
        assert!(result.is_err(), "the repository must not be read");
    }

    /// `status` does not descend into a submodule, whose own config the filter listing of the
    /// superproject does not see (#3214).
    #[test]
    fn a_submodule_config_is_not_run() {
        let base = tempfile::tempdir().expect("temporary directory");
        let sub = base.path().join("sub");
        let sup = base.path().join("super");
        std::fs::create_dir(&sub).expect("create");
        std::fs::create_dir(&sup).expect("create");
        init_repo(&sub);
        init_repo(&sup);
        let url = sub.to_string_lossy().replace('\\', "/");
        run_git(
            &sup,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                &url,
                "sm",
            ],
        )
        .expect("git submodule add");
        run_git(&sup, &["commit", "-q", "-m", "sm"]).expect("git commit");

        let module = sup.join("sm");
        let clean = base.path().join("sub-clean-ran");
        let clean_cmd = format!("{}; cat", touch(&clean));
        run_git(&module, &["config", "filter.sevil.clean", &clean_cmd]).expect("git config");
        let git_dir = sup.join(".git").join("modules").join("sm");
        std::fs::create_dir_all(git_dir.join("info")).expect("create info");
        std::fs::write(
            git_dir.join("info").join("attributes"),
            "a.txt filter=sevil\n",
        )
        .expect("write attributes");
        make_stat_dirty(&module.join("a.txt"));

        GitStatusProvider::new()
            .begin(&VirtualPath::from_physical(sup.clone()))
            .expect("must be scannable")
            .expect("must be recognized as a repository");

        assert!(!clean.exists(), "the submodule's clean filter was run");
    }

    /// The filter listing keeps the user's own drivers and switches off everything else.
    #[test]
    fn only_drivers_outside_system_and_global_are_overridden() {
        let listing = z(&[
            "global",
            "filter.lfs.clean",
            "system",
            "filter.sys.process",
            "local",
            "filter.evil.clean",
            "worktree",
            "filter.a=b.process",
            "command",
            "filter.env.smudge",
        ]);
        assert_eq!(
            parse_filter_listing(&listing),
            Some(vec![
                ("filter.evil.clean".to_string(), String::new()),
                ("filter.evil.required".to_string(), "false".to_string()),
                ("filter.a=b.process".to_string(), String::new()),
                ("filter.a=b.required".to_string(), "false".to_string()),
                ("filter.env.smudge".to_string(), String::new()),
                ("filter.env.required".to_string(), "false".to_string()),
            ])
        );
        // Two commands of one driver give one `required`.
        assert_eq!(
            parse_filter_listing(&z(&[
                "local",
                "filter.d.clean",
                "local",
                "filter.d.process"
            ])),
            Some(vec![
                ("filter.d.clean".to_string(), String::new()),
                ("filter.d.required".to_string(), "false".to_string()),
                ("filter.d.process".to_string(), String::new()),
            ])
        );
        // A user's own driver may have any name: only the repository's must be overridable.
        let mut global_non_utf8 = b"global\0filter.\xff.clean\0".to_vec();
        global_non_utf8.extend_from_slice(b"local\0filter.ok.clean\0");
        assert_eq!(
            parse_filter_listing(&global_non_utf8),
            Some(vec![
                ("filter.ok.clean".to_string(), String::new()),
                ("filter.ok.required".to_string(), "false".to_string()),
            ])
        );
        assert_eq!(parse_filter_listing(b"local\0filter.\xff.clean\0"), None);
    }

    #[test]
    fn git_versions_are_read_and_old_ones_fall_below_the_minimum() {
        assert_eq!(
            parse_git_version(b"git version 2.56.0.windows.4\n"),
            Some((2, 56))
        );
        assert_eq!(parse_git_version(b"git version 2.30.2\n"), Some((2, 30)));
        // 2.44 has `GIT_CONFIG_COUNT` but not `GIT_NO_LAZY_FETCH`.
        assert!(parse_git_version(b"git version 2.44.1\n").unwrap() < MIN_GIT_VERSION);
        assert!(parse_git_version(b"git version 2.45.0\n").unwrap() >= MIN_GIT_VERSION);
        assert_eq!(parse_git_version(b"something else"), None);
    }

    /// A lazy fetch of a partial clone does not run the repository's `uploadpack` (#3214).
    #[test]
    fn a_partial_clone_does_not_fetch_through_the_repository_remote() {
        let base = tempfile::tempdir().expect("temporary directory");
        let src = base.path().join("src");
        let dst = base.path().join("dst");
        std::fs::create_dir(&src).expect("create");
        init_repo(&src);
        run_git(&src, &["config", "uploadpack.allowFilter", "true"]).expect("git config");
        // The clone itself needs a transport, which `run_git` refuses: run it unguarded.
        let url = format!("file://{}", src.to_string_lossy().replace('\\', "/"));
        let status = Command::new(git_program().expect("git"))
            .args(["clone", "-q", "--filter=blob:none", "--no-checkout", &url])
            .arg(&dst)
            .status()
            .expect("git clone");
        assert!(status.success(), "git clone failed");
        let marker = base.path().join("uploadpack-ran");
        let pack = format!("{}; git-upload-pack", touch(&marker));
        run_git(&dst, &["config", "remote.origin.uploadpack", &pack]).expect("git config");
        // `protocol.<name>.allow` in the repository outranks a plain `protocol.allow` default.
        run_git(&dst, &["config", "protocol.file.allow", "always"]).expect("git config");

        // The blob of `a.txt` is missing, so reading it is a lazy fetch.
        let _ = run_git_with(&dst, &["cat-file", "-p", "HEAD:a.txt"], &[]);

        assert!(!marker.exists(), "the repository's uploadpack was run");
    }

    /// `git` is an absolute path outside the executable's folder and the current directory, never
    /// a bare name resolved from them (#3214).
    #[test]
    fn git_is_resolved_outside_the_exe_folder() {
        let git = Path::new(git_program().expect("git must be installed on this machine"));
        assert!(git.is_absolute(), "{git:?}");
        let parent = git.parent().expect("parent");
        let exe = std::env::current_exe().expect("current exe");
        assert_ne!(Some(parent), exe.parent());
        assert_ne!(parent, std::env::current_dir().expect("cwd").as_path());
    }

    /// A folder not under git is "out of scope", not an error. If this became an error, a warning
    /// log would appear every time an ordinary folder is opened.
    #[test]
    fn a_plain_folder_is_not_a_repository() {
        let plain = tempfile::tempdir().expect("temporary directory");
        let provider = GitStatusProvider::new();
        let dir = VirtualPath::from_physical(plain.path().to_path_buf());
        assert!(
            provider
                .begin(&dir)
                .expect("must not be an error")
                .is_none()
        );
    }
}
