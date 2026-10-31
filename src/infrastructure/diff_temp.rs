//! The location of remote files fetched to be handed to the diff tool (#1382).
//!
//! # Location
//!
//! `%TEMP%\nextfiler-diff\<pid>-<time>-<seq>\{left,right}\<display name>`.
//!
//! - One directory (a session) is made per comparison. The diff tool may still have the files of
//!   the previous comparison open, so it is not reused.
//! - Left and right are split into separate subdirectories. A comparison of `a\readme.txt` and
//!   `b\readme.txt` has the same name, and writing to the same place would make one of them vanish.
//! - The file name **keeps the display name** (for the diff tool's heading and for syntax
//!   highlighting by extension). However, the display name comes from a virtual file system, so it
//!   is not concatenated onto the path as it is ([`sanitize_file_name`]).
//!
//! # Root for editing
//!
//! Editing a remote file (#1458) uses the same mechanism with a different root ([`edit_root`] =
//! `%TEMP%\nextfiler-edit`). Only the sweep deadline differs ([`EDIT_STALE_AFTER`]).
//!
//! # Root for opening
//!
//! The fetch that opens a remote file with the associated app (#2880) uses [`open_root`] =
//! `%TEMP%\nextfiler-open`. The opened copy is read-only and carries no user edits, so the sweep
//! deadline is the same 24 hours as for diffs ([`OPEN_STALE_AFTER`]).
//!
//! # Cleanup
//!
//! It is not known when the diff tool is closed (WinMerge may hand off to an existing process and
//! finish immediately). So sessions are not deleted right after a comparison, and **at startup and
//! each time a remote comparison starts, sessions older than 24 hours are deleted**
//! ([`sweep_stale`]; in resident operation the "next startup" does not come for days). A session
//! whose fetch failed or was canceled, or whose launch failed, is deleted on the spot (it was
//! never handed to the diff tool).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The name of the location made under `%TEMP%`.
const ROOT_NAME: &str = "nextfiler-diff";

/// The name of the location for editing (#1458). It is kept separate from the one for diffs (swept
/// at 24 hours) because an edit can stay open in an editor for days, so the sweep deadline
/// ([`EDIT_STALE_AFTER`]) differs.
const EDIT_ROOT_NAME: &str = "nextfiler-edit";

/// The name of the location for opening (#2880).
const OPEN_ROOT_NAME: &str = "nextfiler-open";

/// Sessions older than this are deleted at startup.
pub const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// The length allowed for one file name (**the number of UTF-16 units**; a Win32 path length is
/// counted in this unit). It is kept short of `MAX_PATH` so that even after adding the length on
/// the temporary directory side, a diff tool that does not support long paths can open it.
const MAX_NAME_UNITS: usize = 120;

/// Left and right of a comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffSlot {
    Left,
    Right,
}

impl DiffSlot {
    fn dir_name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

/// The root of the location (`%TEMP%\nextfiler-diff`).
pub fn root() -> PathBuf {
    std::env::temp_dir().join(ROOT_NAME)
}

/// The root of the location for editing (`%TEMP%\nextfiler-edit`, #1458).
///
/// How a session is cut, how names are made safe and the sweep use the same functions as for diffs
/// (which take the root as an argument).
pub fn edit_root() -> PathBuf {
    std::env::temp_dir().join(EDIT_ROOT_NAME)
}

/// The deadline for sweeping an editing session (7 days). The file being edited is updated at every
/// save, but the modification time of the session directory itself does not move, so the 24 hours
/// for diffs could delete it from under an editor that has been open for a long time.
pub const EDIT_STALE_AFTER: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The root of the location for opening (`%TEMP%\nextfiler-open`, #2880).
pub fn open_root() -> PathBuf {
    std::env::temp_dir().join(OPEN_ROOT_NAME)
}

/// The deadline for sweeping an opening session (24 hours). The opened copy is read-only and
/// carries no user edits, so the same as for diffs is fine.
pub const OPEN_STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// Decides the path of the directory of a new session (does not create it).
///
/// A sequence number is added so that sessions do not overlap even at the same time in the same
/// process.
pub fn new_session_dir(root: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    root.join(format!("{}-{stamp}-{seq}", std::process::id()))
}

/// The path within the session where the file of the `slot` side is put.
pub fn slot_path(session: &Path, slot: DiffSlot, display_name: &str) -> PathBuf {
    session
        .join(slot.dir_name())
        .join(sanitize_file_name(display_name))
}

/// Turns a display name that comes from a virtual file system into a form that is safe as a single
/// file name.
///
/// - What comes before a separator (`\` `/`) is thrown away and only the last component is used
///   (so that `..\..\x` cannot get out of the location).
/// - Characters that cannot be used in a Windows file name and control characters are replaced
///   with `_`.
/// - Trailing periods and spaces are dropped (Win32 silently strips them, making it a different
///   name).
/// - Empty, `.` and `..` become `file`.
/// - A reserved device name (`CON` `NUL` `COM1`, etc.; the same with an extension) gets `_` at the
///   front.
/// - A name that is too long is shortened, keeping the extension.
pub fn sanitize_file_name(display_name: &str) -> String {
    let last = display_name
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(display_name);
    let replaced: String = last
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = replaced.trim_end_matches(['.', ' ']);
    let mut name = if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "file".to_string()
    } else {
        trimmed.to_string()
    };
    if is_reserved_device_name(&name) {
        name.insert(0, '_');
    }
    shorten(&name)
}

/// Whether it is a reserved device name. For `COM` / `LPT`, in addition to the numbers 1 to 9, the
/// superscript `¹²³` are also reserved.
fn is_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let (Some(prefix), Some(digit)) = (upper.get(..3), upper.get(3..)) else {
        return false;
    };
    matches!(prefix, "COM" | "LPT")
        && matches!(
            digit,
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
        )
}

fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// Shortens a name that is too long, keeping the extension (from the last `.`; only a short one).
/// The length is counted in UTF-16 units, and a cut is never made in the middle of a surrogate
/// pair (characters are dropped per `char`).
fn shorten(name: &str) -> String {
    if utf16_len(name) <= MAX_NAME_UNITS {
        return name.to_string();
    }
    let ext = name
        .rfind('.')
        .map(|i| &name[i..])
        .filter(|ext| utf16_len(ext) <= 16)
        .unwrap_or("");
    let budget = MAX_NAME_UNITS - utf16_len(ext);
    let mut stem = String::new();
    let mut used = 0;
    for c in name.chars() {
        if used + c.len_utf16() > budget {
            break;
        }
        used += c.len_utf16();
        stem.push(c);
    }
    format!("{stem}{ext}")
}

/// Makes a file read-only (**test support**).
///
/// What makes a file fetched in production read-only is the fetch job (`DiffFetchJob`), and the
/// same processing is written directly there (so as not to increase the dependency from the
/// application layer to infrastructure). This exists for tests that reproduce that state and
/// check the cleanup.
#[cfg(test)]
pub(crate) fn mark_read_only(path: &Path) -> io::Result<()> {
    let mut permissions = std::fs::metadata(path)?.permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(path, permissions)
}

/// Deletes the session directory along with its contents. Read-only files are deleted too.
///
/// Windows' `remove_dir_all` can fail on a read-only file, so the attribute is removed first and
/// then it is deleted. **If it could not be deleted, the remaining files are made read-only
/// again** — if a file that the diff tool still has open became writable, the protection that
/// keeps edits from being silently discarded would be lost.
pub fn remove_session(session: &Path) -> io::Result<()> {
    set_read_only_recursive(session, false);
    let result = std::fs::remove_dir_all(session);
    if result.is_err() {
        set_read_only_recursive(session, true);
    }
    result
}

fn set_read_only_recursive(dir: &Path, read_only: bool) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            set_read_only_recursive(&path, read_only);
        } else if file_type.is_file()
            && let Ok(metadata) = entry.metadata()
        {
            let mut permissions = metadata.permissions();
            if permissions.readonly() != read_only {
                #[allow(clippy::permissions_set_readonly_false)]
                permissions.set_readonly(read_only);
                let _ = std::fs::set_permissions(&path, permissions);
            }
        }
    }
}

/// Under `root`, deletes the sessions whose modification time is older than `now - max_age`.
/// Returns the number deleted.
///
/// Called once at startup. Those that could not be deleted (the diff tool still has them open,
/// etc.) are tried again at the next startup.
pub fn sweep_stale(root: &Path, now: SystemTime, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        let is_stale = now.duration_since(modified).is_ok_and(|age| age >= max_age);
        if !is_stale {
            continue;
        }
        match remove_session(&path) {
            Ok(()) => removed += 1,
            Err(e) => log::info!(
                "could not delete the temporary file (will retry next time): {path:?}: {e}"
            ),
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The root for editing is a separate location from the one for diffs (#1458). The separation
    /// exists so that the 24-hour sweep for diffs does not delete a copy being edited, so the
    /// trailing name and the difference in deadline are pinned.
    #[test]
    fn edit_root_is_separate_from_the_diff_root() {
        assert!(edit_root().ends_with("nextfiler-edit"));
        assert_ne!(edit_root(), root());
        assert!(EDIT_STALE_AFTER > STALE_AFTER);
    }

    /// The root for opening (#2880) is a location separate from both the diff one and the editing
    /// one. The separation exists so that the sweep deadlines are not mixed.
    #[test]
    fn open_root_is_separate_from_the_diff_and_edit_roots() {
        assert!(open_root().ends_with("nextfiler-open"));
        assert_ne!(open_root(), root());
        assert_ne!(open_root(), edit_root());
    }

    #[test]
    fn sanitize_keeps_ordinary_names() {
        assert_eq!(sanitize_file_name("readme.txt"), "readme.txt");
        assert_eq!(
            sanitize_file_name("日本語 ファイル.md"),
            "日本語 ファイル.md"
        );
    }

    /// Even if a separator is mixed into the display name, it does not get out of the location.
    #[test]
    fn sanitize_drops_path_components() {
        assert_eq!(sanitize_file_name(r"..\..\evil.txt"), "evil.txt");
        assert_eq!(sanitize_file_name("a/b/c.txt"), "c.txt");
        assert_eq!(sanitize_file_name(".."), "file");
        assert_eq!(sanitize_file_name(r"dir\"), "file");
        assert_eq!(sanitize_file_name(""), "file");
    }

    #[test]
    fn sanitize_replaces_invalid_chars_and_trailing_dots() {
        assert_eq!(sanitize_file_name("a:b*c?.txt"), "a_b_c_.txt");
        assert_eq!(sanitize_file_name("tab\there"), "tab_here");
        assert_eq!(sanitize_file_name("name. . "), "name");
    }

    #[test]
    fn sanitize_escapes_reserved_device_names() {
        assert_eq!(sanitize_file_name("CON"), "_CON");
        assert_eq!(sanitize_file_name("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_file_name("com1.log"), "_com1.log");
        assert_eq!(sanitize_file_name("COM0.log"), "COM0.log");
        assert_eq!(sanitize_file_name("console.txt"), "console.txt");
        assert_eq!(sanitize_file_name("CONIN$"), "_CONIN$");
        assert_eq!(sanitize_file_name("conout$.txt"), "_conout$.txt");
        assert_eq!(sanitize_file_name("COM¹.txt"), "_COM¹.txt");
        assert_eq!(sanitize_file_name("lpt³"), "_lpt³");
        assert_eq!(sanitize_file_name("COM10.txt"), "COM10.txt");
    }

    #[test]
    fn sanitize_shortens_long_names_keeping_extension() {
        let long = format!("{}.txt", "a".repeat(300));
        let short = sanitize_file_name(&long);
        assert_eq!(utf16_len(&short), MAX_NAME_UNITS);
        assert!(short.ends_with(".txt"));

        // A character outside the BMP is 2 UTF-16 units for 1 character. Without counting by unit
        // it would be double the length.
        let wide = format!("{}.txt", "😀".repeat(100));
        let short = sanitize_file_name(&wide);
        assert!(utf16_len(&short) <= MAX_NAME_UNITS, "{}", utf16_len(&short));
        assert!(short.ends_with(".txt"));
    }

    /// Even with the same name on left and right, they do not end up in the same place.
    #[test]
    fn left_right_same_name_do_not_collide() {
        let session = Path::new(r"C:\t\s");
        let left = slot_path(session, DiffSlot::Left, "readme.txt");
        let right = slot_path(session, DiffSlot::Right, "readme.txt");
        assert_ne!(left, right);
        assert!(left.starts_with(session) && right.starts_with(session));
    }

    #[test]
    fn session_dirs_are_unique() {
        let root = Path::new(r"C:\t");
        assert_ne!(new_session_dir(root), new_session_dir(root));
    }

    /// A file made read-only can also be deleted along with the session.
    #[test]
    fn remove_session_removes_read_only_files() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("s");
        let file = slot_path(&session, DiffSlot::Left, "a.txt");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"x").unwrap();
        mark_read_only(&file).unwrap();
        assert!(std::fs::metadata(&file).unwrap().permissions().readonly());

        remove_session(&session).unwrap();
        assert!(!session.exists());
    }

    #[test]
    fn sweep_stale_removes_old_keeps_recent() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let session = root.join("s1");
        let file = slot_path(&session, DiffSlot::Right, "a.txt");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"x").unwrap();
        mark_read_only(&file).unwrap();
        // A file directly under the location is not a session, so it is not touched.
        std::fs::write(root.join("stray.txt"), b"y").unwrap();

        // It was just made, so it is new as seen from "now".
        assert_eq!(sweep_stale(root, SystemTime::now(), STALE_AFTER), 0);
        assert!(session.exists());

        // Seen from 25 hours later, it is old.
        let later = SystemTime::now() + Duration::from_secs(25 * 60 * 60);
        assert_eq!(sweep_stale(root, later, STALE_AFTER), 1);
        assert!(!session.exists());
        assert!(root.join("stray.txt").exists());
    }

    #[test]
    fn sweep_stale_without_root_is_noop() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(
            sweep_stale(&temp.path().join("absent"), SystemTime::now(), STALE_AFTER),
            0
        );
    }
}
