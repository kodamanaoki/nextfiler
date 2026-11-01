//! Advances the preview to the next/previous "file" (#1408 M1).
//!
//! The preview pane is designed to follow the list's cursor ([`PreviewController`]), so what
//! "advance" really does is only move the list's cursor. This controller combines the three steps
//!
//! 1. decide the destination row (skipping directories and `..`)
//! 2. move only the cursor (the highlight; the check set is not touched)
//! 3. make the preview follow to the destination
//!
//! into a single verb. The cleanup of step 2 **explicitly calls**
//! [`PreviewController::update_for_selection`] because `set_selected_item` is an operation called
//! from outside the view. On a real machine too, `ILVN_COMMAND_TARGET_CHANGED` is not sent on the
//! spot; it is finally sent at the exit of the next `WM_PAINT` that `invalidate()` raises
//! (`item_list_view.rs::wnd_proc` → `notify_command_target_if_changed`). The mock view has no
//! message loop, so this route is never sent there. Calling the merge point directly makes the
//! preview follow deterministically on a real machine and in tests alike. Even if it is called
//! twice, `update_for_selection` rejects the second call by comparing `preview_shown`, so there is
//! no harm.
//!
//! **This is the first place that makes the preview follow explicitly.** The existing routes that
//! move the cursor from outside the view (`SearchController::perform_search_and_jump` /
//! `toggle_selection_and_advance`) explicitly call only
//! `RolesController::update_roles_viewport_for_active_tab` (#1116), and leave the preview side to
//! the next `WM_PAINT` — for them moving the cursor is the purpose and the preview is incidental.
//! Here **moving the preview is the purpose**, so leaving it to the same route would hide
//! "I advanced but nothing changed" from the tests.

use super::layout_state::PendingAdvance;
use super::tab::PendingAdvanceLanding;
use super::{
    DirectoryListingController, NavigationController, PreviewController, RolesController,
    WindowState,
};
use crate::application::job_manager::{ExpansionTarget, JobId};
use crate::domain::error::AppError;
use crate::domain::file_system::FileItem;
use crate::domain::virtual_path::VirtualPath;
use windows::Win32::Foundation::HWND;

/// The direction of the advance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvanceDirection {
    Next,
    Prev,
}

/// Who triggered the advance (#2015).
///
/// The advance rules are the same for both; the only difference is the **lifetime of the
/// cross-boundary wait** — a crossing triggered by the slideshow is discarded, along with the
/// enumeration it is waiting on, at the moment the slideshow is stopped
/// ([`PendingAdvance::origin`]).
///
/// [`PendingAdvance::origin`]: super::layout_state::PendingAdvance::origin
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvanceOrigin {
    /// A user operation (a command, a right click, a binding).
    User,
    /// A slideshow tick. It carries which run it belongs to (when an asynchronous completion
    /// arrives, it is checked whether that run is still running, so that a failure of a previous
    /// run does not stop the current run).
    Slideshow(super::SlideshowRunId),
}

/// Which end the cursor is placed at after crossing into a neighboring folder (#1408).
///
/// **It is not "the first/last row" but "the first/last **file**".** Placing it naively at index 0
/// puts the cursor on `..`, and the preview becomes folder information even though the user
/// advanced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvanceLanding {
    /// It advanced into the next folder (`Next`), so reading starts from that folder's first
    /// file.
    FirstFile,
    /// It went back into the previous folder (`Prev`), so reading goes back from that folder's
    /// last file.
    LastFile,
}

impl AdvanceLanding {
    /// The landing point when crossing in this direction.
    pub fn for_direction(dir: AdvanceDirection) -> Self {
        match dir {
            AdvanceDirection::Next => Self::FirstFile,
            AdvanceDirection::Prev => Self::LastFile,
        }
    }
}

pub struct PreviewAdvanceController;

impl PreviewAdvanceController {
    /// The only exit that reports that the end was reached (#2015).
    ///
    /// During a slideshow `advance` keeps being hit on every tick, so unless the fact that the
    /// advance cannot continue at the end is stopped here, the next tick runs into the same end
    /// again and toasts pile up (if each of the three exits stopped it individually, the hole
    /// where only the asynchronous cross-boundary failure (the two places in `on_siblings_ready`)
    /// forgets to stop it, so a toast keeps appearing every tick, is easy to reintroduce). When
    /// the slideshow could be stopped, only the slideshow's toast
    /// (`toast-preview-slideshow-ended`) is shown and the ordinary "reached the end" toast is not
    /// — so that there is **only one**.
    fn report_no_more(state: &mut WindowState) {
        use super::{SlideshowController, StopReason};
        use crate::presentation::components::toast_notification::ToastOptions;

        if SlideshowController::stop(state, StopReason::Ended) {
            return;
        }
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(crate::fl!(
                "toast-preview-advance-no-more"
            )));
        }
    }

    /// The body of `preview-next` / `preview-prev`.
    ///
    /// When the preview is hidden ([`PreviewController::is_active`] is false) it returns with a
    /// toast (`toast-preview-advance-unavailable`) without moving the cursor.
    ///
    /// When there is no more file row in that direction, it is the **end of the folder**. If the
    /// setting [`AppConfig::preview_advance_across_folders`] is on, it continues into the
    /// neighboring folder ([`cross_to_sibling`](Self::cross_to_sibling)); if it is off (the
    /// default), it returns via [`report_no_more`](Self::report_no_more) without moving the
    /// cursor.
    ///
    /// [`AppConfig::preview_advance_across_folders`]:
    ///     crate::domain::config::AppConfig::preview_advance_across_folders
    pub fn advance(state: &mut WindowState, dir: AdvanceDirection) {
        Self::advance_from(state, dir, AdvanceOrigin::User);
    }

    /// The body of [`advance`](Self::advance). `origin` is only noted in the cross-boundary wait
    /// ([`PendingAdvance`]) and does not change the advance rules themselves (#2015).
    pub fn advance_from(state: &mut WindowState, dir: AdvanceDirection, origin: AdvanceOrigin) {
        use crate::presentation::components::toast_notification::ToastOptions;

        if !PreviewController::is_active(state) {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-preview-advance-unavailable"
                )));
            }
            return;
        }

        let pane_index = state.ui.pane_manager.active_pane_index();
        let target = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| {
                let len = lv.get_item_count().max(0) as usize;
                let from = lv.get_focused_item_index().map(|i| i.max(0) as usize);
                let is_file = |i: usize| lv.item_at(i).is_some_and(|item| !item.file_type.is_dir());
                Self::next_file_index(len, from, dir, &is_file)
            });

        let Some(index) = target else {
            Self::cross_to_sibling(state, pane_index, dir, origin);
            return;
        };

        if let Some(lv) = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref()
        {
            lv.set_selected_item(index as i32);
            lv.ensure_visible(index as i32);
        }
        // Call this after releasing the borrow of the view (a programmatic scroll is not notified
        // to the parent, so this is the same remedy as #1116).
        RolesController::update_roles_viewport_for_active_tab(state, pane_index);
        // As in the module doc above, call the merge point explicitly. Even when two or more
        // marks remain, show the destination rather than the digest (#2430).
        PreviewController::follow_cursor(state, pane_index);
    }

    /// The end of the folder was reached. If the setting is on, continue into the neighboring
    /// folder (#1408).
    ///
    /// **Enumerating the parent folder is asynchronous** (it is thrown to the worker's lane and
    /// comes back via `AppMessage::TreeExpandComplete`). Reading it synchronously here would stall
    /// the UI thread for tens of seconds on SMB / cloud (#881). The place where the enumeration
    /// comes back is [`on_siblings_ready`](Self::on_siblings_ready).
    ///
    /// Places that cannot be crossed are rejected first:
    ///
    /// - The setting is off (the default) — this is the implementation of "stop at the end"
    ///   itself.
    /// - Search results (`search://`) and synthetic listings (pseudo roots such as `tag://`) —
    ///   the rows are not "children of the current location", so the "folder we are in now" does
    ///   not appear in the parent's listing. The concept of a neighbor does not exist.
    /// - There is no parent (directly under a drive, the root of an archive, a pseudo root
    ///   itself).
    ///
    /// When another crossing is already being waited on, it is not thrown again (so that repeated
    /// key presses do not pile up enumerations).
    fn cross_to_sibling(
        state: &mut WindowState,
        pane_index: usize,
        dir: AdvanceDirection,
        origin: AdvanceOrigin,
    ) {
        // It is read only when the end is reached (this is not a route that runs every time the
        // selection moves), so `load` is fine.
        let allowed = state
            .services
            .config_repository
            .as_ref()
            .is_some_and(|repo| repo.load().preview_advance_across_folders());

        let target = allowed
            .then(|| Self::sibling_scan_request(state, pane_index))
            .flatten();

        let Some((fs, parent, from_folder_name, visibility)) = target else {
            Self::report_no_more(state);
            return;
        };

        // Repeated key presses while waiting do not throw it again (the crossing uses the result
        // of the earlier request).
        if state.ui.layout_state.preview_advance.is_some() {
            return;
        }

        let view_id = state.ui.pane_manager.panes[pane_index].active_tab().view_id;
        let Some(job_id) = state.services.job_manager.as_ref().and_then(|jm| {
            jm.request_tree_expansion(
                fs,
                parent.to_fs_path(),
                ExpansionTarget::PreviewSibling,
                visibility,
            )
        }) else {
            return;
        };
        state.ui.layout_state.preview_advance = Some(PendingAdvance {
            job_id,
            view_id,
            dir,
            origin,
            parent,
            from_folder_name,
            generation: state.ui.layout_state.preview_generation,
        });
    }

    /// The material needed to submit a crossing. `None` for a place that cannot be crossed (the
    /// decision is gathered in one place).
    ///
    /// What it returns is (the FS that enumerates the parent, the parent's path, the name of the
    /// folder we are in now, the enumeration filter). The filter is resolved through the same
    /// single path as the list, the tree and the breadcrumbs (#835 / #1457) — if only this place
    /// read it by a different criterion, the advance would jump to a folder that is not shown in
    /// the list.
    fn sibling_scan_request(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<(
        std::sync::Arc<dyn crate::domain::FileSystem>,
        VirtualPath,
        String,
        crate::application::visibility_filter::VisibilityFilter,
    )> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let current = pane.get_current_path();
        if current.is_search() || current.is_synthetic_view() {
            return None;
        }
        let parent = current.parent()?;
        let from_folder_name = current.file_name()?;
        let fs = pane.active_tab().navigator.get_current_fs();
        let visibility = DirectoryListingController::resolve_visibility(state, &parent);
        Some((fs, parent, from_folder_name, visibility))
    }

    /// The enumeration of the parent folder came back (addressed to
    /// [`ExpansionTarget::PreviewSibling`] in `AppMessage::TreeExpandComplete`). It picks the
    /// neighboring folder and moves there.
    ///
    /// There are two conditions for acceptance. **`job_id`** must match the one being waited on
    /// (if a newer request has been issued, the old result is discarded), and **`view_id`** must
    /// match the current active tab (tabs and panes can be switched while waiting for the
    /// enumeration; without the check, a different tab the user is looking at would move on its
    /// own).
    pub fn on_siblings_ready(
        state: &mut WindowState,
        window: HWND,
        job_id: JobId,
        result: Result<Vec<FileItem>, AppError>,
    ) {
        let Some(pending) = state.ui.layout_state.preview_advance.take() else {
            return;
        };
        if pending.job_id != job_id {
            // A newer request is waiting. Put back the note that was taken out and discard the old
            // result.
            state.ui.layout_state.preview_advance = Some(pending);
            return;
        }

        let pane_index = state.ui.pane_manager.active_pane_index();
        // **If the preview has been closed, the result of the advance is no longer needed.**
        //
        // The generation (below) cannot catch this. The OFF branch of `PreviewController::toggle`
        // only clears `preview_shown` and cancels the job, and does not go through
        // `bump_generation` (the generation advances only in `submit_preview` and `invalidate`),
        // so the generation still matches after closing. Without this check, "although it was
        // closed with `F3`, only the late-arriving result of the advance moves the current
        // location to the neighboring folder" — from the user's point of view, a feature that was
        // closed rewrites the location.
        //
        // The check is placed on the **side that applies the result** so that it keeps working
        // even if the ways of closing increase. One could instead clear `preview_advance` in the
        // OFF branch of `toggle`, but then a hole for forgetting to clear it opens every time a
        // way of closing is added.
        let still_here = PreviewController::is_active(state)
            && state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .is_some_and(|pane| {
                // The tab must not have been swapped.
                if pane.active_tab().view_id != pending.view_id {
                    return false;
                }
                // **And that tab must still be in the folder that triggered the advance.**
                // `view_id` is numbered only once per tab and does not change when it navigates,
                // so without this "it moved to another place in the same tab while waiting" slips
                // through, and it jumps to the neighbor picked from the old parent's listing.
                //
                // **The parent alone is not enough.** If it moves to another folder under the same
                // parent while waiting (opening `work\other` while `work\sub` is advancing), the
                // parent still matches, and the user is pulled away from the place they just
                // opened. The origin folder's name is checked too. Both names are taken from the
                // same `current.file_name()`, so there is no variation in spelling.
                let current = pane.get_current_path();
                let same_parent = current
                    .parent()
                    .is_some_and(|now| now.to_canonical_url() == pending.parent.to_canonical_url());
                let same_folder = current.file_name().as_deref() == Some(&pending.from_folder_name);
                same_parent && same_folder
            })
            // **And what the preview is showing must not have changed.** With only the location
            // check, a user who stayed in the same folder but picked a different file would be
            // taken to the neighboring folder — the longer the wait on the FS, the more it
            // competes with the operation "stop advancing and look at something else".
            && state.ui.layout_state.preview_generation == pending.generation;
        if !still_here {
            // It moved to another tab/pane while waiting, or moved to another place in the same
            // tab. **Discard silently** — no toast either (the user is already looking at a
            // different place, and it could be read as if something happened there).
            return;
        }

        let mut items = match result {
            Ok(items) => items,
            Err(_) => {
                Self::report_no_more(state);
                return;
            }
        };
        // The order of neighbors is decided by the **display order**.
        // `TreeExpansionJob::new_for_directory` returns only the directories, sorted with
        // `name.cmp`, but that is a plain comparison that **does not look at the natural-order
        // setting (#1357)**, so for a user who sees `file2` → `file10` in the list, only the
        // neighbor order would become `file10` → `file2`.
        //
        // What is aligned here goes only as far as natural order, and **the sort saved for that
        // folder (#478) is not looked at** — the neighbor order is always by name (a spec:
        // `docs/dev/specs/operations/commands.md`).
        crate::application::item_model::sort_in_display_order(&mut items);

        let Some(sibling) = Self::pick_sibling(&items, &pending.from_folder_name, pending.dir)
        else {
            Self::report_no_more(state);
            return;
        };

        // Building the destination from a row goes through the single `child_for_listing_item`
        // (the rules of #1715 / #1774 are not copied). The base is **the parent at the time the
        // enumeration was thrown** — re-fetching it from the current location would, if it slipped
        // past the check above, splice an old neighbor onto the new parent's chain.
        let destination = pending
            .parent
            .child_for_listing_item(&sibling.path.to_string_lossy(), &sibling.name);

        // Note the enumeration job from **before** throwing. It is needed to see below whether it
        // "changed".
        let before = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|pane| pane.active_tab().in_flight_listing);

        NavigationController::navigate_to_path(state, window, pane_index, destination, None);

        // The landing point is stored **after** throwing, bound to that enumeration job (the same
        // form as `pending_selection` of #1049). If it were placed before throwing, then when the
        // navigation fails and the enumeration never starts, only the landing point would remain
        // and the tab's next enumeration would consume it.
        //
        // **Bind only when `in_flight_listing` has "changed".** When `navigate_to_path` cannot
        // resolve the destination (cloud not authenticated, connection dropped, archive key), it
        // shows an error and **just returns**, without touching `in_flight_listing`. If a
        // re-listing caused by file watching is running at that time, the value is still `Some`,
        // so read naively, the landing point would be bound to the **re-listing of the old
        // folder**, and on completion the cursor and the preview would jump to the first file
        // (moving to a place that was not asked for, at the same time as the error notification).
        let landing = AdvanceLanding::for_direction(pending.dir);
        let mut bound = false;
        if let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .map(|pane| pane.active_tab_mut())
            && let Some(job) = tab.in_flight_listing
            && Some(job) != before
        {
            tab.pending_advance_landing = Some(PendingAdvanceLanding {
                job,
                landing,
                origin: pending.origin,
            });
            bound = true;
        }
        // If the slideshow's crossing **could not move** to the neighbor (`navigate_to_path` showed
        // an error and returned), stop it here (#2015). If it continued, the next tick would head
        // for the same neighbor again and keep showing the same error at every interval. The
        // navigation side has already shown the error, so staying silent is fine.
        if !bound && let AdvanceOrigin::Slideshow(run) = pending.origin {
            super::SlideshowController::stop_run(state, run, super::StopReason::Silent);
        }
    }

    /// A pure function that picks the neighboring folder from the parent's listing (#1408).
    ///
    /// `items` is in **display order** (already through `sort_in_display_order`). `from` is the
    /// name of the folder we are in now, and it returns the **first directory** on the side of the
    /// direction from that row. Files are not candidates for a neighbor (the advance can only move
    /// to folders). `..` is not a candidate either.
    ///
    /// When the origin is not found (the folder we are in now is not in the parent's listing,
    /// i.e. it was deleted or is not visible because of permissions), it returns `None`. **It does
    /// not fall back to "from the start" there** — for the person who pressed it, it is "one
    /// folder over", not an operation that jumps to an unknown place.
    pub(crate) fn pick_sibling<'a>(
        items: &'a [FileItem],
        from: &str,
        dir: AdvanceDirection,
    ) -> Option<&'a FileItem> {
        let is_folder =
            |item: &FileItem| item.file_type == crate::domain::file_system::FileType::Directory;
        // The origin is looked up **by exact match first, and ignoring case if there is none**.
        // `from` is the spelling of the path the navigator holds, and normalization
        // (`PathResolver::normalize`) does not collapse case — if the user enters by typing
        // `C:\work\SUB` in the address bar or on the command line, it does not match the actual
        // spelling `sub` that the parent's enumeration returns, and the crossing silently has no
        // effect (the same type as #1456's "do not use the same variable for both the lookup key
        // and the actual I/O argument"). Because the exact match is checked first, the right one
        // is chosen even on an FS (cloud, SFTP) where two entries that differ only in case sit
        // side by side.
        let at = items
            .iter()
            .position(|item| is_folder(item) && item.name == from)
            .or_else(|| {
                items
                    .iter()
                    .position(|item| is_folder(item) && item.name.eq_ignore_ascii_case(from))
            })?;
        match dir {
            AdvanceDirection::Next => items[at + 1..].iter().find(|item| is_folder(item)),
            AdvanceDirection::Prev => items[..at].iter().rev().find(|item| is_folder(item)),
        }
    }

    /// A pure function that decides the destination row.
    ///
    /// `from` is the current cursor row (`None` if there is none). `is_file(i)` says whether row i
    /// is a "file that is a target of the advance" (false for directories and `..`). It scans from
    /// the next/previous row without including `from` itself, and does not wrap around (`None`
    /// when the end is reached).
    pub(crate) fn next_file_index(
        len: usize,
        from: Option<usize>,
        dir: AdvanceDirection,
        is_file: &dyn Fn(usize) -> bool,
    ) -> Option<usize> {
        match dir {
            AdvanceDirection::Next => {
                let start = from.map(|f| f + 1).unwrap_or(0);
                (start..len).find(|&i| is_file(i))
            }
            AdvanceDirection::Prev => {
                let end = from.unwrap_or(len);
                (0..end).rev().find(|&i| is_file(i))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::{FileItem, FileType};
    use crate::presentation::windows::window_state::DirectoryListingController;
    use crate::presentation::windows::window_state::pane_test_support::{
        attach_mock_list_view, create_test_state, mk_item, push_second_pane,
    };

    fn parent_dir_item() -> FileItem {
        FileItem::new(
            "..".to_string(),
            std::path::PathBuf::from("C:\\"),
            FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    fn dir_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(format!("C:\\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// Puts `items` in the list with the preview open, and places the cursor on the `target` row.
    fn state_with_items(items: Vec<FileItem>, target: &str) -> WindowState {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        state.ui.layout_state.preview_visible = true;
        DirectoryListingController::apply_items_to_pane(&mut state, 0, items, Some(target), true)
            .expect("apply_items_to_pane should succeed");
        state
    }

    fn focused_index(state: &WindowState) -> Option<i32> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()?
            .get_focused_item_index()
    }

    /// The real-entity paths of the rows that are checked (marked).
    ///
    /// **`get_selected_item_indices()` is not used.** On the real view it returns the highlight
    /// selection (`ports.rs` delegates to `selected_indices()`), and on `MockListView` it returns
    /// the check set — the meaning differs between the mock and the real thing, so it is no tool
    /// for looking at checks.
    fn checked_paths(state: &WindowState) -> Vec<std::path::PathBuf> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("the list exists")
            .checked_paths()
    }

    /// The advance skips folder rows and proceeds to the next file.
    ///
    /// **A miss on `..` is not visible here.** `..` is always at the head of the display order,
    /// and the Next scan starts after the cursor, so it is never evaluated. `..` is stepped on only
    /// when Prev goes back to the head, so that is covered by
    /// [`advancing_backwards_stops_at_the_first_file`](self::advancing_backwards_stops_at_the_first_file)
    /// (it was confirmed that, with a wrong implementation using `FileItem::is_dir` put in, only
    /// that one fails).
    #[test]
    fn advancing_skips_folders_and_the_parent_entry() {
        let mut state = state_with_items(
            vec![
                parent_dir_item(),     // 0: ..
                dir_item("folder-a"),  // 1: folder
                mk_item("first.txt"),  // 2: file
                dir_item("folder-b"),  // 3: folder
                mk_item("second.txt"), // 4: file
            ],
            "first.txt",
        );
        assert_eq!(
            focused_index(&state),
            Some(2),
            "premise: the cursor is on first.txt"
        );

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        assert_eq!(
            focused_index(&state),
            Some(4),
            "it should skip the folder and advance to the next file row"
        );
    }

    #[test]
    fn advancing_at_the_last_file_reports_the_boundary() {
        let mut state = state_with_items(
            vec![
                mk_item("first.txt"),
                dir_item("folder-a"),
                mk_item("second.txt"),
            ],
            "second.txt",
        );
        assert_eq!(focused_index(&state), Some(2));

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        assert_eq!(
            focused_index(&state),
            Some(2),
            "the cursor should not move even on a further Next from the last file"
        );
    }

    /// It does not go before the first file. **The only test that actually checks whether `..` is
    /// skipped.**
    ///
    /// Put `..` at the head of the order, then a folder after it, and Prev from the first file.
    /// An implementation that uses `FileItem::is_dir` for the decision (it compares only with
    /// `FileType::Directory` and returns false for `ParentDir`) would read `..` as a "file" and
    /// the cursor would jump to index 0. A test in the Next direction does not catch this mistake
    /// (`..` exists only at the head, and it is not stepped on unless the scan goes backwards).
    #[test]
    fn advancing_backwards_stops_at_the_first_file() {
        let mut state = state_with_items(
            vec![
                parent_dir_item(),     // 0: ..
                dir_item("folder-a"),  // 1: folder
                mk_item("first.txt"),  // 2: the first file
                mk_item("second.txt"), // 3
            ],
            "first.txt",
        );
        assert_eq!(
            focused_index(&state),
            Some(2),
            "premise: the cursor is on the first file"
        );

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Prev);

        assert_eq!(
            focused_index(&state),
            Some(2),
            "neither `..` nor the folder is a file, so the cursor should not move"
        );
    }

    /// The advance moves **only the cursor (the highlight)**, and the checks (marks) remain.
    ///
    /// What it looks at is `checked_paths()`. `get_selected_item_indices()` **returns the
    /// highlight on the real view** (`ports.rs` delegates to `selected_indices()`), whereas
    /// `MockListView` returns the check set — so a test that reads it as "checks" would make a
    /// claim that holds only on the mock. `checked_paths()` points at the check set on both.
    #[test]
    fn advancing_moves_the_highlight_without_touching_the_checks() {
        let mut state = state_with_items(
            vec![
                mk_item("first.txt"),
                mk_item("second.txt"),
                mk_item("third.txt"),
            ],
            "first.txt",
        );
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.toggle_selection(1);
            lv.toggle_selection(2);
        }
        let before = checked_paths(&state);
        assert_eq!(before.len(), 2, "premise: 2 items are checked: {before:?}");

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        assert_eq!(focused_index(&state), Some(1), "the cursor moves");
        assert_eq!(
            checked_paths(&state),
            before,
            "the check set should not change even after advancing"
        );
    }

    /// After advancing, `preview_shown` points at the destination file.
    ///
    /// **It fails if the explicit call to `update_for_selection` is removed** (the mock view has
    /// no message loop that raises `WM_PAINT`, so a notification route that rides on it is never
    /// sent).
    #[test]
    fn advancing_updates_the_preview_without_waiting_for_a_paint() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        let shown = state
            .ui
            .layout_state
            .preview_shown
            .as_ref()
            .expect("the target should be decided while the preview is shown");
        assert!(
            matches!(shown, crate::presentation::windows::window_state::layout_state::PreviewShown::File { name, .. } if name == "second.txt"),
            "it should show the destination (second.txt): {shown:?}"
        );
    }

    /// Even with two or more marks left, advancing shows the destination file (#2430). When there
    /// are marks the preview shows a digest, but the advance leaves the marks, so if it stayed on
    /// the digest it would be "I advanced but nothing changed" (the slideshow too would advance to
    /// the end without anything being visible).
    ///
    /// It also checks that the destination is kept under a notification that arrives late after
    /// the advance (on a real machine `ILVN_COMMAND_TARGET_CHANGED` is sent at the exit of the
    /// next `WM_PAINT` and calls the ordinary `update_for_selection`), and that it returns to the
    /// digest once the cursor moves to another row.
    #[test]
    fn advancing_with_marks_left_shows_the_destination_instead_of_the_digest() {
        use crate::presentation::windows::window_state::layout_state::PreviewShown;
        let mut state = state_with_items(
            vec![mk_item("a.txt"), mk_item("b.txt"), mk_item("c.txt")],
            "a.txt",
        );
        let shown = |state: &WindowState| {
            state
                .ui
                .layout_state
                .preview_shown
                .clone()
                .expect("the target should be decided while the preview is shown")
        };
        {
            let lv = state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_ref()
                .expect("the list exists");
            lv.toggle_selection(0);
            lv.toggle_selection(1);
        }
        PreviewController::update_for_selection(&mut state, 0);
        assert!(
            matches!(shown(&state), PreviewShown::Multi { count: 2, .. }),
            "premise: two marks give the digest"
        );

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);
        assert!(
            matches!(shown(&state), PreviewShown::File { ref name, .. } if name == "b.txt"),
            "it should show the destination (b.txt) even with the marks left: {:?}",
            shown(&state)
        );

        // A selection notification that arrives late must not return it to the digest.
        PreviewController::update_for_selection(&mut state, 0);
        assert!(
            matches!(shown(&state), PreviewShown::File { ref name, .. } if name == "b.txt"),
            "the destination should be kept even under a notification after the advance: {:?}",
            shown(&state)
        );

        // Moving the cursor to another row returns to the mark-based digest.
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("the list exists")
            .set_selected_item(2);
        PreviewController::update_for_selection(&mut state, 0);
        assert!(
            matches!(shown(&state), PreviewShown::Multi { count: 2, .. }),
            "it should return to the digest once the cursor leaves the landing row: {:?}",
            shown(&state)
        );
    }

    /// The exception for the advance's landing applies only to **the view that advanced** (#2430
    /// PR review). With the same folder open on the left and right, two marks on the right and the
    /// cursor on `b.txt`, after landing the left's advance on `b.txt` and then looking at the
    /// right, the right should still show the digest because it did not advance. If the mark were
    /// checked by path alone, the digest would disappear on the right too and become a single
    /// preview.
    #[test]
    fn the_advance_exception_does_not_leak_into_another_pane_on_the_same_folder() {
        use crate::presentation::windows::window_state::layout_state::PreviewShown;
        let items = || vec![mk_item("a.txt"), mk_item("b.txt"), mk_item("c.txt")];
        let mut state = state_with_items(items(), "a.txt");
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1].active_tab_mut().list_view =
            Some(Box::new(crate::tests::mocks::MockListView::new()));
        DirectoryListingController::apply_items_to_pane(
            &mut state,
            1,
            items(),
            Some("b.txt"),
            true,
        )
        .expect("apply_items_to_pane should succeed");
        {
            let right = state.ui.pane_manager.panes[1]
                .active_tab()
                .list_view
                .as_ref()
                .expect("the list exists");
            right.toggle_selection(0);
            right.toggle_selection(2);
            right.set_selected_item(1);
        }

        // Advance on the left (pane 0) and land on b.txt.
        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);
        assert_eq!(
            focused_index(&state),
            Some(1),
            "premise: the left lands on b.txt"
        );

        // Following when the focus moves to the right (pane 1, whose cursor is also on b.txt).
        PreviewController::update_for_selection(&mut state, 1);
        let shown = state
            .ui
            .layout_state
            .preview_shown
            .clone()
            .expect("the target should be decided while the preview is shown");
        assert!(
            matches!(shown, PreviewShown::Multi { count: 2, .. }),
            "the right pane, which did not advance, should stay on the mark-based digest: {shown:?}"
        );
    }

    #[test]
    fn advancing_while_the_preview_is_hidden_does_nothing() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        state.ui.layout_state.preview_visible = false;

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        assert_eq!(
            focused_index(&state),
            Some(0),
            "the cursor should not move while the preview is hidden"
        );
    }

    // ─── `next_file_index` (pure function) ────────────────────────────────

    #[test]
    fn next_file_index_from_none_finds_the_first_file_forward() {
        let is_file = |i: usize| i != 0; // only index 0 is directory-like
        assert_eq!(
            PreviewAdvanceController::next_file_index(3, None, AdvanceDirection::Next, &is_file),
            Some(1)
        );
    }

    #[test]
    fn next_file_index_from_none_finds_the_last_file_backward() {
        let is_file = |i: usize| i != 2; // only index 2 is directory-like
        assert_eq!(
            PreviewAdvanceController::next_file_index(3, None, AdvanceDirection::Prev, &is_file),
            Some(1)
        );
    }

    #[test]
    fn next_file_index_does_not_wrap_around() {
        let is_file = |_: usize| true;
        assert_eq!(
            PreviewAdvanceController::next_file_index(3, Some(2), AdvanceDirection::Next, &is_file),
            None
        );
        assert_eq!(
            PreviewAdvanceController::next_file_index(3, Some(0), AdvanceDirection::Prev, &is_file),
            None
        );
    }

    // ─── Continuing into the neighboring folder (#1408 crossing) ───────────

    /// The parent folder's listing (display order). `..` and a file row are mixed in to check that
    /// neither becomes a candidate for a neighbor.
    fn parent_listing() -> Vec<FileItem> {
        vec![
            parent_dir_item(),
            dir_item("aaa"),
            dir_item("bbb"),
            mk_item("readme.txt"),
            dir_item("ccc"),
        ]
    }

    #[test]
    fn picking_a_sibling_takes_the_next_folder_after_the_one_we_came_from() {
        let items = parent_listing();
        let picked = PreviewAdvanceController::pick_sibling(&items, "bbb", AdvanceDirection::Next);
        assert_eq!(
            picked.map(|item| item.name.as_str()),
            Some("ccc"),
            "a file row in between should not be a candidate for a neighbor"
        );
    }

    #[test]
    fn picking_a_sibling_backwards_takes_the_previous_folder() {
        let items = parent_listing();
        let picked = PreviewAdvanceController::pick_sibling(&items, "bbb", AdvanceDirection::Prev);
        assert_eq!(
            picked.map(|item| item.name.as_str()),
            Some("aaa"),
            "`..` should not be picked as a neighboring folder"
        );
    }

    #[test]
    fn picking_a_sibling_at_the_end_of_the_parent_returns_none() {
        let items = parent_listing();
        assert!(
            PreviewAdvanceController::pick_sibling(&items, "ccc", AdvanceDirection::Next).is_none(),
            "it does not go past the last folder"
        );
        assert!(
            PreviewAdvanceController::pick_sibling(&items, "aaa", AdvanceDirection::Prev).is_none(),
            "it does not go back before the first folder"
        );
    }

    /// `None` when the origin is not in the parent's listing (deleted, or not visible because of
    /// permissions).
    ///
    /// **It does not fall back to "from the start if not found".** For the person who pressed it,
    /// it is "one folder over", not an operation that jumps to an unknown place.
    #[test]
    fn picking_a_sibling_without_the_starting_folder_returns_none() {
        let items = parent_listing();
        assert!(
            PreviewAdvanceController::pick_sibling(&items, "gone", AdvanceDirection::Next)
                .is_none()
        );
    }

    /// Crossing is off by default. Even when the end is reached, it does not throw the parent's
    /// enumeration.
    ///
    /// An implementation that throws before reading the setting (or one that reads the default as
    /// on) would set a note in `preview_advance` and fail.
    #[test]
    fn crossing_is_off_by_default_so_the_boundary_does_not_scan_the_parent() {
        let mut state = state_with_items(vec![mk_item("only.txt")], "only.txt");

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        assert!(
            state.ui.layout_state.preview_advance.is_none(),
            "it should not enumerate the parent folder by default"
        );
    }

    /// With the setting on, it enumerates the parent at the end and **does not throw again while
    /// waiting**.
    ///
    /// If the re-entry gate is removed, enumerations pile up by as many as the repeated advances
    /// (on a NAS this is a route where one takes several seconds, so as many round trips remain as
    /// the number of presses).
    #[test]
    fn crossing_scans_the_parent_once_while_it_is_waiting() {
        use crate::domain::config::{AppConfig, PreviewConfig};
        use crate::presentation::windows::window_state::pane_test_support::FixedConfigStore;

        let (mut state, _requested) = state_in_subfolder();
        state.services.config_repository = Some(std::sync::Arc::new(FixedConfigStore(AppConfig {
            preview: Some(PreviewConfig {
                advance_across_folders: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        })));
        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![mk_item("only.txt")],
            Some("only.txt"),
            true,
        )
        .expect("apply_items_to_pane should succeed");

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);
        let first = state
            .ui
            .layout_state
            .preview_advance
            .as_ref()
            .map(|pending| pending.job_id);
        assert!(
            first.is_some(),
            "it should throw the parent folder's enumeration at the end"
        );

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);
        let second = state
            .ui
            .layout_state
            .preview_advance
            .as_ref()
            .map(|pending| pending.job_id);
        assert_eq!(second, first, "it should not throw again while waiting");
    }

    /// The state with `C:\work\sub` open. It has a parent (`C:\work`), so it is a target for
    /// crossing.
    ///
    /// **Always set up a `JobManager` that runs the enumeration job** (the second return value is
    /// the receiver of the submitted paths). Without it, `navigate_to_path` returns before
    /// submitting the job and `in_flight_listing` is not set, so **the landing point can never be
    /// stored** — that is, a test that checks "whether a result that should be discarded was
    /// discarded" goes green not because it was discarded but **because nothing happens at all**
    /// (that is actually what happened, and all four mutations that remove the check slipped
    /// through).
    fn state_in_subfolder() -> (WindowState, std::sync::mpsc::Receiver<VirtualPath>) {
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state_with_fs,
        };
        use crate::tests::mocks::MockFileSystem;

        let fs = std::sync::Arc::new(MockFileSystem::new(vec![
            "C:\\",
            "C:\\work",
            "C:\\work\\sub",
            "C:\\work\\other",
        ]));
        let mut state = create_test_state_with_fs(fs);
        attach_mock_list_view(&mut state);
        state.ui.layout_state.preview_visible = true;
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_path(VirtualPath::from_physical(std::path::PathBuf::from(
                "C:\\work\\sub",
            )))
            .expect("the origin folder should open");
        let requested = attach_listing_job_manager(&mut state);
        (state, requested)
    }

    /// A folder passed as a row of the parent's listing. **The path is made relative.**
    ///
    /// With an absolute path, `child_for_listing_item` exits at the leading "an absolute path is
    /// used as it is" branch and **does not look at the base at all** — an implementation that
    /// mixes up the base ends at the same destination, so a test that matches the destination
    /// would guard nothing. With a relative path it falls to `join(display_name)` and the base
    /// takes effect (the same position where `id_based_child` takes effect on ID-based clouds).
    fn sibling_row(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(name),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn waiting_for_siblings(state: &mut WindowState, job_id: JobId) {
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let generation = state.ui.layout_state.preview_generation;
        state.ui.layout_state.preview_advance = Some(PendingAdvance {
            job_id,
            view_id,
            dir: AdvanceDirection::Next,
            origin: AdvanceOrigin::User,
            parent: VirtualPath::from_physical(std::path::PathBuf::from("C:\\work")),
            from_folder_name: "sub".to_string(),
            generation,
        });
    }

    /// When the navigation to the neighbor in the slideshow's crossing **did not start**, the run
    /// stops.
    ///
    /// In a `state` without a `JobManager`, `navigate_to_path` returns before submitting the job,
    /// so `in_flight_listing` does not change — this makes the "could not move" shape. **It fails
    /// if the `!bound` branch at the end of `on_siblings_ready` is removed** — the next tick would
    /// head for the same neighbor again and keep showing the same error at every interval (PR#2077
    /// review P2). For a user's crossing (`User`) there is nothing to stop.
    #[test]
    fn a_crossing_that_cannot_navigate_ends_the_slideshow() {
        use crate::presentation::windows::window_state::SlideshowRun;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockFileSystem;

        let fs = std::sync::Arc::new(MockFileSystem::new(vec![
            "C:\\",
            "C:\\work",
            "C:\\work\\sub",
            "C:\\work\\tail",
        ]));
        let mut state = create_test_state_with_fs(fs);
        attach_mock_list_view(&mut state);
        state.ui.layout_state.preview_visible = true;
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_path(VirtualPath::from_physical(std::path::PathBuf::from(
                "C:\\work\\sub",
            )))
            .expect("the origin folder should open");
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let run = crate::presentation::windows::window_state::SlideshowRunId(1);
        state.ui.layout_state.slideshow = Some(SlideshowRun {
            id: run,
            view_id,
            interval_ms: 1000,
        });
        let job_id = JobId::from_raw(8);
        waiting_for_siblings(&mut state, job_id);
        state
            .ui
            .layout_state
            .preview_advance
            .as_mut()
            .expect("the wait was put in place")
            .origin = AdvanceOrigin::Slideshow(run);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "premise: the enumeration job is not submitted (there is no JobManager)"
        );

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            job_id,
            Ok(vec![sibling_row("sub"), sibling_row("tail")]),
        );

        assert!(
            state.ui.layout_state.slideshow.is_none(),
            "a slideshow that could not move to the neighbor should stop"
        );
        assert!(
            landing(&state).is_none(),
            "the landing point should not have been stored"
        );
    }

    fn landing(state: &WindowState) -> Option<AdvanceLanding> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .pending_advance_landing
            .map(|pending| pending.landing)
    }

    /// Once the neighbor is decided, it **navigates to that neighbor and binds the landing point
    /// to that enumeration job**.
    ///
    /// It checks two things. The **destination** (built from the noted parent as the base; an
    /// implementation that re-fetches the parent from the current location would, if it slipped
    /// past the check above, splice an old neighbor onto the new parent's chain), and **that the
    /// landing point is bound to the job** (if it were not bound, it would be left behind when the
    /// navigation fails, and the tab's next enumeration would consume it).
    #[test]
    fn crossing_navigates_to_the_sibling_and_binds_the_landing_to_that_listing() {
        let (mut state, requested) = state_in_subfolder();
        let job_id = JobId::from_raw(7);
        waiting_for_siblings(&mut state, job_id);

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            job_id,
            Ok(vec![sibling_row("sub"), sibling_row("tail")]),
        );

        let went_to = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the enumeration of the neighboring folder should be submitted");
        assert_eq!(
            went_to.to_canonical_url(),
            VirtualPath::from_physical(std::path::PathBuf::from("C:\\work\\tail"))
                .to_canonical_url(),
            "the neighbor should be built from the noted parent (C:\\work) as the base"
        );
        assert_eq!(
            landing(&state),
            Some(AdvanceLanding::FirstFile),
            "it should store that it lands on the first file of the next folder"
        );
        let bound = state.ui.pane_manager.panes[0]
            .active_tab()
            .pending_advance_landing
            .map(|pending| pending.job);
        assert_eq!(
            bound,
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing,
            "the landing point should be bound to the enumeration job just thrown"
        );
    }

    /// A result for which the tab **moved to another place in the same tab** while waiting is
    /// discarded.
    ///
    /// `view_id` is numbered only once per tab and does not change when it navigates, so the tab
    /// check alone lets it through. If let through, the tab would jump to the neighbor picked from
    /// the old parent's listing.
    #[test]
    fn a_sibling_scan_for_a_folder_we_have_left_is_dropped() {
        let (mut state, _requested) = state_in_subfolder();
        let job_id = JobId::from_raw(7);
        waiting_for_siblings(&mut state, job_id);
        // It moved to another place while waiting (a place whose parent is `C:\`).
        let _ = state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_path(VirtualPath::from_physical(std::path::PathBuf::from(
                "C:\\work",
            )));

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            job_id,
            Ok(vec![dir_item("sub"), dir_item("tail")]),
        );

        assert_eq!(
            landing(&state),
            None,
            "it should not move based on a result for a place we have left"
        );
    }

    /// An old result that arrives while a newer request is waiting is discarded, and **the note is
    /// kept**.
    ///
    /// If the note were discarded with it, the new result that arrives later would be regarded as
    /// "not waiting" and ignored, and the crossing would never happen again.
    #[test]
    fn a_stale_sibling_scan_is_dropped_without_losing_the_pending_one() {
        let (mut state, _requested) = state_in_subfolder();
        waiting_for_siblings(&mut state, JobId::from_raw(7));

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            JobId::from_raw(8),
            Ok(vec![dir_item("sub"), dir_item("tail")]),
        );

        assert!(
            state.ui.layout_state.preview_advance.is_some(),
            "the request being waited on should not be discarded"
        );
        assert_eq!(landing(&state), None, "it should not move on an old result");
    }

    /// If **the preview was closed** while waiting, it does not move based on that result.
    ///
    /// This is a hole that the generation check cannot catch. The OFF branch of
    /// `PreviewController::toggle` does not go through `bump_generation`, so the generation still
    /// matches after closing — "although it was closed with `F3`, only the late-arriving result of
    /// the advance moves the current location to the neighboring folder" happens.
    #[test]
    fn a_sibling_scan_is_dropped_when_the_preview_was_closed() {
        let (mut state, _requested) = state_in_subfolder();
        let job_id = JobId::from_raw(7);
        waiting_for_siblings(&mut state, job_id);
        // It was closed with `F3` while waiting (the generation does not advance).
        let before = state.ui.layout_state.preview_generation;
        state.ui.layout_state.preview_visible = false;
        assert_eq!(
            state.ui.layout_state.preview_generation, before,
            "premise: the generation does not advance on closing (if it did, the generation check \
             alone would suffice)"
        );

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            job_id,
            Ok(vec![sibling_row("sub"), sibling_row("tail")]),
        );

        assert_eq!(
            landing(&state),
            None,
            "it should not rewrite the current location after closing"
        );
    }

    /// If it moved to **another folder under the same parent** while waiting, it does not move
    /// based on that result.
    ///
    /// With an implementation that checks only the parent, a user who opened `work\other` while
    /// waiting for the advance of `work\sub` is pulled away from the place just opened to the
    /// neighbor of `sub` (the parent is `work` in both, so it passes). It is discarded only when
    /// the origin folder's name is checked as well.
    #[test]
    fn a_sibling_scan_for_a_folder_we_left_for_its_sibling_is_dropped() {
        let (mut state, _requested) = state_in_subfolder();
        let job_id = JobId::from_raw(7);
        waiting_for_siblings(&mut state, job_id);
        // While waiting, another folder under the same parent was opened.
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_path(VirtualPath::from_physical(std::path::PathBuf::from(
                "C:\\work\\other",
            )))
            .expect("it should be able to move to the neighboring folder");
        // **State the premise explicitly.** If this stays `sub`, a mutation that drops the origin
        // name from the check still passes green (that actually happened once).
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .get_current_path()
                .file_name()
                .as_deref(),
            Some("other"),
            "premise: it has moved to another folder"
        );

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            job_id,
            Ok(vec![sibling_row("sub"), sibling_row("tail")]),
        );

        assert_eq!(
            landing(&state),
            None,
            "it should not pull away from the neighboring folder just opened"
        );
    }

    /// When the navigation did not start an enumeration, **the landing point is not bound**.
    ///
    /// When `navigate_to_path` cannot resolve the destination, it just shows an error and returns
    /// without touching `in_flight_listing`. If a re-listing caused by file watching is running
    /// there, an implementation that reads it naively binds the landing point to **that old
    /// folder's enumeration**, and on completion the cursor jumps to the first file.
    ///
    /// "The enumeration does not start even though it was thrown" is made by removing the
    /// `JobManager` (`state_in_subfolder` sets it up by default, so it is explicitly dropped only
    /// here).
    #[test]
    fn a_landing_is_not_bound_to_a_listing_that_was_already_running() {
        let (mut state, _requested) = state_in_subfolder();
        state.services.job_manager = None;
        let job_id = JobId::from_raw(7);
        waiting_for_siblings(&mut state, job_id);
        // A re-listing unrelated to the advance is in progress.
        let unrelated = JobId::from_raw(42);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(unrelated);

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            job_id,
            Ok(vec![sibling_row("sub"), sibling_row("tail")]),
        );

        assert_eq!(
            landing(&state),
            None,
            "the landing point should not be bound to an enumeration it did not start"
        );
    }

    /// If **a different file in the same folder was selected** while waiting, it does not move
    /// based on that result.
    ///
    /// With an implementation that only checks the location, neither the tab nor the folder has
    /// changed, so it passes, and a user who stopped advancing to look at something else is taken
    /// to the neighboring folder. The preview's generation advances "only when what is shown
    /// changes", so adding it to the check detects this.
    #[test]
    fn a_sibling_scan_is_dropped_when_the_preview_moved_to_another_file() {
        let (mut state, _requested) = state_in_subfolder();
        let job_id = JobId::from_raw(7);
        waiting_for_siblings(&mut state, job_id);
        // A different file was selected while waiting = the preview was replaced.
        state.ui.layout_state.preview_generation = crate::application::preview::PreviewTarget(
            state.ui.layout_state.preview_generation.0 + 1,
        );

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            job_id,
            Ok(vec![sibling_row("sub"), sibling_row("tail")]),
        );

        assert_eq!(
            landing(&state),
            None,
            "a user who stopped advancing and picked something else should not be taken along"
        );
    }

    /// If it moved to another tab/pane while waiting for the enumeration, it does not move based
    /// on that result.
    ///
    /// Without checking `view_id`, a different place the user is looking at now would move on its
    /// own.
    #[test]
    fn a_sibling_scan_that_belongs_to_another_tab_is_dropped() {
        use crate::application::roles_updater::ViewId;

        let (mut state, _requested) = state_in_subfolder();
        let job_id = JobId::from_raw(7);
        waiting_for_siblings(&mut state, job_id);
        // The tab was swapped while waiting (another view came to the front).
        if let Some(pending) = state.ui.layout_state.preview_advance.as_mut() {
            pending.view_id = ViewId(u64::MAX);
        }

        PreviewAdvanceController::on_siblings_ready(
            &mut state,
            HWND::default(),
            job_id,
            Ok(vec![dir_item("sub"), dir_item("tail")]),
        );

        assert_eq!(landing(&state), None, "it should not move another tab");
    }
}
