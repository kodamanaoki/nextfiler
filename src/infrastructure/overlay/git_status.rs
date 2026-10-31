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
use std::path::Path;
use std::process::Command;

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
        let Some(output) = run_git(path, &["status", "--porcelain=v1", "-z", "--", "."]) else {
            return Err(AppError::Unknown(ErrorDetail::key(
                "error-detail-git-status-failed",
            )));
        };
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
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;

    let mut cmd = Command::new("git");
    cmd.arg("--no-optional-locks").arg("-C").arg(dir).args(args);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(output.stdout)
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
    /// `git` is always present in CI (`windows-latest`) and in the development environment (this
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
