//! Tooling for moving the per-item stat that applying watch events differentially requires onto a
//! background thread (#1206).
//!
//! # Do not stat on the UI thread (measured)
//!
//! The [`FsEvent`] of directory watching (#536/#537) **carries only base names**, so applying it
//! differentially to the listing or the tree requires fetching metadata with `get_item` for each
//! item. This used to run in the `AppMessage::FsChanged` / `TreeFsChanged` handlers, i.e. on the
//! UI thread.
//!
//! On the local FS, `get_item` is `FindFirstFileW` underneath. Taking 29 samples at 1-second
//! intervals against `L:\pic` on a real network drive (`\\NAS\Share` assigned to `L:`),
//! where it normally takes 0.1-0.3ms, it periodically blocked for **12,319 / 9,546 / 20,593 /
//! 13,451 ms**.
//!
//! **`std::fs::metadata`, called right after in the same loop, took 1.9-2.5ms.** So it is not a
//! problem specific to `CreateFileW` but a phenomenon where "**the first metadata round trip that
//! is not in the cache takes tens of seconds**", and whichever API runs first bears the whole cost
//! (the same root as `Path::exists()` taking 13-47 seconds in #1198). Switching to a lighter API
//! does not escape it, so **the query itself is moved off the UI thread**.
//!
//! # Why the diff is not built from names alone
//!
//! A diff cannot be built from the information in [`FsEvent`] alone (dropping the stat). The
//! listing needs **the sort keys of size/modified time** to insert into the sorted model, and the
//! tree needs the "is it a directory" decision. So instead of discarding the stat, **the whole
//! batch is done in the background first**, and the decision logic keeps running on the UI thread
//! as before (it just looks up [`FsEventStats`]).
//!
//! # Not letting events overtake each other
//!
//! Watch events keep accumulating while waiting in the background. If they were drained here, a
//! `Removed(a)` that arrived while waiting for the stat of `Added(a)` could be applied first.
//! **Not draining while a check is in progress** (leaving them in the watcher's buffer) keeps the
//! order, and they are processed again after the result has been applied. The mark for that is the
//! claim ticket of [`begin_stat`], and it allows only one per pane for the listing and only one
//! for the tree.

use crate::domain::file_system::{FileItem, FileSystem};
use crate::domain::watcher::FsEvent;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The stat results taken in the background. The key is `dir.join(name)` (built the same way at
/// request time and at lookup time).
///
/// The value is `None` when the stat failed (vanished right after a rename, etc.). `get` also
/// returns `None` for a **path that was not requested**, but the caller can treat both the same
/// way, as "cannot be applied differentially".
#[derive(Default, Debug)]
pub struct FsEventStats(HashMap<PathBuf, Option<FileItem>>);

impl FsEventStats {
    /// The stat result of one item, for the tests of the differential application.
    #[cfg(test)]
    pub fn of(item: FileItem) -> Self {
        Self(HashMap::from([(item.path.clone(), Some(item))]))
    }

    /// The stat result for `path`. `None` if it could not be taken (= cannot be applied
    /// differentially).
    pub fn get(&self, path: &Path) -> Option<&FileItem> {
        self.0.get(path).and_then(|v| v.as_ref())
    }
}

/// The base names that need a stat in the listing's differential application (#548): the new
/// names of `Added` / `Modified` / `Renamed`.
///
/// `Removed` is not needed since it can be removed by name alone. `Overflow` falls to a full
/// re-listing (the caller rejects it first).
pub fn list_stat_targets(events: &[FsEvent]) -> Vec<String> {
    stat_targets(events, true)
}

/// The base names that need a stat in the tree's differential application (#549): the new names
/// of `Added` / `Renamed`.
///
/// The tree displays only names and icons, so `Modified` (size/modified time/attributes) of an
/// existing entry is outside the scope of differential application. **Unlike the listing, it does
/// not stat** (reducing network round trips accordingly).
pub fn tree_stat_targets(events: &[FsEvent]) -> Vec<String> {
    stat_targets(events, false)
}

fn stat_targets(events: &[FsEvent], include_modified: bool) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    let mut push = |name: &str| {
        if seen.insert(name.to_string()) {
            names.push(name.to_string());
        }
    };
    for ev in events {
        match ev {
            FsEvent::Added(name) => push(name),
            FsEvent::Modified(name) if include_modified => push(name),
            FsEvent::Renamed { new_name, .. } => push(new_name),
            FsEvent::Modified(_) | FsEvent::Removed(_) | FsEvent::Overflow => {}
        }
    }
    names
}

/// Stats the `names` directly under `dir` together. **Call it on a background thread** (tests call
/// it synchronously).
pub fn collect(fs: &Arc<dyn FileSystem>, dir: &Path, names: &[String]) -> FsEventStats {
    let mut stats = FsEventStats::default();
    for name in names {
        let path = dir.join(name);
        let item = fs.get_item(&path).ok();
        stats.0.insert(path, item);
    }
    stats
}

/// Stats together a batch spanning several parent directories (tree, #549).
pub fn collect_batches(
    fs: &Arc<dyn FileSystem>,
    batches: &[TreeStatBatch],
    targets: impl Fn(&[FsEvent]) -> Vec<String>,
) -> FsEventStats {
    let mut stats = FsEventStats::default();
    for batch in batches {
        for name in targets(&batch.events) {
            let path = batch.dir.join(&name);
            let item = fs.get_item(&path).ok();
            stats.0.insert(path, item);
        }
    }
    stats
}

/// The result of one batch of the listing's background stat (#1206). The payload of
/// `AppMessage::FsEventsStatted`.
///
/// `dir` / `view_id` are for checking that the pane did not move or the tab did not switch during
/// the stat. `events` is the drained batch, and items with no result in `stats` fall back to a
/// full re-listing (the #536 route).
pub struct ListStatResult {
    pub pane_index: usize,
    pub dir: PathBuf,
    pub view_id: crate::application::roles_updater::ViewId,
    /// The model generation at drain time (`Tab::sort_generation`).
    ///
    /// **Checking the location and the tab alone is not enough.** If the same tab goes back and
    /// forth `A → B → A`, or the same folder is refreshed, `dir`, `view_id` and the watch target
    /// all return to the originals, so a re-listing that came in during the stat is missed. The
    /// listing after a re-listing is authoritative (the deletion of `a` is already factored in),
    /// so inserting a stale `FileItem` into it would resurrect a row that does not exist. The
    /// generation always advances on a new listing, so checking it detects "did a listing come in
    /// between" directly.
    pub sort_generation: u64,
    pub events: Vec<FsEvent>,
    pub stats: FsEventStats,
    /// The mark itself of "this pane's stat is in progress". **The receiver drops it after
    /// finishing the differential application** (see [`StatTicket`] for details).
    pub ticket: StatTicket,
}

/// The result of re-matching one batch for following a search-results listing (`search://`)
/// (#2250). The payload of `AppMessage::SearchEventsRematched`.
///
/// `listing` / `view_id` / `sort_generation` are used for the check for the same reason as in
/// [`ListStatResult`] — the only difference is that `rematch` is done in the background instead of
/// a stat; the convention of checking that no listing, tab switch or move came in between is the
/// same as the listing's ordinary differential application.
pub struct SearchRematchResult {
    pub pane_index: usize,
    pub listing: crate::domain::virtual_path::VirtualPath,
    pub view_id: crate::application::roles_updater::ViewId,
    pub sort_generation: u64,
    pub changes: Vec<crate::domain::live_search::LiveSearchChange>,
    /// A mark that the re-match of one of the origins failed (`rematch` returned `Err`), so the
    /// whole should be re-listed without applying `changes`.
    pub needs_refresh: bool,
    /// The visibility rule used for the re-match (#2338). The applying side also drops rows with
    /// the same value — if it were looked up separately at delivery and at application, there
    /// would remain room for a mismatch where the re-match lets a row through and the application
    /// rejects it (or the reverse).
    pub visibility: crate::domain::visibility_filter::VisibilityFilter,
    /// Treated the same as [`ListStatResult::ticket`]. The receiver drops it after finishing the
    /// application.
    pub ticket: StatTicket,
}

/// In the tree's background stat (#1206), the drained event sequence to apply to one parent
/// directory.
pub struct TreeStatBatch {
    pub dir: PathBuf,
    pub events: Vec<FsEvent>,
    /// The child-node attachment generation **of this parent** at drain time
    /// (`TreeViewState::population_generation_of`).
    ///
    /// The same reason as the listing's [`ListStatResult::sort_generation`]. Merely re-looking-up
    /// whether the node exists and whether it is expanded/loaded misses the case where **the same
    /// node was collapsed and re-expanded** during the stat. The children after re-expansion are
    /// authoritative, so putting a stale `Added` into them would grow a node that does not exist,
    /// and a stale `Removed` would delete a node that survived.
    ///
    /// **Held per parent** (pointed out in the PR#1213 re-review). With one for the whole tree,
    /// even the completion of expanding an unrelated node would discard all batches, and the
    /// drained events would be lost.
    pub population_generation: u64,
}

/// The result of one round of the tree's background stat (#1206). The payload of
/// `AppMessage::TreeFsEventsStatted`.
pub struct TreeStatResult {
    pub batches: Vec<TreeStatBatch>,
    pub stats: FsEventStats,
    /// Treated the same as [`ListStatResult::ticket`].
    pub ticket: StatTicket,
}

/// The unit of an in-progress stat. One per pane for the listing, one for the whole tree.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum StatKey {
    /// The listing of `pane_index` (#548).
    List(usize),
    /// The whole tree (#549). There are several watchers, but draining is done for all watchers
    /// at once, so the unit is also one.
    Tree,
}

/// The progress state of the watch events' stat (#1206). It holds no value that appears on
/// display.
#[derive(Default)]
pub struct FsEventStatState {
    /// The units being checked. A mark so that a worker is not started twice for the same unit and
    /// **no draining happens meanwhile**.
    in_flight: Arc<Mutex<HashSet<StatKey>>>,
}

/// A claim ticket representing one in-progress stat. **The mark goes down on `Drop`.**
///
/// It is not an explicit "bring the mark down" call so that the mark is reliably brought down also
/// when the thread could not be started (failure of `Builder::spawn`) or when the notification of
/// the result did not arrive (`post_app_message` fails because the window is gone). If it failed
/// to come down, that unit would never be applied differentially again.
///
/// **The ticket is put on the result message, not the worker, and the UI thread drops it after
/// finishing the differential application.** If it were dropped on the worker side, the UI thread
/// could start the next batch's stat in the gap between dropping and notifying, and if the later
/// batch completed and notified first, the event order would be swapped (`Removed(a)` would be
/// applied before `Added(a)`, and a row that should have vanished would remain).
pub struct StatTicket {
    key: StatKey,
    in_flight: Arc<Mutex<HashSet<StatKey>>>,
}

impl Drop for StatTicket {
    fn drop(&mut self) {
        if let Ok(mut set) = self.in_flight.lock() {
            set.remove(&self.key);
        }
    }
}

/// Whether the stat for `key` is in progress. If it is, the caller does not drain events (to keep
/// the order).
pub fn is_in_flight(state: &FsEventStatState, key: StatKey) -> bool {
    state
        .in_flight
        .lock()
        .map(|set| set.contains(&key))
        .unwrap_or(false)
}

/// Returns a claim ticket if the stat for `key` can be started. `None` if the same unit is already
/// in progress.
///
/// Move the received [`StatTicket`] into the worker's closure, put it as it is on the result
/// message, and carry it to the UI thread. It is dropped when the differential application is
/// finished. Also when the thread could not be started (failure of `Builder::spawn`) or the
/// notification did not arrive, it is dropped together with the closure/message and the mark goes
/// down.
pub fn begin_stat(state: &FsEventStatState, key: StatKey) -> Option<StatTicket> {
    let is_new = state
        .in_flight
        .lock()
        .map(|mut set| set.insert(key))
        .unwrap_or(false);
    is_new.then(|| StatTicket {
        key,
        in_flight: Arc::clone(&state.in_flight),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::MockFileSystem;

    #[test]
    fn list_targets_cover_added_modified_and_renamed_new_name() {
        let events = vec![
            FsEvent::Added("a".into()),
            FsEvent::Modified("b".into()),
            FsEvent::Removed("c".into()),
            FsEvent::Renamed {
                old_name: "d".into(),
                new_name: "e".into(),
            },
            FsEvent::Overflow,
        ];
        // A deletion can be removed by name alone. Overflow is a full re-listing. The old name is
        // not statted.
        assert_eq!(list_stat_targets(&events), vec!["a", "b", "e"]);
    }

    #[test]
    fn tree_targets_skip_modified() {
        let events = vec![
            FsEvent::Added("a".into()),
            FsEvent::Modified("b".into()),
            FsEvent::Renamed {
                old_name: "d".into(),
                new_name: "e".into(),
            },
        ];
        // The tree shows only names and icons, so Modified of an existing entry is irrelevant.
        assert_eq!(tree_stat_targets(&events), vec!["a", "e"]);
    }

    #[test]
    fn targets_are_deduplicated() {
        let events = vec![
            FsEvent::Added("a".into()),
            FsEvent::Modified("a".into()),
            FsEvent::Modified("a".into()),
        ];
        // Even if several events come for the same name, one round trip is enough.
        assert_eq!(list_stat_targets(&events), vec!["a"]);
    }

    #[test]
    fn collect_returns_item_per_requested_name() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\p\\a.txt"]));

        let stats = collect(&fs, Path::new("C:\\p"), &["a.txt".to_string()]);

        assert_eq!(stats.get(Path::new("C:\\p\\a.txt")).unwrap().name, "a.txt");
        // A path that was not requested is None (it can be treated like a stat failure, as
        // "cannot be applied differentially").
        assert!(stats.get(Path::new("C:\\p\\other.txt")).is_none());
    }

    #[test]
    fn collect_maps_failed_stat_to_none() {
        let mock = MockFileSystem::new(vec!["C:\\p\\a.txt"]);
        // A stat failure (vanished right after a rename, etc.). The caller falls to a full
        // re-listing.
        mock.set_should_fail(true);
        let fs: Arc<dyn FileSystem> = Arc::new(mock);

        let stats = collect(&fs, Path::new("C:\\p"), &["a.txt".to_string()]);

        assert!(stats.get(Path::new("C:\\p\\a.txt")).is_none());
    }

    #[test]
    fn collect_batches_spans_multiple_parents() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let batches = vec![
            TreeStatBatch {
                dir: PathBuf::from("C:\\p"),
                events: vec![FsEvent::Added("a".into())],
                population_generation: 0,
            },
            TreeStatBatch {
                dir: PathBuf::from("C:\\q"),
                events: vec![FsEvent::Added("a".into())],
                population_generation: 0,
            },
        ];

        let stats = collect_batches(&fs, &batches, tree_stat_targets);

        // Even with the same name, a different parent is a different key. They are not mixed up.
        assert_eq!(
            stats.get(Path::new("C:\\p\\a")).unwrap().path,
            PathBuf::from("C:\\p\\a")
        );
        assert_eq!(
            stats.get(Path::new("C:\\q\\a")).unwrap().path,
            PathBuf::from("C:\\q\\a")
        );
    }

    #[test]
    fn begin_stat_yields_one_ticket_per_key_until_dropped() {
        let state = FsEventStatState::default();

        // The first one can be taken. Keep holding the claim ticket = a check is in progress.
        let held = begin_stat(&state, StatKey::List(0));
        assert!(held.is_some());
        assert!(is_in_flight(&state, StatKey::List(0)));

        // A second one for the same unit cannot be taken = the caller skips draining.
        assert!(begin_stat(&state, StatKey::List(0)).is_none());

        // Another pane and the tree can be taken independently.
        assert!(begin_stat(&state, StatKey::List(1)).is_some());
        assert!(begin_stat(&state, StatKey::Tree).is_some());
        assert!(!is_in_flight(&state, StatKey::List(2)));

        // Dropping the claim ticket brings the mark down, and the same unit can be checked again.
        drop(held);
        assert!(!is_in_flight(&state, StatKey::List(0)));
        assert!(begin_stat(&state, StatKey::List(0)).is_some());
    }
}
