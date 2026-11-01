//! Subfolder completion for path editing (the address bar's `Edit` mode; #1377).
//!
//! Asynchronously lists the **parent** of the trailing segment being typed, matches the child
//! folder names against it, and feeds them to the COMBOBOX dropdown as candidates. The rules (how
//! the input is split, which parents may be completed, the ordering) belong to [`path_completion`];
//! this file only owns the state, the I/O and putting items in and out of the COMBOBOX.
//!
//! - There is a single entry point, `CBN_EDITCHANGE`
//!   ([`on_edit_query_changed`](OmnibarController::on_edit_query_changed)). Programmatic rewrites
//!   (cycling through history and bookmarks, restoring on `Esc`) are rejected by
//!   `edit_changed_by_user`.
//! - The listing piggybacks on the same job lane and notification route as the breadcrumb flyout
//!   (#825); only the destination is told apart, by [`ExpansionTarget::PathCompletion`]. The UI
//!   thread never waits for I/O.
//! - Only while candidates are shown do `↑` / `↓` (select a candidate), `Tab` (accept and go down
//!   to the next level) and `Esc` (close the candidates) change meaning. When they are closed the
//!   keys behave as before (cycling through history and bookmarks, focus traversal).
//! - Leaving `Edit` mode makes [`set_mode`](OmnibarController::set_mode) call
//!   [`cancel_path_completion`](OmnibarController::cancel_path_completion) to tear it down.
//! - For input with no separator (empty, `s`, `sftp:`), remote schemes that can be typed by hand
//!   are listed with descriptions instead of child folders (#1493; the rules are in
//!   [`scheme_completion`]). They are only narrowed synchronously from a table, with no listing.
//!   The candidate container, the key meanings and the cleanup are shared with subfolder
//!   completion.
//!
//! [`path_completion`]: crate::presentation::components::path_completion
//! [`scheme_completion`]: crate::presentation::components::scheme_completion

use super::ui_components::{CompletionRow, PathCompletionState, PathListing};
use super::{DirectoryListingController, OmnibarController, WindowState};
use crate::application::job_manager::{ExpansionTarget, JobId};
use crate::domain::FileItem;
use crate::domain::error::AppError;
use crate::presentation::components::omnibar::OmnibarMode;
use crate::presentation::components::path_completion::{
    CANDIDATE_LIMIT, accept_text, candidate_text, folder_names, parent_location, rank,
    resolve_parent, split_input,
};
use crate::presentation::components::scheme_completion::{self, scheme_candidates};

/// Submits a listing of the child folders of the parent spelled `parent_text`. Returns `None` for a
/// parent that is not completed or cannot be resolved.
///
/// Shared by the address bar (#1377) and the move-to / destination dialogs (#2317). Only the
/// completion destination `target` differs; which parent is completed, how the FS is resolved and
/// how hidden folders are treated must be the same whichever input field is used.
///
/// The exception is folder aliases (#1461): only when `location_aliases` is true is the parent of
/// an alias (`/proj\`, `~\`) listed at the place it expands to. Pass true only for an **entry
/// point that also expands aliases on commit** (the address bar, the move-to dialog and the
/// destination dialog, #2706) — if completion alone expanded them at an entry point that does not
/// expand on commit, the place the candidates show and the place the commit opens would differ.
pub(super) fn request_completion_listing(
    state: &mut WindowState,
    parent_text: &str,
    target: ExpansionTarget,
    location_aliases: bool,
) -> Option<JobId> {
    let location = if location_aliases {
        let sources = crate::presentation::location_alias_sources::AppAliasSources::new(
            state.services.registered_folder_manager.get(),
        );
        resolve_parent(parent_text, &sources)?
    } else {
        parent_location(parent_text)?
    };
    // As with the flyout, FS resolution is left to the active pane's `Navigator`. A failure (a
    // cloud service that is not signed in, a connection destination that is not connected) quietly
    // produces no completion — we cannot show a sign-in prompt or an error on every keystroke.
    let active_idx = state.ui.pane_manager.active_pane_index();
    let fs = state.ui.pane_manager.panes[active_idx]
        .active_tab_mut()
        .navigator
        .resolve_fs(&location)
        .ok()?;
    // Hidden folders are handled with the same resolution as the list, the tree and the flyout
    // (#835 / #1457).
    let visibility = DirectoryListingController::resolve_visibility(state, &location);
    state.services.job_manager.as_ref()?.request_tree_expansion(
        fs,
        location.to_fs_path(),
        target,
        visibility,
    )
}

impl OmnibarController {
    /// When the input changes during path editing (`CBN_EDITCHANGE`).
    pub fn on_edit_query_changed(state: &mut WindowState) {
        if state.ui.ui_components.omnibar_mode != OmnibarMode::Edit {
            return;
        }
        let Some(text) = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .filter(|ab| ab.edit_changed_by_user())
            .map(|ab| ab.get_path())
        else {
            return;
        };
        Self::update_path_completion(state, &text);
    }

    /// Re-presents the candidates to match the input `text`. Re-submits the listing only when the
    /// parent changed.
    ///
    /// The partly typed scheme (#1493) is checked first, because `split_input` splits `sftp:/` at
    /// the `/` and would treat it as the parent of child folders (a parent that is not completed,
    /// so nothing would be shown).
    fn update_path_completion(state: &mut WindowState, text: &str) {
        if Self::show_scheme_candidates(state, text) {
            return;
        }
        let Some((parent_text, partial)) = split_input(text) else {
            Self::cancel_path_completion(state);
            return;
        };
        if let Some(completion) = state.ui.ui_components.path_completion.as_ref()
            && !matches!(completion.listing, PathListing::Schemes)
            && completion.parent_text == parent_text
        {
            // A keystroke under the same parent. If the listing is already fetched, just narrow it
            // again; if it is still being fetched, narrow it with the current input on arrival.
            if matches!(completion.listing, PathListing::Ready(_)) {
                Self::show_path_candidates(state, partial);
            }
            return;
        }
        Self::cancel_path_completion(state);
        let Some(job_id) =
            request_completion_listing(state, parent_text, ExpansionTarget::PathCompletion, true)
        else {
            return;
        };
        state.ui.ui_components.path_completion = Some(PathCompletionState {
            parent_text: parent_text.to_string(),
            listing: PathListing::Pending(job_id),
            shown: Vec::new(),
        });
    }

    /// When the listing of the parent has finished (the completion notification addressed to
    /// `ExpansionTarget::PathCompletion`).
    ///
    /// Shows the candidates after checking that this is the request we submitted (`job_id`), that
    /// path editing is still going on and that the parent of the current input is spelled the same.
    /// Whatever was typed while the listing was being fetched is narrowed with the input as of
    /// arrival.
    pub fn on_path_completion_ready(
        state: &mut WindowState,
        job_id: JobId,
        result: Result<Vec<FileItem>, AppError>,
    ) {
        let Some(completion) = state.ui.ui_components.path_completion.as_mut() else {
            return;
        };
        if !matches!(completion.listing, PathListing::Pending(id) if id == job_id) {
            return;
        }
        if state.ui.ui_components.omnibar_mode != OmnibarMode::Edit {
            Self::cancel_path_completion(state);
            return;
        }
        completion.listing = PathListing::Ready(folder_names(result));
        let parent_text = completion.parent_text.clone();
        let text = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        match split_input(&text) {
            Some((parent, partial)) if parent == parent_text => {
                Self::show_path_candidates(state, partial);
            }
            _ => Self::cancel_path_completion(state),
        }
    }

    /// Narrows the fetched children with `partial` and lines them up in the dropdown. Closes the
    /// candidates when there are none.
    fn show_path_candidates(state: &mut WindowState, partial: &str) {
        let Some(completion) = state.ui.ui_components.path_completion.as_ref() else {
            return;
        };
        let PathListing::Ready(names) = &completion.listing else {
            return;
        };
        let parent_text = &completion.parent_text;
        let rows = rank(names, partial, CANDIDATE_LIMIT)
            .iter()
            .map(|name| CompletionRow {
                row: candidate_text(parent_text, name),
                accept: accept_text(parent_text, name),
            })
            .collect();
        Self::present_rows(state, rows);
    }

    /// If the input is a partly typed scheme, lines up the matching schemes with descriptions and
    /// returns `true` (#1493). For input that is not one, does nothing and returns `false` (the
    /// caller goes on to subfolder completion).
    fn show_scheme_candidates(state: &mut WindowState, text: &str) -> bool {
        let schemes = scheme_candidates(text);
        if schemes.is_empty() {
            return false;
        }
        let already = state
            .ui
            .ui_components
            .path_completion
            .as_ref()
            .is_some_and(|c| matches!(c.listing, PathListing::Schemes));
        if !already {
            // If a subfolder listing is being fetched, cancel it before swapping.
            Self::cancel_path_completion(state);
            state.ui.ui_components.path_completion = Some(PathCompletionState {
                parent_text: String::new(),
                listing: PathListing::Schemes,
                shown: Vec::new(),
            });
        }
        let rows = schemes
            .into_iter()
            .map(|scheme| CompletionRow {
                row: scheme_completion::row_label(scheme),
                accept: scheme_completion::accept_text(scheme),
            })
            .collect();
        Self::present_rows(state, rows);
        true
    }

    /// Lines up the candidates `rows` in the dropdown and opens it. Closes the candidates when
    /// there are none.
    fn present_rows(state: &mut WindowState, rows: Vec<CompletionRow>) {
        if rows.is_empty() {
            Self::hide_path_candidates(state);
            return;
        }
        let Some(completion) = state.ui.ui_components.path_completion.as_mut() else {
            return;
        };
        completion.shown = rows;
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        ab.clear_items();
        for row in &completion.shown {
            ab.add_plain_item(&row.row);
        }
        ab.show_dropdown_keeping_text();
    }

    /// Closes the candidates and puts the dropdown's contents back to the history and bookmarks.
    /// The fetched listing is kept (typing on narrows it again and shows it).
    fn hide_path_candidates(state: &mut WindowState) {
        let Some(completion) = state.ui.ui_components.path_completion.as_mut() else {
            return;
        };
        if completion.shown.is_empty() {
            return;
        }
        // Clear the state first, then touch the COMBOBOX. Even if the close operation sends a
        // notification back synchronously, the receiver sees "no candidates".
        completion.shown.clear();
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.close_dropdown();
        }
        Self::rebuild_history_items(state);
    }

    /// Discards the completion entirely (a listing being fetched is canceled too). Used when
    /// leaving `Edit` and when the parent changes.
    pub(super) fn cancel_path_completion(state: &mut WindowState) {
        Self::hide_path_candidates(state);
        if let Some(PathCompletionState {
            listing: PathListing::Pending(job_id),
            ..
        }) = state.ui.ui_components.path_completion.take()
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(job_id);
        }
    }

    /// Whether completion candidates are lined up in the dropdown (open or closed).
    pub fn path_candidates_shown(state: &WindowState) -> bool {
        state.ui.ui_components.omnibar_mode == OmnibarMode::Edit
            && state
                .ui
                .ui_components
                .path_completion
                .as_ref()
                .is_some_and(|completion| !completion.shown.is_empty())
    }

    /// Whether the completion candidates are **open and visible**. This is the condition under
    /// which `↑` / `↓` / `Tab` / `Esc` change meaning.
    ///
    /// Even if candidates are lined up, the keys go back to their previous meaning when the user
    /// has closed them with `F4` or the like.
    pub fn path_completion_open(state: &WindowState) -> bool {
        Self::path_candidates_shown(state)
            && state
                .ui
                .ui_components
                .address_bar
                .as_ref()
                .is_some_and(|ab| ab.is_dropdown_open())
    }

    /// Accepts a candidate (`Tab`, a click on a candidate). Takes the candidate chosen with the
    /// arrow keys, or the first one if none is chosen. For a folder, appends a separator and goes
    /// on to completion of the next level; for a scheme, writes `sftp://` and moves on to typing
    /// the host name. Returns `false` if there is nothing to accept.
    ///
    /// The "chosen candidate" is taken **only when the EDIT text matches that row**. The COMBOBOX
    /// picks a prefix-matching row on its own the moment it opens, so looking only at the selected
    /// row would accept a candidate the user did not type.
    pub fn accept_path_completion(state: &mut WindowState) -> bool {
        if !Self::path_candidates_shown(state) {
            return false;
        }
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return false;
        };
        let Some(completion) = state.ui.ui_components.path_completion.as_ref() else {
            return false;
        };
        let text = ab.get_path();
        let chosen = ab
            .get_cur_sel()
            .and_then(|i| completion.shown.get(i))
            .filter(|row| row.row == text)
            .or_else(|| completion.shown.first());
        let Some(next) = chosen.map(|row| row.accept.clone()) else {
            return false;
        };
        Self::commit_completion(state, next);
        true
    }

    /// On `Enter` in path editing, accepts the **scheme row** that was copied into the EDIT
    /// (#1493). Returns `true` when it accepted (the caller does not navigate).
    ///
    /// Once copied into the EDIT, a scheme row reads `sftp://  —  description`, and opening it as
    /// is always fails. The decision is made from **the EDIT text alone** and does not look at
    /// whether candidates are lined up now — because even if the user picks with the arrow keys
    /// and then closes only the candidates with `Esc`, the COMBOBOX leaves the copied row in the
    /// EDIT. Input that matches no row (e.g. just typing `c`) goes on to navigation as before — so
    /// the candidates do not steal the drive-letter completion that takes `c` to `C:\`. Folder
    /// rows are not handled, because the copied text is a path that opens as is.
    pub fn accept_scheme_on_enter(state: &mut WindowState) -> bool {
        if state.ui.ui_components.omnibar_mode != OmnibarMode::Edit {
            return false;
        }
        let Some(next) = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .and_then(|ab| scheme_completion::accept_for_row(&ab.get_path()))
        else {
            return false;
        };
        Self::commit_completion(state, next);
        true
    }

    /// Writes the accepted string `next` into the EDIT and starts the follow-on completion.
    fn commit_completion(state: &mut WindowState, next: String) {
        Self::hide_path_candidates(state);
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.set_path(&next);
            ab.set_caret_to_end();
        }
        // `set_path` is not treated as a keystroke, so completion of the next level starts directly
        // from here.
        Self::update_path_completion(state, &next);
    }

    /// Closes the candidates if they are open (`Esc`). Returns `true` when it closed them (path
    /// editing continues).
    pub fn dismiss_path_completion_popup(state: &mut WindowState) -> bool {
        if !Self::path_completion_open(state) {
            return false;
        }
        Self::hide_path_candidates(state);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileType;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockAddressBar;
    use std::path::PathBuf;
    use windows::Win32::Foundation::HWND;

    fn dir(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn edit_state() -> (WindowState, MockAddressBar) {
        let mut state = create_test_state();
        let ab = MockAddressBar::new();
        state.ui.ui_components.address_bar = Some(Box::new(ab.clone()));
        state.ui.ui_components.omnibar_mode = OmnibarMode::Edit;
        // Where listing jobs are submitted. The completion notification goes to the default no-op,
        // so tests call `on_path_completion_ready` themselves to simulate the arrival.
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        (state, ab)
    }

    fn pending_job(state: &WindowState) -> Option<JobId> {
        match state.ui.ui_components.path_completion.as_ref()?.listing {
            PathListing::Pending(id) => Some(id),
            PathListing::Ready(_) | PathListing::Schemes => None,
        }
    }

    /// Simulates a keystroke: rewrites the EDIT and delivers `CBN_EDITCHANGE`.
    fn type_text(state: &mut WindowState, ab: &MockAddressBar, text: &str) {
        ab.type_text(text);
        OmnibarController::on_edit_query_changed(state);
    }

    /// Completes the listing being fetched with `names`.
    fn complete(state: &mut WindowState, names: &[&str]) {
        let job = pending_job(state).expect("a listing should be in progress");
        OmnibarController::on_path_completion_ready(
            state,
            job,
            Ok(names.iter().map(|n| dir(n)).collect()),
        );
    }

    #[test]
    fn typing_a_segment_requests_children_of_the_parent_once() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        let first = pending_job(&state).expect("the parent C:\\ should be listed");
        // A second keystroke under the same parent does not re-list.
        type_text(&mut state, &ab, r"C:\Wi");
        assert_eq!(pending_job(&state), Some(first));

        complete(&mut state, &["Windows", "Users", "Program Files"]);
        assert_eq!(ab.items(), vec![r"C:\Windows".to_string()]);
        assert!(ab.dropdown_open());
        assert_eq!(*ab.keeping_text_shows.lock().unwrap(), 1);

        // A keystroke under an already fetched parent only narrows the list again.
        type_text(&mut state, &ab, r"C:\U");
        assert_eq!(ab.items(), vec![r"C:\Users".to_string()]);
    }

    /// A `..` / `.` mixed into the listing is not a candidate (`C:\Windows\..` was lined up on a
    /// real machine).
    #[test]
    fn dot_entries_are_not_candidates() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\Windows\");
        complete(&mut state, &["..", ".", "System32"]);
        assert_eq!(ab.items(), vec![r"C:\Windows\System32".to_string()]);
    }

    #[test]
    fn a_stale_completion_is_dropped() {
        // 1) The result for the old parent arrives after the parent changed.
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        let old = pending_job(&state).unwrap();
        type_text(&mut state, &ab, r"D:\x");
        OmnibarController::on_path_completion_ready(&mut state, old, Ok(vec![dir("Windows")]));
        assert!(ab.items().is_empty(), "no candidates for the old parent");
        assert!(
            pending_job(&state).is_some(),
            "the request for the new parent is alive"
        );

        // 2) Path editing was left before the result arrived.
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        let job = pending_job(&state).unwrap();
        OmnibarController::deactivate_edit(&mut state, HWND::default());
        OmnibarController::on_path_completion_ready(&mut state, job, Ok(vec![dir("Windows")]));
        assert!(state.ui.ui_components.path_completion.is_none());
        assert!(!ab.dropdown_open());
    }

    #[test]
    fn programmatic_set_path_does_not_start_completion() {
        let (mut state, ab) = edit_state();
        // Cycling through history and bookmarks writes with `set_path`.
        if let Some(bar) = state.ui.ui_components.address_bar.as_ref() {
            bar.set_path(r"C:\Users\");
        }
        OmnibarController::on_edit_query_changed(&mut state);
        assert!(state.ui.ui_components.path_completion.is_none());
        let _ = ab;
    }

    #[test]
    fn leaving_edit_restores_history_items_and_cancels_the_job() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        complete(&mut state, &["Windows"]);
        assert_eq!(ab.items(), vec![r"C:\Windows".to_string()]);

        OmnibarController::deactivate_edit(&mut state, HWND::default());
        assert!(state.ui.ui_components.path_completion.is_none());
        assert!(!ab.dropdown_open());
        assert!(
            !ab.items().contains(&r"C:\Windows".to_string()),
            "put the history back without leaving the candidates"
        );
    }

    #[test]
    fn tab_accepts_the_selected_else_first_candidate_and_continues() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\Pro");
        complete(&mut state, &["Program Files", "ProgramData"]);
        assert_eq!(ab.items().len(), 2);

        // If the second row was chosen with the arrow keys, take it.
        ab.select_item(1);
        assert!(OmnibarController::accept_path_completion(&mut state));
        assert_eq!(ab.path(), r"C:\ProgramData\");
        // Goes on to the listing of the next level (C:\ProgramData\).
        assert_eq!(
            state
                .ui
                .ui_components
                .path_completion
                .as_ref()
                .map(|c| c.parent_text.as_str()),
            Some(r"C:\ProgramData\")
        );
        assert!(pending_job(&state).is_some());

        // If the selected row and the EDIT disagree (the automatic selection at the moment it
        // opened), take the first one.
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\Pro");
        complete(&mut state, &["Program Files", "ProgramData"]);
        ab.select_item(1);
        ab.type_text(r"C:\Pro");
        assert!(OmnibarController::accept_path_completion(&mut state));
        assert_eq!(ab.path(), r"C:\Program Files\");
    }

    #[test]
    fn a_failed_listing_shows_nothing_and_is_not_retried_per_keystroke() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        let job = pending_job(&state).unwrap();
        OmnibarController::on_path_completion_ready(
            &mut state,
            job,
            Err(AppError::PermissionDenied("x".into())),
        );
        assert!(ab.items().is_empty());
        assert!(!ab.dropdown_open());
        type_text(&mut state, &ab, r"C:\Wi");
        assert!(
            pending_job(&state).is_none(),
            "the same parent is not re-listed"
        );
    }

    #[test]
    fn esc_closes_only_the_candidates() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        complete(&mut state, &["Windows"]);
        assert!(OmnibarController::path_completion_open(&state));

        assert!(OmnibarController::dismiss_path_completion_popup(&mut state));
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Edit);
        assert!(!ab.dropdown_open());
        // It is no longer open, so the second one passes through (to the previous `Esc`).
        assert!(!OmnibarController::dismiss_path_completion_popup(
            &mut state
        ));
    }

    #[test]
    fn uncompletable_parents_request_nothing() {
        let (mut state, ab) = edit_state();
        for text in ["foo", r"rel\x", r"\\server\", "gdrive://root/x"] {
            type_text(&mut state, &ab, text);
            assert!(state.ui.ui_components.path_completion.is_none(), "{text}");
        }
    }

    /// After an accept (`set_path`), a keystroke that **returns to the same string as right after
    /// the accept** is still followed as a keystroke. With a check that keeps the note around,
    /// the return from `C:\ProgramData\` → `zz` (no match, so the candidates close) → Backspace
    /// would be mistaken for a rewrite and the candidates would stay closed.
    #[test]
    fn typing_back_to_the_accepted_text_is_still_a_user_edit() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\Pro");
        complete(&mut state, &["ProgramData"]);
        assert!(OmnibarController::accept_path_completion(&mut state));
        complete(&mut state, &["Microsoft", "Package Cache"]);
        assert_eq!(ab.items().len(), 2);

        // No match, so the candidates close (they are not reopened, so this is the route where the
        // note taken at accept time stays without being overwritten).
        type_text(&mut state, &ab, r"C:\ProgramData\zz");
        assert!(!ab.dropdown_open());
        type_text(&mut state, &ab, r"C:\ProgramData\");
        assert_eq!(
            ab.items().len(),
            2,
            "going back with Backspace returns to all items"
        );
    }

    /// While the candidates are open, `Esc` closes only the candidates **before** it dismisses the
    /// mode (`fold_current_mode`). If the order were reversed, the first `Esc` would end path
    /// editing along with it.
    #[test]
    fn esc_is_routed_to_the_candidates_before_the_mode() {
        use crate::presentation::keyboard::KeyboardHandler;
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        complete(&mut state, &["Windows"]);

        KeyboardHandler::handle_navigation(&mut state, HWND::default(), VK_ESCAPE.0, false);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Edit);
        assert!(!ab.dropdown_open());

        // Control: with the candidates closed, the same `Esc` goes back to the breadcrumb.
        KeyboardHandler::handle_navigation(&mut state, HWND::default(), VK_ESCAPE.0, false);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
    }

    /// While the candidates are open, `Tab` accepts and `Shift+Tab` does not (the previous
    /// reverse-direction traversal).
    #[test]
    fn tab_accepts_but_shift_tab_does_not() {
        use crate::presentation::keyboard::KeyboardHandler;
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB;

        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        complete(&mut state, &["Windows"]);

        KeyboardHandler::handle_navigation(&mut state, HWND::default(), VK_TAB.0, true);
        assert_eq!(ab.path(), r"C:\W", "Shift+Tab does not accept a candidate");

        type_text(&mut state, &ab, r"C:\Wi");
        KeyboardHandler::handle_navigation(&mut state, HWND::default(), VK_TAB.0, false);
        assert_eq!(ab.path(), r"C:\Windows\");
    }

    // ===== Input assistance for schemes (#1493) =====

    fn scheme_rows(ab: &MockAddressBar) -> Vec<String> {
        ab.items()
            .iter()
            .map(|row| row.split("://").next().unwrap_or_default().to_string())
            .collect()
    }

    #[test]
    fn typing_a_scheme_prefix_shows_scheme_rows_without_listing() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, "s");
        assert_eq!(
            scheme_rows(&ab),
            ["sftp", "s3", "s3http", "seafile", "seafilehttp"]
        );
        assert!(ab.dropdown_open());
        assert!(
            pending_job(&state).is_none(),
            "it comes from a table, so no listing"
        );
        assert!(
            ab.items().iter().all(|row| row.contains("  —  ")),
            "rows with descriptions: {:?}",
            ab.items()
        );

        // Empty input gives all schemes.
        type_text(&mut state, &ab, "");
        assert_eq!(
            scheme_rows(&ab).len(),
            crate::domain::virtual_path::REMOTE_SCHEMES.len()
        );

        // Once nothing matches, close and put the history back.
        type_text(&mut state, &ab, "sx");
        assert!(!ab.dropdown_open());
        assert!(state.ui.ui_components.path_completion.is_none());
    }

    /// `Tab` (and a click) also accepts on a scheme row, writing `sftp://` without a description
    /// into the EDIT.
    #[test]
    fn tab_inserts_the_scheme_prefix_and_keeps_editing() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, "f");
        ab.select_item(1);
        assert!(OmnibarController::accept_path_completion(&mut state));
        assert_eq!(ab.path(), "ftps://");
        assert_eq!(
            ab.selection(),
            (7, 7),
            "the caret is at the end (the host name is typed next)"
        );
        assert!(!ab.dropdown_open());
        assert!(state.ui.ui_components.path_completion.is_none());
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Edit);

        // If nothing is chosen, the first one.
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, "web");
        assert!(OmnibarController::accept_path_completion(&mut state));
        assert_eq!(ab.path(), "webdav://");
    }

    /// `Enter` on a scheme row chosen with the arrow keys (the EDIT reads
    /// `ftps://  —  description`) accepts without navigating. `Enter` on just-typed text goes on to
    /// navigation as before.
    #[test]
    fn enter_accepts_only_a_selected_scheme_row() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, "f");
        ab.select_item(1);
        assert!(OmnibarController::accept_scheme_on_enter(&mut state));
        assert_eq!(ab.path(), "ftps://");

        // Control: the typed `f` as is (matching no row) does not accept, i.e. it goes on to
        // navigation.
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, "f");
        assert!(ab.dropdown_open());
        assert!(!OmnibarController::accept_scheme_on_enter(&mut state));
        assert_eq!(ab.path(), "f");
    }

    /// `Enter` through the key route (`handle_navigation`). A row chosen with the arrow keys stays
    /// copied in the EDIT even when `Esc` closes the candidates (a real COMBOBOX does not restore
    /// it), so that `Enter` does not navigate either.
    #[test]
    fn enter_after_esc_on_a_selected_scheme_row_does_not_navigate() {
        use crate::presentation::keyboard::KeyboardHandler;
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};

        let in_flight = |state: &WindowState| {
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some()
        };

        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, "s");
        ab.select_item(0);
        KeyboardHandler::handle_navigation(&mut state, HWND::default(), VK_ESCAPE.0, false);
        assert!(!ab.dropdown_open(), "Esc closes only the candidates");
        assert!(ab.path().starts_with("sftp://  —  "), "{}", ab.path());

        KeyboardHandler::handle_navigation(&mut state, HWND::default(), VK_RETURN.0, false);
        assert_eq!(ab.path(), "sftp://");
        assert!(!in_flight(&state), "must not navigate to the copied row");
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Edit);

        // Control: even with scheme candidates lined up, if the EDIT is not a row it navigates as
        // before (the assert above is not vacuous).
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, "f");
        ab.type_text(r"C:\Windows");
        KeyboardHandler::handle_navigation(&mut state, HWND::default(), VK_RETURN.0, false);
        assert!(in_flight(&state));
    }

    /// A folder row's copied text is a path that opens as is, so `Enter` is not intercepted.
    #[test]
    fn enter_does_not_hijack_folder_rows() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, r"C:\W");
        complete(&mut state, &["Windows"]);
        ab.select_item(0);
        assert!(!OmnibarController::accept_scheme_on_enter(&mut state));
        assert_eq!(ab.path(), r"C:\Windows");
    }

    /// Scheme candidates and subfolder completion replace each other. A listing being fetched is
    /// canceled.
    #[test]
    fn scheme_and_folder_completion_switch_cleanly() {
        let (mut state, ab) = edit_state();
        type_text(&mut state, &ab, "s");
        type_text(&mut state, &ab, r"C:\W");
        assert!(
            pending_job(&state).is_some(),
            "moves on to the folder listing"
        );
        assert!(!ab.dropdown_open(), "no scheme rows are left");

        type_text(&mut state, &ab, "d");
        assert!(
            pending_job(&state).is_none(),
            "the listing is dropped for the scheme"
        );
        assert_eq!(scheme_rows(&ab), ["davs"]);

        // Not shown for `d:` (a partly typed drive letter).
        type_text(&mut state, &ab, "d:");
        assert!(!ab.dropdown_open());
        assert!(state.ui.ui_components.path_completion.is_none());
    }

    /// While candidates are lined up, a list selection (`CBN_SELCHANGE`) only selects a candidate
    /// and does not fall through to a history move.
    #[test]
    fn selecting_a_candidate_does_not_navigate() {
        use crate::presentation::command_handler::control::ControlEventHandler;
        use windows::Win32::UI::WindowsAndMessaging::CBN_SELCHANGE;

        let (mut state, ab) = edit_state();
        // Prepare a place it would actually move to if the suppression were lifted (without one,
        // "does not move" cannot be measured).
        ab.select_history(r"C:\other_dir");
        type_text(&mut state, &ab, r"C:\W");
        complete(&mut state, &["Windows"]);

        let selchange = |state: &mut WindowState| {
            ControlEventHandler::handle(
                HWND::default(),
                state,
                crate::presentation::constants::id::ADDRESS_BAR as u32,
                CBN_SELCHANGE,
            );
        };
        selchange(&mut state);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "selecting a candidate must not navigate"
        );

        // Control: with the candidates closed, the same notification moves to the history (the
        // assert above is not vacuous).
        OmnibarController::dismiss_path_completion_popup(&mut state);
        selchange(&mut state);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some()
        );
    }
}
