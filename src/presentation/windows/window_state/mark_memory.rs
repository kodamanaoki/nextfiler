//! Restores the mark state from before the last file operation (#1394).
//!
//! - **Only the last 1 generation** is remembered. It is one slot for the whole window, and is
//!   overwritten each time across file operations (no history is kept).
//! - **It is not persisted.** It is a temporary note that disappears when the window is closed,
//!   and is not written to `config.toml`.
//! - **It restores only when the location matches** (it falls to the narrow side). Unless the
//!   [`VirtualPath`] at the time of saving matches the active tab's current path, the real-entity
//!   path check of `set_checks_by_path` could unintentionally spread to another location (the same
//!   path on another SFTP host, etc.).
//! - **It does not overwrite when there are 0 marks.** So that a file operation done without
//!   marking anything (e.g. a one-row operation with no marks) does not crush the previous
//!   generation.
//! - **Marks hidden by the instant filter cannot be taken.** Because `checked_paths()` pulls from
//!   the rows being displayed (the same constraint as #1407).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::toast_notification::ToastOptions;

use super::WindowState;

/// For the last 1 generation, the location at the time the marks were taken and the set of
/// real-entity paths.
pub struct SavedMarks {
    pub location: VirtualPath,
    pub paths: HashSet<PathBuf>,
    /// A running number assigned each time a note is made. Used only so that
    /// [`CaptureUndo::revert`] can tell "whether the slot still holds the generation it put in"
    /// (it distinguishes another note with the same contents, so the set of paths cannot take its
    /// place).
    generation: u64,
}

/// The numbering source of [`SavedMarks::generation`]. Unique across windows is enough.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(0);

/// The previous generation that [`MarkMemoryController::capture`] overwrote (#2448).
///
/// When, after the note was made, the operation did not start or ended without transferring
/// anything (the right-drag could not be started, the drag was canceled with Esc, etc.; #2463), it
/// is handed to [`revert`](Self::revert) so that an operation in which nothing happened does not
/// crush the previous generation.
///
/// **It may be carried over until the end of a drag.** A manual internal D&D is held across the
/// message loop, so another note (a key operation during the drag, etc.) may come in between.
/// `revert` restores only when the slot still holds the generation it put in, and does not crush a
/// generation that came in later.
#[must_use = "cancel the note with revert when the operation did not start"]
pub struct CaptureUndo {
    /// `Some((the slot before overwriting, the generation put in))` only when it overwrote. If it
    /// did not overwrite, e.g. because there were 0 marks, `None` — canceling does nothing (it does
    /// not crush another generation noted in the meantime).
    replaced: Option<(Option<SavedMarks>, u64)>,
}

impl CaptureUndo {
    /// Cancels the note and returns the slot to before [`MarkMemoryController::capture`]. If the
    /// slot has already been overwritten by another note, it does nothing (that one is the new
    /// "last marks").
    pub fn revert(self, state: &mut WindowState) {
        let Some((previous, installed)) = self.replaced else {
            return;
        };
        if state
            .ui
            .mark_memory
            .as_ref()
            .is_some_and(|s| s.generation == installed)
        {
            state.ui.mark_memory = previous;
        }
    }
}

pub struct MarkMemoryController;

impl MarkMemoryController {
    /// Notes the marks of the active pane's active tab. If there are 0 marks, it does nothing
    /// (the previous generation is left). The return value is the previous generation that was
    /// overwritten, and a caller for which the operation is certain to be executed may discard it.
    pub fn capture(state: &mut WindowState) -> CaptureUndo {
        let unchanged = CaptureUndo { replaced: None };
        let active_pane_idx = state.ui.pane_manager.active_pane_index();
        let Some(pane) = state.ui.pane_manager.panes.get(active_pane_idx) else {
            return unchanged;
        };
        let tab = pane.active_tab();
        let Some(list_view) = &tab.list_view else {
            return unchanged;
        };
        let paths: HashSet<PathBuf> = list_view.checked_paths().into_iter().collect();
        if paths.is_empty() {
            return unchanged;
        }
        let location = tab.navigator.get_current_path().clone();
        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let previous = state.ui.mark_memory.replace(SavedMarks {
            location,
            paths,
            generation,
        });
        CaptureUndo {
            replaced: Some((previous, generation)),
        }
    }

    /// Restores the noted marks. If there is no slot, the location differs, or there are 0 matching
    /// rows in the current list, it does nothing and reports by toast. The slot is not cleared.
    pub fn restore(state: &mut WindowState) {
        let active_pane_idx = state.ui.pane_manager.active_pane_index();
        let restored = (|| {
            let saved = state.ui.mark_memory.as_ref()?;
            let pane = state.ui.pane_manager.panes.get(active_pane_idx)?;
            let tab = pane.active_tab();
            if tab.navigator.get_current_path() != &saved.location {
                return None;
            }
            let list_view = tab.list_view.as_ref()?;
            // The number of matches is judged in the form "note the marks from before restoring,
            // and put them back if there are 0 matches" (because the only means of counting in
            // advance from the displayed rows are `checked_paths()`/`set_checks_by_path`).
            let previous = list_view.checked_paths();
            list_view.set_checks_by_path(&saved.paths);
            if list_view.checked_paths().is_empty() {
                let previous: HashSet<PathBuf> = previous.into_iter().collect();
                list_view.set_checks_by_path(&previous);
                None
            } else {
                Some(())
            }
        })();

        if restored.is_none()
            && let Some(toast) = &mut state.ui.toast_manager
        {
            toast.show(ToastOptions::info(crate::fl!("toast-mark-restore-none")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::DirectoryListingController;
    use crate::presentation::windows::window_state::pane_test_support::{
        attach_mock_list_view, create_test_state, mk_item,
    };

    fn seed_items(state: &mut WindowState, names: &[&str]) {
        attach_mock_list_view(state);
        let items = names.iter().map(|n| mk_item(n)).collect();
        DirectoryListingController::apply_items_to_pane(state, 0, items, None, true)
            .expect("apply_items_to_pane should succeed");
    }

    fn checked_paths(state: &WindowState) -> HashSet<PathBuf> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("the list exists")
            .checked_paths()
            .into_iter()
            .collect()
    }

    fn mark_by_name(state: &WindowState, names: &[&str]) {
        let paths: HashSet<PathBuf> = names.iter().map(|n| mk_item(n).path).collect();
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("the list exists")
            .set_checks_by_path(&paths);
    }

    #[test]
    fn capture_then_restore_rechecks_the_same_paths() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
        mark_by_name(&state, &["a.txt", "b.txt", "c.txt"]);

        let _ = MarkMemoryController::capture(&mut state);
        mark_by_name(&state, &[]);
        assert!(
            checked_paths(&state).is_empty(),
            "precondition: everything cleared for the moment"
        );

        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            ["a.txt", "b.txt", "c.txt"]
                .iter()
                .map(|n| mk_item(n).path)
                .collect::<HashSet<_>>(),
        );
    }

    #[test]
    fn capture_with_no_marks_keeps_the_previous_generation() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt"]);
        mark_by_name(&state, &["a.txt"]);

        let _ = MarkMemoryController::capture(&mut state);
        mark_by_name(&state, &[]);

        // The second time, capture while still empty (the previous generation must not be
        // crushed).
        let _ = MarkMemoryController::capture(&mut state);

        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            [mk_item("a.txt").path].into_iter().collect::<HashSet<_>>(),
            "an empty capture must not overwrite the previous generation"
        );
    }

    #[test]
    fn restore_replaces_current_marks() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
        mark_by_name(&state, &["a.txt"]);

        let _ = MarkMemoryController::capture(&mut state);
        mark_by_name(&state, &["c.txt"]);

        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            [mk_item("a.txt").path].into_iter().collect::<HashSet<_>>(),
            "restoring replaces; the mark on another row from before restoring must come off"
        );
    }

    #[test]
    fn restore_in_another_location_does_nothing() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt"]);
        mark_by_name(&state, &["a.txt"]);

        let _ = MarkMemoryController::capture(&mut state);
        mark_by_name(&state, &["b.txt"]);

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from("D:\\other")));

        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            [mk_item("b.txt").path].into_iter().collect::<HashSet<_>>(),
            "nothing must change at a different location"
        );
    }

    #[test]
    fn restore_drops_paths_that_no_longer_exist() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
        mark_by_name(&state, &["a.txt", "b.txt", "c.txt"]);

        let _ = MarkMemoryController::capture(&mut state);

        // Imitate the state where b.txt is gone (it drops out of the list).
        seed_items(&mut state, &["a.txt", "c.txt"]);

        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            ["a.txt", "c.txt"]
                .iter()
                .map(|n| mk_item(n).path)
                .collect::<HashSet<_>>(),
            "only the rows that remain must be marked"
        );
    }

    #[test]
    fn restore_with_no_match_keeps_the_current_marks() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
        mark_by_name(&state, &["a.txt"]);

        let _ = MarkMemoryController::capture(&mut state);

        // a.txt is gone, and the user has marked c.txt anew.
        seed_items(&mut state, &["b.txt", "c.txt"]);
        mark_by_name(&state, &["c.txt"]);

        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            [mk_item("c.txt").path].into_iter().collect::<HashSet<_>>(),
            "a restore with 0 matches must not clear the current marks"
        );
    }

    #[test]
    fn restore_without_a_saved_generation_changes_nothing() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt"]);
        mark_by_name(&state, &["b.txt"]);

        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            [mk_item("b.txt").path].into_iter().collect::<HashSet<_>>(),
        );
    }

    /// Canceling the note of an operation that did not start (#2448: the right-drag could not be
    /// started) brings back the previous generation that was overwritten.
    #[test]
    fn revert_after_capture_restores_the_previous_generation() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
        mark_by_name(&state, &["a.txt"]);
        let _ = MarkMemoryController::capture(&mut state);

        mark_by_name(&state, &["b.txt"]);
        let undo = MarkMemoryController::capture(&mut state);
        undo.revert(&mut state);

        mark_by_name(&state, &["c.txt"]);
        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            [mk_item("a.txt").path].into_iter().collect::<HashSet<_>>(),
            "the previous generation (a.txt), not the canceled note (b.txt), must be restored"
        );
    }

    /// Canceling the first note returns the slot to empty (the current marks are not left
    /// remembered).
    #[test]
    fn revert_of_the_first_capture_leaves_no_generation() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt"]);
        mark_by_name(&state, &["a.txt"]);

        let undo = MarkMemoryController::capture(&mut state);
        undo.revert(&mut state);

        assert!(
            state.ui.mark_memory.is_none(),
            "it must return to the slot from before noting (empty)"
        );
    }

    /// Canceling a note that did not overwrite because of 0 marks does nothing — it does not erase
    /// the previous generation.
    #[test]
    fn revert_of_a_no_op_capture_keeps_the_slot() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt"]);
        mark_by_name(&state, &["a.txt"]);
        let _ = MarkMemoryController::capture(&mut state);

        mark_by_name(&state, &[]);
        let undo = MarkMemoryController::capture(&mut state);
        undo.revert(&mut state);

        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            [mk_item("a.txt").path].into_iter().collect::<HashSet<_>>(),
            "canceling a note that did not overwrite must not erase the previous generation"
        );
    }

    /// Even canceling a note carried over until the end of a drag (#2463) does not crush another
    /// note that came in meanwhile. **Fails when**: `revert` returns the slot without looking at
    /// the generation (the "last marks" noted by an operation during the drag are lost as
    /// collateral of the canceled drag).
    #[test]
    fn revert_leaves_a_later_capture_alone() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
        mark_by_name(&state, &["a.txt"]);
        let carried = MarkMemoryController::capture(&mut state);

        mark_by_name(&state, &["b.txt"]);
        let _ = MarkMemoryController::capture(&mut state);
        carried.revert(&mut state);

        mark_by_name(&state, &["c.txt"]);
        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            [mk_item("b.txt").path].into_iter().collect::<HashSet<_>>(),
            "the note that came in later (b.txt) must remain"
        );
    }
}
