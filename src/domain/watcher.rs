//! The capability abstraction for watching file system changes (Issue #693).
//!
//! The receiver that adds `as_watchable()` to `FileSystem` so that the ability to detect external
//! changes to a folder (create / delete / rename / update) can be implemented optionally per file
//! system. The local one wraps `ReadDirectoryChangesW` (`infrastructure::directory_watcher`), and in
//! the future the cloud can plug in Microsoft Graph delta query / Dropbox longpoll+cursor / Google
//! Drive changes API as implementations of this trait.
//!
//! The changes are accumulated into a shared buffer as a sequence of normalized [`FsEvent`] carrying
//! the **base name** directly under the watch root, and the receiving side (the differential
//! application in presentation, #548/#549) drains it and reflects it per kind. When information is
//! lost, [`FsEvent::Overflow`] is put in, and the receiving side falls back to a full
//! re-enumeration.

use crate::domain::error::AppError;
use crate::domain::fs_boundary_path::is_plain_child_name;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A normalized file system event representing a change directly under the watch root. In
/// non-recursive watching ([`watch`]) it carries the **base name** directly under the watch root
/// (the name of the direct child). In recursive watching ([`watch_subtree`]) it carries the
/// **relative path from the watch root** (with Windows `\` separators; the same as the base name for
/// a direct child). `Renamed` is composed into one entry by the watch implementation by pairing
/// OLD/NEW. `Overflow` is a loss of information (buffer overflow / cursor reset and the like), and
/// the receiving side falls back to a full re-enumeration.
///
/// The names are **data from the watched file system, not a trusted path**: over a network share
/// they are relayed from the server's CHANGE_NOTIFY response (#3224). Joined to the watch root as is,
/// an absolute name, a drive-relative `C:x` or a `..` segment would point outside it. Every
/// receiver passes a drained batch through [`contain_events`] before it joins a name to anything.
///
/// [`watch`]: WatchableFileSystem::watch
/// [`watch_subtree`]: WatchableFileSystem::watch_subtree
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FsEvent {
    /// An entry was added.
    Added(String),
    /// An entry was removed.
    Removed(String),
    /// The content of an existing entry changed (size / modification time / attributes).
    Modified(String),
    /// A rename (an OLD/NEW pair composed into one entry).
    Renamed { old_name: String, new_name: String },
    /// A loss of information. Makes the receiver fall back to a full re-enumeration because a
    /// differential application is impossible.
    Overflow,
}

/// Whether a name an [`FsEvent`] carries points inside the watch root (#3284).
///
/// For a non-recursive watch (`subtree = false`) the name must be one plain segment
/// ([`is_plain_child_name`]). For a recursive watch it is a relative path with `\` separators, and
/// every segment must be plain. Either way an absolute path, a UNC path, a drive-relative `C:x`, a
/// leading `\`, an empty segment, `.`, `..`, `/` and `:` are refused. `:` costs nothing locally:
/// NTFS reports a write to an alternate data stream under the file's own name (measured).
pub fn is_contained_event_name(name: &str, subtree: bool) -> bool {
    if subtree {
        name.split('\\').all(is_plain_child_name)
    } else {
        is_plain_child_name(name)
    }
}

/// Replaces every event of `events` whose name points outside the watch root
/// ([`is_contained_event_name`]) with [`FsEvent::Overflow`], keeping the order (#3284).
///
/// A refused name is treated as lost information rather than dropped: the receiver falls back to a
/// full re-enumeration of the watched folder, so a real change behind the odd name is still picked
/// up from the listing. A `Renamed` is replaced when either of its names is refused.
pub fn contain_events(events: Vec<FsEvent>, subtree: bool) -> Vec<FsEvent> {
    let ok = |name: &str| is_contained_event_name(name, subtree);
    events
        .into_iter()
        .map(|ev| {
            let contained = match &ev {
                FsEvent::Added(n) | FsEvent::Removed(n) | FsEvent::Modified(n) => ok(n),
                FsEvent::Renamed { old_name, new_name } => ok(old_name) && ok(new_name),
                FsEvent::Overflow => true,
            };
            if contained { ev } else { FsEvent::Overflow }
        })
        .collect()
}

/// A handle to a running folder watch. `Drop` requests a stop, and the implementation side completes
/// the cleanup (reclaiming the thread, releasing the handle) in the background. **`Drop` does not
/// block the calling thread (#1214)**: even if the implementation is blocked inside an OS call, the
/// reclaiming is left to the background and it returns immediately (the local implementation has a
/// dedicated reclaiming thread that does `join` → handle release. The only exception is when the
/// reclaiming thread itself cannot be created due to resource exhaustion, in which case the local
/// implementation tolerates leaking one stop event).
///
/// As a consequence of being non-blocking, **`Drop` does not synchronize with processing in
/// progress**. The stop is an observation-based procedure: "when the implementation side observes
/// the stop request, it stops new watch I/O and cancels and winds down pending I/O", and a start
/// procedure that raced between the request and the observation (opening a handle or issuing a
/// watch request) is possible (it will eventually be wound down on observing the stop). Likewise, a
/// callback (`on_change`) that has already started running can complete after `Drop` returns, and a
/// notification can arrive (in the synchronous-join days too, a notification that had been posted
/// but not yet processed arrived in the same way). The side that receives the notification must
/// handle it by checking against the current state (re-establishing the watch, whether the location
/// matches). The existing presentation discards the old `events` along with the watcher when
/// swapping it, so a late notification harmlessly spins idle.
pub trait DirectoryWatch: Send {
    /// An observation point that waits until the watch is actually established (= arming complete)
    /// (#1155).
    ///
    /// The return of `watch()` only guarantees that "the procedure to start watching was entered".
    /// In a structure like the local implementation, where another thread issues the watch request
    /// to the OS (`ReadDirectoryChangesW`), a change made right after the return can fall before the
    /// request is issued and be missed. This is an observation point for closing that window by
    /// waiting; it blocks until arming completes and returns success or failure.
    ///
    /// - `true`: the watch request has been issued successfully. Changes made after that are
    ///   subject to detection.
    /// - `false`: it was not settled within `timeout`, or the **initial** start-up failed (the
    ///   target could not be opened, etc.). A settled result is not overturned, but when the
    ///   implementation handles recovery in the background (the open retry of the local
    ///   implementation, #1214), the watch can come up and events can start arriving after `false`
    ///   was settled.
    ///
    /// An implementation whose watch request issuance completes synchronously (already established
    /// at the time `watch()` returns) may return `true` without waiting.
    fn wait_until_armed(&self, timeout: Duration) -> bool;

    /// Whether the watch is still running (#2250).
    ///
    /// The local implementation winds down and ends the watch when the watched folder itself
    /// disappears (#572). For the watch of a displayed folder, the pane moves to an ancestor (#552),
    /// so it is not a problem, but a search origin has no such mechanism, and the guard "do not
    /// re-establish for the same origin" **keeps holding a stopped watch**. The decision to
    /// re-establish looks at liveness here and re-establishes if it has stopped. The default is
    /// `true` (for implementations that have no way of stopping).
    fn is_alive(&self) -> bool {
        true
    }
}

/// The capability of a `FileSystem` that can watch for external changes to a folder (#693).
///
/// Only a file system whose
/// [`FileSystem::as_watchable`](crate::domain::file_system::FileSystem::as_watchable) returns `Some`
/// can be watched. For a file system that cannot be watched (the default), the caller falls back to
/// no watching.
pub trait WatchableFileSystem: Send + Sync {
    /// Starts non-recursive watching of the `path` folder. Calls `on_change` when a change is
    /// detected (when the debounce expires). `on_change` is expected to be a closure, passed by the
    /// presentation side, that posts a notification to the UI thread (the implementation layer does
    /// not know UI messages).
    ///
    /// - `events`: when `Some`, changes are normalized into [`FsEvent`] and accumulated into the
    ///   sequence (list differential update #548, tree differential update #549). With `None` there
    ///   is no parsing and only a notification, and what happens after the notification is up to the
    ///   caller (the only current user is the parent directory watch #552, where the receiving side
    ///   uses it as a trigger to check the existence of the displayed folder itself).
    /// - `debounce`: the window for batching additional changes after a change is detected (#1375).
    ///   If changes continue within the window it is extended, and `on_change` is called only once
    ///   after things settle. It is **passed once per watch and for good**, and to change it later
    ///   the watch must be re-established (re-establishing on a settings change is the caller's
    ///   responsibility). The default and the clamp of the value are held by `WatchTuning` in the
    ///   application layer, and here the received window is used as is.
    ///
    /// `Err` is returned only when it **can be told on the spot** that watching cannot be started
    /// (unsupported file system, resource exhaustion, etc.), and the caller falls back to no
    /// watching. Dropping the returned [`DirectoryWatch`] stops it.
    ///
    /// **This call must not block (#1214).** The only caller is the UI thread, and if the watch
    /// target is a network drive, the watch request to the OS (opening a handle, etc.) can take tens
    /// of seconds to return. The implementation side moves the time-consuming procedures to a
    /// background thread, so a failure to open the target (a nonexistent path, no access) appears
    /// not as `Err` but as `false` from [`DirectoryWatch::wait_until_armed`] (and as events not
    /// arriving). This failure is not observed by the caller and is not re-attached either, because
    /// of the caller's guard "do not re-establish for the same path", so **recovery from a temporary
    /// failure (retry and the like) is the implementation side's responsibility** (the local
    /// implementation's worker retries the open while waiting for a stop request).
    fn watch(
        &self,
        path: &Path,
        on_change: Box<dyn Fn() + Send + 'static>,
        events: Option<Arc<Mutex<Vec<FsEvent>>>>,
        debounce: Duration,
    ) -> Result<Box<dyn DirectoryWatch>, AppError>;

    /// Starts **recursive** watching of the `path` folder (equivalent to `bWatchSubtree`). The
    /// contract is the same as [`watch`](Self::watch) except that it detects changes under the
    /// subtree (regardless of the depth of descendants): non-blocking (#1214); an open failure
    /// appears as `false` from `wait_until_armed`; recovery from a temporary failure is the
    /// implementation side's responsibility; and `debounce` has the same meaning.
    ///
    /// The only difference is the name that the [`FsEvent`] pushed to `events` carries, which becomes
    /// the **relative path from the watch root** (with Windows `\` separators; the same as the base
    /// name for a direct child).
    ///
    /// `Err` is returned only when it can be told on the spot that watching cannot be started
    /// (unsupported file system, resource exhaustion, etc.). The default implementation treats it as
    /// unsupported and always returns `Err(AppError::Unsupported)`.
    fn watch_subtree(
        &self,
        _path: &Path,
        _on_change: Box<dyn Fn() + Send + 'static>,
        _events: Option<Arc<Mutex<Vec<FsEvent>>>>,
        _debounce: Duration,
    ) -> Result<Box<dyn DirectoryWatch>, AppError> {
        Err(AppError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names a real watch reports stay accepted: a direct child for both kinds of watch, and a
    /// relative path below the root for a recursive one. Refusing them would turn every ordinary
    /// change into a full re-enumeration.
    #[test]
    fn contained_names_accept_children_and_relative_subpaths() {
        for name in ["a.txt", "folder", ".gitignore", "a b.txt", "x..y"] {
            assert!(
                is_contained_event_name(name, false),
                "{name:?} non-recursive"
            );
            assert!(is_contained_event_name(name, true), "{name:?} recursive");
        }
        assert!(is_contained_event_name(r"sub\x.txt", true));
        assert!(is_contained_event_name(r"a\b\c", true));
        // A non-recursive watch reports only direct children, so a separator is not one of them.
        assert!(!is_contained_event_name(r"sub\x.txt", false));
    }

    /// Names that would point outside the watch root once joined to it are refused for both kinds
    /// of watch (#3284).
    #[test]
    fn escaping_names_are_refused() {
        for name in [
            r"C:\Windows\x.txt",
            "C:x.txt",
            r"\\srv\share\x.txt",
            r"\x.txt",
            "..",
            ".",
            "",
            r"..\x.txt",
            r"sub\..\..\x.txt",
            r"sub\\x.txt",
            r"sub\",
            "sub/x.txt",
            "../x.txt",
            "a.txt:stream",
        ] {
            assert!(
                !is_contained_event_name(name, false),
                "{name:?} non-recursive"
            );
            assert!(!is_contained_event_name(name, true), "{name:?} recursive");
        }
    }

    /// Only the events with a refused name become `Overflow`, in place; the others and their order
    /// are kept. A rename is refused when either side is.
    #[test]
    fn contain_events_turns_escaping_events_into_overflow() {
        let renamed = |old: &str, new: &str| FsEvent::Renamed {
            old_name: old.into(),
            new_name: new.into(),
        };
        let events = vec![
            FsEvent::Added("a.txt".into()),
            FsEvent::Added(r"C:\outside.txt".into()),
            FsEvent::Removed(r"..\x".into()),
            FsEvent::Modified("b.txt".into()),
            renamed("c.txt", "d.txt"),
            renamed("e.txt", "D:e.txt"),
            renamed(r"\\srv\s\e.txt", "e.txt"),
            FsEvent::Overflow,
        ];

        assert_eq!(
            contain_events(events, false),
            vec![
                FsEvent::Added("a.txt".into()),
                FsEvent::Overflow,
                FsEvent::Overflow,
                FsEvent::Modified("b.txt".into()),
                renamed("c.txt", "d.txt"),
                FsEvent::Overflow,
                FsEvent::Overflow,
                FsEvent::Overflow,
            ]
        );
    }
}
