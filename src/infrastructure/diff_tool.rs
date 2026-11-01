//! Detection and launch of an external diff tool (the default candidate is WinMerge) (#1382).
//!
//! The setting is **a single prefix** in `[diff] command` (the same style as `[editor]` /
//! `[viewer]`), and the absolute paths of the left and right sides are quoted and appended at the
//! end, one each. The launch does not call `CreateProcessW` on its own but joins
//! [`external_app_launch`](crate::infrastructure::external_app_launch).

use crate::domain::error::AppError;
use crate::infrastructure::external_app_launch::{fits_command_line, open_in_external_app};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The relative location of the WinMerge executable (under the install destination).
const WINMERGE_RELATIVE: &str = r"WinMerge\WinMergeU.exe";

/// Candidates for the default location of WinMerge (in priority order). Those whose environment
/// variable is missing are skipped, and duplicates are removed.
///
/// Both machine-wide (`ProgramFiles` / `ProgramFiles(x86)`) and per-user
/// (`LOCALAPPDATA\Programs`) locations are looked at — the WinMerge installer creates both forms.
pub fn winmerge_candidates(env: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let roots = [
        env("ProgramFiles").map(PathBuf::from),
        env("ProgramFiles(x86)").map(PathBuf::from),
        env("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Programs")),
    ];
    let mut candidates: Vec<PathBuf> = Vec::new();
    for root in roots.into_iter().flatten() {
        let candidate = root.join(WINMERGE_RELATIVE);
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    candidates
}

/// **The first candidate that exists.** The environment variables and the existence check can be
/// injected.
pub fn detect_winmerge_with(
    env: impl Fn(&str) -> Option<OsString>,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    winmerge_candidates(env)
        .into_iter()
        .find(|candidate| exists(candidate))
}

/// Detection of WinMerge in the real environment.
///
/// The only places looked at are local disks, Program Files and LOCALAPPDATA, so there is no
/// concern that `is_file` (a synchronous stat) stops the UI thread for long, as it would on SMB.
pub fn detect_winmerge() -> Option<PathBuf> {
    detect_winmerge_with(|name| std::env::var_os(name), |path| path.is_file())
}

/// Decides the command-line prefix of the diff tool. The configured value if there is one,
/// otherwise a prefix that quotes the path of the detected WinMerge. If neither exists, `None`
/// (the caller shows guidance).
///
/// When detected, only `/u` (do not add to recent items) is attached. Other options are a matter
/// of the user's taste, so if needed they are asked to state them explicitly in `[diff] command`.
pub fn resolve_diff_command(
    configured: Option<&str>,
    detect: impl FnOnce() -> Option<PathBuf>,
) -> Option<String> {
    if let Some(command) = configured {
        return Some(command.to_string());
    }
    detect().map(|path| format!("\"{}\" /u", path.display()))
}

/// Whether the command line made by appending `left` and `right` to `command` fits within the
/// limit of `CreateProcessW`. If false, the launch must not be attempted, and the caller must
/// refuse with a dedicated reason (trying would give guidance with the wrong cause, "the
/// registered tool is bad").
pub fn fits(command: &str, left: &Path, right: &Path) -> bool {
    fits_command_line(command, &[left.to_path_buf(), right.to_path_buf()])
}

/// Launches the diff tool with `left` then `right` (one process).
pub fn launch_diff(command: &str, left: &Path, right: &Path) -> Result<(), AppError> {
    open_in_external_app(command, &[left.to_path_buf(), right.to_path_buf()])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(*value))
        }
    }

    const FULL_ENV: &[(&str, &str)] = &[
        ("ProgramFiles", r"C:\Program Files"),
        ("ProgramFiles(x86)", r"C:\Program Files (x86)"),
        ("LOCALAPPDATA", r"C:\Users\u\AppData\Local"),
    ];

    #[test]
    fn winmerge_candidates_cover_program_files_x86_and_localappdata() {
        assert_eq!(
            winmerge_candidates(env_of(FULL_ENV)),
            vec![
                PathBuf::from(r"C:\Program Files\WinMerge\WinMergeU.exe"),
                PathBuf::from(r"C:\Program Files (x86)\WinMerge\WinMergeU.exe"),
                PathBuf::from(r"C:\Users\u\AppData\Local\Programs\WinMerge\WinMergeU.exe"),
            ]
        );
        // Missing environment variables are skipped, and the same location is made into one.
        assert_eq!(
            winmerge_candidates(env_of(&[
                ("ProgramFiles", r"C:\P"),
                ("ProgramFiles(x86)", r"C:\P"),
            ])),
            vec![PathBuf::from(r"C:\P\WinMerge\WinMergeU.exe")]
        );
    }

    #[test]
    fn detect_winmerge_returns_first_existing() {
        let second = PathBuf::from(r"C:\Program Files (x86)\WinMerge\WinMergeU.exe");
        let third = PathBuf::from(r"C:\Users\u\AppData\Local\Programs\WinMerge\WinMergeU.exe");
        let found = detect_winmerge_with(env_of(FULL_ENV), |p| p == second || p == third);
        assert_eq!(found, Some(second));
    }

    #[test]
    fn detect_winmerge_none_when_absent() {
        assert_eq!(detect_winmerge_with(env_of(FULL_ENV), |_| false), None);
        assert_eq!(detect_winmerge_with(env_of(&[]), |_| true), None);
    }

    #[test]
    fn resolve_prefers_configured() {
        let resolved = resolve_diff_command(Some("mydiff.exe -x"), || {
            panic!("does not detect when a setting exists")
        });
        assert_eq!(resolved.as_deref(), Some("mydiff.exe -x"));
        assert_eq!(resolve_diff_command(None, || None), None);
    }

    #[test]
    fn resolve_quotes_detected_path_with_spaces() {
        let resolved = resolve_diff_command(None, || {
            Some(PathBuf::from(r"C:\Program Files\WinMerge\WinMergeU.exe"))
        });
        assert_eq!(
            resolved.as_deref(),
            Some(r#""C:\Program Files\WinMerge\WinMergeU.exe" /u"#)
        );
    }
}
