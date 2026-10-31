//! The table from the real paths of known folders (Downloads, Documents, etc.) to localized
//! display names (#2320).
//!
//! Explorer shows `C:\Users\<u>\Downloads` as `ダウンロード` according to the
//! `LocalizedResourceName` of `desktop.ini`. Since #2299 normalized `shell:Downloads` and the like
//! to `Physical`, the tab name had been the `file_name()` of the real path (`Downloads`). This
//! module supplies that name.
//!
//! # The table is built only once, and lookups do no I/O
//!
//! Tab names are built on the UI thread at every navigation, tab insertion and `sync_tabs`.
//! Throwing a shell API call each time could stall for tens of seconds on a folder on a NAS because
//! of the `desktop.ini` read (`SHGetFileInfoW` takes seconds when cold). So the real paths and
//! display names of the known folders are looked up **only once per process** into a table, and
//! building a tab name answers with only a string match.
//!
//! - A known folder over the network (a redirect to a NAS) is not put in the table (it stays the
//!   English name). The check is the I/O-free
//!   [`network_path::is_network_path`](super::network_path::is_network_path).
//! - Switching the display language presupposes signing out, so the table is not rebuilt. If a
//!   known folder's location is moved while running, the name stays attached to the old location
//!   until a restart. A known folder that could not be resolved the first time (for example on a
//!   drive with its media removed) also stays the English name until a restart.
//!
//! # For display only
//!
//! The names returned here are used only for **display**, such as tab names. Routes that use a name
//! as identity, such as rename, comparison and sync, must look at the real path (`file_name()`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// If `path` is a known folder itself, returns its localized display name. Items under it are not
/// targets.
pub fn localized_name(path: &Path) -> Option<String> {
    static TABLE: OnceLock<Vec<(PathBuf, String)>> = OnceLock::new();
    lookup(TABLE.get_or_init(build_table), path).map(str::to_string)
}

/// The targets of the table. Of the user folders, those that Explorer shows with a localized name.
fn known_folder_ids() -> [&'static windows::core::GUID; 11] {
    use windows::Win32::UI::Shell::{
        FOLDERID_Contacts, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads,
        FOLDERID_Favorites, FOLDERID_Links, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_SavedGames,
        FOLDERID_SavedSearches, FOLDERID_Videos,
    };
    [
        &FOLDERID_Desktop,
        &FOLDERID_Documents,
        &FOLDERID_Downloads,
        &FOLDERID_Music,
        &FOLDERID_Pictures,
        &FOLDERID_Videos,
        &FOLDERID_Favorites,
        &FOLDERID_Links,
        &FOLDERID_Contacts,
        &FOLDERID_SavedGames,
        &FOLDERID_SavedSearches,
    ]
}

fn build_table() -> Vec<(PathBuf, String)> {
    // The first call is usually on the UI thread (STA already initialized → balanced by
    // `S_FALSE`). Even if it comes from an uninitialized thread, such as in tests, initialize only
    // while the shell API is being called.
    let _com = super::com_scope::ComScope::new();
    // The network exclusion does not exclude removable drives with no media (a configuration where
    // a known folder was moved to an SD card). Turn the "Please insert a disk" prompt and the long
    // wait there into an immediate error.
    super::drives_root_filesystem::with_fail_critical_errors(|| {
        build_table_with(
            known_folder_ids().into_iter().filter_map(known_folder_path),
            super::network_path::is_network_path,
            |path| super::drives_root_filesystem::shell_display_name(&path.to_string_lossy()),
        )
    })
}

/// The flag for looking up the path of a known folder. **It does not verify existence** (PR#2427
/// review P2).
///
/// The default (`KF_FLAG_DEFAULT`) checks that the path exists, so for a known folder redirected to
/// a disconnected or unreachable NAS, this very lookup, before it reaches the network exclusion
/// ([`build_table_with`]), waits for a network timeout. `SEM_FAILCRITICALERRORS` does not skip this
/// check. Only the current path is looked up, and a local folder that does not exist is dropped by
/// the failure to get the display name at the later stage.
const KNOWN_FOLDER_FLAGS: windows::Win32::UI::Shell::KNOWN_FOLDER_FLAG =
    windows::Win32::UI::Shell::KF_FLAG_DONT_VERIFY;

/// The real path of a known folder (existence is not checked). `None` if it cannot be resolved.
///
/// Besides building the table, it is also used to resolve built-in aliases such as `/downloads`
/// (#1461).
pub fn known_folder_path(rfid: &windows::core::GUID) -> Option<PathBuf> {
    use windows::Win32::UI::Shell::SHGetKnownFolderPath;
    // SAFETY: `rfid` is a valid KNOWNFOLDERID. On success the PWSTR is CoTaskMemAlloc-allocated,
    //         and it is freed after being copied into a string.
    let path = unsafe {
        let pwstr = SHGetKnownFolderPath(rfid, KNOWN_FOLDER_FLAGS, None).ok()?;
        let path = pwstr.to_string().unwrap_or_default();
        windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _));
        path
    };
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// The rules for building the table. The resolution on the real machine (paths, network check,
/// display names) is received as arguments so that only the rules can be tested.
/// - A path over the network is excluded **before looking up the display name** (the lookup itself
///   touches the NAS).
/// - A row whose display name cannot be looked up, and a row identical to the folder name (an
///   English environment, etc.; listing it would not change the answer), are not listed.
fn build_table_with(
    paths: impl IntoIterator<Item = PathBuf>,
    is_network: impl Fn(&Path) -> bool,
    display_name: impl Fn(&Path) -> Option<String>,
) -> Vec<(PathBuf, String)> {
    paths
        .into_iter()
        .filter(|path| !is_network(path))
        .filter_map(|path| {
            let name = display_name(&path)?;
            let same_as_folder = path
                .file_name()
                .is_some_and(|n| n.to_string_lossy() == name);
            (!same_as_folder).then_some((path, name))
        })
        .collect()
}

/// Looks up the name of the row that exactly matches `path` in the table. Case and a trailing
/// separator are ignored.
fn lookup<'a>(table: &'a [(PathBuf, String)], path: &Path) -> Option<&'a str> {
    let path = trim_trailing_separators(path);
    table
        .iter()
        .find(|(known, _)| super::path_identity::same_path(trim_trailing_separators(known), path))
        .map(|(_, name)| name.as_str())
}

/// `C:\Users\u\Downloads\` → `C:\Users\u\Downloads`. **For matching only**, and `C:\` becomes `C:`
/// (a drive root is never a known folder, so the answer of the match does not change). A path of
/// only separators is returned as it is rather than made empty.
fn trim_trailing_separators(path: &Path) -> &Path {
    // Cut it as an `OsStr` without going through a `String` (so a lone surrogate does not collapse,
    // #1563).
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut end = bytes.len();
    while end > 0 && matches!(bytes[end - 1], b'\\' | b'/') {
        end -= 1;
    }
    if end == 0 || end == bytes.len() {
        return path;
    }
    // SAFETY: the cut position is right before an ASCII separator, a valid boundary of
    // `as_encoded_bytes`.
    Path::new(unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(&bytes[..end]) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Vec<(PathBuf, String)> {
        vec![
            (
                PathBuf::from(r"C:\Users\u\Downloads"),
                "ダウンロード".to_string(),
            ),
            (
                PathBuf::from(r"C:\Users\u\OneDrive\Documents"),
                "ドキュメント".to_string(),
            ),
        ]
    }

    /// Even with variations in the notation of the real path (case, a trailing separator), it can
    /// be looked up as the same known folder.
    #[test]
    fn lookup_matches_case_insensitively_and_ignores_trailing_separator() {
        let table = table();
        for path in [
            r"C:\Users\u\Downloads",
            r"c:\users\U\DOWNLOADS",
            r"C:\Users\u\Downloads\",
        ] {
            assert_eq!(
                lookup(&table, Path::new(path)),
                Some("ダウンロード"),
                "{path}"
            );
        }
        assert_eq!(
            lookup(&table, Path::new(r"C:\Users\u\OneDrive\Documents")),
            Some("ドキュメント")
        );
    }

    /// A name is attached only to the known folder itself. It is not attached to items under it or
    /// to a prefix match of the name.
    #[test]
    fn lookup_does_not_match_descendant_or_sibling() {
        let table = table();
        for path in [
            r"C:\Users\u\Downloads\sub",
            r"C:\Users\u\Downloads2",
            r"C:\Users\u",
            r"C:\",
        ] {
            assert_eq!(lookup(&table, Path::new(path)), None, "{path}");
        }
    }

    #[test]
    fn lookup_none_for_empty_table() {
        assert_eq!(lookup(&[], Path::new(r"C:\Users\u\Downloads")), None);
    }

    /// A known folder over the network is excluded **before looking up the display name** (the
    /// lookup itself touches the NAS and can stop the UI thread).
    #[test]
    fn build_table_skips_network_paths_without_querying_display_name() {
        let table = build_table_with(
            [
                PathBuf::from(r"\\nas\share\Downloads"),
                PathBuf::from(r"C:\Users\u\Pictures"),
            ],
            |path| path.to_string_lossy().starts_with(r"\\"),
            |path| {
                assert!(
                    !path.to_string_lossy().starts_with(r"\\"),
                    "looked up the display name of a path over the network: {}",
                    path.display()
                );
                Some("ピクチャ".to_string())
            },
        );
        assert_eq!(
            table,
            vec![(
                PathBuf::from(r"C:\Users\u\Pictures"),
                "ピクチャ".to_string()
            )]
        );
    }

    /// Getting the path skips the existence check (PR#2427 review P2). If it were made to check, a
    /// known folder redirected to a NAS would be made to wait before the network exclusion. The
    /// tests of the table rules pass already-resolved paths, so this earlier stage can only be
    /// pinned by the flag.
    #[test]
    fn known_folder_path_does_not_verify_existence() {
        use windows::Win32::UI::Shell::KF_FLAG_DONT_VERIFY;
        assert_eq!(
            KNOWN_FOLDER_FLAGS.0 & KF_FLAG_DONT_VERIFY.0,
            KF_FLAG_DONT_VERIFY.0
        );
    }

    /// A row whose display name cannot be looked up, and a row identical to the folder name (an
    /// English environment), are not listed.
    #[test]
    fn build_table_skips_unresolved_and_same_as_folder_names() {
        let table = build_table_with(
            [
                PathBuf::from(r"C:\Users\u\Downloads"),
                PathBuf::from(r"D:\Music"),
                PathBuf::from(r"C:\Users\u\Videos"),
            ],
            |_| false,
            |path| match path.file_name()?.to_str()? {
                "Downloads" => Some("Downloads".to_string()),
                "Music" => None,
                _ => Some("ビデオ".to_string()),
            },
        );
        assert_eq!(
            table,
            vec![(PathBuf::from(r"C:\Users\u\Videos"), "ビデオ".to_string())]
        );
    }

    /// Trailing trimming for matching only. A path of only separators is not made empty. `C:\`
    /// becomes `C:` (for matching only).
    #[test]
    fn trim_keeps_non_trailing_paths_intact() {
        assert_eq!(trim_trailing_separators(Path::new(r"C:\")), Path::new("C:"));
        assert_eq!(
            trim_trailing_separators(Path::new(r"C:\a\")),
            Path::new(r"C:\a")
        );
        assert_eq!(
            trim_trailing_separators(Path::new(r"C:\a")),
            Path::new(r"C:\a")
        );
        assert_eq!(trim_trailing_separators(Path::new(r"\")), Path::new(r"\"));
    }
}
