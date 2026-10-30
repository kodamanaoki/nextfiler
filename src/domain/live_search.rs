//! Keeping the search result list up to date (#2250 M2).
//!
//! The receiver that re-matches the sequence of [`FsEvent`](crate::domain::watcher::FsEvent)
//! delivered by [`crate::domain::watcher::WatchableFileSystem::watch_subtree`] against the search
//! condition, and turns it into a sequence of changes ([`LiveSearchChange`]) that can be applied
//! to the search result list as is. The presentation side (M3) sets up `watch_subtree` for each
//! origin of a search pane, accumulates events on a background thread, passes them through here,
//! and applies the changes that come back to the list model — **it does not rescan everything**.
//!
//! Only a search file system whose `FileSystem::as_live_search()` returns `Some` has this
//! capability. The default is `None` (= the events concerned fall back to a full re-enumeration).

use crate::domain::error::AppError;
use crate::domain::file_system::FileItem;
use crate::domain::visibility_filter::VisibilityFilter;
use crate::domain::watcher::FsEvent;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// One change to apply to the search result list.
///
/// The order of application is the order of the `Vec` that [`LiveSearchFileSystem::rematch`]
/// returned — several entries can line up for the same path (for example a `Remove` followed by
/// an `Upsert` of the same path), and the receiving side must apply them in the order of the
/// sequence.
#[derive(Debug, Clone)]
pub enum LiveSearchChange {
    /// Removes the row of `path` from the list. If `subtree` is true, also removes all rows under
    /// `path` (with a separator boundary, i.e. `path` itself and the descendants that have a
    /// complete level below `path`). If false, removes only the row of `path` itself.
    Remove { path: PathBuf, subtree: bool },
    /// Adds the row of `path` (= `item.path`), or, if it is already in the list, replaces the row
    /// with the same `path`.
    Upsert(FileItem),
}

/// The capability of a search file system whose search result list can be kept up to date by the
/// watch events of the origin folders (#2250).
///
/// Only a file system whose
/// [`FileSystem::as_live_search`](crate::domain::file_system::FileSystem::as_live_search) returns
/// `Some` takes this route. For a search that does not support it (a server-side search, an
/// empty-folder condition), the caller sees `None` and falls back to a full re-enumeration.
pub trait LiveSearchFileSystem: Send + Sync {
    /// The list of origins where recursive watching should be set up (absolute paths that
    /// `base_fs` can read).
    ///
    /// For a multi-folder-base search (`in:`) there are two or more. The caller sets up
    /// [`WatchableFileSystem::watch_subtree`](crate::domain::watcher::WatchableFileSystem::watch_subtree)
    /// on each element of this list.
    fn watch_roots(&self) -> Vec<PathBuf>;

    /// Re-matches the watch-event sequence `events` observed at the origin `root` (one element of
    /// [`watch_roots`](Self::watch_roots)) against the search condition, and turns it into a
    /// sequence of changes to apply to the list.
    ///
    /// If `root` matches none of the elements of `watch_roots()`, returns an empty `Vec` (the safe
    /// side for the case where an event of an old origin arrives late during a re-setup).
    ///
    /// # Conversion rules
    ///
    /// - [`FsEvent::Overflow`] is ignored (not queued). The caller must fall back to a full
    ///   re-enumeration for this origin — this method is dedicated to applying differences and does
    ///   not fill in lost information.
    /// - [`FsEvent::Removed(rel)`] → `Remove { path: root.join(rel), subtree: true }`.
    /// - [`FsEvent::Renamed { old_name, new_name }`] → first
    ///   `Remove { path: root.join(old_name), subtree: true }`, then `new_name` is processed the
    ///   same as `Added` (including the scan of a folder brought in).
    /// - [`FsEvent::Added(rel)`] / [`FsEvent::Modified(rel)`] → `path = root.join(rel)`
    ///   is judged in the following order:
    ///   1. If any level of `rel` (parent levels with `is_dir = true`, the last level with the
    ///      item's own kind) hits an exclude pattern (`exclude:`), finish with
    ///      `Remove { path, subtree: true }` (it does not walk below — the same convention as
    ///      `walk` not descending into excluded folders). If a parent level is a folder that drops
    ///      out of the list under `visibility` (the list's display rules; hidden attribute,
    ///      always-hidden patterns), likewise finish with `Remove { path, subtree: true }` (#2338).
    ///   2. If `base_fs.get_item(&path)` is `Err`, `Remove { path, subtree: true }` (it is already
    ///      gone). Only [`AppError::OperationCancelled`], however, is propagated as `Err`.
    ///   3. If `Ok(item)`, build the location (`relative_dir`) with the same derivation as `walk`
    ///      and make it `item.with_relative_dir(..)`; if it matches the condition (equivalent to
    ///      `ItemFilter`: name, kind, modification time, tags, content), `Upsert(item)`,
    ///      otherwise `Remove { path, subtree: false }`. If `item` itself drops out of the list
    ///      under `visibility`, however, `Remove { path, subtree: true }` regardless of the
    ///      condition (#2338; when a folder gets the hidden attribute, what had been shown under
    ///      it also disappears here).
    ///   4. **Only for `Added`** (it does not descend for `Modified`), if `item` is a recursable
    ///      folder (`Directory` and not a reparse point), walk below it with the ordinary scan
    ///      (`walk`) and additionally queue every item found as an `Upsert` — because for a folder
    ///      brought in from outside, no event arrives for each item below it. The scan does not
    ///      descend into folders that drop out under `visibility`.
    ///
    /// `visibility` is the same rules as when the list was enumerated (`None` means no rules = the
    /// descent is not narrowed). **What is under a folder whose hidden attribute was removed does
    /// not come back** — the attribute change arrives as `Modified`, and `Modified` does not
    /// descend into folders (it arrives at every change of the contents, so descending would be
    /// heavy). It comes back on the next re-enumeration (F5).
    ///
    /// Cancellation propagates to `cancel` (both the content-search read and the scan below).
    fn rematch(
        &self,
        root: &Path,
        events: &[FsEvent],
        visibility: Option<&VisibilityFilter>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<LiveSearchChange>, AppError>;
}
