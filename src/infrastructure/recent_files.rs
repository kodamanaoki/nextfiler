//! The supplier of the "recent files" on the home screen (#681).
//!
//! Reads the same source as Explorer's "Recent items" — the `.lnk` files that the OS lines up in
//! the shell's Recent folder (`FOLDERID_Recent` = `%APPDATA%\Microsoft\Windows\Recent`).
//! NextFiler's own history ([`HistoryManager`](crate::application::history_manager)) is a record
//! of **visited folders** and carries no files. If we kept our own "recent" for files, it would be
//! something different that does not show files opened in other apps, so we look at the OS's list
//! as it is.
//!
//! # Do not call from the UI thread
//!
//! Resolving a `.lnk` (`IShellLinkW::Resolve`) and the target's `metadata` can block on a network
//! share whose target does not respond (`Path::exists()` was measured waiting up to 47 seconds on
//! SMB, #1198). The caller must always run it on a background thread and return only the result to
//! the UI thread (the home view calls it from the background load of `HomeController`).
//!
//! Call it on a thread where COM (apartment thread) has been initialized.

use crate::domain::file_system::{FileItem, FileType};
use std::path::PathBuf;
use std::time::SystemTime;
use windows::Win32::UI::Shell::{FOLDERID_Recent, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

/// The real path of the shell's Recent folder. `None` if it cannot be obtained.
fn recent_folder() -> Option<PathBuf> {
    unsafe {
        let pwstr = SHGetKnownFolderPath(&FOLDERID_Recent, KF_FLAG_DEFAULT, None).ok()?;
        if pwstr.is_null() {
            return None;
        }
        let path = pwstr.to_string().ok()?;
        windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _));
        if path.is_empty() {
            None
        } else {
            Some(PathBuf::from(path))
        }
    }
}

/// Returns up to `limit` recently used files, newest first (#681).
///
/// Looks at the `.lnk` files of the Recent folder in order of **the shortcut's own modification
/// time**, newest first, and picks up only those whose target is an existing **file**. The
/// modification time of a `.lnk` is the time the item was last opened, not the modification time
/// of the target file itself (ordering by the latter would not give the order of last opened).
///
/// What is excluded:
///
/// - A target that is a folder — this is a list of files. Folders are the job of "Pinned" and the
///   history.
/// - A `.lnk` whose target is gone — Recent keeps the links of deleted files. A card that cannot
///   be opened would give nothing to press.
/// - A `.lnk` that cannot be resolved (one pointing at a namespace item, etc.).
///
/// It cuts off as soon as `limit` entries are gathered. Hundreds accumulate in the Recent folder,
/// so resolving all of them would mean waiting even for ones that are not shown. **Sorting is done
/// first, over all of them** (sorting after cutting off would give "the first N in directory
/// enumeration order", not the newest first).
pub fn list_recent_files(limit: usize) -> Vec<FileItem> {
    let Some(folder) = recent_folder() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&folder) else {
        return Vec::new();
    };

    // Gather (the time it was last opened, the `.lnk` path) and sort newest first.
    let mut links: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if crate::domain::shortcut::link_kind_of_path(&path)
                != Some(crate::domain::shortcut::LinkKind::Shell)
            {
                return None;
            }
            let used_at = entry.metadata().ok()?.modified().ok()?;
            Some((used_at, path))
        })
        .collect();
    // Newest first (descending). `sort_by_key` cannot express descending directly, so the key is
    // reversed.
    links.sort_by_key(|(used_at, _)| std::cmp::Reverse(*used_at));

    // Keep the "Please insert a disk" dialog and long waits from appearing for targets on media
    // that is not ready or on disconnected mapped drives (the same guard as the `drives://`
    // enumeration and capacity query).
    crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
        let mut items = Vec::new();
        for (used_at, link) in links {
            if items.len() >= limit {
                break;
            }
            let Some(target) = crate::infrastructure::shortcut::read_link_target(&link) else {
                continue;
            };
            let Ok(meta) = std::fs::metadata(&target) else {
                continue; // The target is gone (Recent keeps the link).
            };
            if meta.is_dir() {
                continue;
            }
            let name = target
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| target.to_string_lossy().to_string());
            items.push(FileItem::new(
                name,
                target,
                FileType::File,
                meta.len(),
                Some(used_at),
                0,
            ));
        }
        items
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Never returns more than `limit`. Hundreds accumulate in the Recent folder, so if the limit
    /// did not work, `.lnk` files would keep being resolved for cards that are not shown.
    ///
    /// So as not to depend on the contents of the Recent folder of the environment it runs in, it
    /// looks at **the upper bound of the count only** (it passes even in an environment with 0).
    #[test]
    fn respects_the_limit() {
        assert!(list_recent_files(3).len() <= 3);
        assert!(list_recent_files(0).is_empty());
    }

    /// Only file items are ever returned. Folders are the job of "Pinned" and the history, and are
    /// not mixed in here.
    #[test]
    fn yields_only_files() {
        for item in list_recent_files(5) {
            assert_eq!(item.file_type, FileType::File, "{:?}", item.path);
            assert!(!item.name.is_empty(), "{:?}", item.path);
        }
    }
}
