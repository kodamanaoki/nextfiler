//! The mode mediation layer of the Omnibar (the unified input field; #644).
//!
//! Switches the single COMBOBOX of the address bar row
//! ([`AddressBar`](crate::presentation::components::address_bar::AddressBar)) according to
//! [`OmnibarMode`]. Previously a separate control for filtering (the `filter_input` EDIT) was laid
//! over it; the control itself is now unified into the one COMBOBOX (#644), and the meaning of the
//! input, the commit behavior and whether a background update is allowed are switched by mode. The
//! mode state is held explicitly in
//! [`UIComponents::omnibar_mode`](crate::presentation::windows::window_state::ui_components::UIComponents)
//! (the implicit derivation from the visible state was removed).
//!
//! The default appearance is the breadcrumb, not the COMBOBOX (#676); the
//! [`BreadcrumbBar`](crate::presentation::components::breadcrumb_bar::BreadcrumbBar) and the
//! COMBOBOX overlap in the band. [`OmnibarMode::uses_edit_control`] alone decides which of the two
//! is visible, and [`apply_mode_visibility`](OmnibarController::apply_mode_visibility) does the
//! actual switching.
//!
//! - Clicking the blank part of the breadcrumb / the `4` key calls
//!   [`activate_edit`](OmnibarController::activate_edit) (to edit mode).
//! - `/` (with the list focused) calls [`activate`](OmnibarController::activate) (to filter mode).
//!   When the tree has the focus it calls
//!   [`activate_tree_filter`](OmnibarController::activate_tree_filter) (to tree filter mode;
//!   #1447).
//! - An input change (`CBN_EDITCHANGE`) calls
//!   [`on_query_changed`](OmnibarController::on_query_changed) (while a tree filter is active,
//!   [`on_tree_query_changed`](OmnibarController::on_tree_query_changed)).
//! - `Escape` calls the various `deactivate*` (back to breadcrumb mode).
//!
//! During filter / command / search mode the background refresh of the current path is suppressed,
//! so that the matching term is not overwritten (the
//! [`OmnibarMode::allows_path_refresh`] guard of
//! [`refresh_address_drive_bar`](super::StatusUiController::refresh_address_drive_bar); a
//! recurrence prevention of the same kind as [#531]).
//!
//! [#531]: the problem that an automatic refresh overwrote the text being typed in the address bar.

use super::popup_host::{self, PopupRequest};
use super::ui_components::{BreadcrumbFlyoutPending, OmnibarOrigin};
use super::{FocusedPane, LayoutController, WindowState};
use crate::application::job_manager::ExpansionTarget;
use crate::application::mark_pattern::{MarkPatternError, MarkPatternSpec};
use crate::domain::config::MarkPatternPresetConfig;
use crate::domain::name_matcher::{NameMatcher, NamePatternError};
use crate::domain::named_presets;
use crate::presentation::breadcrumb::{
    FLYOUT_ITEM_LIMIT, FlyoutChildren, FlyoutEntry, flyout_children,
};
use crate::presentation::command_registry;
use crate::presentation::components::omnibar::OmnibarMode;
use crate::presentation::components::specs::BreadcrumbBarOperation;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::window_state::{
    DirectoryListingController, MetadataSortController, NavigationController, PendingMetadataMark,
    RolesController, StatusUiController, TreeController,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};

pub struct OmnibarController;

/// **What a transient mode is bound to** ([`OmnibarController::mode_binding`]).
///
/// The three gatekeepers — pane switching (`dismiss_pane_unbound_modes`), origin rebuilding
/// (`on_model_rebuilt`) and origin disappearance (`dismiss_if_origin_gone`) — decide "whether to
/// dismiss" from this one classification.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ModeBinding {
    /// Bound to nothing (Breadcrumb / Edit). It is not something to dismiss in the first place
    /// (`is_transient`).
    Unbound,
    /// A candidate dropdown bound to the active pane (Command / Tabs / Go). It is dismissed when
    /// the pane moves, and not dismissed by a re-listing of the origin.
    Pane,
    /// Bound to the origin's list ([`OmnibarOrigin`]) (Filter / Search / Mark). It is not dismissed
    /// when the pane moves, and is dismissed when the origin disappears or moves to another place.
    Origin,
    /// Bound to the tree (the one shared view in the window) (TreeFilter, #1447). It is not
    /// dismissed by a pane move, a rebuild of the list or the disappearance of the origin (it has
    /// no list to act on).
    Tree,
}

impl OmnibarController {
    /// Swaps the visibility of the breadcrumb and the COMBOBOX to match the current mode (#676).
    ///
    /// Every piece of code that rewrites the mode must go through this. It is the entry point that
    /// gathers the visibility decision in the one place [`OmnibarMode::uses_edit_control`], so that
    /// ShowWindow is not written out separately for each mode.
    pub fn apply_mode_visibility(state: &WindowState) {
        let editing = state.ui.ui_components.omnibar_mode.uses_edit_control();
        if let Some(bc) = state.ui.ui_components.breadcrumb_bar.as_ref() {
            bc.set_visible(!editing);
        }
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.set_visible(editing);
        }
    }

    /// The only entry point that changes the mode (#676).
    ///
    /// The assignment and the visibility update are always paired. Assigning `omnibar_mode`
    /// directly would cause inconsistencies such as the COMBOBOX staying hidden in an input mode
    /// (i.e. neither focus nor input reaches it), so every mode transition goes through here.
    fn set_mode(state: &mut WindowState, window: HWND, mode: OmnibarMode) {
        // Path-editing completion (#1377) exists only while in `Edit`. Every route out (commit,
        // Esc, focus loss, a transition to another mode) goes through here, so tear it down once,
        // here.
        if mode != OmnibarMode::Edit {
            Self::cancel_path_completion(state);
        }
        state.ui.ui_components.omnibar_mode = mode;
        Self::apply_mode_visibility(state);
        // #833: Re-apply the band's effective Mica to match the mode change. Entering an editing
        // mode makes the band opaque (to prevent the COMBOBOX from fading), and returning to the
        // breadcrumb restores Mica. Every mode transition passes through this one place, so an
        // entry point cannot forget to attach it.
        LayoutController::apply_header_backdrop(state, window);
    }

    /// Enters path-editing mode (COMBOBOX visible; #676).
    ///
    /// The common entry point for clicking the blank part of the breadcrumb, stopping by during
    /// `Tab` traversal (#1532) and the command palette's `focus-address-bar` (the default key `4`
    /// was removed in #1526). Selects the whole path so that it can be retyped as is (the same
    /// behavior as Explorer / Files).
    pub fn activate_edit(state: &mut WindowState, window: HWND) {
        // When coming directly from another mode, do not skip the previous mode's cleanup (the
        // same policy as activate_search).
        Self::dismiss_transient_modes_except(state, window, OmnibarMode::Edit);

        Self::set_mode(state, window, OmnibarMode::Edit);
        // Flow in the current path at the time editing starts (mode==Edit is a mode in which
        // refresh may write the path). Select-all (#1547) must come **after** this, because
        // `SetWindowTextW` clears the selection.
        StatusUiController::refresh_address_drive_bar(state, true);

        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.set_focus();
            ab.select_all();
        }
    }

    /// Leaves edit mode and returns to breadcrumb mode (#676). The common route for Escape and
    /// focus loss.
    pub fn deactivate_edit(state: &mut WindowState, window: HWND) {
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        Self::restore_path_mode(state);
    }

    /// When a breadcrumb segment is clicked (#676). Navigates to that level.
    pub fn on_breadcrumb_segment_clicked(state: &mut WindowState, window: HWND, index: usize) {
        let Some(target) = state
            .ui
            .ui_components
            .breadcrumb_bar
            .as_ref()
            .and_then(|bc| bc.segment_target(index))
        else {
            return;
        };
        let idx = state.ui.pane_manager.active_pane_index();
        NavigationController::navigate_to_path(state, window, idx, target, None);
    }
    // ===== The breadcrumb's chevron flyout (#825) =====

    /// When a chevron (or "…") is pressed.
    ///
    /// If `segment_index` is `Some(i)`, shows the **child folders of segment `i`**. This is I/O to
    /// the FS, so it is fetched asynchronously, and
    /// [`on_breadcrumb_children_ready`](Self::on_breadcrumb_children_ready) opens the menu once
    /// they arrive. For `None` ("…"), shows the collapsed ancestors. Those can be built from the
    /// segment list at hand alone, so this is synchronous.
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread (the `None` branch
    /// runs the popup's modal loop, so it does not take a `WindowState` argument, #1725).
    pub unsafe fn on_breadcrumb_flyout_requested(
        window: HWND,
        segment_index: Option<usize>,
        x: i32,
        y: i32,
    ) {
        match segment_index {
            // This only submits a listing (no popup is opened), so borrow and finish here.
            Some(index) => {
                if let Some(state) = unsafe { popup_host::state_of(window) } {
                    Self::request_breadcrumb_children(state, window, index, (x, y));
                }
            }
            None => unsafe { Self::show_hidden_ancestors_flyout(window, (x, y)) },
        }
    }

    /// The "…" flyout. Lines up as they are the ancestors that were collapsed for lack of width
    /// (#825).
    ///
    /// No listing is needed (the segment list already has both the labels and the destinations),
    /// so it opens on the spot when pressed.
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    unsafe fn show_hidden_ancestors_flyout(window: HWND, anchor: (i32, i32)) {
        let entries: Vec<FlyoutEntry> = match unsafe { popup_host::state_of(window) } {
            Some(state) => state
                .ui
                .ui_components
                .breadcrumb_bar
                .as_ref()
                .map(|bc| bc.hidden_ancestors())
                .unwrap_or_default()
                .into_iter()
                .map(|segment| FlyoutEntry {
                    label: segment.label,
                    target: segment.target,
                })
                .collect(),
            None => return,
        };
        if entries.is_empty() {
            // That it could be pressed means there should have been an omission, but it is empty if
            // the layout has been swapped in the meantime.
            return;
        }
        unsafe {
            Self::show_flyout_menu(
                window,
                FlyoutChildren {
                    entries,
                    dropped: 0,
                },
                anchor,
            )
        };
    }

    /// Fetches the chevron's list of child folders asynchronously (#825).
    ///
    /// FS resolution is left to the active pane's `Navigator` (i.e. the `FileSystemRouter`). The
    /// router picks the FS by the path's scheme alone, so section pseudo roots, cloud, archives and
    /// connection file systems are all covered by one route (the tree side's
    /// `populate_tree_children` cannot be used, because it branches on a node handle).
    fn request_breadcrumb_children(
        state: &mut WindowState,
        window: HWND,
        segment_index: usize,
        anchor: (i32, i32),
    ) {
        let Some(target) = state
            .ui
            .ui_components
            .breadcrumb_bar
            .as_ref()
            .and_then(|bc| bc.segment_target(segment_index))
        else {
            return;
        };
        // Drop the earlier request (so that an old list does not open afterwards on repeated
        // clicks).
        Self::cancel_breadcrumb_flyout(state);

        let active_idx = state.ui.pane_manager.active_pane_index();
        let resolved = state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .navigator
            .resolve_fs(&target);
        let fs = match resolved {
            Ok(fs) => fs,
            Err(error) => {
                // A cloud service that is not signed in is guided to the sign-in confirmation, as
                // in tree expansion (the merge point of #780).
                if let Some(service) = target.service_type()
                    && state.services.cloud_fs.fs_for_service(service).is_none()
                    && state.services.auth_services.get(service).is_some()
                {
                    TreeController::confirm_and_run_login(window, service);
                    return;
                }
                Self::notify_error(window, &error);
                return;
            }
        };

        // Listing filters are handled with the same resolution as the list pane and the tree
        // (#835 / #1457).
        let visibility = DirectoryListingController::resolve_visibility(state, &target);
        let Some(job_id) = state.services.job_manager.as_ref().and_then(|jm| {
            jm.request_tree_expansion(
                fs,
                target.to_fs_path(),
                ExpansionTarget::BreadcrumbFlyout,
                visibility,
            )
        }) else {
            return;
        };
        state.ui.ui_components.breadcrumb_flyout = Some(BreadcrumbFlyoutPending {
            job_id,
            // Remember the tab that was pressed, because the tab / pane can be switched while
            // waiting for the listing (a review finding).
            view_id: state.ui.pane_manager.panes[active_idx].active_tab().view_id,
            segment_index,
            target,
            anchor,
        });
        // Show on the chevron that we are waiting (the UI thread is not stopped, so this is the
        // only clue).
        if let Some(bc) = state.ui.ui_components.breadcrumb_bar.as_mut() {
            bc.set_pending_chevron(Some(segment_index));
        }
    }

    /// When the listing of the child folders has finished (the completion notification addressed to
    /// `ExpansionTarget::BreadcrumbFlyout`).
    ///
    /// The user can move elsewhere while it is being fetched, so this opens only after checking
    /// **that it is the job we submitted**, **that it is still the tab that was pressed**,
    /// **that the same segment still points at the same place** and **that we are still in
    /// breadcrumb mode**. If any of them has broken, the result is dropped (to prevent the list of
    /// a place the user does not remember pressing from suddenly opening).
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread (it runs the
    /// popup's modal loop, so it does not take a `WindowState` argument, #1725).
    pub unsafe fn on_breadcrumb_children_ready(
        window: HWND,
        job_id: crate::application::job_manager::JobId,
        result: Result<Vec<crate::domain::FileItem>, crate::domain::error::AppError>,
    ) {
        // Close the borrow before opening after the acceptance decision (the decision itself does
        // not open a popup).
        let Some((children, anchor)) = (unsafe { popup_host::state_of(window) })
            .and_then(|state| Self::accept_breadcrumb_children(state, window, job_id, result))
        else {
            return;
        };
        unsafe { Self::show_flyout_menu(window, children, anchor) };
    }

    /// Decides whether to accept the listing result that arrived, and if so returns the menu's
    /// contents and the display position.
    ///
    /// It was split out of [`on_breadcrumb_children_ready`](Self::on_breadcrumb_children_ready) so
    /// that **the borrow is closed before the popup is opened** (#1725). This only touches
    /// `WindowState` and does not open the menu.
    fn accept_breadcrumb_children(
        state: &mut WindowState,
        window: HWND,
        job_id: crate::application::job_manager::JobId,
        result: Result<Vec<crate::domain::FileItem>, crate::domain::error::AppError>,
    ) -> Option<(FlyoutChildren, (i32, i32))> {
        let pending = state.ui.ui_components.breadcrumb_flyout.take()?;
        if pending.job_id != job_id {
            // A different (i.e. newer) request is waiting. Put back the pending we took out and
            // drop the old result.
            state.ui.ui_components.breadcrumb_flyout = Some(pending);
            return None;
        }
        if let Some(bc) = state.ui.ui_components.breadcrumb_bar.as_mut() {
            bc.set_pending_chevron(None);
        }
        if state.ui.ui_components.omnibar_mode.uses_edit_control() {
            return None;
        }
        // Check both the tab that was pressed against the current active tab, and the level that
        // was pressed against the current segment.
        let active_view = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .map(|pane| pane.active_tab().view_id);
        let segment_now = state
            .ui
            .ui_components
            .breadcrumb_bar
            .as_ref()
            .and_then(|bc| bc.segment_target(pending.segment_index));
        if !pending.still_targets(active_view, segment_now.as_ref()) {
            return None;
        }
        // A listing failure (access denied, a communication drop) is **not treated as an empty
        // list**. Showing "No subfolders" would falsely report a folder that merely could not be
        // read as "empty". A cancellation is the result of the user's own action (pressing the next
        // chevron), so it is dropped silently — though on cancellation the pending is replaced at
        // the same time, so normally the job_id check above rejects it and it never gets here.
        let dirs = match result {
            Ok(dirs) => dirs,
            Err(crate::domain::error::AppError::OperationCancelled) => return None,
            Err(error) => {
                Self::notify_error(window, &error);
                return None;
            }
        };
        // Known folders are lined up with the same localized names as the breadcrumb (#2429).
        let children = flyout_children(
            &pending.target,
            &dirs,
            FLYOUT_ITEM_LIMIT,
            crate::infrastructure::known_folder_names::localized_name,
        );
        Some((children, pending.anchor))
    }

    /// Opens the flyout's menu and navigates to the chosen folder (#825).
    ///
    /// The popup is a synchronous modal loop (it does not return until closed), so it is not run
    /// while holding `&mut WindowState` — build and show the items with icons, then **after it
    /// closes** re-take the state and navigate (#1725; for the division into stages see
    /// [`popup_host::with_state`]).
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    unsafe fn show_flyout_menu(window: HWND, children: FlyoutChildren, anchor: (i32, i32)) {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::glyph_icon::glyph;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    // Icons (#678) follow the theme color and are 16px scaled by DPI. They are not
                    // attached in high contrast (#1110).
                    let theme = &state.ui.theme_state.theme;
                    let mut builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(MenuIconStyle::from_tokens(
                            theme.colors(),
                            theme.scale(16),
                        ))
                        .with_style(
                            crate::presentation::components::popup_menu::MenuPopupStyle::from_theme(
                                theme,
                            ),
                        );
                    if children.entries.is_empty() {
                        builder =
                            builder.add_disabled_item(0, &crate::fl!("breadcrumb-flyout-empty"));
                    }
                    for (i, entry) in children.entries.iter().enumerate() {
                        // id 0 means "nothing was chosen", so items start from 1.
                        builder = builder.add_icon_item(i + 1, &entry.label, glyph::FOLDER);
                    }
                    if children.dropped > 0 {
                        // What was dropped at the limit is not erased silently (so it is not
                        // misread as "everything is shown").
                        builder = builder.add_separator().add_disabled_item(
                            0,
                            &crate::fl!("breadcrumb-flyout-truncated", count = children.dropped),
                        );
                    }
                    Some(PopupRequest::new(builder, window, anchor).with_data(children))
                },
                |state, cmd, children| {
                    if let Some(entry) = (cmd > 0).then(|| children.entries.get(cmd - 1)).flatten()
                    {
                        let idx = state.ui.pane_manager.active_pane_index();
                        NavigationController::navigate_to_path(
                            state,
                            window,
                            idx,
                            entry.target.clone(),
                            None,
                        );
                    }
                    || {}
                },
            );
        }
    }

    // ===== The breadcrumb segment's context menu (#1714) =====

    /// When a segment is right-clicked. Shows "Open in New Tab" and "Open in Other Pane" for the
    /// folder that the segment points at.
    ///
    /// The menu is a `TrackPopupMenu` (synchronous), so, like the flyout
    /// ([`Self::show_flyout_menu`]), it **runs after it closes**. That is why `WM_COMMAND` is not
    /// passed to the parent, and the "route that passes the target explicitly" the Issue listed is
    /// not needed — the target is in this function's scope. Riding on the handler of
    /// `IDM_TAB_OPEN_IN_NEW_TAB` (which picks the target from `last_focused_pane`) would open the
    /// focused row instead of the segment that was pressed.
    ///
    /// It arrives one message late through a post (#1714's `post_context_menu_request`), so if we
    /// have moved to edit mode in the meantime it is dropped (the same kind as the flyout's
    /// staleness check; this prevents a menu that came from the breadcrumb from opening while the
    /// breadcrumb is not visible).
    ///
    /// # Why it does not take `&mut WindowState` (PR#1724 review P2 → #1725)
    ///
    /// **While the popup is running, not a single exclusive reference to `WindowState` may be kept
    /// alive.** The division into stages is owned by [`popup_host::with_state`] (the reason and
    /// the meaning of the three stages are in that module's comment).
    ///
    /// # Safety
    ///
    /// `window` is the main window, and a valid `WindowState` (or null) must be stored in its
    /// `GWLP_USERDATA`. This must be called from the UI thread.
    pub unsafe fn on_breadcrumb_context_menu_requested(
        window: HWND,
        segment_index: usize,
        x: i32,
        y: i32,
    ) {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use crate::presentation::glyph_icon::glyph;

        /// "Open in New Tab". id 0 is "nothing was chosen", so this starts from 1.
        const CMD_NEW_TAB: usize = 1;
        /// "Open in Other Pane".
        const CMD_OTHER_PANE: usize = 2;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    if state.ui.ui_components.omnibar_mode.uses_edit_control() {
                        return None;
                    }
                    let target = state
                        .ui
                        .ui_components
                        .breadcrumb_bar
                        .as_ref()
                        .and_then(|bc| bc.segment_target(segment_index))?;
                    // Dismiss a waiting chevron flyout (#825) here. Re-entry happens even after the
                    // borrow is closed, so drop it together with its listing job **before
                    // opening**. If it were left, a completion would land while the menu is shown
                    // and `on_breadcrumb_children_ready` would open a second popup
                    // (`show_flyout_menu` opens after taking the pending out itself, so it does not
                    // hit this).
                    Self::cancel_breadcrumb_flyout(state);
                    let theme = &state.ui.theme_state.theme;
                    let builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(MenuIconStyle::from_tokens(
                            theme.colors(),
                            theme.scale(16),
                        ))
                        .with_style(MenuPopupStyle::from_theme(theme))
                        .add_icon_item(
                            CMD_NEW_TAB,
                            &crate::fl!("menu-open-in-new-tab"),
                            glyph::FOLDER,
                        )
                        // Even in single-pane view, **show the item**. Pressing it creates two
                        // panes and then opens there (#1496. The first version followed the
                        // precedent of #869 and stopped with a warning toast, but that was a dead
                        // end for a user who arrived from the right-click, with nothing to do but
                        // "press `2` first"). Hiding it would hide the feature itself.
                        .add_icon_item(
                            CMD_OTHER_PANE,
                            &crate::fl!("menu-open-in-other-pane"),
                            glyph::DUAL_PANE,
                        );
                    Some(PopupRequest::new(builder, window, (x, y)).with_data(target))
                },
                |state, cmd, target| {
                    match cmd {
                        CMD_NEW_TAB => {
                            // The merge point of #1418. The setting `new_tab_find_existing` (#1712)
                            // takes effect as is. The pane is the one active **at the time** the
                            // menu closed (if re-entry switched it, that one is the current
                            // target).
                            let pane_index = state.ui.pane_manager.active_pane_index();
                            crate::presentation::keyboard::tab_ops::open_path_in_background_tab(
                                state, window, pane_index, target,
                            );
                        }
                        CMD_OTHER_PANE => {
                            NavigationController::open_path_in_other_pane(state, window, target);
                        }
                        _ => {}
                    }
                    || {}
                },
            );
        }
    }

    /// Drops a waiting flyout request (#825). Also stops the listing job.
    fn cancel_breadcrumb_flyout(state: &mut WindowState) {
        if let Some(pending) = state.ui.ui_components.breadcrumb_flyout.take()
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(pending.job_id);
        }
        if let Some(bc) = state.ui.ui_components.breadcrumb_bar.as_mut() {
            bc.set_pending_chevron(None);
        }
    }

    /// Reports a failure by the route that matches its severity (toast / modal).
    fn notify_error(window: HWND, error: &crate::domain::error::AppError) {
        let title = crate::fl!("error-title-default");
        crate::presentation::error_notification::ErrorPresenter::post_notify(window, &title, error);
    }

    /// Whether filter mode is active.
    pub fn is_active(state: &WindowState) -> bool {
        state.ui.ui_components.omnibar_mode == OmnibarMode::Filter
    }

    /// Enters filter mode. Empties the Omnibar, shows the cue banner and focuses it. If it is
    /// already in filter mode and **the origin is the current list**, it only returns the focus to
    /// the input field.
    ///
    /// If `/` is pressed after moving to another pane while still in filter mode, it **rebinds** —
    /// clears the filter on the origin side, then re-enters with an empty input with the current
    /// active pane as the origin (#2216). Carrying over the opposite side's matching term would
    /// make keystrokes keep filtering the opposite side's list.
    pub fn activate(state: &mut WindowState, window: HWND) {
        // When coming directly from another mode, do not skip the previous mode's cleanup (the same
        // as `:`; #2219).
        Self::dismiss_transient_modes_except(state, window, OmnibarMode::Filter);
        let already = Self::is_active(state) && Self::origin_is_displayed(state);
        if Self::is_active(state) && !already {
            Self::deactivate_inner(state, window, false);
        }
        Self::set_mode(state, window, OmnibarMode::Filter);
        // Record the origin so that the filter is kept across a same-directory refresh.
        if !already {
            state.ui.ui_components.omnibar_origin = Self::capture_origin(state);
        }
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        if !already {
            // Push the path display aside and make it a matching-term input. If there is a held
            // filter (#1347), put it in the input field and select all (the list is already
            // filtered by this term — the model side is always up to date at the time
            // `held_filter` was set (`hold_current_query`) and by the re-application on rebuild
            // (`on_model_rebuilt` → `apply_held_filter`), so there is no need to call
            // `on_query_changed` again here). Otherwise empty (an empty query = not filtered).
            let held = Self::active_held_filter(state).map(str::to_string);
            ab.set_path(held.as_deref().unwrap_or(""));
            ab.set_cue_banner(Some(&crate::fl!("omnibar-filter-placeholder")));
            // Close the history dropdown if it is shown while filtering (to avoid a clash of
            // meaning).
            ab.close_dropdown();
        }
        ab.set_focus();
        ab.select_all();
    }

    /// Call when the input text changes (`CBN_EDITCHANGE`). Applies the matching term to the
    /// **origin's list** and updates the status bar. An empty string clears it (shows all items).
    pub fn on_query_changed(state: &mut WindowState) {
        let query = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        let trimmed = query.trim();
        let arg = (!trimmed.is_empty()).then_some(trimmed);
        let Some(origin) = Self::resolve_origin(state) else {
            return;
        };
        if let Some(lv) = Self::list_view_at(state, origin.pane_index, origin.tab_index) {
            lv.set_filter(arg);
        }
        // If the filter contains a metadata condition, start a scan of all items, and cancel it
        // once it no longer does (#2572).
        MetadataSortController::ensure_metadata_scan(state, origin.pane_index, origin.tab_index);
        // The visible set changed, so re-seed role resolution (icons) on the display list after
        // filtering. If the old viewport assumption is kept, the icons of items newly made visible
        // by the filter are not resolved (#642).
        if origin.displayed {
            RolesController::seed_roles_updater_for_pane(state, origin.pane_index);
        }
        StatusUiController::update_status_bar(state);
    }

    /// Appends a preset's (#1356) token (`after:2026-09-22 before:2026-09-23` / `size:>=1MB` …) to
    /// the filter input field and applies it on the spot.
    ///
    /// Enters filter mode if not already in it (`activate` dismisses the other input modes). If
    /// there is already an entered matching term, it **appends to the end, separated by a
    /// space** — the search token grammar is AND over whitespace-separated terms, so adding
    /// "this month" to `*.jpg` gives "jpg files of this month". The meaning when the same key is
    /// repeated (last wins / `attr:` is AND) is decided by the grammar side
    /// (`SearchQuery::parse_omnibar_text`).
    ///
    /// After appending, the caret is placed at the end. `activate` selects all together with the
    /// focus, so as it stands a single character typed next would erase the appended part along
    /// with the rest.
    pub fn append_filter_token(state: &mut WindowState, window: HWND, token: &str) {
        // Filter itself is not dismissed (appending to the entered matching term is this
        // function's job).
        Self::activate(state, window);
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        let current = ab.get_path();
        let current = current.trim();
        let text = if current.is_empty() {
            token.to_string()
        } else {
            format!("{current} {token}")
        };
        ab.set_path(&text);
        ab.set_caret_to_end();
        Self::on_query_changed(state);
    }

    /// **Replaces** the input field with the matching term of a saved filter (#1451).
    ///
    /// Unlike [`append_filter_token`](Self::append_filter_token), it replaces rather than appends,
    /// because the name of a saved filter refers to the **whole** condition. Simply appending to
    /// the matching term that remains would make the chosen name (e.g. `大きい画像`) disagree with
    /// the condition actually in effect (the original matching term AND the saved condition).
    pub fn replace_filter_query(state: &mut WindowState, window: HWND, query: &str) {
        // Filter itself is not dismissed (the same as `append_filter_token`).
        Self::activate(state, window);
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        ab.set_path(query);
        ab.set_caret_to_end();
        Self::on_query_changed(state);
    }

    /// Leaves filter mode (back to path mode). Clears the filter, restores the current path to the
    /// Omnibar and returns the focus to the list.
    pub fn deactivate(state: &mut WindowState, window: HWND) {
        Self::deactivate_inner(state, window, true);
    }

    /// If the active pane's instant filter is **actually in effect**, clears it and returns `true`
    /// (#1442).
    ///
    /// Used for the first step of "Up". Unlike [`deactivate`](Self::deactivate), it does not move
    /// the focus — "Up" also comes from the tree view and the command bar's buttons, so moving the
    /// focus to the list as part of clearing would take it away from where the user pressed.
    ///
    /// The decision is made not by the Omnibar's mode but by **whether the model is hiding rows**
    /// (`filter_active`). Merely pressing `/` (an empty matching term) leaves the mode at `Filter`,
    /// so deciding by mode would swallow one "Up" with nothing changing on screen.
    ///
    /// The filter is applied only to the origin's list, so when "Up" is pressed on the opposite
    /// pane after moving there during the mode, the result is `false` because the opposite list is
    /// not filtered (it does not swallow one navigation on the opposite side, #2216).
    pub fn clear_filter_if_filtering(state: &mut WindowState, window: HWND) -> bool {
        // On a list with a held filter (#1347), the first step of "Up" is not used to release the
        // hold — the hold is specified to survive folder navigation, and navigation itself is not
        // a signal to release. With no held filter, as before (the pinning of #1442 does not go
        // through here and falls to the later check). However, while retyping over the held term
        // with `/` (the origin is this list's Filter mode), the first step is used to clear as
        // before — the target of the clear is the held term (`deactivate_inner`). If the held term
        // was merely put in as is (not retyped), clearing would change nothing on screen, so only
        // when the input differs from the held term is it regarded as "retyping".
        let editing_here = Self::is_active(state)
            && Self::origin_is_displayed(state)
            && state
                .ui
                .ui_components
                .address_bar
                .as_ref()
                .is_some_and(|ab| Some(ab.get_path().trim()) != Self::active_held_filter(state));
        if Self::active_held_filter(state).is_some() && !editing_here {
            return false;
        }
        if !Self::active_list_view(state).is_some_and(|lv| lv.filter_active()) {
            return false;
        }
        Self::deactivate_inner(state, window, false);
        true
    }

    /// Sets the current matching term as the origin tab's held filter (#1347,
    /// [`Tab::held_filter`](super::tab::Tab::held_filter)) and returns only the mode to the
    /// breadcrumb without clearing the filter (`Shift+Enter`).
    ///
    /// If the input field is empty, the hold is released (`Tab::held_filter = None`). If the origin
    /// tab cannot be looked up, it does nothing (it is not called at all outside Filter mode, and
    /// if the origin tab has been closed there is nowhere to set it). The substance is a reuse of
    /// [`deactivate_inner`](Self::deactivate_inner) — the hold is set first and then it is
    /// called, so `set_filter` returns to the held term (or `None` when releasing).
    pub fn hold_current_query(state: &mut WindowState, window: HWND) {
        if state.ui.ui_components.omnibar_mode != OmnibarMode::Filter {
            return;
        }
        let Some(origin) = Self::resolve_origin(state) else {
            return;
        };
        let query = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        let trimmed = query.trim();
        let held = (!trimmed.is_empty()).then(|| trimmed.to_string());
        if let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get_mut(origin.pane_index)
            .and_then(|p| p.tabs.get_mut(origin.tab_index))
        {
            tab.held_filter = held;
        }
        Self::deactivate_inner(state, window, true);
    }

    /// Releases the held filter (#1347) of the active pane's displayed tab. If one was in effect,
    /// also clears the model's filter and returns `true`; if not, does nothing and returns `false`.
    ///
    /// Unlike [`deactivate`](Self::deactivate), it does not move the focus — it is called from the
    /// first step of `Esc` (a release that does not go through the mode), so it does not take the
    /// focus away from the list or the tree.
    pub fn release_held_filter(state: &mut WindowState, _window: HWND) -> bool {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let Some(tab_index) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab_index())
        else {
            return false;
        };
        let had = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .and_then(|p| p.tabs.get_mut(tab_index))
            .is_some_and(|t| t.held_filter.take().is_some());
        if !had {
            return false;
        }
        if let Some(lv) = Self::list_view_at(state, pane_index, tab_index) {
            lv.set_filter(None);
        }
        // The filter came off, so cancel the metadata scan if it is no longer needed (#2572).
        MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
        RolesController::seed_roles_updater_for_pane(state, pane_index);
        StatusUiController::update_status_bar(state);
        true
    }

    /// Sets / releases the held filter (#1347) (the command `toggle-held-filter`).
    ///
    /// The order of the decision is "typing → held → anything else". In Filter mode with the origin
    /// being the active displayed tab, **moves the current matching term into the hold**
    /// regardless of whether there is a hold (clears it if empty) — if, while retyping over the
    /// held term, it looked only at the hold and released it, the list would return to all items
    /// with the matching term still in the input field. If not typing but held, release. If
    /// neither, enter filter mode (the same as `/`; then hold with `Shift+Enter`).
    pub fn toggle_held_filter(state: &mut WindowState, window: HWND) {
        if Self::is_active(state) && Self::origin_is_displayed(state) {
            Self::hold_current_query(state, window);
            return;
        }
        if Self::active_held_filter(state).is_some() {
            Self::release_held_filter(state, window);
            return;
        }
        Self::activate(state, window);
    }

    /// The held filter (#1347) of the active pane's displayed tab. Used by the status bar and the
    /// command's check display.
    pub fn active_held_filter(state: &WindowState) -> Option<&str> {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        pane.active_tab().held_filter.as_deref()
    }

    /// Extracts the matching term of the held filter (#1347) as a mask that also applies to copy /
    /// move with folders selected and to the under-folder computation of folder sizes (#2229).
    ///
    /// Returns `Some` only when the setting `[filter] held_scopes_operations` (off by default) is
    /// on and a held filter is set. The caller passes the mask obtained here as is to
    /// [`TransferSource::with_subtree`](crate::application::job_manager::TransferSource::with_subtree)
    /// and the like.
    ///
    /// If the held term consists only of tokens that need I/O such as `content:` / `tag:`, so that
    /// not a single condition remains
    /// ([`ItemCondition::parse_for_listing`](crate::application::item_condition::ItemCondition::parse_for_listing)
    /// drops them all), the list side does not filter and shows all items — returning it as a mask
    /// anyway would leave only the operation's targets empty because of a held term that has no
    /// effect on the list. It is decided with the same interpretation as the list's
    /// [`set_filter_impl`](crate::application::item_model::ItemModel).
    ///
    /// A held term that contains a metadata condition (`width:` / `title:` etc., #2572) is also
    /// returned as a mask. The operation side's expansion (`SubtreeMask`) reads and evaluates the
    /// items one by one on the job's thread (#2577). If the decision used `ItemCondition::parse`
    /// (which drops metadata), a held term of only `width:>1920` would look like "no condition",
    /// and the operation would carry all items although the list is filtered.
    pub fn held_scope_mask(state: &WindowState) -> Option<String> {
        let held = Self::active_held_filter(state)?;
        let scoped = state
            .services
            .config_repository
            .as_ref()
            .is_some_and(|repo| repo.load().held_filter_scopes_operations());
        if !scoped {
            return None;
        }
        if crate::application::item_condition::ItemCondition::parse_for_listing(held)
            .condition
            .is_empty()
        {
            return None;
        }
        Some(held.to_string())
    }

    /// The body of [`deactivate`](Self::deactivate). If `focus_list` is false, the focus is not
    /// moved.
    ///
    /// What gets cleared is **the origin's list** (#2216). Applying it to the active pane's list
    /// would, when `Esc` is pressed after moving to another pane during the mode, clear the
    /// opposite side (which has no filter) and leave the origin side filtered with no display in
    /// the band. When the origin cannot be looked up (right after the origin's tab was closed; in
    /// tests, the pinning of #1442, which clears a list filtered without going through the mode
    /// by "Up", is this case), apply it to the active pane's displayed tab — clearing a list that
    /// has no filter is harmless.
    fn deactivate_inner(state: &mut WindowState, window: HWND, focus_list: bool) {
        let target = Self::resolve_origin(state)
            .map(|o| (o.pane_index, o.tab_index, o.displayed))
            .or_else(|| Self::active_tab_location(state).map(|(p, t)| (p, t, true)));
        if let Some((pane_index, tab_index, displayed)) = target {
            // Clear the model's filter — but if that tab has a held filter (#1347), return to the
            // held term instead of showing all items (the hold is not released by Esc or by
            // dismissing the input).
            let held = state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .and_then(|p| p.tabs.get(tab_index))
                .and_then(|t| t.held_filter.clone());
            if let Some(lv) = Self::list_view_at(state, pane_index, tab_index) {
                // While held, folders are exempt from matching (#2229). Showing all items
                // (held=None) can stay with set_filter.
                match held.as_deref() {
                    Some(q) => lv.set_held_filter(q),
                    None => lv.set_filter(None),
                }
            }
            // Clearing (or returning to the held term) changes whether the metadata scan is needed
            // (#2572).
            MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
            // All items are shown again, so re-seed the role resolution that was seeded with the
            // old filtered display list for all items (#642).
            if displayed {
                RolesController::seed_roles_updater_for_pane(state, pane_index);
            }
        }
        // Return the mode, then restore the Omnibar display to the current path (mode==Breadcrumb,
        // so refresh's path-overwrite guard does not apply).
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        state.ui.ui_components.omnibar_origin = None;
        if focus_list {
            Self::restore_path_mode(state);
        } else {
            Self::restore_path_display(state);
        }
        StatusUiController::update_status_bar(state);
    }

    /// The common restore processing when returning from an input mode to breadcrumb mode. Removes
    /// the cue banner, restores the current path to the breadcrumb / Omnibar and returns the focus
    /// to the list. Before calling, set `omnibar_mode` back to [`OmnibarMode::Breadcrumb`] (so as
    /// to pass refresh's path-overwrite guard).
    fn restore_path_mode(state: &mut WindowState) {
        Self::restore_path_display(state);
        if let Some(lv) = Self::active_list_view(state) {
            lv.set_focus();
        }
    }

    /// Does **only the display restore** part of [`restore_path_mode`](Self::restore_path_mode).
    ///
    /// It does not move the focus, so it can be called from a restore triggered by focus loss
    /// (`CBN_KILLFOCUS`). Moving the focus to the list there would take the focus back from where
    /// the user clicked.
    fn restore_path_display(state: &mut WindowState) {
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.set_cue_banner(None);
        }
        // Visibility has already been settled by the caller's set_mode.
        StatusUiController::refresh_address_drive_bar(state, true);
    }

    /// When the COMBOBOX loses focus during edit mode (#676).
    ///
    /// Discards the input and returns to the breadcrumb (the same as Explorer / Files). The focus
    /// has already moved elsewhere, so it is not taken back.
    pub fn on_edit_focus_lost(state: &mut WindowState, window: HWND) {
        if state.ui.ui_components.omnibar_mode != OmnibarMode::Edit {
            return;
        }
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        Self::restore_path_display(state);
    }

    /// Dismisses the transient modes bound to the active pane (Command / Tabs / Go).
    ///
    /// Call this before an **entry point that moves the active pane** (focus switching to the
    /// opposite pane, #1404) moves it. Filter / Search / Mark are bound to the origin's list
    /// ([`OmnibarOrigin`]), so they are not dismissed when the pane moves — the opposite side can
    /// be operated while looking at the filtered list (#2216). TreeFilter acts on the one shared
    /// tree in the window, so it is not dismissed regardless of the pane (#1447). Command / Tabs /
    /// Go are candidate dropdowns, and moving only the active pane would leave the candidates in
    /// the band, so they are dismissed. The classification is an exhaustive `match` in
    /// [`mode_binding`](Self::mode_binding), so adding a mode does not compile until "what it is
    /// bound to" is decided there.
    pub fn dismiss_pane_unbound_modes(state: &mut WindowState, window: HWND) {
        let mode = state.ui.ui_components.omnibar_mode;
        if Self::is_transient(mode) && Self::mode_binding(mode) == ModeBinding::Pane {
            Self::fold_current_mode(state, window);
        }
    }

    /// Dismisses the transient input modes (Filter / TreeFilter / Command / Search / Mark / Tabs)
    /// unless they are `keep`.
    ///
    /// Only one mode is set at a time (`omnibar_mode` is a single value), so "dismiss everything
    /// other than `keep`" is the same as "dismiss if the current mode is not `keep`". Each
    /// `activate_*` calls it with its own mode as `keep` — it does not dismiss itself, and keeps
    /// the input via `already`. An entry point from outside the modes that "dismisses whatever the
    /// current mode is and then proceeds" (feeding a filter from a preset, #1356) passes through
    /// here via `activate`.
    ///
    /// With `dismiss_*_if_active` lined up per entry point, every added mode would cause an
    /// omission (#1392 dropped `Tabs` in two places, and #2219 found `activate_command` missing
    /// Search). The table of how to dismiss is in one place, the exhaustive `match` of
    /// [`fold_current_mode`](Self::fold_current_mode), and adding a mode does not compile until it
    /// is decided there.
    ///
    /// Edit is not a transient mode (`is_transient`), so it is not dismissed regardless of `keep`
    /// — `deactivate_edit` only discards the input, and the following `set_mode` and
    /// `set_path("")` do the same cleanup. In addition, `deactivate_edit` moves the focus to the
    /// list through `restore_path_mode`, so passing it through would add one more round trip in
    /// which the immediately following `activate_*` returns the focus to the band (when entering
    /// Edit from Filter and the like in the opposite direction, the other side's cleanup causes the
    /// same round trip. That is as before, and here it is merely not increased).
    fn dismiss_transient_modes_except(state: &mut WindowState, window: HWND, keep: OmnibarMode) {
        let mode = state.ui.ui_components.omnibar_mode;
        if mode != keep && Self::is_transient(mode) {
            if mode == OmnibarMode::TreeFilter {
                // The cleanup for moving to the next mode does not send the focus to the tree
                // (#1447). Sending it would change `last_focused_pane` to TreeView through the
                // synchronous `ILVN_GOT_FOCUS`, and a palette opened from the list with `:` would
                // drop the list-oriented commands from its candidates. Only `Esc`
                // (`fold_current_mode`) returns the focus to the tree.
                Self::deactivate_tree_filter_inner(state, window, false);
            } else {
                Self::fold_current_mode(state, window);
            }
        }
    }

    /// Whether this is a transient input mode (Filter / TreeFilter / Command / Search / Mark /
    /// Tabs).
    ///
    /// Breadcrumb is the default appearance and Edit is "the other appearance of the same band"
    /// (the doc of [`OmnibarMode`]); neither is something to dismiss when entering another mode.
    /// The `match` is exhaustive, so adding a mode does not compile until "whether the activate
    /// functions dismiss it" is decided here.
    fn is_transient(mode: OmnibarMode) -> bool {
        match mode {
            OmnibarMode::Breadcrumb | OmnibarMode::Edit => false,
            OmnibarMode::Filter
            | OmnibarMode::TreeFilter
            | OmnibarMode::Command
            | OmnibarMode::Search
            | OmnibarMode::Mark
            | OmnibarMode::Tabs
            | OmnibarMode::Go => true,
        }
    }

    /// What a mode is bound to ([`ModeBinding`]).
    ///
    /// - [`Origin`](ModeBinding::Origin) (Filter / Search / Mark): the input acts on the origin's
    ///   list. It is **not dismissed when the active pane moves** (the opposite side can be
    ///   operated while looking at the filtered list, #2216), and instead is **dismissed when the
    ///   origin's list disappears or moves to another place** (`on_model_rebuilt` /
    ///   `dismiss_if_origin_gone`).
    /// - [`Pane`](ModeBinding::Pane) (Command / Tabs / Go): these are candidate dropdowns that do
    ///   not act on the list, so the reverse — dismissed when the pane moves, and not dismissed by
    ///   a re-listing of the origin.
    /// - [`Tree`](ModeBinding::Tree) (TreeFilter, #1447): the target is the one shared tree in the
    ///   window. Not dismissed by a pane switch, nor by a rebuild or disappearance of the origin.
    /// - [`Unbound`](ModeBinding::Unbound) (Breadcrumb / Edit): not something to dismiss in the
    ///   first place (`is_transient`).
    ///
    /// These three places (the pane-switch classification, the origin-disappearance gatekeeper and
    /// the re-listing gatekeeper) used to be separate, non-exhaustive `matches!`, so adding a mode
    /// passed silently (the same kind as dropping `Tabs` in #1392).
    fn mode_binding(mode: OmnibarMode) -> ModeBinding {
        match mode {
            OmnibarMode::Breadcrumb | OmnibarMode::Edit => ModeBinding::Unbound,
            OmnibarMode::Command | OmnibarMode::Tabs | OmnibarMode::Go => ModeBinding::Pane,
            OmnibarMode::Filter | OmnibarMode::Search | OmnibarMode::Mark => ModeBinding::Origin,
            OmnibarMode::TreeFilter => ModeBinding::Tree,
        }
    }

    /// Dismisses the current mode and returns to the breadcrumb. The table of per-mode cleanup
    /// (`deactivate_*`) is here (#2219 / #2225). `Esc` (`KeyboardHandler::handle_escape_key`) just
    /// calls this once; the activate functions come here through
    /// `dismiss_transient_modes_except`, and the switch to the opposite pane through
    /// [`dismiss_pane_unbound_modes`](Self::dismiss_pane_unbound_modes).
    ///
    /// Only the route that dismisses when the origin's list disappears or moves is held separately
    /// by `fold_pane_bound_mode` — there the caller chooses whether to return the focus to the
    /// list (`focus_list`), so it calls `deactivate_*_inner` directly. Its targets are limited to
    /// the modes that [`mode_binding`](Self::mode_binding) classifies as
    /// [`Origin`](ModeBinding::Origin), and that `match` is exhaustive too.
    ///
    /// Returns `true` if it dismissed something. Breadcrumb has nothing to dismiss, so it does
    /// nothing and returns `false` — `Esc` uses this to tell "consumed by clearing the mode" from
    /// "proceed to the exit confirmation".
    pub fn fold_current_mode(state: &mut WindowState, window: HWND) -> bool {
        match state.ui.ui_components.omnibar_mode {
            OmnibarMode::Breadcrumb => return false,
            OmnibarMode::Edit => Self::deactivate_edit(state, window),
            OmnibarMode::Filter => Self::deactivate(state, window),
            OmnibarMode::TreeFilter => Self::deactivate_tree_filter(state, window),
            OmnibarMode::Command => Self::deactivate_command(state, window),
            OmnibarMode::Search => Self::deactivate_search(state, window),
            OmnibarMode::Mark => Self::deactivate_mark(state, window),
            OmnibarMode::Tabs => Self::deactivate_tabs(state, window),
            OmnibarMode::Go => Self::deactivate_go(state, window),
        }
        true
    }

    // ===== Tree filter (#1447 / OmnibarMode::TreeFilter) =====

    /// The entry point for `/`. If the tree has the focus (and the tree is shown), enters the tree
    /// filter ([`activate_tree_filter`](Self::activate_tree_filter)); otherwise enters the list
    /// filter ([`activate`](Self::activate)).
    ///
    /// The dispatch criterion is `last_focused_pane` (chosen the same way as for commands that
    /// "take a target", such as delete and copy).
    pub fn activate_for_focus(state: &mut WindowState, window: HWND) {
        let tree_focused = state.ui.layout_state.show_tree_view
            && state.ui.layout_state.last_focused_pane == FocusedPane::TreeView;
        if tree_focused {
            Self::activate_tree_filter(state, window);
        } else {
            Self::activate(state, window);
        }
    }

    /// Whether this is tree filter mode.
    pub fn is_tree_filter_active(state: &WindowState) -> bool {
        state.ui.ui_components.omnibar_mode == OmnibarMode::TreeFilter
    }

    /// Enters tree filter mode. Empties the Omnibar, shows the cue banner and focuses it. If it is
    /// already in tree filter mode, it only returns the focus to the input field and selects all
    /// (the matching term is kept).
    ///
    /// Unlike Filter, it does not record an origin ([`OmnibarOrigin`]) — the target is the one
    /// shared tree in the window and is not bound to a list's pane or tab
    /// ([`ModeBinding::Tree`]).
    pub fn activate_tree_filter(state: &mut WindowState, window: HWND) {
        // When coming directly from another mode, do not skip the previous mode's cleanup (the
        // same as `activate`).
        Self::dismiss_transient_modes_except(state, window, OmnibarMode::TreeFilter);
        let already = Self::is_tree_filter_active(state);
        Self::set_mode(state, window, OmnibarMode::TreeFilter);
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        if !already {
            ab.set_path("");
            ab.set_cue_banner(Some(&crate::fl!("omnibar-tree-filter-placeholder")));
            // Close the history dropdown if it is shown (to avoid a clash of meaning; the same as
            // Filter).
            ab.close_dropdown();
        }
        ab.set_focus();
        ab.select_all();
    }

    /// Call when the input text changes (`CBN_EDITCHANGE`). Applies the matching term to the tree
    /// and updates icon resolution and the status bar. Whitespace only clears it (shows all
    /// nodes).
    pub fn on_tree_query_changed(state: &mut WindowState) {
        let query = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        let trimmed = query.trim();
        let arg = (!trimmed.is_empty()).then_some(trimmed);
        if let Some(tv) = state.ui.tree_view_state.view.as_ref() {
            tv.set_tree_filter(arg);
        }
        // The visible set changed, so re-seed role resolution (icons) on the display after
        // filtering (the same kind as #642).
        TreeController::submit_role_resolves_for_visible_tree_nodes(state);
        StatusUiController::update_status_bar(state);
    }

    /// Call after the model has been rebuilt by the tree's root rebuild (`rebuild_tree_roots`);
    /// if a tree filter is active, re-applies the input field's matching term to the new model.
    /// Does nothing if the mode differs.
    pub fn reapply_tree_filter(state: &mut WindowState) {
        if Self::is_tree_filter_active(state) {
            Self::on_tree_query_changed(state);
        }
    }

    /// Moves the focus to the tree while keeping the filter (`Enter` / `Shift+Enter`; the mode
    /// stays TreeFilter; the same kind as the list Filter's `Enter`).
    pub fn focus_tree_keeping_filter(state: &WindowState) {
        if let Some(tv) = state.ui.tree_view_state.view.as_ref() {
            tv.set_focus();
        }
    }

    /// Call when the tree is hidden (the menu's [Folder Tree], applying the settings). Dismisses
    /// the tree filter if it is active (#1447).
    ///
    /// [`ModeBinding::Tree`] is a classification that is dismissed neither by a pane switch nor by
    /// a list rebuild, so the route where the tree itself disappears dismisses it explicitly here.
    /// If it were left, keystrokes in the band would filter an invisible tree, and `Enter` /
    /// `Esc` would send the focus to the hidden tree and the key input would be swallowed. The
    /// caller returns the focus to the list, so it is not moved here.
    pub fn dismiss_tree_filter_for_hidden_tree(state: &mut WindowState, window: HWND) {
        if Self::is_tree_filter_active(state) {
            Self::deactivate_tree_filter_inner(state, window, false);
        }
    }

    /// Leaves tree filter mode (back to path mode). Clears the filter, restores the current path to
    /// the Omnibar, returns the focus to the tree and shows the current location.
    pub fn deactivate_tree_filter(state: &mut WindowState, window: HWND) {
        Self::deactivate_tree_filter_inner(state, window, true);
    }

    /// The body of [`deactivate_tree_filter`](Self::deactivate_tree_filter). If `focus_tree` is
    /// false, the focus is not moved. It does not touch `omnibar_origin` (TreeFilter does not use
    /// an origin).
    fn deactivate_tree_filter_inner(state: &mut WindowState, window: HWND, focus_tree: bool) {
        if let Some(tv) = state.ui.tree_view_state.view.as_ref() {
            tv.set_tree_filter(None);
        }
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        Self::restore_path_display(state);
        if focus_tree {
            Self::focus_tree_keeping_filter(state);
        }
        // Show the current location, which was hidden during filtering, in the tree that is back to
        // showing all nodes. However, do not realign while the tree selection is locked (#1898) —
        // the node chosen by filtering is the locked selection, and returning to the current
        // location would take it away.
        if !TreeController::is_locked(state) {
            TreeController::sync_tree_with_current_path(state, window);
        }
        TreeController::submit_role_resolves_for_visible_tree_nodes(state);
        StatusUiController::update_status_bar(state);
    }

    // ===== Command palette (#42 / OmnibarMode::Command) =====

    /// Starts the command palette. Empties the Omnibar and shows all commands as candidates in the
    /// dropdown.
    pub fn activate_command(state: &mut WindowState, window: HWND) {
        // When transitioning from a state in which a filter is active (the route where '/' filter
        // → Enter returns to the list and stays in Filter mode), run the previous mode's cleanup
        // first. Neglecting this means `lv.set_filter(None)` is not reached in deactivate_command()
        // after Command overwrites it, and the list stays hidden in the filtered state although in
        // Path mode. The same goes for the other modes (Search was being dropped: #2219).
        Self::dismiss_transient_modes_except(state, window, OmnibarMode::Command);
        Self::set_mode(state, window, OmnibarMode::Command);
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.set_path("");
            ab.set_cue_banner(Some(&crate::fl!("omnibar-command-placeholder")));
            ab.set_focus();
            ab.select_all();
        }
        // User commands that can be named (#1344) are resolved **only once, when opened**
        // (`ConfigRepository::load` has no cache, and calling it on every keystroke would run
        // reading config.toml and TOML parsing on the UI thread).
        state.ui.ui_components.omnibar_user_commands = Self::resolve_user_commands(state);
        // An empty query = feed all commands as candidates.
        Self::populate_command_candidates(state, "");
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.show_dropdown();
        }
    }

    /// Call when the input changes in command mode (`CBN_EDITCHANGE`). Fuzzy-filters by the
    /// matching term and updates the candidate dropdown.
    pub fn on_command_query_changed(state: &mut WindowState) {
        let query = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        Self::populate_command_candidates(state, query.trim());
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.show_dropdown();
        }
    }

    /// Executes the currently selected command (the first one if none is selected). Leaves command
    /// mode, then passes the id to [`CommandHandler`] to join the existing dispatch.
    ///
    /// **It calls the dispatcher directly instead of sending `WM_COMMAND` to its own window**
    /// (#1896). This holds `&mut WindowState`, and sending would make the receiving side's
    /// `WM_COMMAND` arm create another `&mut WindowState` from `GWLP_USERDATA`, overlapping
    /// exclusive references. One of the entry points (the candidate click's `CBN_SELENDOK`) is
    /// already inside `CommandHandler::handle`, so sending would also have meant sending
    /// `WM_COMMAND` from within `WM_COMMAND`.
    ///
    /// Only user commands (#1344) skip the command id and call
    /// [`UserCommandController::run_by_alias`] **by alias**. The candidates are a snapshot taken
    /// when the palette was opened, and the config can be edited externally before we get here —
    /// if the sort-order index were sent, then when a different registration has taken the same
    /// position, an external process different from the one chosen on screen would be launched.
    ///
    /// **When a command runs, the focus is always on the list** (#2079 / #2087). It first goes
    /// through [`deactivate_command`](Self::deactivate_command) → `restore_path_mode` →
    /// `lv.set_focus()`; the real `SetFocus` raises `WM_SETFOCUS` → `ILVN_GOT_FOCUS`
    /// (`notify_parent` is `SendMessageW`) **synchronously**, and `handle_got_focus` sets
    /// `last_focused_pane = ListView`, and only then is `CommandHandler::handle` called. A command
    /// via the palette therefore always targets **the list's selection**, even if the focus was on
    /// the tree before the palette was opened — not making `Scope::List` a listing condition must
    /// not be taken as the ground for "it reaches the tree selection". The order (focus restore →
    /// execution) is pinned by the test below, and the `GOT_FOCUS` → `last_focused_pane` side is
    /// held by `listview_notify_handler::handle_got_focus`.
    ///
    /// [`UserCommandController::run_by_alias`]: crate::presentation::windows::window_state::UserCommandController::run_by_alias
    pub fn execute_selected_command(state: &mut WindowState, window: HWND) {
        use crate::presentation::command_registry::PaletteTarget;

        let sel = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .and_then(|ab| ab.get_cur_sel())
            .unwrap_or(0);
        let target = state
            .ui
            .ui_components
            .omnibar_command_results
            .get(sel)
            .cloned();
        // Dismiss the mode first, then execute (so that the state stays consistent even if the
        // execution involves navigation and the like).
        Self::deactivate_command(state, window);
        match target {
            Some(PaletteTarget::Builtin(id)) => unsafe {
                crate::presentation::command_handler::CommandHandler::handle(
                    window,
                    state,
                    WPARAM(id),
                    LPARAM(0),
                );
            },
            Some(PaletteTarget::UserCommand(alias)) => {
                super::UserCommandController::run_by_alias(state, &alias, window);
            }
            None => {}
        }
    }

    /// Leaves command mode and returns to path mode. Clears the candidate list, restores the
    /// history and writes the path back.
    pub fn deactivate_command(state: &mut WindowState, window: HWND) {
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        state.ui.ui_components.omnibar_command_results.clear();
        state.ui.ui_components.omnibar_user_commands.clear();
        // Clean up the list swapped in for the candidates and restore the history dropdown.
        Self::rebuild_history_items(state);
        Self::restore_path_mode(state);
    }

    // ===== Tab list (#1392 / OmnibarMode::Tabs) =====

    /// Opens the tab list. Empties the Omnibar and shows the open tabs (in last-active order,
    /// excluding the current tab) and the closed tabs (#1343) as candidates in the dropdown.
    ///
    /// The container is the same as the command palette's
    /// ([`activate_command`](Self::activate_command)), and the cleanup when coming from another
    /// mode goes through in the same order. The row order and filtering are held by
    /// [`tab_list`](super::tab_list) (rebuilding them here would make only the order on a real
    /// machine differ even though the model's tests pass — the same reason as #1355).
    pub fn activate_tabs(state: &mut WindowState, window: HWND) {
        Self::dismiss_transient_modes_except(state, window, OmnibarMode::Tabs);
        Self::set_mode(state, window, OmnibarMode::Tabs);
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.set_path("");
            ab.set_cue_banner(Some(&crate::fl!("omnibar-tabs-placeholder")));
            ab.set_focus();
            ab.select_all();
        }
        // Build the rows only once, when opened (the doc of `omnibar_tab_rows`).
        state.ui.ui_components.omnibar_tab_rows =
            super::tab_list::collect_rows(&state.ui.pane_manager);
        Self::populate_tab_candidates(state, "");
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.show_dropdown();
        }
    }

    /// Call when the input changes in tab list mode (`CBN_EDITCHANGE`). Filters by the matching
    /// term and updates the candidate dropdown.
    pub fn on_tabs_query_changed(state: &mut WindowState) {
        let query = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        Self::populate_tab_candidates(state, query.trim());
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.show_dropdown();
        }
    }

    /// Jumps to the currently selected row (the first one if none is selected). After dismissing
    /// the mode, for an open tab calls [`tab_ops::jump_to_tab`], and for a closed tab takes out the
    /// record and passes it to [`tab_ops::reopen_closed_entry`].
    ///
    /// What a row holds is an identity, and **it is looked up again here** — if that tab has
    /// disappeared through an `AppMessage` that arrived while it was open (the auto-close of #1991
    /// and the like), nothing is done. For a closed tab too, it is called off if the record at
    /// `index` has a path different from the one shown (doing nothing is more correct than opening
    /// a place different from the row that was shown. The same rule as the history list #1389).
    ///
    /// It dismisses first for the same reason as the command palette — `restore_path_mode`
    /// returns the focus to the list before the switch begins, so the focus move after the switch
    /// (`TabFocus::ContentView`) does not end up in the form "the focus stays on a hidden list".
    ///
    /// [`tab_ops::jump_to_tab`]: crate::presentation::keyboard::tab_ops::jump_to_tab
    /// [`tab_ops::reopen_closed_entry`]: crate::presentation::keyboard::tab_ops::reopen_closed_entry
    pub fn execute_selected_tab(state: &mut WindowState, window: HWND) {
        use super::tab_list::{TabTarget, resolve_open};
        use crate::presentation::keyboard::tab_ops;

        let sel = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .and_then(|ab| ab.get_cur_sel())
            .unwrap_or(0);
        let target = state.ui.ui_components.omnibar_tab_results.get(sel).cloned();
        Self::deactivate_tabs(state, window);
        match target {
            Some(TabTarget::Open { pane_id, view_id }) => {
                if let Some((pane_index, tab_index)) =
                    resolve_open(&state.ui.pane_manager, pane_id, view_id)
                {
                    unsafe { tab_ops::jump_to_tab(state, window, pane_index, tab_index) };
                }
            }
            Some(TabTarget::Closed { index, path }) => {
                let still_there = state
                    .ui
                    .pane_manager
                    .closed_tabs()
                    .iter_recent_first()
                    .any(|(i, closed)| i == index && closed.path == path);
                if !still_there {
                    return;
                }
                let Some(closed) = state.ui.pane_manager.remove_closed_tab(index) else {
                    return;
                };
                let pane_index = state.ui.pane_manager.active_pane_index();
                unsafe { tab_ops::reopen_closed_entry(state, window, pane_index, closed) };
            }
            None => {}
        }
    }

    /// Leaves tab list mode and returns to the breadcrumb. Clears the candidates, restores the
    /// history dropdown and writes the path back (the same kind as `deactivate_command`).
    pub fn deactivate_tabs(state: &mut WindowState, window: HWND) {
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        state.ui.ui_components.omnibar_tab_results.clear();
        state.ui.ui_components.omnibar_tab_rows.clear();
        Self::rebuild_history_items(state);
        Self::restore_path_mode(state);
    }

    /// Filters the rows from when it was opened (`omnibar_tab_rows`), swaps the COMBOBOX's
    /// candidate list and syncs `omnibar_tab_results` in display order.
    fn populate_tab_candidates(state: &mut WindowState, query: &str) {
        use super::tab_list::filter_rows;

        let rows = filter_rows(query, &state.ui.ui_components.omnibar_tab_rows);
        state.ui.ui_components.omnibar_tab_results =
            rows.iter().map(|r| r.target.clone()).collect();
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.clear_items();
            for row in &rows {
                ab.add_plain_item(&row.label);
            }
        }
    }

    // ===== Go to location (#1425 / OmnibarMode::Go) =====

    /// Enters go-to-location mode (#1425). The container and the flow are the same as the tab list
    /// ([`activate_tabs`](Self::activate_tabs)), and the candidates are built by
    /// [`goto_list`](super::goto_list).
    pub fn activate_go(state: &mut WindowState, window: HWND) {
        Self::dismiss_transient_modes_except(state, window, OmnibarMode::Go);
        Self::set_mode(state, window, OmnibarMode::Go);
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.set_path("");
            ab.set_cue_banner(Some(&crate::fl!("omnibar-go-placeholder")));
            ab.set_focus();
            ab.select_all();
        }
        // Build the rows only once, when opened (the doc of `omnibar_go_rows`).
        let sources = Self::gather_go_sources(state);
        state.ui.ui_components.omnibar_go_rows = super::goto_list::collect_rows(&sources);
        Self::populate_go_candidates(state, "");
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.show_dropdown();
        }
    }

    /// Gathers the candidate sources. **It makes no query that could cause a wait for a
    /// response** — it runs on the UI thread every time the mode opens, so it does not look up
    /// volume labels (`GetVolumeInformationW`) or the shell display names of pins
    /// (`pinned_display_name`) (a network drive or NAS stalls for tens of seconds). Drives are
    /// only the enumeration of letters (`GetLogicalDrives`), and standard folders are only the real
    /// paths of known folders (existence is not checked; the same as `AppAliasSources::builtin`)
    /// and display names from a lookup table built just once.
    fn gather_go_sources(state: &WindowState) -> super::goto_list::GotoSources {
        use super::NavigationController;
        use super::goto_list::{BuiltinSource, DriveSource, GotoSources};
        use crate::application::location_alias::{AliasSources, BuiltinFolder};
        use crate::domain::virtual_path::VirtualPath;

        let services = &state.services;
        let history = &services.history_manager;
        // The "place it enters" written alongside a drive row is found by the same rule as
        // `navigate_to_drive` at commit time (`drive_entry_target`). The settings are loaded only
        // once, when opened.
        let remember = services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default()
            .remember_drive_dirs();
        let current = state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();
        let drives = services
            .file_system
            .list_drives()
            .unwrap_or_default()
            .into_iter()
            .map(|root| {
                let root_path = VirtualPath::from_string(&root);
                let remembered = NavigationController::drive_memory_key(&root_path)
                    .and_then(|c| history.drive_dir(c))
                    .map(|dir| VirtualPath::from_string(&dir));
                let target = NavigationController::drive_entry_target(
                    &root_path, &current, remembered, remember,
                );
                let entry = (target != root_path).then(|| target.to_canonical_url());
                DriveSource { root, entry }
            })
            .collect();
        let alias_sources =
            crate::presentation::location_alias_sources::AppAliasSources::new(Vec::new());
        let builtin = BuiltinFolder::ALL
            .into_iter()
            .filter_map(|folder| {
                let path = alias_sources.builtin(folder)?;
                let name = crate::infrastructure::known_folder_names::localized_name(
                    std::path::Path::new(&path),
                );
                Some(BuiltinSource { folder, path, name })
            })
            .collect();
        GotoSources {
            registered: services.registered_folder_manager.get(),
            pinned: services
                .cloud_fs
                .pinned_folder_manager()
                .map(|m| m.get())
                .unwrap_or_default(),
            drives,
            builtin,
            history: history.get_history().unwrap_or_default(),
        }
    }

    /// Call when the input changes in go-to-location mode (`CBN_EDITCHANGE`).
    pub fn on_go_query_changed(state: &mut WindowState) {
        let query = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        Self::populate_go_candidates(state, query.trim());
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.show_dropdown();
        }
    }

    /// Moves to the location of the currently selected row (the first one if none is selected).
    /// It dismisses the mode before moving for the same reason as
    /// [`execute_selected_tab`](Self::execute_selected_tab). The destination pane is the active one
    /// at that moment. If there are no candidates, it only dismisses.
    ///
    /// What a row points at is a string (a path) or a drive letter, so even if the candidate
    /// sources change while it is open, it does not jump to a different place. For a place that
    /// has vanished, ordinary navigation returns "Path not found".
    pub fn execute_selected_go(state: &mut WindowState, window: HWND) {
        use super::NavigationController;
        use super::goto_list::GotoTarget;
        use crate::domain::virtual_path::VirtualPath;

        let sel = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .and_then(|ab| ab.get_cur_sel())
            .unwrap_or(0);
        let target = state.ui.ui_components.omnibar_go_results.get(sel).cloned();
        Self::deactivate_go(state, window);
        let pane_index = state.ui.pane_manager.active_pane_index();
        match target {
            // Bookmarks, standard folders and history. For an ID-based cloud service (GD / Box)
            // that is not signed in, insert the sign-in confirmation as with Enter in the address
            // field (after signing in, it moves there).
            Some(GotoTarget::Path(path)) => {
                let target = VirtualPath::from_string(&path);
                if crate::presentation::keyboard::KeyboardHandler::confirm_id_based_login(
                    state, window, &target,
                ) {
                    return;
                }
                NavigationController::navigate_to_path(
                    state,
                    window,
                    pane_index,
                    target,
                    Some(String::new()),
                );
            }
            // A pin opens the same way as the Home Pinned list (the sign-in confirmation for a
            // service root, the #1350 entry for a drive root).
            Some(GotoTarget::Pinned(path)) => {
                crate::presentation::windows::listview_notify_handler::open_pinned_listing_item(
                    state, window, pane_index, &path,
                );
            }
            Some(GotoTarget::Drive(letter)) => NavigationController::navigate_to_drive(
                state,
                window,
                pane_index,
                VirtualPath::from_string(&format!("{letter}:\\")),
            ),
            None => {}
        }
    }

    /// Leaves go-to-location mode and returns to the breadcrumb (the same kind as
    /// `deactivate_tabs`).
    pub fn deactivate_go(state: &mut WindowState, window: HWND) {
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        state.ui.ui_components.omnibar_go_results.clear();
        state.ui.ui_components.omnibar_go_rows.clear();
        Self::rebuild_history_items(state);
        Self::restore_path_mode(state);
    }

    /// Filters the rows from when it was opened (`omnibar_go_rows`), swaps the COMBOBOX's
    /// candidate list and syncs `omnibar_go_results` in display order.
    fn populate_go_candidates(state: &mut WindowState, query: &str) {
        let rows = super::goto_list::filter_rows(query, &state.ui.ui_components.omnibar_go_rows);
        state.ui.ui_components.omnibar_go_results = rows.iter().map(|r| r.target.clone()).collect();
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.clear_items();
            for row in &rows {
                ab.add_plain_item(&row.label);
            }
        }
    }

    // ===== Search (#649 / OmnibarMode::Search) =====

    /// Whether search mode (#649) is active.
    pub fn is_search_active(state: &WindowState) -> bool {
        state.ui.ui_components.omnibar_mode == OmnibarMode::Search
    }

    /// Starts search mode. Empties the Omnibar, shows the cue banner and focuses it. If it is
    /// already in search mode and the origin is the current list, it only returns the focus to the
    /// input field (the search term being typed is kept). If pressed after moving to another pane,
    /// it rebinds (the same as [`activate`](Self::activate)).
    pub fn activate_search(state: &mut WindowState, window: HWND) {
        // When transitioning from another mode, run the previous mode's cleanup first (the same
        // reason as activate_command: do not skip clearing the filter or cleaning up the command
        // candidates).
        Self::dismiss_transient_modes_except(state, window, OmnibarMode::Search);
        let already = Self::is_search_active(state) && Self::origin_is_displayed(state);
        if Self::is_search_active(state) && !already {
            Self::deactivate_search_inner(state, window, false);
        }
        Self::set_mode(state, window, OmnibarMode::Search);
        // Record the origin so that the search term is kept across a same-directory refresh.
        if !already {
            state.ui.ui_components.omnibar_origin = Self::capture_origin(state);
        }
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        if !already {
            ab.set_path("");
            ab.set_cue_banner(Some(&crate::fl!("omnibar-search-placeholder")));
            // Close the history dropdown if it is shown while typing a search term (to avoid a
            // clash of meaning).
            ab.close_dropdown();
        }
        ab.set_focus();
        ab.select_all();
    }

    /// Runs the search with the search condition being typed (confirmed with Enter). Dismisses
    /// search mode, then navigates to `search://{origin_folder}?q={search_term}...` (joining the
    /// #482 foundation). The input is interpreted by the token grammar, as in
    /// `report type:image after:2026-01-01` (#650). If not a single condition can be taken (only
    /// whitespace, etc.), it only clears.
    ///
    /// Both the origin and the destination are **the pane where the mode was started** (#2216).
    /// Even if the opposite pane is clicked while typing the search term, the commit opens on the
    /// side where it was started. If the origin's tab no longer exists, it only clears.
    pub fn execute_search(state: &mut WindowState, window: HWND) {
        let text = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        let query = crate::domain::virtual_path::SearchQuery::parse_omnibar_text(&text);
        if query.is_empty() {
            Self::deactivate_search(state, window);
            return;
        }
        // Stop an unreadable regular expression (a forgotten closing of `m/^img`, etc.) here
        // (#1444). `NameMatcher::parse` falls to a partial match, so going on would just return
        // 0 items after scanning everything under the base, with no clue to the user that a `/` is
        // missing. As with committing a mark (`execute_mark`), report the reason with a toast and
        // have the user retype without dismissing the mode. **The instant filter, which is
        // evaluated on every keystroke, is excluded** — it has no commit point and the hidden rows
        // are visible on the spot, so it falls silently.
        if let Err(e) = NameMatcher::try_parse(&query.term) {
            Self::toast_name_pattern_error(state, &e);
            return;
        }
        if Self::refuse_unreadable_exclude(state, &text) {
            return;
        }
        let target = Self::resolve_origin(state).and_then(|origin| {
            // If the origin's tab is hidden (normally the mode has been dismissed by the rebuild on
            // a tab switch), there is nowhere to open.
            if !origin.displayed {
                return None;
            }
            let current = state
                .ui
                .pane_manager
                .panes
                .get(origin.pane_index)?
                .tabs
                .get(origin.tab_index)?
                .navigator
                .get_current_path();
            Some((origin.pane_index, search_target(current, query)))
        });
        // Dismiss the mode first, then navigate (the same policy as execute_selected_command).
        Self::deactivate_search(state, window);
        if let Some((pane_index, target)) = target {
            NavigationController::navigate_to_path(state, window, pane_index, target, None);
        }
    }

    /// Searches for empty folders under the current folder (#941). Started from the Tools menu /
    /// command palette, it navigates directly to `search://{current_folder}?empty=folders` (it does
    /// not enter the Omnibar, because the condition is fixed and there is nothing to type).
    ///
    /// The results are only the outermost empty folders, and they have real-entity paths. They can
    /// be multi-selected and deleted as they are.
    pub fn search_empty_folders(state: &mut WindowState, window: HWND) {
        let query = crate::domain::virtual_path::SearchQuery {
            empty_folders: true,
            ..Default::default()
        };
        let idx = state.ui.pane_manager.active_pane_index();
        // If the current location is already a search result, inherit its base (to prevent nesting
        // of `search://`).
        let Some(target) = state
            .ui
            .pane_manager
            .panes
            .get(idx)
            .map(|p| search_target(p.get_current_path(), query))
        else {
            return;
        };
        NavigationController::navigate_to_path(state, window, idx, target, None);
    }

    /// The subfolder flattening toggle (#1424). Moves to `search://{current_folder}?flatten=1`,
    /// which merges all items under the current folder into one sheet, or returns to the original
    /// folder if the flattened display is already shown. As with
    /// [`search_empty_folders`](Self::search_empty_folders), it navigates directly without entering
    /// the Omnibar.
    pub fn toggle_flatten(state: &mut WindowState, window: HWND) {
        let idx = state.ui.pane_manager.active_pane_index();
        let Some(target) = state
            .ui
            .pane_manager
            .panes
            .get(idx)
            .map(|p| flatten_toggle_target(p.get_current_path()))
        else {
            return;
        };
        NavigationController::navigate_to_path(state, window, idx, target, None);
    }

    /// Searches with the condition of a saved filter (#1451). It does not enter an Omnibar mode,
    /// and moves directly to `search://` from the active pane's current location (the same form as
    /// [`search_empty_folders`](Self::search_empty_folders) — because there is nothing fixed to
    /// type).
    ///
    /// If not a single condition can be taken (a registration of an empty string or only
    /// whitespace), it does nothing. An unreadable name pattern (a forgotten closing of `m/…/`,
    /// etc.) is reported with a toast, as in [`execute_search`](Self::execute_search), and it does
    /// not move.
    pub fn search_with_query(state: &mut WindowState, window: HWND, text: &str) {
        let query = crate::domain::virtual_path::SearchQuery::parse_omnibar_text(text);
        if query.is_empty() {
            return;
        }
        if let Err(e) = NameMatcher::try_parse(&query.term) {
            Self::toast_name_pattern_error(state, &e);
            return;
        }
        if Self::refuse_unreadable_exclude(state, text) {
            return;
        }
        let idx = state.ui.pane_manager.active_pane_index();
        let Some(target) = state
            .ui
            .pane_manager
            .panes
            .get(idx)
            .map(|p| search_target(p.get_current_path(), query))
        else {
            return;
        };
        NavigationController::navigate_to_path(state, window, idx, target, None);
    }

    /// Refuses, with a toast, a commit with an unreadable exclude pattern (a separator in the
    /// middle, as in `exclude:a/b`, #1400). Returns true if it refused.
    ///
    /// As the token grammar's convention has `parse_omnibar_text` drop an unreadable value to "no
    /// condition", going on would line up in the results the things under what the user meant to
    /// exclude, and the user could not see why the exclusion is not working. As with an unreadable
    /// regular expression (#1444), it is reported at the commit point. The wording is shared,
    /// because it is the same mistake in the same grammar as "copy / move with exclusion" (#1406).
    fn refuse_unreadable_exclude(state: &mut WindowState, text: &str) -> bool {
        let Some(pattern) =
            crate::domain::virtual_path::SearchQuery::unreadable_exclude_pattern(text)
        else {
            return false;
        };
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(crate::fl!(
                "error-exclude-pattern-path",
                pattern = pattern
            )));
        }
        true
    }

    /// Leaves search mode and returns to path mode. Restores the current path to the Omnibar and
    /// returns the focus to the list.
    pub fn deactivate_search(state: &mut WindowState, window: HWND) {
        Self::deactivate_search_inner(state, window, true);
    }

    /// The body of [`deactivate_search`](Self::deactivate_search). If `focus_list` is false, the
    /// focus is not moved (when dismissing on the rebuild of an origin that is in the background;
    /// [`on_model_rebuilt`](Self::on_model_rebuilt)).
    fn deactivate_search_inner(state: &mut WindowState, window: HWND, focus_list: bool) {
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        state.ui.ui_components.omnibar_origin = None;
        if focus_list {
            Self::restore_path_mode(state);
        } else {
            Self::restore_path_display(state);
        }
    }

    // ===== Bulk pattern marking (#860 / OmnibarMode::Mark) =====

    /// Whether mark mode (#860) is active.
    pub fn is_mark_active(state: &WindowState) -> bool {
        state.ui.ui_components.omnibar_mode == OmnibarMode::Mark
    }

    /// Starts mark mode (`G`). **Restores the pattern committed last time to the input field and
    /// selects all**. Enter re-applies it as is, and if the user starts typing, the first
    /// keystroke replaces it.
    ///
    /// By putting the remembered pattern in a visible place, the input field, what
    /// `mark-pattern-toggle` acts on can be confirmed here. If it is already in mark mode, it only
    /// returns the focus to the input field (the pattern being typed is kept).
    ///
    /// **Named presets (#1487) are not shown here.** Calling them is the job of the
    /// [`mark_preset_menu`](super::mark_preset_menu) popup — the reasons (they cannot be chosen
    /// with the keyboard, and the COMBOBOX overwrites the edit field) are written in that module.
    pub fn activate_mark(state: &mut WindowState, window: HWND) {
        // When coming directly from another mode, do not skip the previous mode's cleanup (the
        // same policy as activate_search).
        Self::dismiss_transient_modes_except(state, window, OmnibarMode::Mark);

        // If the origin is a different pane, rebind (the same as [`activate`](Self::activate),
        // #2216).
        let already = Self::is_mark_active(state) && Self::origin_is_displayed(state);
        if Self::is_mark_active(state) && !already {
            Self::deactivate_mark_inner(state, window, false);
        }
        Self::set_mode(state, window, OmnibarMode::Mark);
        if !already {
            state.ui.ui_components.omnibar_origin = Self::capture_origin(state);
        }
        let previous = state.ui.ui_components.omnibar_mark_pattern.clone();
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        if !already {
            ab.set_path(previous.as_deref().unwrap_or(""));
            ab.set_cue_banner(Some(&crate::fl!("omnibar-mark-placeholder")));
            // Close the history dropdown if it is shown while typing a pattern (to avoid a clash of
            // meaning).
            ab.close_dropdown();
        }
        ab.set_focus();
        ab.select_all();
    }

    /// Commits the mark with the pattern being typed (Enter). Acts on the matching rows as `spec`
    /// says, remembers the input **as is** (switches included), and then dismisses the mode.
    ///
    /// For an empty input, it applies nothing and only clears (the remembered pattern is not
    /// changed either). An input whose format cannot be read is reported with a toast and **the
    /// mode is not dismissed** — dismissing would require `G` again to retype.
    pub fn execute_mark(state: &mut WindowState, window: HWND) {
        let pattern = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        let pattern = pattern.trim().to_string();
        let spec = match MarkPatternSpec::parse(&pattern) {
            Ok(spec) => spec,
            // An empty input means "nothing was typed", so dismiss silently (the behavior since
            // #860).
            Err(MarkPatternError::Blank) => {
                Self::deactivate_mark(state, window);
                return;
            }
            Err(e) => {
                Self::toast_mark_error(state, &e);
                return;
            }
        };
        // The target is **the list where the mode was started** (#2216). Even if the opposite pane
        // is clicked while typing the pattern, the commit takes effect on the side where it was
        // started. If the origin's tab no longer exists or is hidden (the same rule as
        // `execute_search`), it is not applied to a list and only the remembered pattern is
        // updated.
        let target = Self::resolve_origin(state)
            .filter(|origin| origin.displayed)
            .map(|origin| (origin.pane_index, origin.tab_index));
        Self::apply_parsed_mark(state, &spec, pattern, target);
        Self::deactivate_mark(state, window);
    }

    /// Applies a mark with a single raw input and remembers it as the last pattern (#1487).
    ///
    /// The entry point called from the preset popup
    /// ([`mark_preset_menu`](super::mark_preset_menu)). It does not go through the Omnibar, so it
    /// **does not enter the mode**, but parsing, applying, remembering and the way a format error
    /// is reported all go through exactly the same route as committing with `G` — written
    /// separately, one of them would go stale when a switch is added.
    ///
    /// An empty input (a registration with no pattern written) silently does nothing. The same
    /// treatment as an empty input on `G`: something where "nothing was typed" is not reported as
    /// an error.
    pub fn apply_mark_pattern(state: &mut WindowState, pattern: &str) {
        let pattern = pattern.trim().to_string();
        match MarkPatternSpec::parse(&pattern) {
            // It does not go through the mode, so the target is the active pane's displayed tab.
            Ok(spec) => {
                let target = Self::active_tab_location(state);
                Self::apply_parsed_mark(state, &spec, pattern, target);
            }
            Err(MarkPatternError::Blank) => {}
            Err(e) => Self::toast_mark_error(state, &e),
        }
    }

    /// Applies the parsed `spec` to the list at `target` (`(pane_index, tab_index)`) and remembers
    /// `pattern` as the last pattern. If `target` is `None` (the origin's tab was closed, etc.),
    /// only the remembered pattern is updated.
    fn apply_parsed_mark(
        state: &mut WindowState,
        spec: &MarkPatternSpec,
        pattern: String,
        target: Option<(usize, usize)>,
    ) {
        if let Some(target) = target {
            Self::mark_or_defer(state, spec, &pattern, target, false);
        }
        state.ui.ui_components.omnibar_mark_pattern = Some(pattern);
        StatusUiController::update_status_bar(state);
    }

    /// Toggles the mark with the pattern committed last (`mark-pattern-toggle`). If all matching
    /// rows are already marked, unmarks them; otherwise marks them. If nothing is remembered, it
    /// does nothing (and does not enter the mode).
    ///
    /// What is remembered is the raw input with switches, so the narrowing of targets (`-D` /
    /// `-F`) is carried over. That the action switches (`-U` / `-!`) are not looked at is the
    /// controller side's convention (`on_toggle_mark_by_pattern`). A remembered pattern that cannot
    /// be parsed does not remain (`execute_mark` rejects it at commit), so if it fails here,
    /// nothing is done silently.
    pub fn toggle_mark_with_last_pattern(state: &mut WindowState) {
        let Some(pattern) = state.ui.ui_components.omnibar_mark_pattern.clone() else {
            return;
        };
        let Ok(spec) = MarkPatternSpec::parse(&pattern) else {
            return;
        };
        if let Some(target) = Self::active_tab_location(state) {
            Self::mark_or_defer(state, &spec, &pattern, target, true);
        }
        StatusUiController::update_status_bar(state);
    }

    /// Applies a mark to the list at `(pane, tab)`. With a metadata condition (#2578), when the
    /// displayed rows include files that have not been scanned, it does not apply, and instead
    /// places a wait on the tab and starts a scan of all items (on completion
    /// [`MetadataSortController::apply_pending_mark`] applies it exactly once). `toggle` is whether
    /// this is a set toggle (`mark-pattern-toggle`).
    fn mark_or_defer(
        state: &mut WindowState,
        spec: &MarkPatternSpec,
        pattern: &str,
        (pane_index, tab_index): (usize, usize),
        toggle: bool,
    ) {
        let Some(lv) = Self::list_view_at(state, pane_index, tab_index) else {
            return;
        };
        if !(spec.reads_metadata() && lv.mark_awaits_metadata()) {
            if toggle {
                lv.toggle_mark_by_pattern(spec);
            } else {
                lv.mark_by_pattern(spec);
            }
            // The pattern mark committed later takes priority. If the wait for the previous
            // metadata condition were left, the completion of the scan would silently overturn the
            // user's last operation (such as clearing everything with `-U *`).
            state.ui.pane_manager.panes[pane_index].tabs[tab_index].pending_metadata_mark = None;
            return;
        }
        // If there is already a wait, overwrite it (between requests with metadata conditions, only
        // the last one is applied).
        let tab = &mut state.ui.pane_manager.panes[pane_index].tabs[tab_index];
        let location = tab.navigator.get_current_path().to_canonical_url();
        tab.pending_metadata_mark = Some(PendingMetadataMark {
            pattern: pattern.to_string(),
            toggle,
            location,
            // The full scan to wait for is recorded when `ensure_metadata_scan` issues it. A scan
            // that is already in flight is not made the thing to wait on (it may be a scan narrowed
            // by location).
            awaiting: None,
        });
        // If no scan is issued (e.g. 0 readable files), `ensure` applies with the values at hand
        // and consumes the wait. Notify only when a wait remains, i.e. when we really wait.
        MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
        let waiting = state.ui.pane_manager.panes[pane_index].tabs[tab_index]
            .pending_metadata_mark
            .is_some();
        if waiting && let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(crate::fl!(
                "toast-mark-pattern-awaiting-metadata"
            )));
        }
    }

    /// Reads the pattern mark presets (#1487) from the settings and shapes them so they can be
    /// listed.
    ///
    /// Call it **only once, just before opening the popup** (`ConfigRepository::load` has no
    /// cache, so calling it often would run parsing of config.toml on the UI thread). The shaped
    /// result is not written back to the settings (merely calling it does not touch the original).
    pub fn resolve_mark_presets(state: &WindowState) -> Vec<MarkPatternPresetConfig> {
        let Some(repo) = state.services.config_repository.as_ref() else {
            return Vec::new();
        };
        named_presets::sanitize(repo.load().mark_pattern_presets.unwrap_or_default())
    }

    /// Reads the saved filters (#1451) from the settings and shapes them so they can be listed.
    ///
    /// The same kind as [`resolve_mark_presets`](Self::resolve_mark_presets) — call it **only once,
    /// just before opening the popup** (`ConfigRepository::load` has no cache). The shaped result
    /// is not written back to the settings.
    pub fn resolve_saved_filters(
        state: &WindowState,
    ) -> Vec<crate::domain::config::SavedFilterConfig> {
        let Some(repo) = state.services.config_repository.as_ref() else {
            return Vec::new();
        };
        named_presets::sanitize(repo.load().saved_filters.unwrap_or_default())
    }

    /// Tells the user that the format could not be read (#1487 / #1459).
    fn toast_mark_error(state: &mut WindowState, error: &MarkPatternError) {
        let message = match error {
            // The caller dismisses first, so this is never reached.
            MarkPatternError::Blank => return,
            MarkPatternError::MissingPattern => crate::fl!("toast-mark-pattern-missing"),
            // A regular expression error is not specific to marks, so the wording is shared with
            // the search commit (#1444).
            MarkPatternError::UnterminatedRegex => {
                Self::toast_name_pattern_error(state, &NamePatternError::UnterminatedRegex);
                return;
            }
            MarkPatternError::InvalidRegex(reason) => {
                Self::toast_name_pattern_error(
                    state,
                    &NamePatternError::InvalidRegex(reason.clone()),
                );
                return;
            }
            // Condition tokens (#1459) — dropping silently to "no condition" would run a mark on
            // all items, so report them with their spelling as is (the same formatting as
            // `filtered_refusal_message`).
            MarkPatternError::UnreadableToken(tokens) => crate::fl!(
                "toast-mark-pattern-unreadable-token",
                tokens = tokens.join(" / ")
            ),
            MarkPatternError::UnsupportedToken(tokens) => crate::fl!(
                "toast-mark-pattern-unsupported-token",
                tokens = tokens
                    .iter()
                    .map(|key| format!("{key}:"))
                    .collect::<Vec<_>>()
                    .join(" / ")
            ),
        };
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
    }

    /// Tells the user that a name pattern (`m/…/`) could not be read (#1444).
    ///
    /// The way of reading is unified in the one place [`NameMatcher`], so the wording of the reason
    /// is not split by entry point either — committing a mark (`G`) and committing a search (`S`)
    /// say the same thing about the same typing mistake.
    fn toast_name_pattern_error(state: &mut WindowState, error: &NamePatternError) {
        let message = Self::name_pattern_error_message(error);
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
    }

    /// The wording of the reason a name pattern could not be read (#1444). The search and mark
    /// toasts and the refusal of conditional copy / move (#1451) use the same phrasing.
    pub fn name_pattern_error_message(error: &NamePatternError) -> String {
        match error {
            NamePatternError::UnterminatedRegex => {
                crate::fl!("toast-name-pattern-unterminated-regex")
            }
            NamePatternError::EmptyRegex => crate::fl!("toast-name-pattern-empty-regex"),
            NamePatternError::InvalidRegex(reason) => {
                crate::fl!("toast-name-pattern-invalid-regex", reason = reason.clone())
            }
        }
    }

    /// Leaves mark mode and returns to breadcrumb mode.
    pub fn deactivate_mark(state: &mut WindowState, window: HWND) {
        Self::deactivate_mark_inner(state, window, true);
    }

    /// The body of [`deactivate_mark`](Self::deactivate_mark). `focus_list` means the same as in
    /// [`deactivate_search_inner`](Self::deactivate_search_inner).
    fn deactivate_mark_inner(state: &mut WindowState, window: HWND, focus_list: bool) {
        Self::set_mode(state, window, OmnibarMode::Breadcrumb);
        state.ui.ui_components.omnibar_origin = None;
        if focus_list {
            Self::restore_path_mode(state);
        } else {
            Self::restore_path_display(state);
        }
    }

    /// Fuzzy-filters the registry, swaps the COMBOBOX's candidate list and syncs
    /// `omnibar_command_results` in display order.
    ///
    /// The listed targets are limited to commands that are in the palette (`in_palette`) and
    /// **executable in the current context** (#876). The COMBOBOX cannot gray items out, so
    /// commands that cannot be executed, such as "Copy" when nothing is selected, are dropped from
    /// the candidates. User commands with an alias (#1344) are lined up in the same column.
    ///
    /// Filtering, sorting and the wording of rows are held by the registry side
    /// ([`command_registry::palette_candidates`]). If they were rebuilt here, only the order on a
    /// real machine could differ even though the registry's tests pass (#1355).
    fn populate_command_candidates(state: &mut WindowState, query: &str) {
        let ctx = StatusUiController::command_context(state);
        let candidates = command_registry::palette_candidates(
            query,
            &ctx,
            &state.ui.ui_components.omnibar_user_commands,
        );

        state.ui.ui_components.omnibar_command_results =
            candidates.iter().map(|c| c.target.clone()).collect();
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.clear_items();
            for c in &candidates {
                ab.add_plain_item(&c.label);
            }
        }
    }

    /// Resolves, from the settings, the user commands that can be named (#1344).
    ///
    /// Aliases that could not be adopted (malformed, a clash with a built-in, a duplicate) are
    /// dropped to `log::warn!`. They are not made toasts because the same warning would pile up
    /// every time the palette is opened — presenting them to the user is done by the settings
    /// dialog at input time.
    fn resolve_user_commands(
        state: &WindowState,
    ) -> Vec<crate::presentation::command_registry::user_entries::UserEntry> {
        use crate::presentation::command_registry::user_entries;

        let Some(repo) = state.services.config_repository.as_ref() else {
            return Vec::new();
        };
        let (entries, conflicts) = user_entries::resolve(&repo.load());
        for conflict in &conflicts {
            log::warn!(
                "user_commands: alias '{}' ({}) cannot be adopted ({:?}).",
                conflict.alias,
                conflict.display,
                conflict.problem
            );
        }
        entries
    }

    /// Rebuilds the history dropdown items (shared by the restore on leaving command mode, #42, and
    /// the initial population at startup). Feeds in the navigation history and the bookmarks by
    /// the same procedure as at startup.
    pub fn rebuild_history_items(state: &WindowState) {
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        ab.clear_items();
        let history = state
            .services
            .history_manager
            .get_history()
            .unwrap_or_default();
        // Home / section nodes (#656) are shown with fixed localized names (the English-fallback
        // address_bar_path is not shown raw).
        for h in history.into_iter().rev() {
            let vp = crate::domain::virtual_path::VirtualPath::from_string(&h);
            ab.add_history_display(&crate::presentation::utils::display_path(&vp), &h);
        }
        let registered = state.services.registered_folder_manager.get();
        for r in registered {
            let vp = crate::domain::virtual_path::VirtualPath::from_string(&r.path);
            ab.add_history_display(&crate::presentation::utils::display_path(&vp), &r.path);
        }
    }

    /// If the tab has a held filter set (#1347,
    /// [`Tab::held_filter`](super::tab::Tab::held_filter)), re-applies it to that displayed list.
    /// If not, it does nothing (the new model stays unfiltered).
    ///
    /// Called from the start of [`on_model_rebuilt`](Self::on_model_rebuilt) — the hold takes
    /// effect across folder navigation independently of the mode, so it is applied before the
    /// Filter / Search / Mark decision (`mode_binding`).
    pub(crate) fn apply_held_filter(state: &mut WindowState, pane_index: usize) {
        let Some(tab_index) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab_index())
        else {
            return;
        };
        let Some(held) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| p.tabs.get(tab_index))
            .and_then(|t| t.held_filter.clone())
        else {
            return;
        };
        if let Some(lv) = Self::list_view_at(state, pane_index, tab_index) {
            // While held, folders are exempt from matching (#2229). For the mask to apply to a
            // copy / move with folders selected, folders must be traversable and selectable even
            // while held.
            lv.set_held_filter(&held);
        }
        // If the held term is a metadata condition, start a scan (#2572).
        MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
        RolesController::seed_roles_updater_for_pane(state, pane_index);
        StatusUiController::update_status_bar(state);
    }

    /// Call right after the model of the displayed tab of the pane `pane_index` has been rebuilt
    /// (#644). While in filter / search / mark mode, if the rebuild is "a refresh of the same
    /// directory of the origin's list (file operation completion, file watching)", it keeps the
    /// input (for Filter, re-applying the matching term to the new model; for search, the search
    /// term being typed; for mark, the pattern being typed), and if it is "navigation of the
    /// origin's list to a different directory", it dismisses the mode (the transient nature of
    /// #642).
    ///
    /// The decision is made against the **origin** ([`OmnibarOrigin`]; #2216). If decided against
    /// the active pane, when the opposite pane is re-listed after moving there during the mode, a
    /// different directory would dismiss the mode and leave the origin side's filter stranded, and
    /// the same directory would re-apply the origin's matching term to the opposite pane's new
    /// model. Concretely:
    ///
    /// - The origin's tab no longer exists (the tab or pane was closed) → dismiss.
    /// - The pane rebuilt is not the origin's → do nothing (the origin's list has not changed).
    /// - It is the origin's pane but the displayed tab is not the origin's tab (the tab was
    ///   switched) → dismiss. Even if the same folder is open, the matching term is not carried
    ///   over to another tab's new model.
    /// - The origin's tab with a different directory → dismiss. The same directory → keep (Filter
    ///   re-applies).
    ///
    /// When it does not dismiss, refresh's path-overwrite guard keeps working as before (the
    /// address bar keeps the matching term, and when the origin side moves to another place the
    /// mode is dismissed and it returns to the current path).
    pub fn on_model_rebuilt(state: &mut WindowState, window: HWND, pane_index: usize) {
        // The held filter (#1347) works independently of the Omnibar's mode — before the decision
        // for the transient modes bound to the origin (Filter/Search/Mark), re-apply it every time
        // to that pane's displayed tab.
        Self::apply_held_filter(state, pane_index);
        let mode = state.ui.ui_components.omnibar_mode;
        if Self::mode_binding(mode) != ModeBinding::Origin {
            return;
        }
        let keep = match Self::resolve_origin(state) {
            None => false,
            Some(origin) if origin.pane_index != pane_index => return,
            Some(origin) => {
                origin.displayed
                    && state
                        .ui
                        .ui_components
                        .omnibar_origin
                        .as_ref()
                        .is_some_and(|o| o.canonical == origin.canonical)
            }
        };
        // Return the focus to the list on dismissal only when the origin is the active pane (the
        // same extent as the previous "dismiss on a rebuild of the active pane"). When an origin in
        // the background is moved to another place and dismissed (path sync from the opposite
        // side, etc.), the user is in the middle of operating the tree or the opposite list, so the
        // focus is not taken from there.
        let focus_list = pane_index == state.ui.pane_manager.active_pane_index();
        match (mode, keep) {
            // Same directory: re-apply the matching term to the new model, which was rebuilt
            // unfiltered.
            (OmnibarMode::Filter, true) => Self::on_query_changed(state),
            (OmnibarMode::Search, true) | (OmnibarMode::Mark, true) => {}
            (_, false) => Self::fold_pane_bound_mode(state, window, focus_list),
            _ => {}
        }
    }

    /// Call when the origin's list has disappeared **without a rebuild**; if the origin of a
    /// transient mode (Filter / Search / Mark) can no longer be looked up, dismisses it (#2216).
    ///
    /// The caller is `close_tab`, which closes the last tab and makes the whole pane disappear —
    /// other ways of removing, such as closing one tab or going from dual back to single, involve a
    /// rebuild of the remaining list, so [`on_model_rebuilt`](Self::on_model_rebuilt) makes the
    /// same decision. The focus is not moved (restoring the focus after closing is done by the
    /// caller).
    pub fn dismiss_if_origin_gone(state: &mut WindowState, window: HWND) {
        if Self::mode_binding(state.ui.ui_components.omnibar_mode) != ModeBinding::Origin
            || Self::resolve_origin(state).is_some()
        {
            return;
        }
        Self::fold_pane_bound_mode(state, window, false);
    }

    /// Dismisses the modes bound to the origin (Filter / Search / Mark) through the clearing route
    /// that lets the caller choose how the focus is handled.
    ///
    /// A table that pairs with [`fold_current_mode`](Self::fold_current_mode); the only difference
    /// is `focus_list` (the callers do not move the focus to the list when the origin is in the
    /// background). The `match` is exhaustive, so adding a mode does not compile until "does it
    /// dismiss here too" is decided — the other arms are empty because they are rejected by the
    /// [`Origin`](ModeBinding::Origin) gatekeeper of [`mode_binding`](Self::mode_binding) and are
    /// never reached.
    fn fold_pane_bound_mode(state: &mut WindowState, window: HWND, focus_list: bool) {
        match state.ui.ui_components.omnibar_mode {
            OmnibarMode::Filter => Self::deactivate_inner(state, window, focus_list),
            OmnibarMode::Search => Self::deactivate_search_inner(state, window, focus_list),
            OmnibarMode::Mark => Self::deactivate_mark_inner(state, window, focus_list),
            OmnibarMode::Breadcrumb
            | OmnibarMode::Edit
            | OmnibarMode::TreeFilter
            | OmnibarMode::Command
            | OmnibarMode::Tabs
            | OmnibarMode::Go => {}
        }
    }

    /// Shapes the active pane's displayed tab into a form recorded as the origin (#2216).
    fn capture_origin(state: &WindowState) -> Option<OmnibarOrigin> {
        let pane = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())?;
        let tab = pane.active_tab();
        Some(OmnibarOrigin {
            pane_id: pane.id,
            view_id: tab.view_id,
            canonical: tab.navigator.get_current_path().to_canonical_url(),
        })
    }

    /// Looks up the origin ([`OmnibarOrigin`]) again as the current `(pane_index, tab_index)`.
    /// `None` if the tab or pane has already been closed.
    fn resolve_origin(state: &WindowState) -> Option<ResolvedOrigin> {
        let origin = state.ui.ui_components.omnibar_origin.as_ref()?;
        let (pane_index, tab_index) =
            super::tab_list::resolve_open(&state.ui.pane_manager, origin.pane_id, origin.view_id)?;
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let tab = pane.tabs.get(tab_index)?;
        Some(ResolvedOrigin {
            pane_index,
            tab_index,
            displayed: pane.active_tab_index() == tab_index,
            canonical: tab.navigator.get_current_path().to_canonical_url(),
        })
    }

    /// Whether the origin is the active pane's displayed tab. False if it moved to another pane
    /// during the mode.
    fn origin_is_displayed(state: &WindowState) -> bool {
        Self::resolve_origin(state).is_some_and(|o| {
            o.displayed && o.pane_index == state.ui.pane_manager.active_pane_index()
        })
    }

    /// The `(pane_index, tab_index)` of the active pane's displayed tab. The target for an entry
    /// point that does not go through the mode (a mark from a preset).
    fn active_tab_location(state: &WindowState) -> Option<(usize, usize)> {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        Some((pane_index, pane.active_tab_index()))
    }

    /// The list view of the tab at `(pane_index, tab_index)` (including hidden tabs).
    fn list_view_at(
        state: &WindowState,
        pane_index: usize,
        tab_index: usize,
    ) -> Option<&dyn crate::presentation::components::specs::ListViewOperation> {
        state
            .ui
            .pane_manager
            .panes
            .get(pane_index)?
            .tabs
            .get(tab_index)?
            .list_view
            .as_deref()
    }

    /// The list view of the active pane's active tab.
    fn active_list_view(
        state: &WindowState,
    ) -> Option<&dyn crate::presentation::components::specs::ListViewOperation> {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())?
            .active_tab()
            .list_view
            .as_deref()
    }
}

/// The result of looking up an [`OmnibarOrigin`] again as the current pane number and tab number
/// ([`OmnibarController::resolve_origin`]).
struct ResolvedOrigin {
    pane_index: usize,
    tab_index: usize,
    /// Whether the origin's tab is that pane's displayed tab. Role resolution is not re-seeded for
    /// the list of a hidden tab.
    displayed: bool,
    /// The directory the origin's tab has open **now** (canonical URL). Compared with the origin's
    /// record to decide whether navigation happened.
    canonical: String,
}

/// Builds the search destination [`VirtualPath::Search`] from the current location and the search
/// condition (#649). If the current location is already a search result (`search://`), it
/// inherits the base to make a "re-search from the same place" (to prevent nesting of
/// `search://`).
fn search_target(
    current: &crate::domain::virtual_path::VirtualPath,
    query: crate::domain::virtual_path::SearchQuery,
) -> crate::domain::virtual_path::VirtualPath {
    use crate::domain::virtual_path::VirtualPath;
    let base = match current {
        VirtualPath::Search { base, .. } => (**base).clone(),
        other => other.clone(),
    };
    VirtualPath::Search {
        base: Box::new(base),
        query: Box::new(query),
    }
}

/// A pure function that finds the toggle destination of `toggle-subfolders` (#1424).
///
/// - If it is already a flatten search, it returns to the base (the original folder).
/// - For an ordinary search (flatten false), it switches to a search with the same base and only
///   flatten turned on.
/// - Otherwise (an ordinary folder, etc.), it enters a flatten search with the current location as
///   the base.
fn flatten_toggle_target(
    current: &crate::domain::virtual_path::VirtualPath,
) -> crate::domain::virtual_path::VirtualPath {
    use crate::domain::virtual_path::{SearchQuery, VirtualPath};
    match current {
        VirtualPath::Search { base, .. } if current.is_flattened_search() => (**base).clone(),
        VirtualPath::Search { base, .. } => VirtualPath::Search {
            base: base.clone(),
            query: Box::new(SearchQuery {
                flatten: true,
                ..Default::default()
            }),
        },
        other => search_target(
            other,
            SearchQuery {
                flatten: true,
                ..Default::default()
            },
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{OmnibarController, flatten_toggle_target, search_target};
    use crate::domain::config::{AppConfig, ConfigStore, MarkPatternPresetConfig};
    use crate::domain::virtual_path::{SearchQuery, VirtualPath};
    use crate::presentation::components::omnibar::OmnibarMode;
    use crate::presentation::components::specs::AddressBarOperation;
    use crate::presentation::windows::window_state::WindowState;
    use crate::presentation::windows::window_state::pane_test_support::{
        attach_listing_job_manager, create_test_state_with_fs, push_second_pane,
    };
    use crate::tests::mocks::{MockAddressBar, MockFileSystem, MockListView};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use windows::Win32::Foundation::HWND;

    /// A `ConfigStore` that returns a fixed `AppConfig` (the same style as the tests of
    /// `user_command_controller`).
    struct FixedConfigStore(AppConfig);

    impl ConfigStore for FixedConfigStore {
        fn load(&self) -> AppConfig {
            self.0.clone()
        }
        fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    fn preset(name: &str, pattern: &str) -> MarkPatternPresetConfig {
        MarkPatternPresetConfig {
            name: Some(name.to_string()),
            pattern: Some(pattern.to_string()),
        }
    }

    /// Builds a state with an address bar mock and a config holding the given presets plugged in.
    fn state_with_presets(presets: Vec<MarkPatternPresetConfig>) -> (WindowState, MockAddressBar) {
        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\work")));
        let address_bar = MockAddressBar::new();
        state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));
        state.services.config_repository = Some(Arc::new(FixedConfigStore(AppConfig {
            mark_pattern_presets: (!presets.is_empty()).then_some(presets),
            ..Default::default()
        })));
        (state, address_bar)
    }

    /// Mark mode **does not put presets in the dropdown** (#1487).
    ///
    /// Calling them is the job of the `mark_preset_menu` popup. If candidates were lined up here,
    /// mark mode's key handling (`FilterInputKeyHandler`) would swallow `↑` / `↓` / `F4`, making a
    /// band where **items can only be chosen with the mouse**, and since the COMBOBOX also copies
    /// the selected row's string into the edit field, the commit target would turn into a
    /// heading.
    #[test]
    fn activate_mark_does_not_put_presets_in_the_dropdown() {
        let (mut state, ab) = state_with_presets(vec![
            preset("画像だけ", "-F *.jpg;*.png"),
            preset("連番の写真", r"m/^img\d+\.jpg$/"),
        ]);
        state.ui.ui_components.omnibar_mark_pattern = Some("*.txt".to_string());

        OmnibarController::activate_mark(&mut state, HWND::default());

        assert!(ab.items().is_empty(), "no candidates are fed in");
        assert!(
            !ab.dropdown_open(),
            "the path history is not shown either (to avoid a clash of meaning)"
        );
        assert_eq!(ab.path(), "*.txt", "the last pattern is restored");
        assert_eq!(
            ab.selection(),
            (0, "*.txt".encode_utf16().count()),
            "select all so that typing replaces it"
        );
    }

    /// A registration with no name drops out of the list handed to the popup (#1487).
    ///
    /// If this slips, the row chosen on screen and the pattern applied would disagree by one.
    #[test]
    fn nameless_presets_are_dropped_before_the_popup() {
        let (state, _ab) = state_with_presets(vec![
            MarkPatternPresetConfig {
                name: None,
                pattern: Some("*.tmp".to_string()),
            },
            preset("画像だけ", "-F *.jpg"),
        ]);

        let presets = OmnibarController::resolve_mark_presets(&state);

        assert_eq!(presets.len(), 1);
        assert_eq!(presets[0].pattern(), "-F *.jpg");
    }

    /// With no config it is empty (the popup is not opened, and the caller reports it with a
    /// toast).
    #[test]
    fn no_config_means_no_presets() {
        let (mut state, _ab) = state_with_presets(vec![]);
        assert!(OmnibarController::resolve_mark_presets(&state).is_empty());
        state.services.config_repository = None;
        assert!(OmnibarController::resolve_mark_presets(&state).is_empty());
    }

    /// An input applied from the popup is also remembered **with its switches**, the same as
    /// committing with `G` (#1487). If they were dropped, toggling the last pattern would act on a
    /// different target.
    #[test]
    fn a_preset_applied_from_the_popup_is_remembered_like_a_typed_one() {
        let (mut state, _ab) = state_with_presets(vec![]);

        OmnibarController::apply_mark_pattern(&mut state, "  -D *.txt  ");

        assert_eq!(
            state.ui.ui_components.omnibar_mark_pattern.as_deref(),
            Some("-D *.txt"),
            "only the surrounding whitespace is dropped when remembering (the same as committing with `G`)"
        );
    }

    /// An instant filter preset (#1356): enters filter mode if not already in it, puts the token in
    /// the input field and applies it to the list on the spot. The caret is at the end (with
    /// `activate`'s select-all left as it is, a single character typed next would erase the
    /// appended part along with the rest).
    #[test]
    fn append_filter_token_enters_filter_mode_when_idle() {
        let (mut state, ab) = state_with_presets(vec![]);
        let mock = crate::tests::mocks::MockListView::new();
        let calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));

        OmnibarController::append_filter_token(&mut state, HWND::default(), "size:>=1MB");

        assert!(OmnibarController::is_active(&state), "enters filter mode");
        assert_eq!(ab.path(), "size:>=1MB");
        let end = "size:>=1MB".encode_utf16().count();
        assert_eq!(
            ab.selection(),
            (end, end),
            "the caret is at the end with no selection"
        );
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "set_filter(Some(\"size:>=1MB\"))"),
            "applied to the list on the spot: {:?}",
            calls.lock().unwrap()
        );
    }

    /// If there is an already entered matching term, **append to the end, separated by a space**
    /// (they combine with AND).
    #[test]
    fn append_filter_token_appends_with_a_space() {
        let (mut state, ab) = state_with_presets(vec![]);
        let mock = crate::tests::mocks::MockListView::new();
        let calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        OmnibarController::activate(&mut state, HWND::default());
        ab.set_path("  *.jpg  ");

        OmnibarController::append_filter_token(&mut state, HWND::default(), "after:2026-09-01");

        assert_eq!(ab.path(), "*.jpg after:2026-09-01");
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "set_filter(Some(\"*.jpg after:2026-09-01\"))"),
            "{:?}",
            calls.lock().unwrap()
        );
    }

    /// A saved filter (#1451) **replaces** the input field — appending would make the name and the
    /// content disagree.
    #[test]
    fn replace_filter_query_replaces_existing_text() {
        let (mut state, ab) = state_with_presets(vec![]);
        let mock = crate::tests::mocks::MockListView::new();
        let calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        OmnibarController::activate(&mut state, HWND::default());
        ab.set_path("*.jpg");

        OmnibarController::replace_filter_query(&mut state, HWND::default(), "size:>=1MB");

        assert_eq!(
            ab.path(),
            "size:>=1MB",
            "the matching term that was there does not remain"
        );
        let end = "size:>=1MB".encode_utf16().count();
        assert_eq!(
            ab.selection(),
            (end, end),
            "the caret is at the end with no selection"
        );
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "set_filter(Some(\"size:>=1MB\"))"),
            "{:?}",
            calls.lock().unwrap()
        );
    }

    /// A preset whose format cannot be read, and a preset with no pattern, do not rewrite the
    /// remembered pattern (#1487).
    #[test]
    fn an_unreadable_preset_does_not_touch_the_remembered_pattern() {
        let (mut state, _ab) = state_with_presets(vec![]);
        state.ui.ui_components.omnibar_mark_pattern = Some("*.txt".to_string());

        for bad in ["-D", "m/^img", "m/[a-/", "", "   "] {
            OmnibarController::apply_mark_pattern(&mut state, bad);
            assert_eq!(
                state.ui.ui_components.omnibar_mark_pattern.as_deref(),
                Some("*.txt"),
                "`{bad}` does not rewrite the remembered pattern"
            );
        }
    }

    /// Committing remembers the input with its switches as is, and the mode is dismissed (#1487).
    #[test]
    fn executing_remembers_the_input_with_its_switches() {
        let (mut state, ab) = state_with_presets(vec![]);
        ab.set_path("-D *.txt");

        OmnibarController::execute_mark(&mut state, HWND::default());

        assert_eq!(
            state.ui.ui_components.omnibar_mark_pattern.as_deref(),
            Some("-D *.txt"),
            "if the switches were dropped when remembering, toggling the last pattern would act on a different target"
        );
        assert!(!OmnibarController::is_mark_active(&state));
    }

    /// An input whose format cannot be read does not dismiss the mode (so it can be retyped). The
    /// remembered pattern is not changed either (#1487).
    #[test]
    fn an_unreadable_input_keeps_the_mode_open() {
        let (mut state, ab) = state_with_presets(vec![]);
        state.ui.ui_components.omnibar_mark_pattern = Some("*.txt".to_string());
        OmnibarController::activate_mark(&mut state, HWND::default());

        for bad in ["-D", "m/^img", "m/[a-/"] {
            ab.set_path(bad);
            OmnibarController::execute_mark(&mut state, HWND::default());
            assert!(
                OmnibarController::is_mark_active(&state),
                "if `{bad}` dismissed the mode, G would be needed again to retype"
            );
            assert_eq!(
                state.ui.ui_components.omnibar_mark_pattern.as_deref(),
                Some("*.txt"),
                "`{bad}` does not rewrite the remembered pattern"
            );
        }
    }

    /// An empty input dismisses silently (the behavior since #860). The remembered pattern is not
    /// changed either.
    #[test]
    fn a_blank_input_just_closes_the_mode() {
        let (mut state, ab) = state_with_presets(vec![]);
        state.ui.ui_components.omnibar_mark_pattern = Some("*.txt".to_string());
        OmnibarController::activate_mark(&mut state, HWND::default());
        ab.set_path("   ");

        OmnibarController::execute_mark(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert_eq!(
            state.ui.ui_components.omnibar_mark_pattern.as_deref(),
            Some("*.txt")
        );
    }

    /// After entering edit mode, the current path that was flowed in must remain **fully
    /// selected** (#1547).
    ///
    /// `activate_edit` depends on the order "write the path → select all". The real
    /// `SetWindowTextW` clears the selection and puts the caret at the end, so if the order were
    /// swapped to call `select_all` first, the selection would vanish and typing would append at
    /// the end (`MockAddressBar::set_path` reproduces the same aftermath, so breaking the order
    /// makes this fail).
    ///
    /// It can be called with `HWND::default()` (null) because `apply_header_backdrop` returns early
    /// on null. It looks only at the wiring, without creating a window.
    #[test]
    fn activate_edit_leaves_the_current_path_fully_selected() {
        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\Windows")));
        let address_bar = MockAddressBar::new();
        state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));

        OmnibarController::activate_edit(&mut state, HWND::default());

        assert_eq!(address_bar.path(), r"C:\Windows");
        assert_eq!(
            address_bar.selection(),
            (0, r"C:\Windows".encode_utf16().count()),
            "the whole path must be selected so typing replaces it"
        );
    }

    #[test]
    fn flatten_toggle_target_enters_flatten_from_a_folder() {
        let current = VirtualPath::from_physical(PathBuf::from(r"C:\work"));
        let target = flatten_toggle_target(&current);
        assert_eq!(
            target,
            VirtualPath::Search {
                base: Box::new(current),
                query: Box::new(SearchQuery {
                    flatten: true,
                    ..Default::default()
                }),
            }
        );
    }

    #[test]
    fn flatten_toggle_target_leaves_flatten_to_its_base() {
        let base = VirtualPath::from_physical(PathBuf::from(r"C:\work"));
        let current = VirtualPath::Search {
            base: Box::new(base.clone()),
            query: Box::new(SearchQuery {
                flatten: true,
                ..Default::default()
            }),
        };
        let target = flatten_toggle_target(&current);
        assert_eq!(target, base);
    }

    #[test]
    fn flatten_toggle_target_from_a_search_keeps_the_base() {
        let base = VirtualPath::from_physical(PathBuf::from(r"C:\work"));
        let current = VirtualPath::Search {
            base: Box::new(base.clone()),
            query: Box::new(SearchQuery::new("a")),
        };
        let target = flatten_toggle_target(&current);
        assert_eq!(
            target,
            VirtualPath::Search {
                base: Box::new(base),
                query: Box::new(SearchQuery {
                    flatten: true,
                    ..Default::default()
                }),
            }
        );
    }

    #[test]
    fn search_target_uses_current_dir_as_base() {
        let current = VirtualPath::from_physical(PathBuf::from(r"C:\work"));
        let target = search_target(&current, SearchQuery::new("report"));
        assert_eq!(
            target,
            VirtualPath::Search {
                base: Box::new(current),
                query: Box::new(SearchQuery::new("report")),
            }
        );
        assert_eq!(
            target.to_canonical_url(),
            "search://file:///C:/work?q=report"
        );
    }

    #[test]
    fn search_target_reuses_base_when_already_searching() {
        // Searching again from on top of a search result does not nest search://, and inherits the
        // base.
        let base = VirtualPath::from_physical(PathBuf::from(r"C:\work"));
        let current = VirtualPath::Search {
            base: Box::new(base.clone()),
            query: Box::new(SearchQuery::new("old")),
        };
        let target = search_target(&current, SearchQuery::new("new"));
        assert_eq!(
            target,
            VirtualPath::Search {
                base: Box::new(base),
                query: Box::new(SearchQuery::new("new")),
            }
        );
    }

    #[test]
    fn search_target_carries_omnibar_filters_into_the_url() {
        // Confirm end to end that the Omnibar's token grammar (#650) carries through to the
        // query of search://.
        let current = VirtualPath::from_physical(PathBuf::from(r"C:\work"));
        let query = SearchQuery::parse_omnibar_text("report type:image after:2026-01-01");
        let target = search_target(&current, query);
        assert_eq!(
            target.to_canonical_url(),
            "search://file:///C:/work?q=report&type=image&modified_since=2026-01-01"
        );
    }

    /// **The palette hands the focus back to the list before running the command** (#2079 /
    /// #2087).
    ///
    /// Even when the palette is opened and committed with the focus left on the tree, by the time
    /// `CommandHandler::handle` is called the list has already had `SetFocus` — in the real thing
    /// `WM_SETFOCUS` → `ILVN_GOT_FOCUS` synchronously sets `last_focused_pane = ListView` — so a
    /// command via the palette always targets the list's selection. What this pins is that
    /// **order** (`set_focus` → execution). `MockListView`'s `set_focus` does not raise the
    /// notification, so `last_focused_pane` itself does not move, and the order is read from the
    /// sequence of `calls`. It fails if `deactivate_command` is moved after `handle`.
    ///
    /// The command executed is `IDM_EDIT_SELECT_ALL`, which leaves a trace on the list
    /// (`select_all(true)`). With a command that takes its target from "the side that has the
    /// focus now", no difference would appear as long as the mock raises no notification.
    #[test]
    fn the_palette_hands_focus_back_to_the_list_before_running_the_command() {
        use crate::presentation::command_registry::PaletteTarget;
        use crate::presentation::components::menu;
        use crate::presentation::windows::window_state::FocusedPane;
        use crate::tests::mocks::MockListView;

        let (mut state, _ab) = state_with_presets(vec![]);
        let lv = MockListView::new();
        let calls = lv.calls.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

        OmnibarController::activate_command(&mut state, HWND::default());
        assert!((state.ui.ui_components.omnibar_mode == OmnibarMode::Command));
        // Replace the first candidate (the one committed when nothing is selected) with "Select
        // All".
        state.ui.ui_components.omnibar_command_results =
            vec![PaletteTarget::Builtin(menu::IDM_EDIT_SELECT_ALL)];
        calls.lock().unwrap().clear();

        OmnibarController::execute_selected_command(&mut state, HWND::default());

        let calls = calls.lock().unwrap().clone();
        let focus = calls.iter().position(|c| c == "set_focus");
        let run = calls.iter().position(|c| c == "select_all(true)");
        assert!(
            run.is_some(),
            "the committed command did not reach the list: {calls:?}"
        );
        assert!(
            matches!((focus, run), (Some(f), Some(r)) if f < r),
            "the list's set_focus must come before the command execution: {calls:?}"
        );
        assert!(
            !(state.ui.ui_components.omnibar_mode == OmnibarMode::Command),
            "after execution, command mode has been dismissed"
        );
    }

    // ===== Tab list (#1392) =====

    /// A state with three tabs (the first one displayed) and an address bar mock. `D:\one` →
    /// `D:\two` are activated in that order and then it returns to the first, so the head of the
    /// list is "`D:\two`, which was active last".
    fn state_with_three_tabs() -> (WindowState, MockAddressBar) {
        let (mut state, ab) = state_with_presets(vec![]);
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.add_tab(VirtualPath::from_physical(PathBuf::from(r"D:\one")));
        pane.add_tab(VirtualPath::from_physical(PathBuf::from(r"D:\two")));
        pane.switch_tab(1);
        pane.switch_tab(2);
        pane.switch_tab(0);
        (state, ab)
    }

    /// Opening lines up the candidates and opens the dropdown. The candidates do not include the
    /// displayed tab, and are fed into the COMBOBOX in the same order and the same count as
    /// `omnibar_tab_results`.
    #[test]
    fn activating_tabs_lists_the_other_tabs_and_opens_the_dropdown() {
        let (mut state, ab) = state_with_three_tabs();

        OmnibarController::activate_tabs(&mut state, HWND::default());

        assert!((state.ui.ui_components.omnibar_mode == OmnibarMode::Tabs));
        assert!(ab.dropdown_open(), "the candidate dropdown should be open");
        assert_eq!(ab.path(), "", "the matching term starts empty");
        let items = ab.items();
        assert_eq!(items.len(), 2, "the displayed tab is not listed: {items:?}");
        assert_eq!(
            state.ui.ui_components.omnibar_tab_results.len(),
            items.len(),
            "the execution target column and the COMBOBOX row count should match"
        );
        assert!(
            items[0].contains("two"),
            "the head is D:\\two, which was active last: {items:?}"
        );
    }

    /// Committing jumps after dismissing the mode. If nothing is selected (`get_cur_sel` = None),
    /// it goes to the first row, i.e. the previous tab.
    #[test]
    fn selecting_a_tab_row_folds_the_mode_before_jumping() {
        let (mut state, _ab) = state_with_three_tabs();
        OmnibarController::activate_tabs(&mut state, HWND::default());

        OmnibarController::execute_selected_tab(&mut state, HWND::default());

        assert!(
            !(state.ui.ui_components.omnibar_mode == OmnibarMode::Tabs),
            "after execution, tab list mode has been dismissed"
        );
        assert!(
            state.ui.ui_components.omnibar_tab_results.is_empty(),
            "the candidate column is dropped on dismissal"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            2,
            "Enter with empty input goes to D:\\two (index 2), which was active last"
        );
    }

    /// Committing the row of a tab that vanished while it was open does not jump to another tab
    /// (it is looked up again by identity).
    #[test]
    fn a_row_whose_tab_was_closed_meanwhile_does_nothing() {
        let (mut state, _ab) = state_with_three_tabs();
        OmnibarController::activate_tabs(&mut state, HWND::default());
        // Close, while it is open, the tab that the first row (D:\two, index 2) points at (the
        // equivalent of #1991).
        assert!(state.ui.pane_manager.remove_tab(0, 2));
        assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 2);

        OmnibarController::execute_selected_tab(&mut state, HWND::default());

        assert!(!(state.ui.ui_components.omnibar_mode == OmnibarMode::Tabs));
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            0,
            "looking up by index would jump to D:\\one (old index 1 → now the end). It looks up by identity, so it does not move"
        );
    }

    /// Committing the row of a closed tab takes out only that record and reopens it.
    #[test]
    fn selecting_a_closed_tab_row_reopens_exactly_that_entry() {
        use super::super::tab_list::TabTarget;

        let (mut state, _ab) = state_with_three_tabs();
        // Close D:\two (index 2) → D:\one (index 1) in that order. The records are [two, one].
        assert!(state.ui.pane_manager.remove_tab(0, 2));
        assert!(state.ui.pane_manager.remove_tab(0, 1));
        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 2);
        OmnibarController::activate_tabs(&mut state, HWND::default());
        let results = state.ui.ui_components.omnibar_tab_results.clone();
        assert_eq!(
            results.len(),
            2,
            "only one tab, the displayed one, is open, so only the 2 closed rows"
        );
        // Treat the second row (the older one = D:\two) as chosen.
        let TabTarget::Closed { index, .. } = &results[1] else {
            panic!("the second row should be a closed tab's row: {results:?}");
        };
        assert_eq!(*index, 0, "the older one is index 0 in entries");
        state.ui.ui_components.omnibar_tab_results = vec![results[1].clone()];

        OmnibarController::execute_selected_tab(&mut state, HWND::default());

        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            1,
            "only the one chosen disappears from the records"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            2,
            "one tab comes back"
        );
        assert!(
            state.ui.pane_manager.panes[0].tabs.iter().any(|t| t
                .navigator
                .get_current_path()
                .address_bar_path()
                .contains("two")),
            "what came back is the chosen D:\\two"
        );
    }

    /// Feeding a filter from a preset (#1356 `append_filter_token`) dismisses the list before
    /// entering Filter even while the tab list is open. The menu bar's "instant filter preset" can
    /// be chosen with the mouse with the list left open, so without dismissing it the COMBOBOX
    /// would keep the tab rows while in Filter, and later the tab rows would line up in Edit mode's
    /// history dropdown and "choosing one would navigate to that label".
    #[test]
    fn a_filter_preset_folds_the_tab_list_before_entering_filter_mode() {
        let (mut state, ab) = state_with_three_tabs();
        OmnibarController::activate_tabs(&mut state, HWND::default());
        assert!(!state.ui.ui_components.omnibar_tab_results.is_empty());

        OmnibarController::append_filter_token(&mut state, HWND::default(), "type:image");

        assert!(OmnibarController::is_active(&state), "has entered Filter");
        assert!(
            state.ui.ui_components.omnibar_tab_results.is_empty()
                && state.ui.ui_components.omnibar_tab_rows.is_empty(),
            "the tab list's candidate column is dropped"
        );
        assert!(
            !ab.items()
                .iter()
                .any(|i| i.contains(super::super::tab_list::LABEL_SEPARATOR)),
            "no tab rows remain in the dropdown: {:?}",
            ab.items()
        );
    }

    /// Opening while filtering runs the filter's cleanup, and conversely opening another mode
    /// while the tab list is open drops the list's candidates (the pattern of a missed cleanup on
    /// a mode transition, the lesson of #649 / #860).
    #[test]
    fn activating_tabs_from_another_mode_cleans_it_up() {
        let (mut state, ab) = state_with_three_tabs();

        OmnibarController::activate(&mut state, HWND::default());
        assert!(OmnibarController::is_active(&state));
        OmnibarController::activate_tabs(&mut state, HWND::default());
        assert!(
            !OmnibarController::is_active(&state),
            "the filter is dismissed"
        );
        assert!((state.ui.ui_components.omnibar_mode == OmnibarMode::Tabs));
        assert_eq!(ab.items().len(), 2);

        OmnibarController::activate_search(&mut state, HWND::default());
        assert!(
            !(state.ui.ui_components.omnibar_mode == OmnibarMode::Tabs),
            "opening search dismisses the list"
        );
        assert!(
            state.ui.ui_components.omnibar_tab_results.is_empty(),
            "the list's candidate column is dropped"
        );
        assert!(
            ab.items().is_empty()
                || !ab.items()[0].contains(super::super::tab_list::LABEL_SEPARATOR),
            "the dropdown does not stay as the tab candidates (it goes back to the history): {:?}",
            ab.items()
        );
    }

    // ===== The origin of transient modes (#2216) =====

    /// A state with two panes (pane 0 = `C:\work`, pane 1 = `D:\other`; the active one is 0) with
    /// an observation list placed in each. The returned `calls` are in pane-number order.
    fn state_with_two_panes() -> (WindowState, MockAddressBar, Vec<Arc<Mutex<Vec<String>>>>) {
        let (mut state, ab) = state_with_presets(vec![]);
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"D:\other")));
        let calls = state
            .ui
            .pane_manager
            .panes
            .iter_mut()
            .map(|pane| {
                let lv = MockListView::new();
                let calls = lv.calls.clone();
                pane.active_tab_mut().list_view = Some(Box::new(lv));
                calls
            })
            .collect();
        (state, ab, calls)
    }

    fn received(calls: &Arc<Mutex<Vec<String>>>, needle: &str) -> bool {
        calls.lock().unwrap().iter().any(|s| s == needle)
    }

    /// Extracts only **the last `set_filter(..)` call** from the records (for the held filter
    /// tests). A clear with `focus_list` pushes `set_focus` onto the same list right after, so a
    /// plain `.last()` cannot pick it up.
    fn last_set_filter(calls: &Arc<Mutex<Vec<String>>>) -> Option<String> {
        calls
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|c| c.starts_with("set_filter(") || c.starts_with("set_held_filter("))
            .cloned()
    }

    fn clear_all(calls: &[Arc<Mutex<Vec<String>>>]) {
        for c in calls {
            c.lock().unwrap().clear();
        }
    }

    /// Enters filter mode in the active pane (0) and applies the matching term `a`.
    fn begin_filter(state: &mut WindowState, ab: &MockAddressBar) {
        OmnibarController::activate(state, HWND::default());
        ab.set_path("a");
        OmnibarController::on_query_changed(state);
    }

    const FILTER_A: &str = "set_filter(Some(\"a\"))";
    const FILTER_NONE: &str = "set_filter(None)";
    /// Applying a held filter (#1347) goes through `set_held_filter`, not `set_filter` (#2229).
    const HELD_FILTER_A: &str = "set_held_filter(\"a\")";

    /// Filter in pane 0, move to pane 1 and press `Esc` — the clear reaches **the origin, pane 0**,
    /// and does not touch pane 1's list (symptom 1 of the Issue).
    #[test]
    fn esc_after_moving_to_the_other_pane_unfilters_the_origin_pane() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        assert!(
            received(&calls[0], FILTER_A),
            "precondition: pane 0 is filtered"
        );
        state.ui.pane_manager.set_active_pane_index(1);

        OmnibarController::deactivate(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(
            received(&calls[0], FILTER_NONE),
            "the clear should reach the origin, pane 0: {:?}",
            calls[0].lock().unwrap()
        );
        assert!(
            !received(&calls[1], FILTER_NONE),
            "must not touch pane 1's list: {:?}",
            calls[1].lock().unwrap()
        );
        assert!(state.ui.ui_components.omnibar_origin.is_none());
    }

    /// Even if "Up" is pressed from the opposite pane, it does not spend a press on the origin's
    /// filter (`false`).
    #[test]
    fn go_up_from_the_other_pane_does_not_spend_a_press_on_the_origin_filter() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        state.ui.pane_manager.set_active_pane_index(1);
        clear_all(&calls);

        assert!(!OmnibarController::clear_filter_if_filtering(
            &mut state,
            HWND::default()
        ));
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);
        assert!(!received(&calls[0], FILTER_NONE));
    }

    /// A rebuild of a pane that is not the origin is unrelated to the mode — whether a different
    /// folder or the same folder, the mode is not dismissed and the matching term is not sent to
    /// either list (symptom 2 of the Issue).
    #[test]
    fn a_rebuild_of_the_other_pane_leaves_the_mode_alone() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        state.ui.pane_manager.set_active_pane_index(1);
        clear_all(&calls);

        // A different folder.
        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 1);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);
        assert!(
            calls[0].lock().unwrap().is_empty(),
            "{:?}",
            calls[0].lock().unwrap()
        );
        assert!(
            calls[1].lock().unwrap().is_empty(),
            "{:?}",
            calls[1].lock().unwrap()
        );

        // Even if the same folder is open, the matching term is not re-applied to the opposite
        // side's new model.
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\work")));
        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 1);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);
        assert!(
            !received(&calls[1], FILTER_A),
            "the matching term must not flow to the opposite side: {:?}",
            calls[1].lock().unwrap()
        );
    }

    /// If the origin pane is re-listed with the same folder while it is in the background
    /// (watching, `F5`), the matching term is re-applied to the origin's new model.
    #[test]
    fn a_same_folder_rebuild_of_the_origin_pane_reapplies_the_query_while_inactive() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        state.ui.pane_manager.set_active_pane_index(1);
        clear_all(&calls);

        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 0);

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);
        assert!(
            received(&calls[0], FILTER_A),
            "should be re-applied to the origin, pane 0: {:?}",
            calls[0].lock().unwrap()
        );
        // It is fine for the status bar update to read the active side's (1) count. Only the
        // matching term must not flow.
        assert!(
            !received(&calls[1], FILTER_A),
            "the matching term must not flow to pane 1, which is merely active: {:?}",
            calls[1].lock().unwrap()
        );
    }

    /// If the origin's tab moves to a different folder, the mode is dismissed (the #644 convention
    /// as is).
    #[test]
    fn navigating_the_origin_pane_folds_the_filter() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        clear_all(&calls);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\elsewhere")));

        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 0);

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(received(&calls[0], FILTER_NONE));
        assert!(state.ui.ui_components.omnibar_origin.is_none());
    }

    /// If the tab is switched in the origin pane, the mode is dismissed even if the same folder is
    /// open — the matching term is not carried over to another tab's new model. The clear reaches
    /// the list of the origin's tab (the hidden side).
    #[test]
    fn switching_tabs_in_the_origin_pane_folds_the_filter_even_for_the_same_folder() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        clear_all(&calls);
        let pane = &mut state.ui.pane_manager.panes[0];
        let new_tab = pane.add_tab(VirtualPath::from_physical(PathBuf::from(r"C:\work")));
        pane.switch_tab(new_tab);

        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 0);

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(
            received(&calls[0], FILTER_NONE),
            "the clear should reach the origin tab's list: {:?}",
            calls[0].lock().unwrap()
        );
        assert!(state.ui.ui_components.omnibar_origin.is_none());
    }

    /// The mode is dismissed on the first rebuild after the origin pane was closed (dual →
    /// single).
    #[test]
    fn closing_the_origin_pane_folds_the_mode_on_the_next_rebuild() {
        let (mut state, ab, calls) = state_with_two_panes();
        state.ui.pane_manager.set_active_pane_index(1);
        begin_filter(&mut state, &ab);
        assert!(
            received(&calls[1], FILTER_A),
            "precondition: the origin is pane 1"
        );
        state.ui.pane_manager.panes.truncate(1);
        state.ui.pane_manager.set_active_pane_index(0);
        clear_all(&calls);

        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 0);

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(state.ui.ui_components.omnibar_origin.is_none());
        // The origin cannot be looked up, so the clear falls to the active side (the remaining
        // pane 0). It is a `set_filter(None)` on a list that has no filter, so harmless. We only
        // check that the matching term does not flow.
        assert!(
            !received(&calls[0], FILTER_A),
            "the matching term must not flow to the remaining pane 0: {:?}",
            calls[0].lock().unwrap()
        );
    }

    /// Moving to the opposite side while staying in filter mode and pressing `/` rebinds — clears
    /// the origin side and re-enters with an empty input with the current pane as the origin.
    /// Later keystrokes take effect on the new origin.
    #[test]
    fn activating_the_filter_from_another_pane_rebinds_it() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        state.ui.pane_manager.set_active_pane_index(1);
        clear_all(&calls);

        OmnibarController::activate(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);
        assert!(
            received(&calls[0], FILTER_NONE),
            "the previous origin is cleared"
        );
        assert_eq!(ab.path(), "", "the input starts empty");
        let origin = state
            .ui
            .ui_components
            .omnibar_origin
            .as_ref()
            .expect("the origin is recorded");
        assert_eq!(origin.pane_id, state.ui.pane_manager.panes[1].id);

        ab.set_path("b");
        OmnibarController::on_query_changed(&mut state);
        assert!(received(&calls[1], "set_filter(Some(\"b\"))"));
        assert!(!received(&calls[0], "set_filter(Some(\"b\"))"));
    }

    /// Committing a search opens in **the pane where the mode was started**. Even if the opposite
    /// side was clicked while typing, the listing is submitted on the origin side.
    #[test]
    fn search_executes_against_the_origin_pane() {
        let (mut state, ab, _calls) = state_with_two_panes();
        let _rx = attach_listing_job_manager(&mut state);
        OmnibarController::activate_search(&mut state, HWND::default());
        state.ui.pane_manager.set_active_pane_index(1);
        ab.set_path("report");

        OmnibarController::execute_search(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "the search listing should be submitted on the origin, pane 0"
        );
        assert!(
            state.ui.pane_manager.panes[1]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "it is not submitted on pane 1, which is merely active"
        );
    }

    /// Invoking a saved filter (#1451) does not enter an Omnibar mode, and the search listing is
    /// submitted as is from the active pane's current location.
    #[test]
    fn search_with_query_navigates_the_active_pane() {
        let (mut state, _ab) = state_with_presets(vec![]);
        let _rx = attach_listing_job_manager(&mut state);

        OmnibarController::search_with_query(&mut state, HWND::default(), "size:>=1MB");

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "the search listing should be submitted"
        );
    }

    /// A saved filter from which not a single condition can be taken (an empty string or only
    /// whitespace) does not move.
    #[test]
    fn search_with_query_does_nothing_when_the_condition_is_empty() {
        let (mut state, _ab) = state_with_presets(vec![]);
        let _rx = attach_listing_job_manager(&mut state);

        OmnibarController::search_with_query(&mut state, HWND::default(), "   ");

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "an empty condition does not move"
        );
    }

    /// An unreadable name pattern is reported with a toast and does not move (the same treatment
    /// as `execute_search`).
    #[test]
    fn search_with_query_does_not_navigate_on_broken_regex() {
        let (mut state, _ab) = state_with_presets(vec![]);
        let _rx = attach_listing_job_manager(&mut state);

        OmnibarController::search_with_query(&mut state, HWND::default(), "m/^img");

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "an unreadable regular expression does not move"
        );
    }

    /// Committing with an unreadable regular expression does not send out a scan and does not
    /// dismiss the mode (#1444). Going on would just return 0 items after sweeping everything
    /// under the base, and there is nothing on screen that lets the user notice the forgotten
    /// closing `/`.
    #[test]
    fn a_broken_regex_does_not_start_a_search() {
        let (mut state, ab, _calls) = state_with_two_panes();
        let _rx = attach_listing_job_manager(&mut state);
        OmnibarController::activate_search(&mut state, HWND::default());
        ab.set_path("m/^img");

        OmnibarController::execute_search(&mut state, HWND::default());

        assert_eq!(
            state.ui.ui_components.omnibar_mode,
            OmnibarMode::Search,
            "stays in search mode so that it can be retyped"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "no scan is submitted"
        );
    }

    /// Committing with an unreadable exclude pattern (a separator in the middle, #1400) does not
    /// send out a scan and does not dismiss the mode. Dropping to "no condition" and going on
    /// would silently line up in the results the things under what the user meant to exclude.
    #[test]
    fn an_unreadable_exclude_does_not_start_a_search() {
        let (mut state, ab, _calls) = state_with_two_panes();
        let _rx = attach_listing_job_manager(&mut state);
        OmnibarController::activate_search(&mut state, HWND::default());
        ab.set_path("report exclude:build/out");

        OmnibarController::execute_search(&mut state, HWND::default());

        assert_eq!(
            state.ui.ui_components.omnibar_mode,
            OmnibarMode::Search,
            "stays in search mode so that it can be retyped"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "no scan is submitted"
        );
    }

    /// A readable exclude pattern goes on to the search as is (the counterpart of the test above).
    #[test]
    fn a_readable_exclude_starts_a_search() {
        let (mut state, ab, _calls) = state_with_two_panes();
        let _rx = attach_listing_job_manager(&mut state);
        OmnibarController::activate_search(&mut state, HWND::default());
        ab.set_path("report exclude:node_modules/;*.tmp");

        OmnibarController::execute_search(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some()
        );
    }

    /// A search from a saved filter also stops on the same exclude pattern mistake.
    #[test]
    fn search_with_query_does_not_navigate_on_unreadable_exclude() {
        let (mut state, _ab) = state_with_presets(vec![]);
        let _rx = attach_listing_job_manager(&mut state);

        OmnibarController::search_with_query(&mut state, HWND::default(), "x exclude:a/b");

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "an unreadable exclude pattern does not move"
        );
    }

    /// A closed regular expression goes on to the search as is (the counterpart that shows the
    /// tests above are not stopping "regular expressions themselves").
    #[test]
    fn a_closed_regex_starts_a_search() {
        let (mut state, ab, _calls) = state_with_two_panes();
        let _rx = attach_listing_job_manager(&mut state);
        OmnibarController::activate_search(&mut state, HWND::default());
        ab.set_path("m/^img/");

        OmnibarController::execute_search(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some()
        );
    }

    /// Committing a mark also applies to the origin's list.
    #[test]
    fn mark_executes_against_the_origin_pane() {
        let (mut state, ab, calls) = state_with_two_panes();
        OmnibarController::activate_mark(&mut state, HWND::default());
        state.ui.pane_manager.set_active_pane_index(1);
        ab.set_path("*.txt");

        OmnibarController::execute_mark(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(
            received(&calls[0], "mark_by_pattern"),
            "should apply to the origin, pane 0: {:?}",
            calls[0].lock().unwrap()
        );
        assert!(!received(&calls[1], "mark_by_pattern"));
    }

    /// When an origin in the background is moved to another place and dismissed (path sync from
    /// the opposite side, etc.), the focus is not returned to the list — the user is operating the
    /// opposite side or the tree at that time. If the origin is the active pane, it returns to the
    /// list as before.
    #[test]
    fn folding_from_a_background_origin_does_not_move_focus() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        state.ui.pane_manager.set_active_pane_index(1);
        clear_all(&calls);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\elsewhere")));

        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 0);

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(received(&calls[0], FILTER_NONE), "the origin is cleared");
        assert!(
            !received(&calls[1], "set_focus"),
            "must not take the focus to the active side's list: {:?}",
            calls[1].lock().unwrap()
        );

        // When the origin is the active pane, the focus returns from the input field to the list
        // (as before).
        state.ui.pane_manager.set_active_pane_index(0);
        begin_filter(&mut state, &ab);
        clear_all(&calls);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\work")));
        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 0);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(
            received(&calls[0], "set_focus"),
            "{:?}",
            calls[0].lock().unwrap()
        );
    }

    /// Moving to the opposite side while staying in search mode and opening it again rebinds (the
    /// origin moves to the current pane, and the input is empty). The same pattern as Filter is
    /// hand-written in three places, so it is pinned per mode.
    #[test]
    fn activating_search_from_another_pane_rebinds_it() {
        let (mut state, ab, _calls) = state_with_two_panes();
        OmnibarController::activate_search(&mut state, HWND::default());
        ab.set_path("report");
        state.ui.pane_manager.set_active_pane_index(1);

        OmnibarController::activate_search(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Search);
        assert_eq!(ab.path(), "", "the input starts empty");
        let origin = state
            .ui
            .ui_components
            .omnibar_origin
            .as_ref()
            .expect("the origin is recorded");
        assert_eq!(origin.pane_id, state.ui.pane_manager.panes[1].id);
    }

    /// Mark mode is the same (after rebinding, the input field starts with the last pattern
    /// restored).
    #[test]
    fn activating_mark_from_another_pane_rebinds_it() {
        let (mut state, ab, _calls) = state_with_two_panes();
        OmnibarController::activate_mark(&mut state, HWND::default());
        ab.set_path("*.txt");
        state.ui.pane_manager.set_active_pane_index(1);

        OmnibarController::activate_mark(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Mark);
        assert_eq!(
            ab.path(),
            "",
            "a pattern that was not committed is not carried over"
        );
        let origin = state
            .ui
            .ui_components
            .omnibar_origin
            .as_ref()
            .expect("the origin is recorded");
        assert_eq!(origin.pane_id, state.ui.pane_manager.panes[1].id);
    }

    /// When the origin pane disappeared without a rebuild (the last tab was closed), the mode is
    /// dismissed on the spot. If the origin remains, nothing is done.
    #[test]
    fn dismiss_if_origin_gone_folds_only_when_the_origin_is_gone() {
        let (mut state, ab, calls) = state_with_two_panes();
        state.ui.pane_manager.set_active_pane_index(1);
        begin_filter(&mut state, &ab);
        clear_all(&calls);

        OmnibarController::dismiss_if_origin_gone(&mut state, HWND::default());
        assert_eq!(
            state.ui.ui_components.omnibar_mode,
            OmnibarMode::Filter,
            "not dismissed if the origin remains"
        );

        state.ui.pane_manager.panes.truncate(1);
        state.ui.pane_manager.set_active_pane_index(0);
        OmnibarController::dismiss_if_origin_gone(&mut state, HWND::default());
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(state.ui.ui_components.omnibar_origin.is_none());
        assert!(
            !received(&calls[0], "set_focus"),
            "the focus is not moved: {:?}",
            calls[0].lock().unwrap()
        );
    }

    // ===== The table of which modes each activate_* dismisses (#2219) =====

    /// The transient modes (Filter / Command / Search / Mark / Tabs / Go). The source of the rows
    /// and columns of the table test.
    const TRANSIENT_MODES: [OmnibarMode; 6] = [
        OmnibarMode::Filter,
        OmnibarMode::Command,
        OmnibarMode::Search,
        OmnibarMode::Mark,
        OmnibarMode::Tabs,
        OmnibarMode::Go,
    ];

    /// A state with three tabs (so the `Tabs` candidate column is not empty) and an observation
    /// list placed in the active tab. The returned `calls` are the call records of that list.
    fn state_for_mode_table() -> (WindowState, MockAddressBar, Arc<Mutex<Vec<String>>>) {
        let (mut state, ab) = state_with_three_tabs();
        // So that the `Go` candidate column is not empty regardless of how the OS's known folders
        // resolve (the residue check is "there are rows", so if it were empty it would pass
        // without checking anything about whether the mode was dismissed).
        state
            .services
            .registered_folder_manager
            .add(r"D:\registered".to_string());
        let lv = MockListView::new();
        let calls = lv.calls.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        (state, ab, calls)
    }

    /// Enters `mode` and plants the residue that the mode should remove in its cleanup.
    fn enter_mode_with_residue(state: &mut WindowState, ab: &MockAddressBar, mode: OmnibarMode) {
        match mode {
            OmnibarMode::Filter => begin_filter(state, ab),
            OmnibarMode::Command => OmnibarController::activate_command(state, HWND::default()),
            OmnibarMode::Search => OmnibarController::activate_search(state, HWND::default()),
            OmnibarMode::Mark => OmnibarController::activate_mark(state, HWND::default()),
            OmnibarMode::Tabs => OmnibarController::activate_tabs(state, HWND::default()),
            OmnibarMode::Go => OmnibarController::activate_go(state, HWND::default()),
            OmnibarMode::Breadcrumb | OmnibarMode::Edit => unreachable!("not a transient mode"),
            OmnibarMode::TreeFilter => unreachable!("outside the list table; tree table pins it"),
        }
        assert_eq!(
            state.ui.ui_components.omnibar_mode, mode,
            "precondition: entered {mode:?}"
        );
        assert!(
            residue_of(state, mode),
            "precondition: the residue of {mode:?} was planted"
        );
    }

    /// Whether residue that only `mode`'s cleanup (`deactivate_*`) removes is still there.
    fn residue_of(state: &WindowState, mode: OmnibarMode) -> bool {
        let ui = &state.ui.ui_components;
        match mode {
            OmnibarMode::Filter => state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_ref()
                .is_some_and(|lv| lv.filter_active()),
            OmnibarMode::Command => !ui.omnibar_command_results.is_empty(),
            OmnibarMode::Search | OmnibarMode::Mark => ui.omnibar_origin.is_some(),
            OmnibarMode::Tabs => !ui.omnibar_tab_rows.is_empty(),
            OmnibarMode::Go => !ui.omnibar_go_rows.is_empty(),
            OmnibarMode::Breadcrumb | OmnibarMode::Edit => unreachable!("not a transient mode"),
            OmnibarMode::TreeFilter => unreachable!("outside the list table; tree table pins it"),
        }
    }

    /// Calls the target `activate_*`.
    fn activate_into(state: &mut WindowState, target: OmnibarMode) {
        let window = HWND::default();
        match target {
            OmnibarMode::Filter => OmnibarController::activate(state, window),
            OmnibarMode::Command => OmnibarController::activate_command(state, window),
            OmnibarMode::Search => OmnibarController::activate_search(state, window),
            OmnibarMode::Mark => OmnibarController::activate_mark(state, window),
            OmnibarMode::Tabs => OmnibarController::activate_tabs(state, window),
            OmnibarMode::Go => OmnibarController::activate_go(state, window),
            OmnibarMode::Edit => OmnibarController::activate_edit(state, window),
            OmnibarMode::TreeFilter => OmnibarController::activate_tree_filter(state, window),
            OmnibarMode::Breadcrumb => unreachable!("has no activate"),
        }
    }

    /// The table of which `activate_*` dismisses which mode (#2219).
    ///
    /// For every pair of the 6 transient modes of an origin × the 7 entry points (Filter / Command
    /// / Search / Mark / Tabs / Go / Edit), it pins that the mode after entering is the target,
    /// that the origin was dismissed, and that the origin's residue is gone.
    ///
    /// "Dismissed" is measured by `restore_path_mode`, which every `deactivate_*` passes through,
    /// doing a `set_focus` on the list (the target `activate_*` itself does not move the focus to
    /// the list). The residue is per origin (Filter: the list's filter / Command: the candidate
    /// column / Tabs: the rows / Search and Mark: `omnibar_origin`). Residue may remain in only two
    /// kinds of cases:
    /// - Re-entering the same mode. Filter / Search / Mark keep the input via `already`, and
    ///   Command / Tabs / Go rebuild the candidates, so neither becomes empty.
    /// - The pairs that move from Search / Mark to Filter / Search / Mark. The target re-captures
    ///   the same origin, so `omnibar_origin` stays Some — only the record of `set_focus` shows
    ///   whether it was dismissed.
    ///
    /// If the code went back to lining up `dismiss_*_if_active` by hand and dropped one, the row
    /// for that pair would turn red here (the pattern where #1392 dropped `Tabs` in two places, and
    /// #2219 found `activate_command` missing Search and `activate` missing Command / Tabs).
    #[test]
    fn every_activate_folds_every_other_transient_mode() {
        let targets = [
            OmnibarMode::Filter,
            OmnibarMode::Command,
            OmnibarMode::Search,
            OmnibarMode::Mark,
            OmnibarMode::Tabs,
            OmnibarMode::Go,
            OmnibarMode::Edit,
        ];
        let mut failures = Vec::new();
        for from in TRANSIENT_MODES {
            for to in targets {
                let (mut state, ab, calls) = state_for_mode_table();
                enter_mode_with_residue(&mut state, &ab, from);
                calls.lock().unwrap().clear();

                activate_into(&mut state, to);

                let folded = received(&calls, "set_focus");
                let residue = residue_of(&state, from);
                let rebinds_origin = matches!(
                    (from, to),
                    (
                        OmnibarMode::Search | OmnibarMode::Mark,
                        OmnibarMode::Filter | OmnibarMode::Search | OmnibarMode::Mark
                    )
                );
                let expect_folded = from != to;
                let expect_residue = from == to || rebinds_origin;
                if state.ui.ui_components.omnibar_mode != to
                    || folded != expect_folded
                    || residue != expect_residue
                {
                    failures.push(format!(
                        "{from:?} → {to:?}: mode={:?} folded={folded} (expected {expect_folded}) \
                         residue={residue} (expected {expect_residue})",
                        state.ui.ui_components.omnibar_mode
                    ));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "missed dismissals:\n{}",
            failures.join("\n")
        );
    }

    /// What is dismissed before moving to another pane is only Command / Tabs / Go, which are
    /// "bound to the pane" (#1404 / #2216). Filter / Search / Mark, which are bound to the origin,
    /// are carried over. If a mode is added and the classification is forgotten, this turns red.
    #[test]
    fn focus_other_pane_folds_only_pane_unbound_modes() {
        for from in TRANSIENT_MODES {
            let (mut state, ab, _calls) = state_for_mode_table();
            enter_mode_with_residue(&mut state, &ab, from);

            OmnibarController::dismiss_pane_unbound_modes(&mut state, HWND::default());

            let expected = match from {
                OmnibarMode::Command | OmnibarMode::Tabs | OmnibarMode::Go => {
                    OmnibarMode::Breadcrumb
                }
                other => other,
            };
            assert_eq!(
                state.ui.ui_components.omnibar_mode, expected,
                "F6 from {from:?}: only the modes bound to the pane are carried over"
            );
        }
    }

    /// The table that `Esc` goes through (#2225): from any of the 6 transient modes and Edit, a
    /// single `fold_current_mode` returns to the breadcrumb (`true`) and that mode's cleanup
    /// (removing the residue, returning the focus to the list) runs. Breadcrumb has nothing to
    /// dismiss and gives `false` (the side that proceeds to the exit confirmation).
    ///
    /// If one arm is put back to `{}` (as Edit was before #2225), the row for that origin turns
    /// red. What catches the **addition** of a mode is not this array but the exhaustive `match`es
    /// of `enter_mode_with_residue` / `residue_of` / `activate_into` (they do not compile without
    /// writing the new arm).
    #[test]
    fn fold_current_mode_folds_every_mode_to_breadcrumb() {
        let mut failures = Vec::new();
        for from in TRANSIENT_MODES.into_iter().chain([OmnibarMode::Edit]) {
            let (mut state, ab, calls) = state_for_mode_table();
            if from == OmnibarMode::Edit {
                OmnibarController::activate_edit(&mut state, HWND::default());
            } else {
                enter_mode_with_residue(&mut state, &ab, from);
            }
            assert_eq!(
                state.ui.ui_components.omnibar_mode, from,
                "precondition: entered {from:?}"
            );
            calls.lock().unwrap().clear();

            let folded = OmnibarController::fold_current_mode(&mut state, HWND::default());

            let focused_list = received(&calls, "set_focus");
            // Edit has no "residue" (the next `set_mode` overwrites it), so only returning the
            // focus to the list is taken as the evidence of cleanup.
            let residue = from != OmnibarMode::Edit && residue_of(&state, from);
            if !folded
                || state.ui.ui_components.omnibar_mode != OmnibarMode::Breadcrumb
                || !focused_list
                || residue
            {
                failures.push(format!(
                    "{from:?}: folded={folded} mode={:?} focused_list={focused_list} residue={residue}",
                    state.ui.ui_components.omnibar_mode
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "missed dismissals:\n{}",
            failures.join("\n")
        );

        let (mut state, _ab, calls) = state_for_mode_table();
        assert!(
            !OmnibarController::fold_current_mode(&mut state, HWND::default()),
            "Breadcrumb has nothing to dismiss"
        );
        assert!(
            !received(&calls, "set_focus"),
            "Breadcrumb should do nothing but it touched the list: {:?}",
            calls.lock().unwrap()
        );
    }

    /// When entering another mode from Edit (`activate_*`), Edit is not dismissed — this avoids the
    /// round trip in which the immediately following `activate_*` returns the focus that
    /// `deactivate_edit` moved to the list, back to the band. A watch that the activate functions
    /// do not pass through [`fold_current_mode`] even after it gained an Edit arm (#2225). It turns
    /// red if `dismiss_transient_modes_except` starts dismissing Edit.
    #[test]
    fn activate_from_edit_does_not_bounce_focus_through_list() {
        let targets = [
            OmnibarMode::Filter,
            OmnibarMode::Command,
            OmnibarMode::Search,
            OmnibarMode::Mark,
            OmnibarMode::Tabs,
            OmnibarMode::Go,
            OmnibarMode::Edit,
        ];
        for to in targets {
            let (mut state, _ab, calls) = state_for_mode_table();
            OmnibarController::activate_edit(&mut state, HWND::default());
            calls.lock().unwrap().clear();

            activate_into(&mut state, to);

            assert_eq!(state.ui.ui_components.omnibar_mode, to, "Edit → {to:?}");
            assert!(
                !received(&calls, "set_focus"),
                "Edit → {to:?}: must not bounce the focus through the list: {:?}",
                calls.lock().unwrap()
            );
        }
    }

    // ===== Held filter (#1347) =====

    /// When `Shift+Enter` (on the controller side, [`hold_current_query`]) moves the current
    /// matching term into a hold, it is set on the tab, the filter is not cleared, and only the
    /// mode is dismissed back to the breadcrumb.
    #[test]
    fn holding_pins_the_query_and_folds_without_unfiltering() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        clear_all(&calls);

        OmnibarController::hold_current_query(&mut state, HWND::default());

        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .as_deref(),
            Some("a")
        );
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        let last_filter = last_set_filter(&calls[0]);
        assert_eq!(
            last_filter,
            Some(HELD_FILTER_A.to_string()),
            "the filter must not be cleared and must stay as the held term (set_held_filter with folder exemption, #2229): {:?}",
            calls[0].lock().unwrap()
        );
    }

    /// Even after navigating to another folder following a hold, the held term is re-applied to
    /// the new model on every rebuild (at the start of `on_model_rebuilt`, independent of the
    /// mode).
    #[test]
    fn a_held_filter_is_reapplied_after_navigating() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());
        clear_all(&calls);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\elsewhere")));

        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 0);

        assert!(
            received(&calls[0], HELD_FILTER_A),
            "the held term must be re-applied even after moving folders (set_held_filter with folder exemption, #2229): {:?}",
            calls[0].lock().unwrap()
        );
    }

    /// Even if the input is changed with `/` once more while held, dismissing the mode returns the
    /// filter to the held term (it does not become a clear of everything).
    #[test]
    fn esc_in_filter_mode_falls_back_to_the_held_query() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());
        OmnibarController::activate(&mut state, HWND::default());
        ab.set_path("ab");
        OmnibarController::on_query_changed(&mut state);
        clear_all(&calls);

        OmnibarController::deactivate(&mut state, HWND::default());

        let last_filter = last_set_filter(&calls[0]);
        assert_eq!(
            last_filter,
            Some(HELD_FILTER_A.to_string()),
            "after dismissing, it must return to the held term (a), and must not become a clear of everything (None) (#2229): {:?}",
            calls[0].lock().unwrap()
        );
    }

    /// When entering with `/` while held, the held term is put in the input field and selected
    /// entirely.
    #[test]
    fn activate_prefills_the_held_query() {
        let (mut state, ab, _calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());

        OmnibarController::activate(&mut state, HWND::default());

        assert_eq!(ab.path(), "a");
        let end = "a".encode_utf16().count();
        assert_eq!(ab.selection(), (0, end));
    }

    /// Releasing drops both the tab's hold and the model's filter and returns `true`. Without a
    /// hold, `false`.
    #[test]
    fn releasing_clears_the_tab_and_the_model() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());
        clear_all(&calls);

        assert!(OmnibarController::release_held_filter(
            &mut state,
            HWND::default()
        ));
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .is_none()
        );
        assert!(
            received(&calls[0], FILTER_NONE),
            "{:?}",
            calls[0].lock().unwrap()
        );

        assert!(!OmnibarController::release_held_filter(
            &mut state,
            HWND::default()
        ));
    }

    /// While a held filter is in effect, "Up" (`clear_filter_if_filtering`, #1442) is not used as
    /// a step that releases it — the hold is specified to survive navigation.
    #[test]
    fn go_up_does_not_spend_a_press_on_a_held_filter() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());
        clear_all(&calls);

        assert!(!OmnibarController::clear_filter_if_filtering(
            &mut state,
            HWND::default()
        ));
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        let recorded = calls[0].lock().unwrap().clone();
        assert!(
            recorded.is_empty(),
            "must not release the hold: {recorded:?}"
        );
    }

    /// A hold belongs to a tab. It is not applied on a rebuild in which a different tab of the same
    /// pane has become the displayed one.
    #[test]
    fn a_held_filter_belongs_to_its_tab() {
        let (mut state, ab, _calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());
        let pane = &mut state.ui.pane_manager.panes[0];
        let new_tab = pane.add_tab(VirtualPath::from_physical(PathBuf::from(r"C:\other")));
        pane.switch_tab(new_tab);
        let mock = MockListView::new();
        let new_tab_calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));

        OmnibarController::on_model_rebuilt(&mut state, HWND::default(), 0);

        let recorded = new_tab_calls.lock().unwrap().clone();
        assert!(
            recorded.is_empty(),
            "the held term must not flow to another tab's list: {recorded:?}"
        );
    }

    /// Holding with the input left empty releases rather than sets a hold.
    #[test]
    fn holding_an_empty_query_releases() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        ab.set_path("");
        clear_all(&calls);

        OmnibarController::hold_current_query(&mut state, HWND::default());

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .is_none()
        );
        assert!(
            received(&calls[0], FILTER_NONE),
            "{:?}",
            calls[0].lock().unwrap()
        );
    }

    /// A toggle while retyping over the held term is not a "release" but "hold again with the
    /// current matching term". If it looked only at whether it is held and released, the list
    /// would return to all items with the matching term still in the input field.
    #[test]
    fn toggling_while_retyping_over_a_held_filter_reholds_the_new_query() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());
        OmnibarController::activate(&mut state, HWND::default());
        ab.set_path("ab");
        OmnibarController::on_query_changed(&mut state);
        clear_all(&calls);

        OmnibarController::toggle_held_filter(&mut state, HWND::default());

        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .as_deref(),
            Some("ab")
        );
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert_eq!(
            last_set_filter(&calls[0]),
            Some("set_held_filter(\"ab\")".to_string())
        );
    }

    /// If not typing but held, the toggle releases; if neither, it enters filter mode.
    #[test]
    fn toggling_outside_the_filter_mode_releases_or_starts_filtering() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());
        clear_all(&calls);

        OmnibarController::toggle_held_filter(&mut state, HWND::default());
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .is_none()
        );
        assert!(received(&calls[0], FILTER_NONE));

        OmnibarController::toggle_held_filter(&mut state, HWND::default());
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .is_none()
        );
    }

    /// "Up" while retyping over the held term uses the first step to clear (= return to the held
    /// term) as before. If the held term was merely put in as is, nothing changes on screen, so it
    /// does not swallow the press.
    #[test]
    fn go_up_while_retyping_over_a_held_filter_falls_back_to_it() {
        let (mut state, ab, calls) = state_with_two_panes();
        begin_filter(&mut state, &ab);
        OmnibarController::hold_current_query(&mut state, HWND::default());
        OmnibarController::activate(&mut state, HWND::default());

        // The held term as is: not swallowed.
        assert!(!OmnibarController::clear_filter_if_filtering(
            &mut state,
            HWND::default()
        ));
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);

        // Retyped: the first step is used, and it returns to the held term.
        ab.set_path("ab");
        OmnibarController::on_query_changed(&mut state);
        clear_all(&calls);
        assert!(OmnibarController::clear_filter_if_filtering(
            &mut state,
            HWND::default()
        ));
        assert_eq!(last_set_filter(&calls[0]), Some(HELD_FILTER_A.to_string()));
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .as_deref(),
            Some("a")
        );
    }

    /// If the held term has not a single condition that acts on names (only tokens that presuppose
    /// I/O, such as `content:`), `held_scope_mask` is `None` even when the setting is on. The list
    /// side is not filtering and still shows all items, so returning it as a mask would leave only
    /// the operation's targets empty because of a term that has no effect on the list.
    ///
    /// Fails when: it returns `Some` unconditionally just because the setting is on.
    #[test]
    fn held_scope_mask_is_none_when_the_held_query_filters_nothing() {
        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        state.ui.pane_manager.panes[0].active_tab_mut().held_filter =
            Some("content:foo".to_string());
        state.services.config_repository = Some(Arc::new(FixedConfigStore(AppConfig {
            filter: Some(crate::domain::config::FilterConfig {
                clear_on_go_up: None,
                hide_patterns: None,
                held_scopes_operations: Some(true),
            }),
            ..Default::default()
        })));

        assert_eq!(OmnibarController::held_scope_mask(&state), None);
    }

    /// Even if the held term contains a metadata condition, `held_scope_mask` returns it when the
    /// setting is on (#2577. The operation's expansion evaluates the metadata). A held term of
    /// only metadata conditions is also not treated as "no condition".
    ///
    /// Fails when: a held term that contains a metadata condition is made `None` / the emptiness
    /// check stays on `ItemCondition::parse`, which drops metadata, and makes `width:>1920`
    /// `None`.
    #[test]
    fn held_scope_mask_carries_metadata_held_filter() {
        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        state.services.config_repository = Some(Arc::new(FixedConfigStore(AppConfig {
            filter: Some(crate::domain::config::FilterConfig {
                clear_on_go_up: None,
                hide_patterns: None,
                held_scopes_operations: Some(true),
            }),
            ..Default::default()
        })));

        state.ui.pane_manager.panes[0].active_tab_mut().held_filter =
            Some("*.jpg width:>1920".to_string());
        assert_eq!(
            OmnibarController::held_scope_mask(&state),
            Some("*.jpg width:>1920".to_string())
        );

        state.ui.pane_manager.panes[0].active_tab_mut().held_filter =
            Some("width:>1920".to_string());
        assert_eq!(
            OmnibarController::held_scope_mask(&state),
            Some("width:>1920".to_string())
        );

        state.ui.pane_manager.panes[0].active_tab_mut().held_filter = Some("*.jpg".to_string());
        assert_eq!(
            OmnibarController::held_scope_mask(&state),
            Some("*.jpg".to_string())
        );
    }

    // ===== Tree filter (#1447 / OmnibarMode::TreeFilter) =====

    /// The call records of a mock.
    type Calls = Arc<Mutex<Vec<String>>>;

    /// Places a tree (with 2 roots) in `state_with_two_panes` and puts the tree in the focused
    /// state. The returned `list_calls` are in pane-number order, and `tree_calls` are the call
    /// records of the tree.
    fn tree_focused_state() -> (WindowState, MockAddressBar, Vec<Calls>, Calls) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::FocusedPane;
        use crate::tests::mocks::MockTreeView;

        let (mut state, ab, list_calls) = state_with_two_panes();
        let roots = [r"C:\work", r"D:\other"]
            .iter()
            .map(|p| {
                FileItem::new(
                    p[3..].to_string(),
                    PathBuf::from(p),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        let tv = MockTreeView::new(roots);
        let tree_calls = tv.calls.clone();
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state.ui.layout_state.show_tree_view = true;
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        (state, ab, list_calls, tree_calls)
    }

    fn tree_filtered(state: &WindowState) -> bool {
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .is_some_and(|tv| tv.tree_filter_active())
    }

    fn list_filtered(state: &WindowState) -> bool {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .is_some_and(|lv| lv.filter_active())
    }

    /// Enters the tree filter with the focus on the tree and types the matching term `a`.
    fn begin_tree_filter(state: &mut WindowState, ab: &MockAddressBar) {
        OmnibarController::activate_tree_filter(state, HWND::default());
        ab.set_path("a");
        OmnibarController::on_tree_query_changed(state);
    }

    /// `/` with the focus on the tree enters the tree filter, and keystrokes filter only the tree.
    /// The list is not filtered, the mode does not become Filter, and no origin is recorded.
    ///
    /// Fails when: the entry point for `/` always goes to the list's `activate` without looking at
    /// the focus (the mode becomes Filter, the list is filtered, and the tree is not filtered).
    #[test]
    fn slash_on_tree_focus_enters_tree_filter_and_list_is_untouched() {
        let (mut state, ab, list_calls, _tree_calls) = tree_focused_state();

        OmnibarController::activate_for_focus(&mut state, HWND::default());
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::TreeFilter);
        assert!(
            !tree_filtered(&state),
            "merely entering does not filter (empty input)"
        );

        ab.set_path("a");
        OmnibarController::on_tree_query_changed(&mut state);

        assert!(
            tree_filtered(&state),
            "the tree is filtered by the matching term"
        );
        assert!(!list_filtered(&state), "the list is not filtered");
        for calls in &list_calls {
            assert!(
                !calls
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|c| c.starts_with("set_filter")),
                "the matching term must not flow to the list: {:?}",
                calls.lock().unwrap()
            );
        }
        assert!(state.ui.ui_components.omnibar_origin.is_none());

        // Returning to only whitespace clears it.
        ab.set_path("  ");
        OmnibarController::on_tree_query_changed(&mut state);
        assert!(!tree_filtered(&state));
    }

    /// `/` with the focus on the list (including the case where the tree is hidden and only the
    /// focus remains) is the list filter as before. The tree is not filtered.
    #[test]
    fn slash_on_list_focus_still_enters_list_filter() {
        use crate::presentation::windows::window_state::FocusedPane;
        for (focus, show_tree) in [
            (FocusedPane::ListView, true),
            (FocusedPane::TreeView, false),
        ] {
            let (mut state, ab, list_calls, _tree_calls) = tree_focused_state();
            state.ui.layout_state.last_focused_pane = focus;
            state.ui.layout_state.show_tree_view = show_tree;

            OmnibarController::activate_for_focus(&mut state, HWND::default());
            ab.set_path("a");
            OmnibarController::on_query_changed(&mut state);

            assert_eq!(
                state.ui.ui_components.omnibar_mode,
                OmnibarMode::Filter,
                "{focus:?} / tree shown={show_tree}"
            );
            assert!(received(&list_calls[0], FILTER_A));
            assert!(!tree_filtered(&state));
        }
    }

    /// `Esc` (`fold_current_mode`) clears the tree filter, returns to the breadcrumb, and returns
    /// the focus to the tree.
    #[test]
    fn escape_folds_tree_filter_and_clears_it() {
        let (mut state, ab, _list_calls, tree_calls) = tree_focused_state();
        begin_tree_filter(&mut state, &ab);
        assert!(tree_filtered(&state), "precondition: the tree is filtered");
        tree_calls.lock().unwrap().clear();

        assert!(OmnibarController::fold_current_mode(
            &mut state,
            HWND::default()
        ));

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(!tree_filtered(&state));
        assert!(
            received(&tree_calls, "set_focus"),
            "the focus returns to the tree: {:?}",
            tree_calls.lock().unwrap()
        );
    }

    /// When the tree is hidden, the tree filter is dismissed. The focus is not sent to the hidden
    /// tree.
    ///
    /// Fails when: the hide route leaves TreeFilter (keystrokes in the band filter an invisible
    /// tree, and `Enter` / `Esc` send the focus to the hidden tree) / dismissing does a
    /// `set_focus` on the hidden tree.
    #[test]
    fn hiding_the_tree_folds_tree_filter_without_focusing_it() {
        let (mut state, ab, _list_calls, tree_calls) = tree_focused_state();
        begin_tree_filter(&mut state, &ab);
        tree_calls.lock().unwrap().clear();
        state.ui.layout_state.show_tree_view = false;

        OmnibarController::dismiss_tree_filter_for_hidden_tree(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(!tree_filtered(&state));
        assert!(
            !received(&tree_calls, "set_focus"),
            "the focus is not sent to the hidden tree: {:?}",
            tree_calls.lock().unwrap()
        );

        // If not TreeFilter, do nothing (the list's Filter is not caught up in it).
        OmnibarController::activate(&mut state, HWND::default());
        OmnibarController::dismiss_tree_filter_for_hidden_tree(&mut state, HWND::default());
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);
    }

    /// Even when the filter is left while the tree selection is locked (#1898), the selection does
    /// not return to the current location.
    ///
    /// **Fails when**: `deactivate_tree_filter_inner` lacks the lock check (the locked selection
    /// chosen by filtering is taken away to the current location at the moment of leaving). As a
    /// control, it also checks that without the lock the same operation returns to the current
    /// location `C:\work`.
    #[test]
    fn leaving_tree_filter_keeps_a_locked_selection() {
        fn run(locked: bool) -> Option<usize> {
            let (mut state, ab, _list_calls, _tree_calls) = tree_focused_state();
            let roots = state.ui.tree_view_state.view.as_ref().unwrap().root_nodes();
            for (&node, path) in roots.iter().zip([r"C:\work", r"D:\other"]) {
                state
                    .ui
                    .tree_view_state
                    .item_map
                    .insert(node, VirtualPath::from_string(path));
            }
            let active = state.ui.pane_manager.active_pane_index();
            let pane = &mut state.ui.pane_manager.panes[active];
            let tab = pane.add_tab(VirtualPath::from_string(r"C:\work"));
            pane.switch_tab(tab);
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .unwrap()
                .select_node(roots[1]);
            state.ui.tree_view_state.locked = locked;
            begin_tree_filter(&mut state, &ab);

            OmnibarController::deactivate_tree_filter(&mut state, HWND::default());

            assert!(!tree_filtered(&state));
            let selected = state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .unwrap()
                .selected_node();
            assert!(selected == Some(roots[0]) || selected == Some(roots[1]));
            selected.map(|s| roots.iter().position(|&r| r == s).unwrap())
        }

        assert_eq!(
            run(true),
            Some(1),
            "while locked, the selection of D:\\other should remain"
        );
        assert_eq!(
            run(false),
            Some(0),
            "control: without the lock it returns to the current location C:\\work"
        );
    }

    /// `Enter` moves only the focus to the tree, keeping both the mode and the filter.
    #[test]
    fn enter_in_tree_filter_moves_focus_to_the_tree_and_keeps_the_filter() {
        let (mut state, ab, _list_calls, tree_calls) = tree_focused_state();
        begin_tree_filter(&mut state, &ab);
        tree_calls.lock().unwrap().clear();

        OmnibarController::focus_tree_keeping_filter(&state);

        assert!(received(&tree_calls, "set_focus"));
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::TreeFilter);
        assert!(tree_filtered(&state));
    }

    /// Pressing the list's `/` (`activate`) during a tree filter dismisses the tree filter and then
    /// enters the list's Filter. The reverse (`/` on the tree during the list's Filter) is the
    /// same.
    ///
    /// Fails when: `dismiss_transient_modes_except` does not dismiss TreeFilter (the tree is left
    /// filtered).
    #[test]
    fn entering_list_filter_folds_tree_filter() {
        let (mut state, ab, _list_calls, tree_calls) = tree_focused_state();
        begin_tree_filter(&mut state, &ab);
        tree_calls.lock().unwrap().clear();

        OmnibarController::activate(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Filter);
        assert!(!tree_filtered(&state), "the tree's filter is cleared");
        assert!(
            !received(&tree_calls, "set_focus"),
            "the cleanup for moving to the next mode does not send the focus to the tree: {:?}",
            tree_calls.lock().unwrap()
        );

        // Reverse direction: move to the tree during the list's Filter and press `/`.
        ab.set_path("b");
        OmnibarController::on_query_changed(&mut state);
        assert!(list_filtered(&state), "precondition: the list is filtered");

        OmnibarController::activate_for_focus(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::TreeFilter);
        assert!(!list_filtered(&state), "the list's filter is cleared");
        assert!(state.ui.ui_components.omnibar_origin.is_none());
    }

    /// Opening the palette with `:` from the list during a tree filter dismisses the tree's filter
    /// but does not send the focus to the tree (PR#2450 review P2).
    ///
    /// Fails when: the cleanup does a `set_focus` on the tree (on a real machine the synchronous
    /// `ILVN_GOT_FOCUS` changes `last_focused_pane` to TreeView, and the palette drops the
    /// list-oriented commands from its candidates. The mock raises no notification, so the
    /// `set_focus` call itself is what is checked).
    #[test]
    fn opening_the_palette_from_tree_filter_does_not_focus_the_tree() {
        let (mut state, ab, _list_calls, tree_calls) = tree_focused_state();
        begin_tree_filter(&mut state, &ab);
        state.ui.layout_state.last_focused_pane = super::super::FocusedPane::ListView;
        tree_calls.lock().unwrap().clear();

        OmnibarController::activate_command(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Command);
        assert!(!tree_filtered(&state), "the tree's filter is cleared");
        assert!(
            !received(&tree_calls, "set_focus"),
            "the focus is not sent to the tree: {:?}",
            tree_calls.lock().unwrap()
        );
        assert_eq!(
            state.ui.layout_state.last_focused_pane,
            super::super::FocusedPane::ListView
        );
    }

    /// `/` again on a tree that is already in TreeFilter: the input field's matching term is kept,
    /// and the filter is maintained too.
    #[test]
    fn slash_again_in_tree_filter_keeps_the_query() {
        let (mut state, ab, _list_calls, _tree_calls) = tree_focused_state();
        begin_tree_filter(&mut state, &ab);

        OmnibarController::activate_for_focus(&mut state, HWND::default());

        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::TreeFilter);
        assert_eq!(ab.path(), "a");
        assert!(tree_filtered(&state));
    }

    /// The tree filter is not dismissed by a pane move, a list rebuild or the disappearance of the
    /// origin (the tree is the one shared view in the window and has no list origin).
    ///
    /// Fails when: `mode_binding` classifies TreeFilter as Pane / Origin.
    #[test]
    fn pane_switch_and_model_rebuilt_do_not_fold_tree_filter() {
        let (mut state, ab, _list_calls, _tree_calls) = tree_focused_state();
        begin_tree_filter(&mut state, &ab);
        let window = HWND::default();

        OmnibarController::dismiss_pane_unbound_modes(&mut state, window);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::TreeFilter);
        assert!(tree_filtered(&state));

        // It is not dismissed by either a rebuild of the same folder or a rebuild after moving to
        // another folder.
        OmnibarController::on_model_rebuilt(&mut state, window, 0);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\elsewhere")));
        OmnibarController::on_model_rebuilt(&mut state, window, 0);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::TreeFilter);
        assert!(tree_filtered(&state));

        // It is not dismissed even if the origin (which TreeFilter does not have) cannot be looked
        // up. The same after a pane has disappeared.
        state.ui.pane_manager.panes.truncate(1);
        OmnibarController::dismiss_if_origin_gone(&mut state, window);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::TreeFilter);
        assert!(tree_filtered(&state));
    }

    /// Even if the model is rebuilt by a root rebuild and loses the filter, `reapply_tree_filter`
    /// applies it again with the input field's matching term. It does nothing unless a tree filter
    /// is active.
    #[test]
    fn reapply_tree_filter_restores_the_query_after_roots_rebuild() {
        let (mut state, ab, _list_calls, _tree_calls) = tree_focused_state();
        begin_tree_filter(&mut state, &ab);
        // Equivalent to swapping the model: the new model is unfiltered.
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .set_tree_filter(None);
        assert!(!tree_filtered(&state), "precondition: the filter was lost");

        OmnibarController::reapply_tree_filter(&mut state);

        assert!(tree_filtered(&state));

        // Do nothing unless a tree filter is active (even if a term remains in the input field).
        OmnibarController::fold_current_mode(&mut state, HWND::default());
        ab.set_path("a");
        OmnibarController::reapply_tree_filter(&mut state);
        assert!(!tree_filtered(&state));
    }
}
