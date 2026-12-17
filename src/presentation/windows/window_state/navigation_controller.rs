use super::WindowState;
use super::pane_controller::PaneController;
use super::tab::{PendingDriveFallback, PendingSelection, SeedOrigin, SelectionRestore, TabSeed};
use super::{DirWatcherController, DirectoryListingController};
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::itemviews::item_list_view::ViewPlaceholder;
use crate::presentation::panels::PanelHost;
use windows::Win32::Foundation::HWND;

pub struct NavigationController;

/// A drive-cycle request carried to the worker that decides its destination (#3046).
///
/// Everything the cycling rule reads from the window is captured here on the UI thread, so the
/// worker needs only the file system to ask readiness.
#[derive(Clone)]
pub(crate) struct DriveCycleRequest {
    /// The request number (`state.ui.drive_cycle_seq` when it was made).
    pub(crate) seq: u64,
    /// The pane that was active.
    pub(crate) pane_index: usize,
    /// The identity of that pane's active tab. The result is adopted only while it is still the
    /// active tab (a duplicated tab has the same location, PR#3143 review).
    tab: crate::application::roles_updater::ViewId,
    /// That pane's location. The result is adopted only while the pane is still here.
    pub(crate) origin: VirtualPath,
    /// `origin.address_bar_path()`, the form the base is matched in.
    shown: String,
    /// `FileSystem::list_drives()`.
    drives: Vec<String>,
    /// The drive the drive bar had selected.
    selected: Option<String>,
    forward: bool,
}

impl DriveCycleRequest {
    /// The drive root to enter, by [`NavigationController::cycle_drive_target`] with `is_ready`
    /// as the readiness answer. `None` only when there is no drive.
    pub(crate) fn resolve_with(&self, is_ready: impl Fn(&str) -> bool) -> Option<String> {
        NavigationController::cycle_drive_target(
            &self.drives,
            &self.shown,
            self.selected.as_deref(),
            self.forward,
            is_ready,
        )
        .map(|index| self.drives[index].clone())
    }
}

/// Where `dispatch_prepared` goes when it decides to divert instead of submitting the request
/// (#1395).
enum PreparedDispatch {
    /// Submit as is (no lock, or Replace/Settle).
    Normal(crate::application::navigator::NavigationRequest),
    /// Get away from the locked tab. `seed` is `Some` only for Back/Forward/Jump, which carry the
    /// history over.
    Diverted {
        path: VirtualPath,
        target_name: Option<String>,
        seed: Option<TabSeed>,
    },
}

impl NavigationController {
    pub fn go_up(
        state: &mut WindowState,
        pane_index: usize,
    ) -> Result<Vec<crate::domain::FileItem>, AppError> {
        PaneController::with_pane_mut(state, pane_index, |pane| {
            pane.active_tab_mut().navigator.go_up()
        })
    }

    pub fn set_path(
        state: &mut WindowState,
        pane_index: usize,
        path: VirtualPath,
    ) -> Result<Vec<crate::domain::FileItem>, AppError> {
        PaneController::with_pane_mut(state, pane_index, |pane| {
            pane.active_tab_mut().navigator.set_path(path)
        })
    }

    pub fn get_focused_item(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<crate::domain::FileItem> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let lv = pane.active_tab().list_view.as_ref()?;
        let index = lv.get_focused_item_index()?;
        lv.item_at(index as usize)
    }

    pub fn refresh_active_pane(
        state: &mut WindowState,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        NavigationController::refresh_pane(
            state,
            state.ui.pane_manager.active_pane_index(),
            target_name,
        )
    }

    pub fn refresh_all_panes(state: &mut WindowState) -> Result<(), windows::core::Error> {
        for i in 0..state.ui.pane_manager.panes.len() {
            NavigationController::refresh_pane(state, i, None)?;
        }
        Ok(())
    }

    /// Returns the directory item focused in the active pane as the canonical URL that the
    /// Pinned / bookmark management uses for saving and matching (#657 review).
    ///
    /// The derivation itself is closed inside
    /// [`item_canonical_url`](crate::application::navigator::item_canonical_url) (see its doc
    /// for how synthetic listings, flat-ID clouds, and section headings are handled). What this
    /// adds is only the extraction of "the focused item of the active pane" and the narrowing to
    /// **directories only**. Returns `None` when there is no focus or the item is not a
    /// directory.
    pub fn focused_dir_canonical_url(state: &WindowState, pane_index: usize) -> Option<String> {
        let tab = state.ui.pane_manager.panes[pane_index].active_tab();
        let lv = tab.list_view.as_ref()?;
        let index = lv.get_focused_item_index()?;
        if index < 0 {
            return None;
        }
        let item = lv.item_at(index as usize)?;
        if item.file_type != crate::domain::FileType::Directory {
            return None;
        }
        let current = state.ui.pane_manager.panes[pane_index].get_current_path();
        crate::application::navigator::item_canonical_url(current, &item)
    }

    /// Asynchronous navigation by path (opening a folder / address bar Enter / menu Open, etc.).
    /// Resolves the FS with `prepare_set_path` and submits the listing to the Concurrent lane.
    /// On failure it shows an error dialog. `target_name` is the item name to focus after
    /// completion; `Some(String::new())` selects the first item.
    ///
    /// **A navigation of a locked tab (#1395) is diverted here.** If the active tab is locked, the
    /// place is not moved and the destination is opened in a new tab with
    /// [`open_diverted_tab`](Self::open_diverted_tab) (the TC way). A system-originated set-aside
    /// (the ancestor of a vanished folder, home on FS invalidation, the archive encoding sweep,
    /// the re-navigation after a password entry) is not a move the user made in place, so call
    /// [`navigate_to_path_as_fallback`](Self::navigate_to_path_as_fallback) instead.
    pub fn navigate_to_path(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: VirtualPath,
        target_name: Option<String>,
    ) {
        if !NavigationController::active_tab_locked(state, pane_index) {
            NavigationController::navigate_to_path_as_fallback(
                state,
                window,
                pane_index,
                path,
                target_name,
            );
            return;
        }
        // Before deciding whether to divert, build the request **relative to the locked tab**. The
        // input is in the notation as seen from that tab (a root-relative one such as `\Windows`
        // is completed with that tab's drive), and a destination that cannot be resolved (a
        // Recycle Bin item that cannot be opened, an FS that cannot be resolved) becomes an error
        // here and nothing is opened — passing the raw input to a new tab would make the new tab
        // itself the completion base, and even on failure one tab that cannot be opened would
        // remain. `prepare_set_path` does not change the navigator, so the locked tab does not
        // move even when diverted.
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            pane.active_tab_mut().navigator.prepare_set_path(path)
        };
        let mut req = match result {
            Ok(req) => req,
            Err(e) => {
                NavigationController::show_navigation_error(window, &e);
                return;
            }
        };
        req.target_name = target_name;
        // If the destination is the place we are already in (the current breadcrumb segment, the
        // button of the current drive, etc.), do not divert. The current location does not move,
        // so there is nothing to protect, and diverting would only add a tab of the same place.
        let here = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .is_some_and(|pane| pane.active_tab().navigator.get_current_path() == &req.path);
        if here {
            NavigationController::request_navigation(state, pane_index, req);
            return;
        }
        unsafe {
            NavigationController::open_diverted_tab(
                state,
                window,
                pane_index,
                req.path,
                req.target_name,
                None,
            );
        }
    }

    /// The body of [`navigate_to_path`](Self::navigate_to_path). **Always moves in place without
    /// looking at the lock (#1395).**
    ///
    /// It may be called only for **system-originated set-asides that the user did not cause**,
    /// such as the fallback to the ancestor of a vanished folder (#552), the set-aside to home
    /// from an invalidated FS, the archive file name encoding sweep, and the re-navigation after
    /// a password entry for an encrypted archive. It moves the current location even for a locked
    /// tab — otherwise the tab would stay at a nonexistent place or an invalidated FS.
    pub fn navigate_to_path_as_fallback(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: VirtualPath,
        target_name: Option<String>,
    ) {
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            pane.active_tab_mut().navigator.prepare_set_path(path)
        };
        match result {
            Ok(mut req) => {
                req.target_name = target_name;
                NavigationController::request_navigation(state, pane_index, req);
            }
            Err(e) => NavigationController::show_navigation_error(window, &e),
        }
    }

    /// Whether the active tab of `pane_index` is locked (#1395).
    fn active_tab_locked(state: &WindowState, pane_index: usize) -> bool {
        state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .is_some_and(|pane| pane.active_tab().attrs.locked)
    }

    /// Opens a navigation diverted away from a locked tab (#1395) in a new tab. After opening, if
    /// `pane_index` is not the original active pane, the active pane and focus are restored.
    ///
    /// **Why restoring is needed**: `open_path_in_new_tab` makes the pane it opened in active
    /// unconditionally. When the opposite-pane sync (`sync_pane_path` / `open_path_in_other_pane`
    /// / `swap_pane_paths` / `cycle_drive`) hits a locked tab of the opposite pane, letting that
    /// pass through would switch the active pane to the pane that is not the target of the
    /// operation.
    ///
    /// # Safety
    /// Because it calls `open_path_in_new_tab`.
    unsafe fn open_diverted_tab(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: VirtualPath,
        target_name: Option<String>,
        seed: Option<TabSeed>,
    ) {
        let original_active_pane = state.ui.pane_manager.active_pane_index();
        unsafe {
            NavigationController::open_path_in_new_tab(
                state,
                window,
                pane_index,
                path,
                target_name,
                seed,
            );
        }
        if pane_index != original_active_pane {
            state
                .ui
                .pane_manager
                .set_active_pane_index(original_active_pane);
            super::LayoutController::focus_content_view(state, original_active_pane);
            PanelHost::url_changed(state, window);
        }
    }

    /// Syncs the paths of the two panes (#869, equivalent to AFxW's `O` / `Shift+O`).
    ///
    /// If `to_other` is `true`, the opposite pane is set to the path of the active pane; if
    /// `false`, the active pane is set to the path of the opposite pane. The navigation is an
    /// ordinary navigation (`NavKind::Push`) via [`navigate_to_path`](Self::navigate_to_path), so
    /// it is pushed onto the history of the synced pane, and the watcher is re-attached
    /// automatically when the listing completes. Focus and the active pane do not move (the sync
    /// only aligns the displayed location and does not change the pane that is the target of the
    /// operation).
    ///
    /// In single-pane display there is no sync destination, so it shows a warning toast and does
    /// nothing. It also does nothing when the same path is already open (no history entry of the
    /// same path is pushed).
    pub fn sync_pane_path(state: &mut WindowState, window: HWND, to_other: bool) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let active_index = state.ui.pane_manager.active_pane_index();
        if state.ui.pane_manager.panes.len() < 2 {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-pane-sync-needs-dual"
                )));
            }
            return;
        }
        let other_index = if active_index == 0 { 1 } else { 0 };
        let (source_index, dest_index) = if to_other {
            (active_index, other_index)
        } else {
            (other_index, active_index)
        };

        let source_path = state.ui.pane_manager.panes[source_index]
            .get_current_path()
            .clone();
        if state.ui.pane_manager.panes[dest_index].get_current_path() == &source_path {
            // While the continuous path sync (#1432) is on, re-take the base even if the places are
            // already the same — this is the operation for going back from a relative
            // correspondence to an absolute sync. When it does move, the re-take happens on
            // completion (`NavSyncJobOrigin::PaneCommand`).
            NavigationController::rebase_nav_sync_to_current(state);
            return;
        }

        NavigationController::navigate_pane_marked(state, window, dest_index, source_path);
    }

    /// Toggles the continuous path sync (#1432).
    ///
    /// Turning it on records the locations of both panes at that moment as the reference point
    /// ([`NavSyncBase`]). The following itself (the navigation of the opposite pane on listing
    /// completion) is not done here. In single-pane display there is no counterpart, so it is not
    /// turned on and a warning toast is shown. **Turning it off is allowed regardless of the
    /// number of panes** — this prevents the user from being unable to turn it off themselves
    /// when one of the routes that collapse to a single pane forgot to turn it off.
    ///
    /// `window` is accepted to match the shape of the other command arms (it is unused for now).
    ///
    /// [`NavSyncBase`]: crate::application::nav_sync::NavSyncBase
    pub fn toggle_nav_sync(state: &mut WindowState, _window: HWND) {
        use crate::application::nav_sync::NavSyncBase;
        use crate::presentation::components::toast_notification::ToastOptions;

        if state.ui.nav_sync.is_none() && state.ui.pane_manager.panes.len() < 2 {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-nav-sync-needs-dual"
                )));
            }
            return;
        }
        let turned_on = if state.ui.nav_sync.is_some() {
            state.ui.nav_sync = None;
            false
        } else {
            let panes = &state.ui.pane_manager.panes;
            state.ui.nav_sync = Some(NavSyncBase::new(
                panes[0].get_current_path().clone(),
                panes[1].get_current_path().clone(),
            ));
            true
        };
        if let Some(toast) = &mut state.ui.toast_manager {
            let message = if turned_on {
                crate::fl!("toast-nav-sync-on")
            } else {
                crate::fl!("toast-nav-sync-off")
            };
            toast.show(ToastOptions::info(message));
        }
        super::StatusUiController::update_status_info(state);
    }

    /// Turns off the continuous path sync (#1432). No toast is shown. Call it from routes where
    /// the counterpart pane goes away, such as switching to a single pane. Updating the status
    /// bar is left to the caller.
    pub fn disable_nav_sync(state: &mut WindowState) {
        state.ui.nav_sync = None;
    }

    /// The following of the continuous path sync (#1432). Called from
    /// [`DirectoryListingController::handle_list_dir_complete`] when the listing of the tab
    /// `pane_idx` / `tab_idx` succeeded and its location is settled.
    ///
    /// This is the merge point for the completion of all navigations (Push / Back / Forward /
    /// Jump / Settle / Replace), so what counts as an origin is narrowed by [`decide_follow`] —
    /// only a move the user made in the active tab. The completion of a listing this mode
    /// submitted (`Tab::nav_sync_job`) is not made an origin — if the completion of the followed
    /// side were made an origin, a late-arriving completion would pull the original pane back
    /// when moves are stacked quickly. On the completion of an inter-pane command, the actual
    /// locations of both panes become the new reference point instead.
    ///
    /// A system-originated set-aside (the ancestor of a vanished folder, home on FS invalidation,
    /// etc.) also arrives as a Push and becomes an origin of following. This is because the
    /// promise of this mode is to keep the opposite side aligned with the place of the side that
    /// was set aside.
    ///
    /// If a move the user made on the opposite side is being listed, the following cancels and
    /// overwrites it (a new navigation of the same tab stops the previous listing).
    ///
    /// If the opposite side is locked, it is not moved. Leaving it to the diversion of
    /// `navigate_to_path` (a new tab) would add a tab to the opposite pane on every move. The
    /// existence check is not done here (`Path::exists` stalls the UI on SMB) — if it does not
    /// exist, the listing fails, and the `Err` arm of `handle_list_dir_complete` reports it.
    ///
    /// [`decide_follow`]: crate::application::nav_sync::decide_follow
    pub fn follow_nav_sync(
        state: &mut WindowState,
        window: HWND,
        pane_idx: usize,
        tab_idx: usize,
        job_id: crate::application::job_manager::JobId,
        kind: crate::application::navigator::NavKind,
    ) {
        use crate::application::nav_sync::{FollowTarget, decide_follow, follow_target};
        use crate::presentation::components::toast_notification::ToastOptions;

        // The mark is consumed here regardless of whether the mode is on (so a completion that
        // arrives while it is off does not leave it behind).
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_idx) else {
            return;
        };
        let is_active_tab = tab_idx == pane.active_tab_index();
        let Some(tab) = pane.tabs.get_mut(tab_idx) else {
            return;
        };
        let mark = tab.nav_sync_job.take_if(|mark| mark.job == job_id);
        let is_follow_job = mark.is_some();
        if mark.is_some_and(|mark| mark.origin == super::tab::NavSyncJobOrigin::PaneCommand) {
            NavigationController::rebase_nav_sync_to_current(state);
        }
        if state.ui.nav_sync.is_none()
            || state.ui.pane_manager.panes.len() < 2
            || !decide_follow(is_active_tab, kind, is_follow_job)
        {
            return;
        }
        let dest_idx = if pane_idx == 0 { 1 } else { 0 };
        let target = {
            let panes = &state.ui.pane_manager.panes;
            let Some(base) = &state.ui.nav_sync else {
                return;
            };
            follow_target(
                base,
                pane_idx,
                panes[pane_idx].get_current_path(),
                panes[dest_idx].get_current_path(),
            )
        };
        let warn = |state: &mut WindowState, message: String| {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(message));
            }
        };
        // The "did not follow" notice is shown only once until following becomes possible (stay
        // silent if the flag is already set).
        let first_block = |state: &mut WindowState| {
            state
                .ui
                .nav_sync
                .as_mut()
                .is_some_and(|base| !std::mem::replace(&mut base.blocked_notified, true))
        };
        match target {
            FollowTarget::AlreadyThere => {
                // Even if the current location equals the destination, the previous following may
                // still be heading to another place (went in and came right back). If left, it
                // would settle later and the correspondence would shift, and because of the mark
                // that completion does not follow again either.
                NavigationController::cancel_pending_follow(state, dest_idx);
                if let Some(base) = &mut state.ui.nav_sync {
                    base.blocked_notified = false;
                }
            }
            FollowTarget::Unreachable => {
                // The opposite side "stays at its original place" — a following that is on its way
                // is also stopped there.
                NavigationController::cancel_pending_follow(state, dest_idx);
                if first_block(state) {
                    warn(state, crate::fl!("toast-nav-sync-unreachable"));
                }
            }
            FollowTarget::Navigate(path) => {
                if NavigationController::active_tab_locked(state, dest_idx) {
                    NavigationController::cancel_pending_follow(state, dest_idx);
                    if first_block(state) {
                        warn(state, crate::fl!("toast-nav-sync-locked"));
                    }
                    return;
                }
                if let Some(base) = &mut state.ui.nav_sync {
                    base.blocked_notified = false;
                }
                let before = NavigationController::active_listing_job(state, dest_idx);
                NavigationController::navigate_to_path_as_fallback(
                    state,
                    window,
                    dest_idx,
                    path,
                    Some(String::new()),
                );
                NavigationController::mark_nav_sync_job(
                    state,
                    dest_idx,
                    before,
                    super::tab::NavSyncJobOrigin::Follow,
                );
            }
        }
    }

    /// Re-takes the reference point of the continuous path sync (#1432) from the **current
    /// locations** of both panes. Does nothing when it is off.
    ///
    /// Sync, swap, and "Open in the other pane" are operations where the user explicitly rebuilds
    /// the correspondence between the two panes, so their result becomes the base from then on
    /// (for example, after `O` both panes are at the same place, i.e. an absolute sync). It is
    /// taken from the actual location, not the commanded one, so that a place that was never
    /// reached because the navigation failed does not become the base — call it only when a
    /// navigation completes (whether it succeeded or not) or when nothing needed to be moved.
    pub(super) fn rebase_nav_sync_to_current(state: &mut WindowState) {
        let panes = &state.ui.pane_manager.panes;
        if panes.len() < 2 {
            return;
        }
        let (left, right) = (
            panes[0].get_current_path().clone(),
            panes[1].get_current_path().clone(),
        );
        if let Some(base) = &mut state.ui.nav_sync {
            *base = crate::application::nav_sync::NavSyncBase::new(left, right);
        }
    }

    /// Cancels the following of the continuous path sync (#1432) in the active tab of
    /// `pane_index` if it has not been settled yet. Call it from branches that do not issue a new
    /// navigation (the opposite side is already at the destination, the destination cannot be
    /// decided, or it is locked) — in a branch that issues a navigation, the submission itself
    /// stops the previous listing.
    ///
    /// Only a listing that **carries the follow mark and has not yet been settled into the
    /// display** is canceled. A move the user made on the opposite side is not stopped. If it was
    /// already settled by the first batch (`streaming_listing`), the current location is already
    /// on the destination side and we do not get here (even if we did, it is left alone so as not
    /// to break a listing drawn halfway). The cleanup is the same as when `request_navigation`
    /// stops an old job, and the display is returned to that of the settled location (it is not
    /// left on "Loading…").
    fn cancel_pending_follow(state: &mut WindowState, pane_index: usize) {
        use super::tab::NavSyncJobOrigin;

        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let tab = pane.active_tab_mut();
        let Some(job) = tab.in_flight_listing else {
            return;
        };
        let pending_follow = tab
            .nav_sync_job
            .is_some_and(|mark| mark.job == job && mark.origin == NavSyncJobOrigin::Follow);
        if !pending_follow || tab.streaming_listing == Some(job) {
            return;
        }
        tab.in_flight_listing = None;
        tab.nav_sync_job = None;
        if let Some(lv) = &tab.list_view {
            lv.set_placeholder(super::directory_listing_controller::placeholder_for_displayed(tab));
        }
        pane.sync_tab_loading();
        if let Some(jm) = state.services.job_manager.as_ref() {
            jm.request_cancel(job);
        }
    }

    /// The listing job running in the active tab of `pane_index`.
    fn active_listing_job(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<crate::application::job_manager::JobId> {
        state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|pane| pane.active_tab().in_flight_listing)
    }

    /// Notes the listing job submitted just before as a mark that it is not to be made an origin
    /// of the continuous path sync (#1432). If nothing was submitted (it did not change from
    /// `before`, e.g. because resolving the FS failed), the mark is not set — setting it would
    /// hide another listing that happened to be running (the user's move). It is not set when the
    /// mode is off.
    fn mark_nav_sync_job(
        state: &mut WindowState,
        pane_index: usize,
        before: Option<crate::application::job_manager::JobId>,
        origin: super::tab::NavSyncJobOrigin,
    ) {
        if state.ui.nav_sync.is_none() {
            return;
        }
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let tab = pane.active_tab_mut();
        if let Some(job) = tab.in_flight_listing
            && tab.in_flight_listing != before
        {
            tab.nav_sync_job = Some(super::tab::NavSyncJob { job, origin });
        }
    }

    /// The navigation of an inter-pane command (sync, swap, open in the other pane). While the
    /// continuous path sync (#1432) is on, its completion is not made an origin of following, and
    /// a mark is set so that the reference point is re-taken on completion.
    fn navigate_pane_marked(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: VirtualPath,
    ) {
        let before = NavigationController::active_listing_job(state, pane_index);
        NavigationController::navigate_to_path(
            state,
            window,
            pane_index,
            path,
            Some(String::new()),
        );
        NavigationController::mark_nav_sync_job(
            state,
            pane_index,
            before,
            super::tab::NavSyncJobOrigin::PaneCommand,
        );
    }

    /// Opens the specified folder in **the other pane** (#1714 / #1496).
    ///
    /// Unlike [`sync_pane_path`](Self::sync_pane_path), which copies the path of the active pane,
    /// **the caller passes the target**. There was no operation until now that sends a place that
    /// does not depend on the current location (an ancestor segment of the breadcrumb, a
    /// selection in the list or the tree) to the opposite pane, so this is placed as that one
    /// place. The right-click on a breadcrumb segment (#1714), the right-click on the list / tree
    /// and the command `open-in-other-pane` (#1496) all merge here.
    ///
    /// **In single-pane display, it switches to two panes and then opens** (#1496). The first
    /// version of #1714 stopped with a warning toast, following sync (#869) and swap (#1393), but
    /// those **take the contents of the opposite pane as their material**, so they need a
    /// counterpart. Here the caller passes the target and only the container is missing, so it
    /// can be created. Ending by telling a user who got here from a right-click "press `2`
    /// first" is a dead end, and Files' "Open in new pane" also creates a pane. In other words,
    /// **"open in a new pane" and "open in the opposite pane" are one and the same operation** —
    /// the limit is two panes, so the destination is always just "the other one".
    ///
    /// If the opposite pane already has the same place open, nothing is done — the result is as
    /// requested, and only the history would grow.
    ///
    /// **Focus and the active pane do not move.** Following the same convention as sync and swap,
    /// only the display of the opposite pane changes. The user's hand does not jump, so they can
    /// keep sending other folders. The same holds when it involves switching to two panes:
    /// [`LayoutController::set_pane_mode`] does not touch focus with `dual = true`.
    ///
    /// [`LayoutController::set_pane_mode`]:
    ///     crate::presentation::windows::window_state::LayoutController::set_pane_mode
    pub fn open_path_in_other_pane(state: &mut WindowState, window: HWND, path: VirtualPath) {
        use crate::presentation::windows::window_state::LayoutController;

        if state.ui.pane_manager.panes.len() < 2 {
            LayoutController::set_pane_mode(state, window, true);
            // When the container could not be created (a view creation failure, etc.), there is
            // nowhere to open it, so give up silently. `set_dual_mode` does not return a failure
            // as an error; it expresses it as the number of panes not growing.
            if state.ui.pane_manager.panes.len() < 2 {
                return;
            }
        }
        let other_index = if state.ui.pane_manager.active_pane_index() == 0 {
            1
        } else {
            0
        };
        if state.ui.pane_manager.panes[other_index].get_current_path() == &path {
            // While the continuous path sync (#1432) is on, make the resulting correspondence (the
            // current location at hand <-> the place sent) the new base. When it does move, it is
            // re-taken on completion (`NavSyncJobOrigin::PaneCommand`).
            NavigationController::rebase_nav_sync_to_current(state);
            return;
        }
        NavigationController::navigate_pane_marked(state, window, other_index, path);
    }

    /// Swaps the displayed contents of the two panes (#1393, equivalent to Total Commander's
    /// `cm_Exchange`).
    ///
    /// Unlike [`sync_pane_path`](Self::sync_pane_path), which aligns in one direction, both panes
    /// move **to each other's path**. Both navigations are ordinary navigations
    /// (`NavKind::Push`), so they are pushed onto the history of both panes, and the watcher is
    /// re-attached automatically when the listing completes. As with sync, **focus and the active
    /// pane do not move** (only the left and right displayed contents are exchanged, and the pane
    /// that is the target of the operation stays the same). Only **the path of each pane's active
    /// tab** is exchanged; the tab layout does not move.
    ///
    /// In single-pane display there is no one to swap with, so it shows a warning toast and does
    /// nothing. It also does nothing when both panes have the same path open (swapping would not
    /// change the appearance, and only the history would grow).
    ///
    /// The two navigations are resolved independently, so if resolving the FS fails on one side,
    /// only that side stays at its original path (the error dialog appears only for the side that
    /// failed). No rollback like that of a transfer is done — it is merely a move of the
    /// displayed location, and the user can simply continue operating.
    pub fn swap_pane_paths(state: &mut WindowState, window: HWND) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let active_index = state.ui.pane_manager.active_pane_index();
        if state.ui.pane_manager.panes.len() < 2 {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-pane-swap-needs-dual"
                )));
            }
            return;
        }
        let other_index = if active_index == 0 { 1 } else { 0 };

        // **Take out both paths first, and then** pass them. The current `prepare_set_path` does
        // not rewrite the current path, and it is settled when the first batch of the listing
        // arrives (#557), so re-reading right after the first one would still return the old path,
        // but that would be a way of writing that leans on the asynchronous settling timing. A swap
        // decides the two paths as one pair, so they are kept separate from later state changes.
        let active_path = state.ui.pane_manager.panes[active_index]
            .get_current_path()
            .clone();
        let other_path = state.ui.pane_manager.panes[other_index]
            .get_current_path()
            .clone();
        if active_path == other_path {
            return;
        }

        // The base of the continuous path sync (#1432) is re-taken from the actual locations of
        // both panes when each one completes.
        NavigationController::navigate_pane_marked(state, window, active_index, other_path);
        NavigationController::navigate_pane_marked(state, window, other_index, active_path);
    }

    /// Moves to the root of the previous / next valid drive (#1491, equivalent to AFxW's
    /// `Ctrl+←` / `Ctrl+→`).
    ///
    /// The target is the list returned by
    /// [`FileSystem::list_drives`](crate::domain::file_system::FileSystem::list_drives), which is
    /// **the same set as the one lined up in the drive bar** (the attached drive letters of
    /// `GetLogicalDrives`). A disconnected network drive is included as long as its letter
    /// remains, but reachability is not queried here — probing a not-ready drive was measured to
    /// stall the UI for tens of seconds (#881 / #1192). Moving to an unreachable drive produces
    /// the same navigation error as clicking it in the drive bar.
    ///
    /// The base is the drive of the current path, and the decision is
    /// `drive_bar::drive_index_for_path`, **the same as the drive bar's selection display**. In a
    /// place that is not under a disk, such as Home / cloud / a section heading, the base is
    /// **the drive the drive bar actually has selected** — `select_drive_from_path` does not
    /// change the selection for a non-disk path (if you move to the cloud after looking at `D:`,
    /// the highlight stays on `D:`), so falling back to `C:` here would disagree with the screen.
    /// Only when that cannot be looked up either (right after startup, or a stale selection after
    /// removal) does it fall back in the order `C:` -> first, the same as the hot-plug rebuild
    /// (`refresh_drive_bar_items`). The aim is to **make the highlight shown on screen and the
    /// base of the cycle agree**; with any other rule, a mismatch would occur such as `D:` looking
    /// selected while `Ctrl+→` goes to `D:`.
    ///
    /// The ends wrap around (the one after the last is the first). Nothing is done only when the
    /// destination is the same as the current path (so that no history entry of the same path is
    /// pushed). With only one drive, pressing from `C:\Windows` moves to `C:\` — this has the
    /// same semantics as re-selecting the current drive in the drive bar, and since it is an
    /// explicit instruction, it returns to the drive root (#972).
    ///
    /// Drives with no media (an empty DVD drive, a card reader with no card; #3046) are skipped,
    /// asked through `FileSystem::is_drive_ready`. If no other drive is ready, the target is the
    /// base itself, so with only `C:` and an empty `D:`, pressing from `C:\` does nothing and
    /// pressing from `C:\Windows` goes to `C:\`.
    ///
    /// **The destination is decided on a worker thread** (PR#3143 review). Asking a removable /
    /// optical drive is a synchronous device query, and a hung driver can hold it until its
    /// timeout, so this only records the request ([`begin_cycle_drive`](Self::begin_cycle_drive))
    /// and spawns the query; the result comes back as `AppMessage::DriveCycleResolved` and
    /// [`finish_cycle_drive`](Self::finish_cycle_drive) moves the pane. If the worker cannot be
    /// created, it falls back to the neighbour without asking (the behaviour before #3046) rather
    /// than blocking the UI thread.
    pub fn cycle_drive(state: &mut WindowState, window: HWND, forward: bool) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };

        let Some(request) = Self::begin_cycle_drive(state, forward) else {
            return;
        };
        let fs = state.services.file_system.clone();
        // `HWND` is not `Send`; carry the raw value across.
        let hwnd_raw = window.0 as isize;
        let fallback = request.resolve_with(|_| true);
        let seq = request.seq;
        let spawned = std::thread::Builder::new()
            .name("nf-drive-cycle".to_string())
            .spawn(move || {
                let Some(target) = request.resolve_with(|root| fs.is_drive_ready(root)) else {
                    return;
                };
                if hwnd_raw != 0 {
                    post_app_message(
                        HWND(hwnd_raw as *mut _),
                        AppMessage::DriveCycleResolved {
                            seq: request.seq,
                            target,
                        },
                    );
                }
            })
            .is_ok();
        if !spawned && let Some(target) = fallback {
            Self::finish_cycle_drive(state, window, seq, target);
        }
    }

    /// Records a drive-cycle request and returns what the worker needs to decide its destination
    /// (#3046). The request number (`state.ui.drive_cycle_seq`) is advanced here, so a result of
    /// an earlier press that is still in flight is dropped on arrival, and a copy is kept in
    /// `state.ui.drive_cycle_pending` for [`finish_cycle_drive`](Self::finish_cycle_drive) to
    /// check against. `None` when there is no drive.
    pub(crate) fn begin_cycle_drive(
        state: &mut WindowState,
        forward: bool,
    ) -> Option<DriveCycleRequest> {
        let drives = state.services.file_system.list_drives().ok()?;
        if drives.is_empty() {
            return None;
        }
        // The drive the drive bar currently highlights. It is the base when the current location
        // is not under a disk, and is `None` in a configuration without the bar (tests where the
        // toolbar is not created, etc.).
        let selected = state
            .ui
            .ui_components
            .toolbar
            .as_ref()
            .and_then(|tb| tb.get_drive_bar())
            .and_then(|db| db.get_selected_drive());
        let pane_index = state.ui.pane_manager.active_pane_index();
        let pane = &state.ui.pane_manager.panes[pane_index];
        let origin = pane.get_current_path().clone();
        let tab = pane.active_tab().view_id;
        state.ui.drive_cycle_seq = state.ui.drive_cycle_seq.wrapping_add(1);
        let request = DriveCycleRequest {
            seq: state.ui.drive_cycle_seq,
            pane_index,
            tab,
            shown: origin.address_bar_path(),
            origin,
            drives,
            selected,
            forward,
        };
        state.ui.drive_cycle_pending = Some(request.clone());
        Some(request)
    }

    /// Resolves the drive-cycle request in flight on the calling thread, in place of the worker,
    /// and applies it (#3046). Tests run with `HWND(null)`, where the worker's post cannot arrive.
    #[cfg(test)]
    pub(crate) fn run_pending_drive_cycle(state: &mut WindowState, window: HWND) {
        let request = state
            .ui
            .drive_cycle_pending
            .clone()
            .expect("a drive-cycle request should be in flight");
        let fs = state.services.file_system.clone();
        let target = request
            .resolve_with(|root| fs.is_drive_ready(root))
            .expect("a drive is listed");
        Self::finish_cycle_drive(state, window, request.seq, target);
    }

    /// Moves the pane to the destination decided on the worker (#3046), the receiving end of
    /// `AppMessage::DriveCycleResolved`.
    ///
    /// The answer is checked against the request kept in `state.ui.drive_cycle_pending`, and is
    /// dropped when:
    ///
    /// - it is not the pending request (a newer press superseded it, or a move of that pane
    ///   cancelled it in `request_navigation`),
    /// - another pane became active,
    /// - another tab of that pane became active (PR#3143 review — a duplicated tab has the same
    ///   location, so the location check alone would move the tab the user switched to), or
    /// - the tab is no longer at the origin.
    ///
    /// The destination was computed from that state, so applying it anywhere else would be a jump
    /// the user did not ask for. Nothing is done when the destination is the current path (so that
    /// no history entry of the same path is pushed).
    pub(crate) fn finish_cycle_drive(
        state: &mut WindowState,
        window: HWND,
        seq: u64,
        target: String,
    ) {
        use crate::presentation::windows::window_state::search_controller::SearchController;

        if seq != state.ui.drive_cycle_seq {
            return;
        }
        // This is the answer to the request in flight, so it is no longer pending, whether it is
        // applied or dropped below.
        let Some(request) = state.ui.drive_cycle_pending.take() else {
            return;
        };
        let pane_index = request.pane_index;
        if state.ui.pane_manager.active_pane_index() != pane_index {
            return;
        }
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        if pane.active_tab().view_id != request.tab {
            return;
        }
        let current = pane.get_current_path().clone();
        if current != request.origin {
            return;
        }
        let target = VirtualPath::from_string(&target);
        if target == current {
            return;
        }

        // When pressed from search results (#482), dismiss the search and then move. The same
        // order as the drive bar's selection (`CBN_SELCHANGE` in `control.rs`).
        if state.ui.search_state.is_searching {
            SearchController::end_search(state, window);
        }
        // Cycling through drives is also an entry into a drive (#1350). The destination is
        // decided again by `navigate_to_drive` depending on whether a memory exists.
        NavigationController::navigate_to_drive(state, window, pane_index, target);
    }

    /// Returns the destination of [`cycle_drive`](Self::cycle_drive) as an index into `drives`
    /// (#1491).
    ///
    /// `current` is the display form of the current path (`address_bar_path()`), and `selected`
    /// is the drive string the drive bar has selected. `None` if the list is empty.
    ///
    /// It is a pure function that holds only the cycling rule itself — if it were shaped so that
    /// it only works after building a `WindowState`, a test could not pin down the base for a
    /// current location that is not under a disk (Home / cloud / a section heading) as the
    /// origin. That is because `MockFileSystem` cannot enumerate there, and in the first place
    /// a pane cannot be moved to that place.
    ///
    /// Drives for which `is_ready` is false are skipped (#3046). The probe is lazy — it is asked
    /// only for the candidates actually examined, in order, never for the base and never past the
    /// returned drive — so that a slow drive behind the first ready one is never asked. When no
    /// other drive is ready the base itself is returned. It runs on the drive-cycle worker
    /// ([`DriveCycleRequest::resolve_with`]), not on the UI thread.
    pub(crate) fn cycle_drive_target(
        drives: &[String],
        current: &str,
        selected: Option<&str>,
        forward: bool,
        is_ready: impl Fn(&str) -> bool,
    ) -> Option<usize> {
        use crate::presentation::components::drive_bar::drive_index_for_path;

        if drives.is_empty() {
            return None;
        }
        // The base is made to match "the drive shown on screen": the drive of the current path ->
        // the drive bar's selection (for a non-disk path `select_drive_from_path` does not change
        // the selection, so this is what the highlight really is) -> `C:` -> first. The last two
        // steps are in the same order as when `refresh_drive_bar_items` restores the selection.
        let base = drive_index_for_path(drives, current)
            .or_else(|| selected.and_then(|s| drive_index_for_path(drives, s)))
            .or_else(|| drive_index_for_path(drives, "C:\\"))
            .unwrap_or(0);
        let len = drives.len();
        // `i == len` would come back to the base, which is returned without asking.
        for i in 1..len {
            let candidate = if forward {
                (base + i) % len
            } else {
                (base + len - i) % len
            };
            if is_ready(&drives[candidate]) {
                return Some(candidate);
            }
        }
        Some(base)
    }

    /// If `path` is a physical path that starts with a drive letter, returns the one-character
    /// uppercase drive letter used as the memory key (#1350). UNC, the `\\?\` prefix, inside an
    /// archive, cloud, Home, section headings, etc. give `None` (not subject to the memory).
    pub(crate) fn drive_memory_key(path: &VirtualPath) -> Option<char> {
        let VirtualPath::Physical(p) = path else {
            return None;
        };
        let mut components = p.components();
        let std::path::Component::Prefix(prefix) = components.next()? else {
            return None;
        };
        let std::path::Prefix::Disk(disk_byte) = prefix.kind() else {
            return None;
        };
        Some((disk_byte as char).to_ascii_uppercase())
    }

    /// The drive letter regarded as "the drive we are in" while `path` is displayed (#1350).
    ///
    /// Unlike the memory key ([`drive_memory_key`](Self::drive_memory_key)), **the inside of an
    /// archive also counts as the underlying drive**. The derivation is the same as the drive
    /// bar's highlight and the base of `cycle_drive` (`drive_index_for_path(address_bar_path)`) —
    /// if only this had a different rule, then in `D:\x.zip\inner` the drive bar would look as if
    /// it had D: selected, yet re-selecting D: would go to the remembered place (instead of the
    /// root of #972).
    fn displayed_drive_letter(path: &VirtualPath) -> Option<char> {
        let shown = path.address_bar_path();
        let std::path::Component::Prefix(prefix) =
            std::path::Path::new(&shown).components().next()?
        else {
            return None;
        };
        let std::path::Prefix::Disk(disk_byte) = prefix.kind() else {
            return None;
        };
        Some((disk_byte as char).to_ascii_uppercase())
    }

    /// The destination when [`cycle_drive`](Self::cycle_drive) or a drive bar click enters a
    /// drive (#1350).
    ///
    /// Returns `root` when `enabled` is false, when there is no memory (`remembered: None`), or
    /// when the drive of the remembered place disagrees with `root` (a broken record). **It also
    /// returns `root` when the same drive is re-selected (the drive of
    /// [`displayed_drive_letter`](Self::displayed_drive_letter)`(current)` is the drive of
    /// `root`)** — this has the same semantics as #972, to give the operation of explicitly
    /// re-selecting the current drive in the drive bar priority over "return to the remembered
    /// place" (otherwise there would be no way to go back to the root). Otherwise it returns the
    /// remembered place `remembered`.
    pub(crate) fn drive_entry_target(
        root: &VirtualPath,
        current: &VirtualPath,
        remembered: Option<VirtualPath>,
        enabled: bool,
    ) -> VirtualPath {
        if !enabled {
            return root.clone();
        }
        let Some(remembered) = remembered else {
            return root.clone();
        };
        if Self::displayed_drive_letter(current) == Self::drive_memory_key(root) {
            return root.clone();
        }
        if Self::drive_memory_key(&remembered) != Self::drive_memory_key(root) {
            return root.clone();
        }
        remembered
    }

    /// The single route for entering a drive (drive bar selection, the `Ctrl+→/←` cycle, Home's
    /// drive cards and Pinned items, activating a row of the drive list) (#1350). `root` is the
    /// root of that drive (`C:\`, etc.).
    ///
    /// The destination is decided by [`drive_entry_target`](Self::drive_entry_target) — if the
    /// memory is enabled (`[navigation] remember_drive_dirs`) and the remembered place is not
    /// broken, there; otherwise `root`. The actual navigation always goes through
    /// [`navigate_to_path`](Self::navigate_to_path) (the diversion of a locked tab works as it
    /// is).
    ///
    /// **Only when submitting to the remembered place**, it matches the
    /// [`in_flight_listing`](super::tab::Tab::in_flight_listing) that was set on that pane's
    /// active tab and attaches [`pending_drive_fallback`](super::tab::Tab::pending_drive_fallback)
    /// — a mark for setting it aside to `root` if the listing of the remembered place fails.
    /// Even when diverted from a locked tab, the new tab that
    /// [`open_diverted_tab`](Self::open_diverted_tab) opened stays active as it is (as long as it
    /// moves the same pane as the caller), so it can be picked up the same way with
    /// `active_tab_mut()`. If `navigate_to_path` rejected it before submission (FS resolution
    /// failure, etc.), no new job is set up, so no mark is attached either — it is not set aside
    /// and just ends with the error displayed.
    pub fn navigate_to_drive(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        root: VirtualPath,
    ) {
        let Some(drive) = Self::drive_memory_key(&root) else {
            NavigationController::navigate_to_path(
                state,
                window,
                pane_index,
                root,
                Some(String::new()),
            );
            return;
        };
        // The recorded value is put on the fallback mark as it is (so that on failure it can be
        // matched with "is it still this value?" and then cleared).
        let remembered_raw = state.services.history_manager.drive_dir(drive);
        let remembered = remembered_raw.as_deref().map(VirtualPath::from_string);
        let enabled = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default()
            .remember_drive_dirs();
        let Some(current) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.active_tab().navigator.get_current_path().clone())
        else {
            return;
        };
        let target = Self::drive_entry_target(&root, &current, remembered, enabled);
        // Note the job before submission, and set the mark **only on the job set up by this
        // call**. When it was rejected before submission (FS resolution failure, failure to create
        // the diverted tab), the tab's previous job survives, and setting the mark on it would make
        // the memory vanish because of the failure of an unrelated folder and send the user to the
        // root of this drive. Job IDs are unique, so comparing values is enough even when another
        // tab becomes active through the diversion.
        let before = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|pane| pane.active_tab().in_flight_listing);
        NavigationController::navigate_to_path(
            state,
            window,
            pane_index,
            target.clone(),
            Some(String::new()),
        );
        if target != root
            && let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index)
        {
            let tab = pane.active_tab_mut();
            if let Some(job) = tab.in_flight_listing
                && Some(job) != before
            {
                tab.pending_drive_fallback = Some(PendingDriveFallback {
                    job,
                    root,
                    drive,
                    remembered: remembered_raw.unwrap_or_default(),
                });
            }
        }
    }

    /// Opens the specified path in a new tab. Tab creation -> ListView creation -> activation ->
    /// re-attaching the watcher -> notifying all Panels -> recomputing the layout are combined
    /// into one. `target_name` is passed as is to [`navigate_settle`](Self::navigate_settle) (when
    /// there is no `seed`) or [`navigate_seeded`](Self::navigate_seeded) (when there is a
    /// `seed`), and with `Some(name)` that item is selected after the listing completes (the use
    /// case where IPC's `ShowItems` opens the parent and selects the target).
    ///
    /// The common route for the keyboard's new tab (Ctrl+Insert) and IPC launch (#487).
    ///
    /// **Where the new tab goes in the tab strip follows the setting
    /// (`window.new_tab_position`, #1994).** The default is the end, as before. Unlike the
    /// setting for the **place** to open (`window.new_tab_location`, #1261), which targets only
    /// the route of `open_new_tab_in_pane`, **the insertion position is uniform regardless of the
    /// entry point** — if "where the added tab appears" differed per entry point, the result
    /// could not be predicted. The exception is restoring a closed tab (#1343) — it goes back to
    /// the position it was in, so the setting is not consulted. The same reason as the restore at
    /// startup (`Pane::add_tab`).
    ///
    /// `seed` is the state carried over by **duplicating a tab** (#1993). When `Some`, the history
    /// is set first and then the listing is submitted with `NavKind::Replace`, and after
    /// completion the display state of the duplication source (cursor, marks, scroll) is
    /// restored ([`navigate_seeded`](Self::navigate_seeded)). When `None` (an ordinary new tab,
    /// not a duplicate), it is submitted with `NavKind::Settle`, which only replaces the one
    /// history entry that `Tab::new` staged with the path settled by the listing
    /// ([`navigate_settle`](Self::navigate_settle), #2013). **Handling a newly added entry point
    /// also takes just this one place** — the "open and switch" routes converge on this function
    /// (there are 4 production call sites of `NavigationController::open_path_in_new_tab(`).
    ///
    /// # Safety
    /// Unsafe because it sets the Win32 focus when creating the new ListView.
    pub unsafe fn open_path_in_new_tab(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: VirtualPath,
        target_name: Option<String>,
        seed: Option<TabSeed>,
    ) {
        unsafe {
            Self::open_path_in_new_tab_inner(
                state,
                window,
                pane_index,
                path,
                target_name,
                seed,
                false,
            )
        }
    }

    /// Opens a launch argument / IPC location whose sender could not tell a folder from a file
    /// (#3147) in a new tab. The same as [`open_path_in_new_tab`](Self::open_path_in_new_tab)
    /// without a seed, except that the first listing asks the FS on the worker whether `path` is
    /// a file, and if so opens its parent with the file focused
    /// ([`Navigator::file_argument_target`]).
    ///
    /// [`Navigator::file_argument_target`]: crate::application::navigator::Navigator::file_argument_target
    ///
    /// # Safety
    /// Unsafe because it sets the Win32 focus when creating the new ListView.
    pub unsafe fn open_argument_in_new_tab(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: VirtualPath,
    ) {
        unsafe {
            Self::open_path_in_new_tab_inner(state, window, pane_index, path, None, None, true)
        }
    }

    /// The body of [`open_path_in_new_tab`](Self::open_path_in_new_tab).
    /// `file_opens_parent` is put on the first `Settle` listing (#3147); it has no effect on a
    /// seeded (duplicated) tab, which is listed with `Replace`.
    unsafe fn open_path_in_new_tab_inner(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: VirtualPath,
        target_name: Option<String>,
        seed: Option<TabSeed>,
        file_opens_parent: bool,
    ) {
        use crate::presentation::components::specs::ListViewOperation;
        use crate::presentation::constants::id;
        use crate::presentation::itemviews::item_list_view::ItemListView;

        // The insertion position (#1994). **Read it every time it opens** — keeping a copy on the
        // `WindowState` side would double-manage it with the settings dialog's save (the same
        // convention as `tab_ops::open_new_tab_in_pane`). Because of borrowing, it is read before
        // taking out the pane.
        let position = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default()
            .new_tab_position();

        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };

        // Create the tab + hide the currently active ListView. The insertion point is decided by
        // `seed.origin`: if there is a duplication source, next to that tab (the right-click menu
        // of #1993 can be pressed on an inactive tab); for a restore (#1343), the very position
        // it was in (the setting is not consulted); if neither, next to the active tab. The three
        // parts of `TabSeed` are promised to be taken from the same one tab, and
        // `Duplicate { source_index }` is one of them. Unless this is verified here, a mixed-up
        // index would be absorbed by the clamping of `add_tab_positioned` and the duplicate would
        // **silently sprout at a different place** (self-review medium).
        let new_tab_index = match &seed {
            Some(seed) => match seed.origin {
                SeedOrigin::Reopen { index } => pane.add_tab_at(path, index),
                SeedOrigin::Duplicate { source_index } => {
                    debug_assert!(
                        pane.tabs
                            .get(source_index)
                            .is_some_and(|tab| tab.navigator.get_current_path() == &path),
                        "take the source_index and the location of TabSeed from the same one tab"
                    );
                    pane.add_tab_positioned(path, position, source_index)
                }
                // A navigation diverted from a locked tab (#1395). The insertion position follows
                // the same rule as duplication (next to the source tab), but the diverted
                // destination is a different place from the source tab, so the `Duplicate`
                // debug_assert is not applied.
                SeedOrigin::Divert { source_index } => {
                    pane.add_tab_positioned(path, position, source_index)
                }
                // Moving / duplicating a tab between panes (#1417). A specified drop-target slot
                // (`Some`) is inserted right there without consulting the setting (the same shape
                // as `Reopen`). `None` follows the setting with the other pane's active tab as the
                // anchor — unlike duplication and diversion, the anchor is not "the tab that was
                // pressed" but "the tab the other pane is currently showing" (it crosses panes,
                // so the source tab cannot be the anchor).
                SeedOrigin::Transfer { index: Some(index) } => pane.add_tab_at(path, index),
                SeedOrigin::Transfer { index: None } => {
                    let anchor = pane.active_tab_index();
                    pane.add_tab_positioned(path, position, anchor)
                }
            },
            None => {
                let anchor = pane.active_tab_index();
                pane.add_tab_positioned(path, position, anchor)
            }
        };
        // The history carried over by duplication is set **before the listing is submitted**
        // (#1993). It only replaces the single-entry history that `Tab::new` created, and moves
        // neither the current location nor the FS (`adopt_history`).
        if let Some(seed) = &seed {
            // It fails to take only when `seed` was built from a different tab (see
            // `adopt_history`). The duplication itself holds with a one-entry history, so it is
            // not aborted, and is left in a form that can be noticed during development.
            let adopted = pane.tabs[new_tab_index]
                .navigator
                .adopt_history(seed.history.clone(), seed.history_index);
            debug_assert!(
                adopted,
                "take the history and location of TabSeed from the same tab"
            );
        }
        if let Some(lv) = &pane.active_tab().list_view {
            lv.set_visible(false);
        }
        pane.set_active_tab_index(new_tab_index);
        let listview_id = if pane_index == 0 {
            id::LIST_VIEW
        } else {
            id::LIST_VIEW_2
        };

        // Create the ListView for the new tab. Visibility and focus are not decided here (see
        // below).
        if let Ok(lv) = ItemListView::new(window, listview_id, &state.ui.theme_state.theme) {
            let boxed_lv: Box<dyn ListViewOperation> = Box::new(lv);
            let pane = &mut state.ui.pane_manager.panes[pane_index];
            pane.active_tab_mut().list_view = Some(boxed_lv);
        }

        // For IPC / a new tab, make the pane it opened in active.
        state.ui.pane_manager.set_active_pane_index(pane_index);

        // The visibility and focus of the new tab are decided in two steps, `HomeController::sync`
        // -> `focus_content_view` (the same single shape by which #681 aligned tab switching and
        // tab closing). The created list must not be given `set_visible(true)` + `SetFocus`
        // directly: when opened with `home://` (the setting of #1261, or when IPC passes
        // `home://`), the `sync` that runs when the asynchronous listing completes only hides that
        // list and shows Home and **does not move focus**, so focus stays on the hidden list and
        // arrow / Enter / Space no longer reach Home.
        super::HomeController::sync(state, window, pane_index);
        super::LayoutController::focus_content_view(state, pane_index);

        // Navigate to the specified path (select target_name after completion, if given).
        match seed {
            Some(seed) => {
                NavigationController::navigate_seeded(state, pane_index, seed, target_name)
            }
            None => NavigationController::navigate_settle(
                state,
                window,
                pane_index,
                target_name,
                file_opens_parent,
            ),
        }

        // Re-attach the watcher to the new tab's folder, notify all Panels of the URL change, and
        // update the layout.
        DirWatcherController::reattach_watcher(state, window, pane_index);
        PanelHost::url_changed(state, window);
        unsafe {
            let mut rect = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
            crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
                window,
                state,
                rect.right - rect.left,
                rect.bottom - rect.top,
            );
        }
    }

    /// Submits the first listing of a duplicated tab (#1993) and ties the display state of the
    /// duplication source to it as a restore hint.
    ///
    /// **The point is to submit with `NavKind::Replace` ([`Navigator::prepare_refresh`]).** A
    /// duplicate comes **after** the history is set by `adopt_history`, so there is no need to
    /// replace the one entry that `Tab::new` staged (unlike the ordinary route of a new tab,
    /// [`navigate_settle`](Self::navigate_settle), which does the replacing with `Settle`, #2013).
    /// Even so, submitting with `Push` would make the `history.push()` at listing completion
    /// **truncate the forward side of the history that was just set** — when the duplication
    /// source was midway through the history after "Back", the forward destination would vanish
    /// and the history would end up with the same place stacked twice. The tab already points at
    /// that place as of [`Tab::new`](super::tab::Tab::new), so `Replace` also fits the meaning of
    /// "read the same place" (the same shape as the re-listing when a background tab is
    /// activated).
    ///
    /// The restore hint is tied **only to a job that could be submitted** (the same convention as
    /// #1049). If it could not be submitted, the hint is meaningless, and leaving it would divert
    /// it to the result of another job, so the duplication source's position would hit an
    /// unrelated listing.
    ///
    /// "Loading…" (#897) is not set by [`request_navigation`](Self::request_navigation) for
    /// `Replace`, so it is set here only when the job could be submitted. The list right after
    /// creation is empty, so without it an unexplained blank would show until reading finishes
    /// (the same reason a background tab sets it at creation).
    ///
    /// [`Navigator::prepare_refresh`]: crate::application::navigator::Navigator::prepare_refresh
    ///
    /// [`seeded_listing_request`]: Self::seeded_listing_request
    fn navigate_seeded(
        state: &mut WindowState,
        pane_index: usize,
        seed: TabSeed,
        target_name: Option<String>,
    ) {
        let req = {
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                return;
            };
            NavigationController::seeded_listing_request(pane.active_tab(), target_name)
        };
        NavigationController::request_navigation(state, pane_index, req);
        // #1405: if `seed.selection` holds no display state that could be taken from the
        // duplication / diversion source (neither `name` nor `index`), use the remembered cursor
        // position of the folder this tab now points at instead. A Back/Forward/Jump diverted from
        // a locked tab (`divert_plan`) always pushes `SelectionRestore::default()`, so without this
        // the memory would always lose to the `pending_selection` of SeedOrigin::Divert (an empty
        // hint that is always Some). When there is display state that could be taken from the
        // duplication source (`SeedOrigin::Duplicate`, etc.), that takes priority.
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let current_path = pane.active_tab().navigator.get_current_path().clone();
        let selection = if seed.selection.name.is_none() && seed.selection.index.is_none() {
            NavigationController::remembered_selection(state, &current_path)
                .unwrap_or(seed.selection)
        } else {
            seed.selection
        };
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let tab = pane.active_tab_mut();
        tab.pending_selection = tab.in_flight_listing.map(|job| PendingSelection {
            job,
            restore: selection,
        });
        if tab.in_flight_listing.is_some()
            && let Some(lv) = &tab.list_view
        {
            lv.set_placeholder(ViewPlaceholder::Loading);
        }
    }

    /// Builds the first listing request of a duplicated tab (#1993).
    ///
    /// **It is essential that it is `NavKind::Replace`** (the reason is in
    /// [`navigate_seeded`](Self::navigate_seeded)). The decision is split out here as a pure
    /// function so that a test can **directly** catch a change that goes back to `Push` — the
    /// harm of `Push` shows up as the history being truncated at listing **completion**, so it
    /// cannot be seen by looking at the state right after submission, however closely.
    fn seeded_listing_request(
        tab: &super::tab::Tab,
        target_name: Option<String>,
    ) -> crate::application::navigator::NavigationRequest {
        let mut req = tab.navigator.prepare_refresh();
        req.target_name = target_name;
        req
    }

    /// Builds the first listing request of a new tab (#2013).
    ///
    /// **It is essential that it is `NavKind::Settle` ([`Navigator::prepare_settle`])** (the
    /// reason is in [`navigate_settle`](Self::navigate_settle)). The decision is split out here
    /// as a pure function for the same reason as
    /// [`seeded_listing_request`](Self::seeded_listing_request) — a regression back to `Push`
    /// does harm only at listing **completion**, so it cannot be seen by looking at the state
    /// right after submission. The kind is pinned here and the test looks at it **directly**.
    ///
    /// [`Navigator::prepare_settle`]: crate::application::navigator::Navigator::prepare_settle
    fn settle_listing_request(
        tab: &mut super::tab::Tab,
        target_name: Option<String>,
    ) -> Result<crate::application::navigator::NavigationRequest, AppError> {
        let mut req = tab.navigator.prepare_settle()?;
        req.target_name = target_name;
        Ok(req)
    }

    /// Submits the first listing of a new tab (#2013).
    ///
    /// `Tab::new` already points at that place, so with the ordinary
    /// [`navigate_to_path`](Self::navigate_to_path) (`Push`) the same place would be stacked on
    /// top of the staged single entry, and "Back" would be enabled right after opening. With
    /// `Replace`, the normalization that only `Push` performs (`canonicalize_path` /
    /// `resolve_virtual_path` / share-link resolution #772) is skipped, and the spelling that IPC
    /// passed stays as it is. Hence `Settle` — it only replaces the single history entry that
    /// `Tab::new` staged with the path settled by the listing, without pushing.
    fn navigate_settle(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        target_name: Option<String>,
        file_opens_parent: bool,
    ) {
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            NavigationController::settle_listing_request(pane.active_tab_mut(), target_name).map(
                |mut req| {
                    req.file_opens_parent = file_opens_parent;
                    req
                },
            )
        };
        match result {
            Ok(req) => NavigationController::request_navigation(state, pane_index, req),
            Err(e) => NavigationController::show_navigation_error(window, &e),
        }
    }

    /// Builds the re-listing request (the merge point of `refresh_pane` / `navigate_refresh`).
    ///
    /// Normally `Navigator::prepare_refresh` (`NavKind::Replace`). Only the first listing of a
    /// background tab (#1418) — when [`Tab::deferred_settle`] is set — is submitted with
    /// `NavKind::Settle` ([`Navigator::prepare_settle`]) to replace the single staged history
    /// entry with the normalized path and put it on the address history and the jump list
    /// (#2054). The 4 switching routes (`activate_tab` / `close_tabs` / `on_tab_selected` /
    /// `PaneLifecycleController::close_tab`) all merge into `refresh_pane`, so taking out the
    /// mark takes just this one place.
    ///
    /// **The mark is not cleared here.** It is cleared when the listing succeeds and is settled
    /// (the `Ok` side of `DirectoryListingController::handle_list_dir_complete`). If it were
    /// cleared the moment the request could be built, the re-listing after a failure of
    /// `list_directory` itself (a NAS fault, a permission error) would become `Replace` and
    /// never pass through the history registration (PR#2058 review P2). When the Settle request
    /// cannot be built (the FS cannot be resolved), it likewise falls to the safe side with
    /// Replace and keeps the mark — the listing failure is shown as before by the `Err` arm of
    /// `handle_list_dir_complete` (here there is no HWND and a modal cannot be shown). In both
    /// cases it becomes Settle on the re-listing after the cause is cleared.
    ///
    /// [`Tab::deferred_settle`]: super::tab::Tab::deferred_settle
    /// [`Navigator::prepare_settle`]: crate::application::navigator::Navigator::prepare_settle
    fn refresh_listing_request(
        tab: &mut super::tab::Tab,
        target_name: Option<String>,
    ) -> crate::application::navigator::NavigationRequest {
        if tab.deferred_settle
            && let Ok(mut req) = tab.navigator.prepare_settle()
        {
            req.target_name = target_name;
            // A `--new-window` argument that may name a file (#3153): the worker asks the FS and
            // opens the parent with the file focused, as for a plain launch argument (#3147).
            req.file_opens_parent = tab.file_opens_parent;
            return req;
        }
        let mut req = tab.navigator.prepare_refresh();
        req.target_name = target_name;
        req
    }

    /// "Up" (moving to the parent folder). On completion, focuses the original folder name as
    /// `target_name`.
    ///
    /// While `[filter] clear_on_go_up` (#1442) is on and an instant filter is applied, **it does
    /// not move and only clears the filter** (calling it again moves to the parent). The guard is
    /// placed at this convergence point because handling it per entry point of "Up" (`BackSpace`
    /// / command bar / palette) would leak every time an entry point is added (the same shape as
    /// #1274).
    ///
    /// **When run from the command palette (`:`), it moves in one go.**
    /// [`OmnibarController::activate_command`] clears the filter at the moment it opens the
    /// palette (the cleanup of #42; the list goes back to all items on the spot), so there are
    /// no hidden rows by the time a command is chosen — inserting a first step here would make
    /// the operation fizzle with no change on screen. The decision is placed on `filter_active()`
    /// rather than on "is it filter mode", so this route is **the result the rule gives, not an
    /// exception to it**.
    ///
    /// Routes that must always move without looking at the filter — activating the `..` row and
    /// the spring navigation of a drag dwell — explicitly call
    /// [`navigate_go_up_ignoring_filter`](Self::navigate_go_up_ignoring_filter).
    pub fn navigate_go_up(state: &mut WindowState, window: HWND, pane_index: usize) {
        if Self::clear_filter_instead_of_going_up(state, window, pane_index) {
            return;
        }
        Self::navigate_go_up_ignoring_filter(state, window, pane_index);
    }

    /// Tries the first step of "Up" (#1442). Returns `true` if it cleared the filter (no move).
    ///
    /// It does not clear on an "Up" of a pane other than the active pane. Clearing the instant
    /// filter involves the Omnibar's state (mode, cue banner, path display), and that state
    /// represents only that of the **active pane** — a move in another pane must not clear the
    /// active pane's filter.
    fn clear_filter_instead_of_going_up(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
    ) -> bool {
        state.ui.ui_components.filter_clear_on_go_up
            && pane_index == state.ui.pane_manager.active_pane_index()
            && super::OmnibarController::clear_filter_if_filtering(state, window)
    }

    /// "Up" by Backspace in the list (`ILVN_BACKSPACE`) (#1482).
    ///
    /// Normally the same as [`navigate_go_up`](Self::navigate_go_up). If the setting
    /// (`[navigation] root_backspace_drives`) is on and the current location is a place with no
    /// parent, it moves to `drives://`. The first step of the instant filter (#1442) is decided
    /// first (if it ends by clearing, no move). The toolbar's "Up", the `go-up` command, and the
    /// tree's Backspace do not go through here.
    pub fn navigate_go_up_from_backspace(state: &mut WindowState, window: HWND, pane_index: usize) {
        if Self::clear_filter_instead_of_going_up(state, window, pane_index) {
            return;
        }
        if state.ui.ui_components.root_backspace_drives {
            let opens_drives = state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .is_some_and(|pane| backspace_opens_drive_list(pane.get_current_path()));
            if opens_drives {
                let drives = VirtualPath::from_string(
                    crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
                );
                Self::navigate_to_path(state, window, pane_index, drives, None);
                return;
            }
        }
        Self::navigate_go_up_ignoring_filter(state, window, pane_index);
    }

    /// Always moves to the parent folder without looking at the instant filter (#1442).
    ///
    /// Called only from the "choose a row and open it" route (Enter / double-click on the `..`
    /// row) and the spring navigation of a drag dwell. For the former, the user chose the row
    /// while looking at it, so there is no point in making it two steps; for the latter, if it
    /// could not spring to `..` while filtering, **the way to go back without canceling the drag
    /// would vanish** (spring loading in `docs/dev/specs/ui/listview.md`).
    pub fn navigate_go_up_ignoring_filter(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
    ) {
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            pane.active_tab_mut().navigator.prepare_go_up()
        };
        NavigationController::dispatch_prepared(state, window, pane_index, result);
    }

    /// Asynchronous navigation one step back in the history. The history index is settled only
    /// when the listing succeeds.
    pub fn navigate_go_back(state: &mut WindowState, window: HWND, pane_index: usize) {
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            pane.active_tab_mut().navigator.prepare_go_back()
        };
        NavigationController::dispatch_prepared(state, window, pane_index, result);
    }

    /// Asynchronous navigation to an arbitrary position in the history (#1389). The history index
    /// is settled only when the listing succeeds.
    pub fn navigate_go_history(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        index: usize,
    ) {
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            pane.active_tab_mut().navigator.prepare_go_history(index)
        };
        NavigationController::dispatch_prepared(state, window, pane_index, result);
    }

    /// Asynchronous navigation one step forward in the history. The history index is settled only
    /// when the listing succeeds.
    pub fn navigate_go_forward(state: &mut WindowState, window: HWND, pane_index: usize) {
        let result = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            pane.active_tab_mut().navigator.prepare_go_forward()
        };
        NavigationController::dispatch_prepared(state, window, pane_index, result);
    }

    /// Asynchronous navigation that re-lists the current path (refresh). It cannot fail and the
    /// history is unchanged. `target_name` is the item name to focus after the listing completes
    /// (an empty string selects the first item).
    ///
    /// If there is a listing job in progress, submission is skipped. If the automatic refresh on
    /// file-operation completion interrupts a Push/Back/Forward in progress, `request_navigation`
    /// would cancel the old job and lose the user's navigation request. The latest contents are
    /// displayed when the Push/Back/Forward completes, so no additional refresh is needed. For
    /// Replace against Replace too, the completion of the one already running is enough.
    ///
    /// Only the first listing of a background tab (#1418) becomes `NavKind::Settle`
    /// ([`refresh_listing_request`](Self::refresh_listing_request), #2054).
    pub fn navigate_refresh(
        state: &mut WindowState,
        pane_index: usize,
        target_name: Option<String>,
    ) {
        let req = {
            let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
                return;
            };
            if pane.active_tab().in_flight_listing.is_some() {
                return;
            }
            NavigationController::refresh_listing_request(
                pane.active_tab_mut(),
                target_name.clone(),
            )
        };
        // The first listing (#2054). There is no display state to restore, so the selection restore
        // hint (#1049) is not taken.
        if req.kind == crate::application::navigator::NavKind::Settle {
            NavigationController::request_navigation(state, pane_index, req);
            return;
        }
        // #1049: the restore hint is taken from **the display before submission**. The first batch
        // of a streaming listing (#533) collapses the selection to the first row with `set_model`,
        // so re-reading the list at completion always gave 0 (`..`), and what was supposed to
        // "return to the original position" jumped to the top every time.
        let restore =
            NavigationController::capture_selection_restore(state, pane_index, target_name);
        NavigationController::request_navigation(state, pane_index, req);
        // Tie it to the job that could be submitted. If it could not be submitted, the hint is
        // meaningless, so put None and discard it along with the leftover from last time (so that
        // it is not diverted to the result of another job).
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            let tab = pane.active_tab_mut();
            tab.pending_selection = tab
                .in_flight_listing
                .map(|job| PendingSelection { job, restore });
        }
    }

    /// Takes, from the list currently displayed, the place to return the cursor to after a
    /// re-listing (#1049).
    ///
    /// **The real path is the first candidate**, and the path of the currently focused row is
    /// always included. Identifying by name alone would jump to the first match when files of
    /// the same name from different folders line up in search results (`search://`) (PR #1053
    /// review P2).
    ///
    /// The name is the second candidate, and the priority order is as follows. **It is needed to
    /// follow routes where the path disappears through a rename.**
    ///
    /// 1. `target_name` (explicit specification by the caller; following a rename from a watcher
    ///    difference #546, etc.)
    /// 2. [`Tab::select_after_op`](super::tab::Tab::select_after_op) (the **post-rename name** of
    ///    the rename submitted just before)
    /// 3. The name of the currently focused row (an ordinary refresh)
    ///
    /// The position is the last resort and is always the currently focused row (= the cursor).
    /// It is used when neither the path nor the name can be found (i.e. when that row vanished).
    ///
    /// An empty-string `target_name` is the existing convention for "select the first item", so
    /// it returns an empty hint that restores nothing (`apply_items_to_pane` picks
    /// `SelectionStrategy::Index(0)` and does not look at the hint itself, but the intent is
    /// closed off here).
    ///
    /// Besides the cursor, it also takes the **marks and the scroll position** (#1407). Both are
    /// lost by `set_model`, so if what should be preserved is gathered in one place, no extra
    /// handling is needed even when the entry points of re-listing grow (the pattern of #1274).
    fn capture_selection_restore(
        state: &mut WindowState,
        pane_index: usize,
        target_name: Option<String>,
    ) -> SelectionRestore {
        // The queued post-rename name is used up in one go even when it is not used (so that a
        // later, unrelated re-listing does not pick it up and jump the cursor to another file).
        let after_op = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .and_then(|pane| pane.active_tab_mut().select_after_op.take());
        if matches!(target_name.as_deref(), Some("")) {
            return SelectionRestore::default();
        }
        let Some(tab_index) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.active_tab_index())
        else {
            return SelectionRestore::default();
        };
        let mut restore = NavigationController::capture_tab_selection(state, pane_index, tab_index);
        // Only the name gets the priority order specific to re-listing laid over it (explicit
        // specification -> post-rename name -> the row we are on now).
        restore.name = target_name.or(after_op).or(restore.name);
        restore
    }

    /// Takes the **display state the tab `tab_index` of `pane_index` is currently showing**
    /// (cursor row, marks, scroll position; #1049 / #1407).
    ///
    /// **The point is that the tab is received explicitly** (#1993). Re-listing
    /// ([`capture_selection_restore`](Self::capture_selection_restore)) targets only the active
    /// tab, but duplicating a tab is based on **the tab that was pressed**, and when it comes
    /// from the right-click menu (#1734) that is not necessarily the active tab. Hard-coding the
    /// active tab here would carry the selection of another, visible tab over to the duplicate.
    ///
    /// A tab that has never been listed (a middle-click background tab #1418) has an empty view,
    /// so a hint with nothing in it is returned — the duplicate starts from the first row as
    /// before.
    pub(crate) fn capture_tab_selection(
        state: &WindowState,
        pane_index: usize,
        tab_index: usize,
    ) -> SelectionRestore {
        let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|pane| pane.tabs.get(tab_index))
        else {
            return SelectionRestore::default();
        };
        SelectionRestore::capture(tab)
    }

    /// The key that remembers the last cursor position per folder (#1405).
    ///
    /// **Synthetic views** (`search://` / `tag://`, [`VirtualPath::is_synthetic_view`]) and
    /// **Home** (`home://`, [`HomeController::is_home`](super::HomeController::is_home)) are
    /// excluded — neither is a place where you "come back and select the same row": a synthetic
    /// view is a list whose aggregated result can change every time, and Home is an arrangement
    /// of cards, not items inside a folder.
    ///
    /// **The inside of an archive is included** (because revisiting a folder inside an archive
    /// has the same value). That the persistence at exit (`LayoutController::save_config`)
    /// excludes only archive tabs separately is because the save-destination path
    /// (`Pane::tab_path_string`) is converted to the parent archive file and so disagrees with
    /// this key, which is unrelated to the decision here.
    pub(crate) fn cursor_memory_key(path: &VirtualPath) -> Option<String> {
        if path.is_synthetic_view() || super::HomeController::is_home(path) {
            return None;
        }
        Some(path.to_canonical_url())
    }

    /// Remembers the last cursor position of that folder from the display before the tab leaves
    /// (#1405).
    ///
    /// **It does not record in the middle of a streaming listing (#533)
    /// (`streaming_listing.is_some()`).** The `set_model` of the first batch collapses the
    /// selection to the first row (`..`), so taking it there would always remember `..` — the
    /// same pitfall that [`capture_selection_restore`](Self::capture_selection_restore) stepped
    /// on with the refresh restore hint.
    ///
    /// A **tab that has never been listed** (the `name` of [`SelectionRestore::capture`] is
    /// `None`) also does nothing — there is no reason to overwrite the earlier value with an
    /// empty memory.
    ///
    /// It always records without looking at the setting (`remember_cursor_positions`): recording
    /// itself is cheap, and it can be used right away when the setting is turned back on (the
    /// same convention as the drive memory of [`navigate_to_drive`](Self::navigate_to_drive)).
    /// The setting is looked at by the reading side,
    /// [`remembered_selection`](Self::remembered_selection).
    pub(crate) fn remember_tab_cursor(state: &WindowState, pane_index: usize, tab_index: usize) {
        let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|pane| pane.tabs.get(tab_index))
        else {
            return;
        };
        if tab.streaming_listing.is_some() {
            return;
        }
        let restore = SelectionRestore::capture(tab);
        let Some(name) = restore.name else {
            return;
        };
        let Some(key) = Self::cursor_memory_key(tab.navigator.get_current_path()) else {
            return;
        };
        state.services.history_manager.record_cursor(
            key,
            crate::domain::config::SavedCursorPosition {
                name,
                index: restore.index,
                scroll_offset: restore.scroll_offset,
            },
        );
    }

    /// Converts the last cursor position remembered for the folder `path` (#1405) into the
    /// restore hint used by the listing that follows. `None` if the setting
    /// (`remember_cursor_positions`) is off. When there is no `config_repository` (a test
    /// environment), it is treated as the default same as unset, i.e. enabled.
    ///
    /// The returned [`SelectionRestore`] has `path: None` (only the name is remembered),
    /// `name: Some`, `index` / `scroll_offset` as the remembered values, and an empty
    /// `checked_paths` (marks are not subject to the memory).
    pub(crate) fn remembered_selection(
        state: &WindowState,
        path: &VirtualPath,
    ) -> Option<SelectionRestore> {
        // For a place that is excluded (a synthetic view, Home), bail out before reading the
        // config file.
        let key = Self::cursor_memory_key(path)?;
        let enabled = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default()
            .remember_cursor_positions();
        if !enabled {
            return None;
        }
        let pos = state.services.history_manager.remembered_cursor(&key)?;
        Some(SelectionRestore {
            path: None,
            name: Some(pos.name),
            index: pos.index,
            checked_paths: Default::default(),
            scroll_offset: pos.scroll_offset,
        })
    }

    /// A pure function that translates a request for "Up" / "Back" / "Forward" / a history jump
    /// into the destination to divert to when the tab is locked (#1395). **It only consumes `req`
    /// and does not look at the navigator** — the history and current position needed to decide
    /// whether to divert are passed in by the caller.
    ///
    /// - `Push` (the request of `prepare_go_up`) opens that place in a new tab as is.
    /// - `Back`/`Forward`/`Jump(_)` carry the history over with them. The destination's position
    ///   in the history is obtained from `req.kind` or from before / after `current_index`
    ///   (`checked_sub`/`+1`). If it cannot be obtained (out of bounds), it is submitted as is
    ///   without diverting — a defensive branch that does not actually occur, because
    ///   `prepare_go_back`/`prepare_go_forward` fall to `prepare_refresh` (`Replace`) at the
    ///   boundary.
    /// - `Replace`/`Settle` do not divert.
    fn divert_plan(
        req: crate::application::navigator::NavigationRequest,
        history: &[VirtualPath],
        current_index: usize,
        source_index: usize,
    ) -> PreparedDispatch {
        use crate::application::navigator::NavKind;

        let target_index = match req.kind {
            NavKind::Push => {
                return PreparedDispatch::Diverted {
                    path: req.path,
                    target_name: req.target_name,
                    seed: None,
                };
            }
            NavKind::Back => match current_index.checked_sub(1) {
                Some(i) => i,
                None => return PreparedDispatch::Normal(req),
            },
            NavKind::Forward => {
                let i = current_index + 1;
                if i >= history.len() {
                    return PreparedDispatch::Normal(req);
                }
                i
            }
            NavKind::Jump(i) => i,
            NavKind::Replace | NavKind::Settle => return PreparedDispatch::Normal(req),
        };
        PreparedDispatch::Diverted {
            path: req.path,
            target_name: req.target_name,
            seed: Some(TabSeed {
                origin: SeedOrigin::Divert { source_index },
                history: history.to_vec(),
                history_index: target_index,
                selection: SelectionRestore::default(),
            }),
        }
    }

    fn dispatch_prepared(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        result: Result<crate::application::navigator::NavigationRequest, AppError>,
    ) {
        match result {
            Ok(req) => {
                let dispatch = if NavigationController::active_tab_locked(state, pane_index) {
                    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                        return;
                    };
                    let (history, current_index) = pane.active_tab().navigator.get_history();
                    let history = history.to_vec();
                    let source_index = pane.active_tab_index();
                    NavigationController::divert_plan(req, &history, current_index, source_index)
                } else {
                    PreparedDispatch::Normal(req)
                };
                match dispatch {
                    PreparedDispatch::Normal(req) => {
                        NavigationController::request_navigation(state, pane_index, req)
                    }
                    PreparedDispatch::Diverted {
                        path,
                        target_name,
                        seed,
                    } => unsafe {
                        NavigationController::open_diverted_tab(
                            state,
                            window,
                            pane_index,
                            path,
                            target_name,
                            seed,
                        );
                    },
                }
            }
            Err(e) => NavigationController::show_navigation_error(window, &e),
        }
    }

    pub(crate) fn show_navigation_error(window: HWND, error: &AppError) {
        let title = crate::fl!("error-title-default");
        crate::presentation::error_notification::ErrorPresenter::post_notify(window, &title, error);
    }

    /// Submits a navigation request to the Concurrent lane (asynchronous).
    ///
    /// It takes the active tab's `in_flight_listing`, cancels the old job, and stores the JobId
    /// of the new job. Completion is received by `AppMessage::ListDirComplete` ->
    /// `handle_list_dir_complete`.
    pub fn request_navigation(
        state: &mut WindowState,
        pane_index: usize,
        mut req: crate::application::navigator::NavigationRequest,
    ) {
        // #835 / #1457: put the material for the destination folder's listing filter (hidden-file
        // display + always-hidden patterns) on the request. All navigations
        // (Push/Back/Forward/Replace/refresh) converge here. The tab's transient override (the
        // hidden-file display toggle value of search results) is passed along with the key URL
        // and affects `show_hidden` only when they match. If they do not match, the config
        // resolution applies (per-folder -> global default -> false).
        //
        // **It is not looked up here** (#2265). The settled path of Push / Settle is not known
        // until the worker side fixes it to the real spelling just before the listing, and
        // `req.path` stays in the spelling as input. The matching of `folder_views` folds case
        // differences (#2302) but not other spellings such as 8.3 short names, so looking it up
        // here would make the per-folder settings drop out for that one listing with such input.
        // The correction can stall on SMB, so it cannot be done on the UI thread.
        req.visibility = DirectoryListingController::tab_visibility_source(state, pane_index);
        // "Is this a listing that moves to another place?" `Replace` (= manual refresh, refresh
        // after a file operation, watcher-originated) is a re-listing of the same path, so false.
        // The three branches below share this distinction. The request is moved below, so note
        // this first.
        //
        // - #897: "Loading…" is shown only for a listing that moves to another place. Showing it
        //   for the same path too would make the display of an empty folder blink "Empty ->
        //   Loading -> Empty".
        // - #1054: discard the in-progress resolution of a link item's target. If the user moves
        //   to another place after opening an unresponsive target, the resolution result that
        //   arrives later would pull them back there. If it were discarded on a same-path
        //   re-listing, "Open" would end up unresponsive just because the folder was updated while
        //   waiting for the resolution. The navigation by the resolution result itself empties
        //   in-flight before submission, so it never cancels itself here.
        // - #884: discard the pending in-place edit of a newly created item. If a file of the same
        //   name exists at the destination, editing of an unrelated item would start on its own.
        //   On a same-path re-listing the created item is about to appear, so it is kept.
        let moves_elsewhere = req.kind != crate::application::navigator::NavKind::Replace;
        // #1405: remember the cursor position from the display before leaving. Place it **before
        // canceling the old job and submitting the new job** — it does not change state directly,
        // but once later processing (the completion of the new job) replaces this tab's model in
        // `apply_items_to_pane`, the material to take (the focused row) is gone. "The current
        // display" before the destination is settled can be taken only here.
        if moves_elsewhere
            && let Some(active_tab_index) = state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .map(|pane| pane.active_tab_index())
        {
            NavigationController::remember_tab_cursor(state, pane_index, active_tab_index);
        }
        // #3411: The view remembered for a search lasts only while the tab keeps showing that
        // search. Any move elsewhere — including Back/Forward and re-running the same search —
        // forgets it, so the next search starts with the default view. A same-path re-listing
        // (`Replace`: sort, refresh, automatic updates) keeps it. Done before the `job_manager`
        // check below, since it does not depend on a job.
        if moves_elsewhere && let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            pane.active_tab_mut().search_view = None;
        }
        // #3046 (PR#3143 review): discard the drive-cycle request still waiting for its worker's
        // answer. The answer was computed from the place this pane is leaving, and until the new
        // listing completes the pane still reports that place, so the check in
        // `finish_cycle_drive` alone would let a late answer cancel this move and jump to a drive.
        // Advancing the number drops the answer on arrival. Same pane only, and not on a same-path
        // re-listing (`Replace`), for the same reasons as #1054 / #1106 below. The cycle's own move
        // clears the request before it gets here.
        if moves_elsewhere
            && state
                .ui
                .drive_cycle_pending
                .as_ref()
                .is_some_and(|request| request.pane_index == pane_index)
        {
            state.ui.drive_cycle_pending = None;
            state.ui.drive_cycle_seq = state.ui.drive_cycle_seq.wrapping_add(1);
        }
        let Some(jm) = state.services.job_manager.as_ref() else {
            return;
        };
        // Discard **only when the submitting pane moved** (#1106). There is only one wait for the
        // whole UI, so discarding without looking at the pane would let a move in another pane
        // catch an unrelated resolution, and the submitting pane's "Open" would end up
        // unresponsive (since #1054 moved the resolution to the background, that operation is
        // really possible). The same shape as #1087 below.
        if moves_elsewhere
            && let Some((owner, pending)) = state.ui.in_flight_shortcut
            && owner == pane_index
        {
            state.ui.in_flight_shortcut = None;
            jm.request_cancel(pending);
        }
        // #1087: discard the in-progress resolution of the duplicate unique name. The resolution
        // target is the folder before the move, so opening a dialog with a result that arrives
        // later would start duplicating an item unrelated to where we are now. On a same-path
        // re-listing (`Replace`) the duplication destination does not change, so it is kept.
        //
        // Discard **only when the submitting pane moved**. There is only one wait for the whole
        // UI, so discarding without looking at the pane would let a move in another pane catch an
        // unrelated resolution, and the submitting pane's input dialog would silently fail to open
        // (since #1087 the UI responds even during resolution, that operation is really possible).
        if moves_elsewhere
            && let Some((owner, pending)) = state.ui.in_flight_duplicate_name
            && owner == pane_index
        {
            state.ui.in_flight_duplicate_name = None;
            jm.request_cancel(pending);
        }
        // #39: discard the in-progress / just-finished folder size calculation. The total remains
        // in the status bar, so unless it is cleared on moving, it **looks like the number for
        // the place we are in now**. If a scan is running, the listing is stopped too (there is
        // no reason to keep reading a place unrelated to the destination). On a same-path
        // re-listing (`Replace`) the target does not change, so it is kept. It is discarded only
        // when the submitting pane moved (the same shape as the two above).
        if moves_elsewhere {
            let leaving = state
                .ui
                .folder_size
                .as_ref()
                .filter(|f| f.pane_index == pane_index)
                .map(|f| (f.job_id, f.running));
            if let Some((job_id, running)) = leaving {
                if running {
                    jm.request_cancel(job_id);
                }
                state.ui.folder_size = None;
            }
        }
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let tab = pane.active_tab_mut();
        if moves_elsewhere {
            tab.pending_inline_rename = None;
        }
        if let Some(old) = tab.in_flight_listing.take() {
            jm.request_cancel(old);
        }
        // Discard the old job's incremental display tracking. The partial of the new job is
        // treated as a first batch under a different job_id, and is appended incrementally after
        // the model is replaced (#533).
        tab.streaming_listing = None;
        // Note the requested path (needed for the failure version when the job panics, #2646).
        let requested_path = req.path.clone();
        let requested_fs = std::sync::Arc::downgrade(&req.fs);
        // A move into a device folder is watched, so a long wait (a locked phone) is announced
        // (#3330). A same-place re-listing is not: it keeps showing the rows it re-reads.
        let mut device_wait = None;
        if let Some(job_id) = jm.request_list_directory(req, pane_index) {
            if moves_elsewhere {
                device_wait = Some((job_id, requested_path.clone()));
            }
            tab.in_flight_listing = Some(job_id);
            tab.in_flight_listing_path = Some((job_id, requested_path));
            tab.in_flight_listing_fs = Some((job_id, requested_fs));
            // Notify only when the job could be submitted. If no job is created, the listing never
            // starts and "Loading…" would stay without ever going away.
            if moves_elsewhere && let Some(lv) = &tab.list_view {
                lv.set_placeholder(ViewPlaceholder::Loading);
            }
        }
        // Align the tab's spinner (#679) with the current in-flight. When submission failed, the
        // old job taken above has been dropped, so this also takes effect on the side that goes
        // away here.
        pane.sync_tab_loading();
        if let Some((job_id, path)) = device_wait {
            super::WpdDeviceController::note_wait(state, job_id, &path);
        }
    }

    pub fn refresh_pane(
        state: &mut WindowState,
        pane_index: usize,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        // refresh lists asynchronously on the Concurrent lane. Completion flows to
        // `apply_items_to_pane` via `AppMessage::ListDirComplete`. The return value `Ok(())` is
        // only the success of submission and does not mean drawing is complete (all callers
        // discard the result).
        NavigationController::navigate_refresh(state, pane_index, target_name.map(String::from));
        Ok(())
    }

    /// Reopens, with an ordinary re-listing, the panes whose first synchronous listing at
    /// startup failed (#1956).
    ///
    /// Call it only **after** `notifier.set_hwnd` (after `CreateWindowExW` returns in
    /// `main_window.rs`). Even if submitted before that, the completion notification is
    /// discarded with `HWND=0`, and the very reason
    /// [`DirectoryListingController::apply_initial_listing`] carried it over to here is lost.
    ///
    /// It is `NavKind::Replace`, so the history does not move — except for a tab whose first
    /// listing is deferred (`Tab::deferred_settle`, such as a `--new-window` argument, #3153),
    /// which `refresh_listing_request` submits as that `Settle`. [`Navigator::prepare_refresh`]
    /// has "if what it holds is a stand-in (`UnresolvedFileSystem`), resolve the FS again", so a
    /// listing can be submitted even from a state where **even the current location's FS cannot
    /// be resolved**, such as an archive that needs a key. The result arrives as usual at
    /// `AppMessage::ListDirComplete` ->
    /// [`handle_list_dir_complete`](DirectoryListingController::handle_list_dir_complete), where
    /// the password prompt (#1397), the error notification, and the ancestor fallback (#552)
    /// take effect.
    ///
    /// The mark is cleared at the moment it is taken out (once at startup; even if the reopening
    /// fails again, that one is an ordinary route and shows the error by itself).
    ///
    /// [`Navigator::prepare_refresh`]: crate::application::navigator::Navigator::prepare_refresh
    /// [`DirectoryListingController::apply_initial_listing`]:
    ///     super::DirectoryListingController::apply_initial_listing
    pub fn retry_failed_initial_listings(state: &mut WindowState) {
        let failed: Vec<usize> = state
            .ui
            .pane_manager
            .panes
            .iter_mut()
            .enumerate()
            .filter_map(|(i, pane)| {
                let tab = pane.active_tab_mut();
                std::mem::take(&mut tab.initial_listing_failed).then_some(i)
            })
            .collect();
        for pane_index in failed {
            NavigationController::navigate_refresh(state, pane_index, None);
            // #1405: the display before reopening stays empty because of the failed first listing,
            // so the restore hint that `navigate_refresh` pushes is also empty (`restore.name` is
            // `None`). If there is a cursor position remembered for that folder, use it instead of
            // the empty hint.
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                continue;
            };
            let tab = pane.active_tab();
            let needs_memory = tab
                .pending_selection
                .as_ref()
                .is_some_and(|p| p.restore.name.is_none());
            if !needs_memory {
                continue;
            }
            let job = tab.pending_selection.as_ref().map(|p| p.job);
            let current_path = tab.navigator.get_current_path().clone();
            let Some(job) = job else { continue };
            if let Some(remembered) =
                NavigationController::remembered_selection(state, &current_path)
                && let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index)
            {
                pane.active_tab_mut().pending_selection = Some(PendingSelection {
                    job,
                    restore: remembered,
                });
            }
        }
    }
}

/// Whether this is a place where Backspace opens `drives://` (the drive list) instead of "Up"
/// (#1482).
///
/// True for a place with no parent (`\\server\share`, the root of a cloud such as `cloud://`).
/// False for the drive list itself, since we have already arrived. A synthetic view such as
/// search results (`is_synthetic_view`) is also made false even though it has no parent — the
/// user who pressed it means to "leave the search", and is not sent to another place.
fn backspace_opens_drive_list(path: &VirtualPath) -> bool {
    path.parent().is_none()
        && !path.is_synthetic_view()
        && path
            != &VirtualPath::from_string(
                crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
            )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::job_manager::{JobId, JobManager, ListDirCompletion};
    use crate::application::navigator::NavKind;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, create_test_state_with_fs,
    };
    use crate::tests::mocks::{CapturingFileOperationNotifier, MockFileSystem};
    use std::path::PathBuf;
    use std::sync::Arc;

    /// The rule for places where Backspace opens the drive list (#1482).
    #[test]
    fn backspace_opens_drive_list_only_at_a_parentless_real_location() {
        use crate::domain::virtual_path::SearchQuery;

        // A place with no parent is true.
        assert!(backspace_opens_drive_list(&VirtualPath::from_string(
            "cloud://"
        )));
        // #1489: the parent of a UNC share root is now the server, so it is an ordinary "Up"
        // (false).
        assert!(!backspace_opens_drive_list(&VirtualPath::from_string(
            r"\\server\share"
        )));
        // The drive list itself is false (we have already arrived).
        assert!(!backspace_opens_drive_list(&VirtualPath::from_string(
            "drives://"
        )));
        // A place with a parent and a drive root are false (an ordinary "Up" / existing behavior).
        assert!(!backspace_opens_drive_list(&VirtualPath::from_string(
            r"C:\Work"
        )));
        assert!(!backspace_opens_drive_list(&VirtualPath::from_string(
            r"C:\"
        )));
        // A synthetic view such as search results is false.
        assert!(!backspace_opens_drive_list(&VirtualPath::Search {
            base: Box::new(VirtualPath::from_string("cloud://")),
            query: Box::new(SearchQuery::new("x")),
        }));
    }

    /// The rule for the destination of drive cycling (#1491).
    ///
    /// The shape of the list is made the same **with a trailing `\`** as its supplier
    /// `FileSystem::list_drives()` (in #972 this disagreed and the matching never hit).
    mod cycle_drive_target {
        use super::*;

        fn drives(letters: &[&str]) -> Vec<String> {
            letters.iter().map(|d| format!("{d}:\\")).collect()
        }

        /// The state where there is no drive bar selection (= it cannot be obtained).
        fn target(letters: &[&str], current: &str, forward: bool) -> Option<String> {
            target_with(letters, current, None, forward)
        }

        fn target_with(
            letters: &[&str],
            current: &str,
            selected: Option<&str>,
            forward: bool,
        ) -> Option<String> {
            let drives = drives(letters);
            NavigationController::cycle_drive_target(&drives, current, selected, forward, |_| true)
                .map(|i| drives[i].clone())
        }

        /// Like `target`, but the drives in `unready` (letters) report no media.
        fn target_unready(
            letters: &[&str],
            unready: &[&str],
            current: &str,
            forward: bool,
        ) -> Option<String> {
            let drives = drives(letters);
            let unready = self::drives(unready);
            NavigationController::cycle_drive_target(&drives, current, None, forward, |root| {
                !unready.iter().any(|u| u == root)
            })
            .map(|i| drives[i].clone())
        }

        /// Steps forward / back by one to the neighboring drive.
        #[test]
        fn steps_to_the_neighbouring_drive() {
            assert_eq!(
                target(&["C", "D", "E"], r"D:\work", true),
                Some(r"E:\".to_string())
            );
            assert_eq!(
                target(&["C", "D", "E"], r"D:\work", false),
                Some(r"C:\".to_string())
            );
        }

        /// The ends wrap around (the one after the last is the first, the one before the first is
        /// the last).
        #[test]
        fn wraps_around_at_both_ends() {
            assert_eq!(
                target(&["C", "D", "E"], r"E:\", true),
                Some(r"C:\".to_string())
            );
            assert_eq!(
                target(&["C", "D", "E"], r"C:\", false),
                Some(r"E:\".to_string())
            );
        }

        /// When the current location is not under a disk, **the drive the drive bar actually has
        /// selected** is used as the base (a PR#1639 review finding).
        ///
        /// `select_drive_from_path` does not change the selection for a non-disk path, so if you
        /// move to the cloud after looking at `D:`, the highlight stays on `D:`. Falling back to
        /// `C:` here would make `Ctrl+→` go to `D:` even though `D:` looks selected (= it
        /// disagrees with the screen).
        #[test]
        fn uses_the_drive_bar_selection_when_the_current_location_is_not_on_a_disk() {
            for current in ["home://", "gdrive://root", r"\\server\share"] {
                assert_eq!(
                    target_with(&["C", "D", "E"], current, Some(r"D:\"), true),
                    Some(r"E:\".to_string()),
                    "the one after the highlighted D: should be E: at {current}"
                );
                assert_eq!(
                    target_with(&["C", "D", "E"], current, Some(r"D:\"), false),
                    Some(r"C:\".to_string()),
                    "the one before the highlighted D: should be C: at {current}"
                );
            }
        }

        /// If the current location is under a disk, it takes priority over the selection (the
        /// selection should already have followed, but even in the instant before it follows, the
        /// current location is not betrayed).
        #[test]
        fn the_current_drive_wins_over_the_drive_bar_selection() {
            assert_eq!(
                target_with(&["C", "D", "E"], r"C:\Windows", Some(r"E:\"), true),
                Some(r"D:\".to_string())
            );
        }

        /// When the selection is not in the list (a stale selection right after removal), it falls
        /// to `C:`.
        #[test]
        fn a_stale_selection_falls_through_to_c() {
            assert_eq!(
                target_with(&["C", "D", "E"], "home://", Some(r"Z:\"), true),
                Some(r"D:\".to_string())
            );
        }

        /// When the selection cannot be obtained (there is no drive bar / nothing is selected right
        /// after startup), the base is the same `C:` to which the drive bar restores its
        /// selection.
        #[test]
        fn falls_back_to_c_when_the_current_location_is_not_on_a_disk() {
            for current in ["home://", "gdrive://root", r"\\server\share"] {
                assert_eq!(
                    target(&["A", "C", "D"], current, true),
                    Some(r"D:\".to_string()),
                    "the next from {current} should be the neighbor of C:"
                );
                assert_eq!(
                    target(&["A", "C", "D"], current, false),
                    Some(r"A:\".to_string()),
                    "the previous from {current} should be the neighbor of C:"
                );
            }
        }

        /// In an environment without `C:`, the first drive is the base (the same as the final
        /// fallback of `refresh_drive_bar_items`).
        #[test]
        fn falls_back_to_the_first_drive_without_c() {
            assert_eq!(
                target(&["D", "E"], "home://", true),
                Some(r"E:\".to_string())
            );
            assert_eq!(
                target(&["D", "E"], "home://", false),
                Some(r"E:\".to_string())
            );
        }

        /// It also falls to `C:` when we are on a drive that is not in the list (right after
        /// removal, etc.).
        #[test]
        fn falls_back_to_c_when_the_current_drive_is_gone() {
            assert_eq!(
                target(&["C", "D"], r"Z:\removed", true),
                Some(r"D:\".to_string())
            );
        }

        /// With only one drive, the destination is itself. It means returning to the drive root,
        /// and whether it actually moves is decided by the caller's "do nothing if it is the same
        /// as the current path".
        #[test]
        fn a_single_drive_targets_itself() {
            assert_eq!(
                target(&["C"], r"C:\Windows", true),
                Some(r"C:\".to_string())
            );
            assert_eq!(
                target(&["C"], r"C:\Windows", false),
                Some(r"C:\".to_string())
            );
        }

        /// With an empty list there is no destination (and the division by zero of `%` is not hit
        /// either).
        #[test]
        fn an_empty_drive_list_has_no_target() {
            assert_eq!(
                NavigationController::cycle_drive_target(&[], r"C:\", None, true, |_| true),
                None
            );
        }

        /// A drive with no media is stepped over in both directions.
        ///
        /// Fails when: readiness is ignored (the empty D: is returned).
        #[test]
        fn skips_a_drive_that_is_not_ready() {
            assert_eq!(
                target_unready(&["C", "D", "L"], &["D"], r"C:\", true),
                Some(r"L:\".to_string())
            );
            assert_eq!(
                target_unready(&["C", "D", "L"], &["D"], r"L:\", false),
                Some(r"C:\".to_string())
            );
        }

        /// The skip continues across the wrap-around.
        ///
        /// Fails when: the search stops at the end of the list instead of wrapping.
        #[test]
        fn wraps_past_an_unready_drive_at_the_end() {
            assert_eq!(
                target_unready(&["C", "D", "E"], &["E"], r"D:\", true),
                Some(r"C:\".to_string())
            );
            assert_eq!(
                target_unready(&["C", "D", "E"], &["C"], r"D:\", false),
                Some(r"E:\".to_string())
            );
        }

        /// Several unready drives in a row are all stepped over.
        ///
        /// Fails when: only one unready drive is skipped.
        #[test]
        fn skips_consecutive_unready_drives() {
            assert_eq!(
                target_unready(&["C", "D", "E", "F"], &["D", "E"], r"C:\", true),
                Some(r"F:\".to_string())
            );
        }

        /// When nothing else is ready the base is returned (like a single drive).
        ///
        /// Fails when: `None` is returned, or the search does not terminate.
        #[test]
        fn returns_the_base_when_no_other_drive_is_ready() {
            assert_eq!(
                target_unready(&["C", "D"], &["D"], r"C:\Windows", true),
                Some(r"C:\".to_string())
            );
        }

        /// The probe stops at the first ready drive; the base is never asked.
        ///
        /// Fails when: every drive is probed (a UI stall regression: the probe runs on the UI
        /// thread), or the base is asked.
        #[test]
        fn probes_only_until_the_first_ready_drive() {
            let drives = drives(&["C", "D", "E", "F"]);
            let asked = std::cell::RefCell::new(Vec::<String>::new());
            let index =
                NavigationController::cycle_drive_target(&drives, r"C:\", None, true, |root| {
                    asked.borrow_mut().push(root.to_string());
                    root != r"D:\"
                });
            assert_eq!(index, Some(2));
            assert_eq!(
                *asked.borrow(),
                vec![r"D:\".to_string(), r"E:\".to_string()]
            );
        }
    }

    /// The extraction rule for the memory key of the drive memory (#1350).
    mod drive_memory_key {
        use super::*;

        fn physical(path: &str) -> VirtualPath {
            VirtualPath::from_physical(PathBuf::from(path))
        }

        #[test]
        fn drive_memory_key_extracts_uppercase_letter() {
            assert_eq!(
                NavigationController::drive_memory_key(&physical(r"C:\Windows")),
                Some('C')
            );
        }

        /// A lowercase drive letter is also returned uppercased.
        #[test]
        fn drive_memory_key_normalizes_lowercase() {
            assert_eq!(
                NavigationController::drive_memory_key(&physical(r"d:\x")),
                Some('D')
            );
        }

        #[test]
        fn drive_memory_key_accepts_drive_root() {
            assert_eq!(
                NavigationController::drive_memory_key(&physical(r"C:\")),
                Some('C')
            );
        }

        /// A UNC path has no drive letter, so it is not subject to the memory.
        #[test]
        fn drive_memory_key_rejects_unc_path() {
            assert_eq!(
                NavigationController::drive_memory_key(&physical(r"\\server\share")),
                None
            );
        }

        /// Non-physical paths such as inside an archive or Home are also excluded.
        #[test]
        fn drive_memory_key_rejects_non_physical_paths() {
            assert_eq!(
                NavigationController::drive_memory_key(&VirtualPath::Shell("home://".to_string())),
                None
            );
        }
    }

    /// The recording conditions of the cursor memory (#1405).
    mod cursor_memory {
        use super::*;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_mock_list_view_observed, mk_item,
        };

        fn physical(path: &str) -> VirtualPath {
            VirtualPath::from_physical(PathBuf::from(path))
        }

        /// When moving to another place (Push), the row that was focused before leaving is
        /// remembered.
        #[test]
        fn leaving_a_folder_records_the_cursor() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            DirectoryListingController::apply_items_to_pane(
                &mut state,
                0,
                vec![mk_item("a.txt"), mk_item("b.txt")],
                Some("b.txt"),
                true,
            )
            .expect("apply should succeed");

            let req = nav_request(&state, "C:\\other", NavKind::Push);
            NavigationController::request_navigation(&mut state, 0, req);

            let key = physical("C:\\").to_canonical_url();
            let pos = state
                .services
                .history_manager
                .remembered_cursor(&key)
                .expect("the row focused before leaving should be remembered");
            assert_eq!(pos.name, "b.txt");
        }

        /// A re-listing of the same place (Replace) does not record.
        #[test]
        fn refresh_does_not_record() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            DirectoryListingController::apply_items_to_pane(
                &mut state,
                0,
                vec![mk_item("a.txt")],
                Some("a.txt"),
                true,
            )
            .expect("apply should succeed");

            let req = nav_request(&state, "C:\\", NavKind::Replace);
            NavigationController::request_navigation(&mut state, 0, req);

            let key = physical("C:\\").to_canonical_url();
            assert_eq!(
                state.services.history_manager.remembered_cursor(&key),
                None,
                "a same-path re-listing is not \"leaving\", so it does not record"
            );
        }

        /// It does not record in the middle of a streaming listing — the `set_model` of the first
        /// batch has collapsed the selection to the first row, so taking it here would always
        /// remember `..`.
        #[test]
        fn streaming_listing_does_not_record() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            DirectoryListingController::apply_items_to_pane(
                &mut state,
                0,
                vec![mk_item("a.txt"), mk_item("b.txt")],
                Some("b.txt"),
                true,
            )
            .expect("apply should succeed");
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .streaming_listing = Some(JobId::from_raw(1));

            let req = nav_request(&state, "C:\\other", NavKind::Push);
            NavigationController::request_navigation(&mut state, 0, req);

            let key = physical("C:\\").to_canonical_url();
            assert_eq!(
                state.services.history_manager.remembered_cursor(&key),
                None,
                "a selection collapsed to the top must not be remembered while streaming"
            );
        }

        /// Synthetic views (`search://`) and Home (`home://`) are not subject to the memory.
        #[test]
        fn synthetic_views_are_not_remembered() {
            use crate::domain::virtual_path::SearchQuery;

            let search = VirtualPath::Search {
                base: Box::new(physical("C:\\work")),
                query: Box::new(SearchQuery::new("report")),
            };
            assert_eq!(NavigationController::cursor_memory_key(&search), None);
            assert_eq!(
                NavigationController::cursor_memory_key(
                    &crate::presentation::windows::window_state::HomeController::home_path()
                ),
                None
            );
        }
    }

    /// The rule that decides the entry destination of the drive memory (#1350).
    mod drive_entry_target {
        use super::*;

        fn physical(path: &str) -> VirtualPath {
            VirtualPath::from_physical(PathBuf::from(path))
        }

        /// When the setting is off, the memory is ignored and it is always the root.
        #[test]
        fn disabled_returns_root() {
            let root = physical(r"D:\");
            let current = physical(r"C:\Windows");
            let remembered = Some(physical(r"D:\Projects"));
            assert_eq!(
                NavigationController::drive_entry_target(&root, &current, remembered, false),
                root
            );
        }

        /// When there is no memory, the root.
        #[test]
        fn no_memory_returns_root() {
            let root = physical(r"D:\");
            let current = physical(r"C:\Windows");
            assert_eq!(
                NavigationController::drive_entry_target(&root, &current, None, true),
                root
            );
        }

        /// When the same drive is re-selected (#972), it returns to the root, taking priority over
        /// the memory.
        #[test]
        fn reselecting_the_same_drive_returns_root() {
            let root = physical(r"D:\");
            let current = physical(r"D:\Videos"); // re-select D: while already on D:
            let remembered = Some(physical(r"D:\Projects"));
            assert_eq!(
                NavigationController::drive_entry_target(&root, &current, remembered, true),
                root
            );
        }

        /// When entering a different drive, it goes to the remembered place.
        #[test]
        fn different_drive_returns_remembered() {
            let root = physical(r"D:\");
            let current = physical(r"C:\Windows");
            let remembered = physical(r"D:\Projects");
            assert_eq!(
                NavigationController::drive_entry_target(
                    &root,
                    &current,
                    Some(remembered.clone()),
                    true
                ),
                remembered
            );
        }

        /// Inside an archive (`D:\x.zip\inner`), "the drive we are in" is also D:. The derivation
        /// is the same as the drive bar's highlight, so re-selecting D: goes to the root (#972).
        /// The memory key excludes archives, so judging the same drive by it would go to the
        /// remembered place.
        #[test]
        fn reselecting_the_drive_from_inside_an_archive_returns_root() {
            let root = physical(r"D:\");
            let current =
                VirtualPath::from_archive(PathBuf::from(r"D:\x.zip"), PathBuf::from("inner"));
            assert_eq!(
                NavigationController::drive_entry_target(
                    &root,
                    &current,
                    Some(physical(r"D:\Projects")),
                    true
                ),
                root
            );
        }

        /// When the drive of the remembered place disagrees with `root` (a broken record), it falls
        /// to the root.
        #[test]
        fn mismatched_remembered_drive_returns_root() {
            let root = physical(r"D:\");
            let current = physical(r"C:\Windows");
            let remembered = Some(physical(r"E:\Somewhere"));
            assert_eq!(
                NavigationController::drive_entry_target(&root, &current, remembered, true),
                root
            );
        }
    }

    /// Wiring tests for [`NavigationController::navigate_to_drive`] (#1350). How the destination
    /// is decided is already covered by the [`drive_entry_target`] tests, so what is checked here
    /// is "the path actually requested" and "whether the fallback mark is attached" — calling
    /// `drive_entry_target` alone cannot reveal a miss in the wiring (forgetting to attach the
    /// mark / forgetting to query the memory).
    mod navigate_to_drive {
        use super::*;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        fn physical(path: &str) -> VirtualPath {
            VirtualPath::from_physical(PathBuf::from(path))
        }

        /// When the remembered place is enabled, it requests a listing there and attaches the
        /// fallback mark.
        #[test]
        fn remembered_dir_is_requested_and_marks_fallback() {
            let fs = Arc::new(
                MockFileSystem::new(vec!["C:\\", "C:\\Windows", "D:\\", "D:\\Projects"])
                    .with_drives(vec!["C:\\", "D:\\"]),
            );
            let mut state = create_test_state_with_fs(fs);
            let window = HWND(std::ptr::null_mut());
            NavigationController::set_path(&mut state, 0, physical(r"C:\Windows"))
                .expect("should be able to move to the precondition path");
            state
                .services
                .history_manager
                .record_drive_dir('D', "D:\\Projects".to_string())
                .unwrap();
            let requested = attach_listing_job_manager(&mut state);

            NavigationController::navigate_to_drive(&mut state, window, 0, physical(r"D:\"));

            let path = requested
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("a listing to the remembered place should be submitted");
            assert_eq!(path, physical(r"D:\Projects"));
            let job = state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .expect("the submitted job should be set up");
            let fallback = state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_drive_fallback
                .clone()
                .expect("entered the remembered place, so the fallback mark is attached");
            assert_eq!(fallback.job, job);
            assert_eq!(fallback.root, physical(r"D:\"));
            assert_eq!(fallback.drive, 'D');
            assert_eq!(
                fallback.remembered, "D:\\Projects",
                "the value of the record that was used is carried, to match against on failure"
            );
        }

        /// When the same drive is re-selected (#972), it goes to the root and no fallback mark is
        /// attached (the destination is `root` itself, so there is nowhere to set aside to even on
        /// failure).
        #[test]
        fn reselecting_the_same_drive_goes_to_root_without_a_marker() {
            let fs = Arc::new(
                MockFileSystem::new(vec!["D:\\", "D:\\Videos", "D:\\Projects"])
                    .with_drives(vec!["D:\\"]),
            );
            let mut state = create_test_state_with_fs(fs);
            let window = HWND(std::ptr::null_mut());
            NavigationController::set_path(&mut state, 0, physical(r"D:\Videos"))
                .expect("should be able to move to the precondition path");
            state
                .services
                .history_manager
                .record_drive_dir('D', "D:\\Projects".to_string())
                .unwrap();
            let requested = attach_listing_job_manager(&mut state);

            NavigationController::navigate_to_drive(&mut state, window, 0, physical(r"D:\"));

            let path = requested
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("a listing to the root should be submitted");
            assert_eq!(path, physical(r"D:\"));
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .pending_drive_fallback
                    .is_none(),
                "the destination is the same as root, so no fallback mark is attached"
            );
        }

        /// When the setting is off, it goes to the root and no fallback mark is attached either.
        #[test]
        fn disabled_setting_goes_to_root_without_a_marker() {
            use crate::domain::config::{AppConfig, NavigationConfig};
            use crate::presentation::windows::window_state::pane_test_support::FixedConfigStore;

            let fs = Arc::new(
                MockFileSystem::new(vec!["C:\\", "C:\\Windows", "D:\\", "D:\\Projects"])
                    .with_drives(vec!["C:\\", "D:\\"]),
            );
            let mut state = create_test_state_with_fs(fs);
            let window = HWND(std::ptr::null_mut());
            NavigationController::set_path(&mut state, 0, physical(r"C:\Windows"))
                .expect("should be able to move to the precondition path");
            state
                .services
                .history_manager
                .record_drive_dir('D', "D:\\Projects".to_string())
                .unwrap();
            state.services.config_repository = Some(Arc::new(FixedConfigStore(AppConfig {
                navigation: Some(NavigationConfig {
                    blank_double_click_go_up: None,
                    remember_drive_dirs: Some(false),
                    double_click: None,
                    remember_cursor_positions: None,
                    ..Default::default()
                }),
                ..Default::default()
            })));
            let requested = attach_listing_job_manager(&mut state);

            NavigationController::navigate_to_drive(&mut state, window, 0, physical(r"D:\"));

            let path = requested
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("a listing to the root should be submitted");
            assert_eq!(path, physical(r"D:\"));
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .pending_drive_fallback
                    .is_none(),
                "the memory is not used when the setting is off, so no fallback mark is attached"
            );
        }

        /// When nothing was submitted, the fallback mark is not attached to **the previous job
        /// left in the tab**. Attaching it would make the memory vanish because of the failure of
        /// an unrelated folder and send the user to the root of this drive. Without a job manager
        /// set up, `request_navigation` returns without submitting, so that is used to create
        /// "nothing was submitted".
        #[test]
        fn no_marker_is_attached_to_a_job_this_call_did_not_start() {
            let fs = Arc::new(
                MockFileSystem::new(vec!["C:\\", "C:\\Windows", "D:\\", "D:\\Projects"])
                    .with_drives(vec!["C:\\", "D:\\"]),
            );
            let mut state = create_test_state_with_fs(fs);
            let window = HWND(std::ptr::null_mut());
            NavigationController::set_path(&mut state, 0, physical(r"C:\Windows"))
                .expect("should be able to move to the precondition path");
            state
                .services
                .history_manager
                .record_drive_dir('D', "D:\\Projects".to_string())
                .unwrap();
            state.services.job_manager = None;
            let old = crate::application::job_manager::JobId::from_raw(77);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(old);

            NavigationController::navigate_to_drive(&mut state, window, 0, physical(r"D:\"));

            let tab = state.ui.pane_manager.panes[0].active_tab();
            assert_eq!(
                tab.in_flight_listing,
                Some(old),
                "precondition: nothing was submitted"
            );
            assert!(
                tab.pending_drive_fallback.is_none(),
                "the fallback mark is not attached to the previous job"
            );
        }
    }

    /// Runs one drive cycle the way the app does, minus the thread hop: the key press makes the
    /// request, and it is resolved with the file system's readiness answer (the worker's body)
    /// and handed to the receiving end (#3046).
    fn cycle_drive_through_worker(state: &mut WindowState, window: HWND, forward: bool) {
        NavigationController::cycle_drive(state, window, forward);
        NavigationController::run_pending_drive_cycle(state, window);
    }

    /// Builds a C: / D: / E: state at `C:\` whose D: has no media, with a listing job manager
    /// that reports the requested path.
    fn three_drive_state_at_c() -> (WindowState, std::sync::mpsc::Receiver<VirtualPath>) {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let fs = Arc::new(
            MockFileSystem::new(vec!["C:\\", "C:\\test", "D:\\", "E:\\"])
                .with_drives(vec!["C:\\", "D:\\", "E:\\"])
                .with_unready_drives(vec!["D:\\"]),
        );
        let mut state = create_test_state_with_fs(fs);
        NavigationController::set_path(
            &mut state,
            0,
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        )
        .expect("should be able to move to the precondition path");
        let requested = attach_listing_job_manager(&mut state);
        (state, requested)
    }

    /// Cycling fizzles only when the destination is the same as the current path (#1491).
    ///
    /// Build an environment with one drive, and take a contrast by changing only the current
    /// location with **the same list and the same key**. Without this, even a different
    /// implementation that "does nothing with one drive" would be green, and it could not be
    /// pinned that pressing from `C:\test` returns to the drive root (the same semantics as
    /// re-selecting the current drive in the drive bar, #972).
    #[test]
    fn cycle_drive_only_skips_when_the_target_is_the_current_path() {
        let window = HWND(std::ptr::null_mut());

        for (current, expect_listing) in [("C:\\", false), ("C:\\test", true)] {
            let fs =
                Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\test"]).with_drives(vec!["C:\\"]));
            let mut state = create_test_state_with_fs(fs);
            install_noop_job_manager(&mut state);
            NavigationController::set_path(
                &mut state,
                0,
                VirtualPath::from_physical(PathBuf::from(current)),
            )
            .expect("should be able to move to the precondition path");

            cycle_drive_through_worker(&mut state, window, true);

            assert_eq!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_some(),
                expect_listing,
                "whether a listing job was submitted when cycling from {current} differs from the expectation"
            );
        }
    }

    /// Cycling steps over a drive with no media (#3046).
    ///
    /// Fails when: the worker's resolution does not ask `is_drive_ready` (the empty D: would be
    /// requested instead of E:).
    #[test]
    fn cycle_drive_skips_an_unready_drive() {
        let window = HWND(std::ptr::null_mut());
        let (mut state, requested) = three_drive_state_at_c();

        cycle_drive_through_worker(&mut state, window, true);

        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("a listing to the next ready drive should be submitted");
        assert_eq!(path, VirtualPath::from_physical(PathBuf::from("E:\\")));
    }

    /// The key press itself does not move the pane: the destination is decided on the worker and
    /// arrives as a message (PR#3143 review — the readiness query can block for seconds on a hung
    /// driver, so it must not run on the UI thread).
    ///
    /// Fails when: `cycle_drive` asks readiness and navigates synchronously (a listing would be
    /// submitted before any message), or does not advance the request number.
    #[test]
    fn cycle_drive_defers_the_move_to_the_worker() {
        let window = HWND(std::ptr::null_mut());
        let (mut state, requested) = three_drive_state_at_c();
        let before = state.ui.drive_cycle_seq;

        NavigationController::cycle_drive(&mut state, window, true);

        assert_eq!(state.ui.drive_cycle_seq, before.wrapping_add(1));
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "no listing may be submitted until the worker's answer arrives"
        );
        assert!(
            requested
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "nothing is requested from the job manager on the key press itself"
        );
    }

    /// A result of an earlier press that arrives after a newer press is dropped (#3046).
    ///
    /// Fails when: `finish_cycle_drive` ignores the request number, so a slow answer of the first
    /// press moves the pane after the second press already decided where to go.
    #[test]
    fn finish_cycle_drive_drops_a_superseded_request() {
        let window = HWND(std::ptr::null_mut());
        let (mut state, requested) = three_drive_state_at_c();
        let first = NavigationController::begin_cycle_drive(&mut state, true).unwrap();
        let _second = NavigationController::begin_cycle_drive(&mut state, true).unwrap();

        NavigationController::finish_cycle_drive(&mut state, window, first.seq, "E:\\".to_string());

        assert!(
            requested
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "the superseded answer must not navigate"
        );
    }

    /// A result that arrives after the user moved the pane elsewhere is dropped (#3046).
    ///
    /// Fails when: `finish_cycle_drive` does not compare the pane's location with the request's
    /// origin, so the pane jumps to a drive computed from where it used to be.
    #[test]
    fn finish_cycle_drive_drops_when_the_pane_moved() {
        let window = HWND(std::ptr::null_mut());
        let (mut state, requested) = three_drive_state_at_c();
        let request = NavigationController::begin_cycle_drive(&mut state, true).unwrap();
        NavigationController::set_path(
            &mut state,
            0,
            VirtualPath::from_physical(PathBuf::from("C:\\test")),
        )
        .expect("the user moves during the query");

        NavigationController::finish_cycle_drive(
            &mut state,
            window,
            request.seq,
            "E:\\".to_string(),
        );

        assert!(
            requested
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "an answer for a location the pane has left must not navigate"
        );
    }

    /// A result that arrives after the user switched to another tab of the same pane at the same
    /// location (a duplicated tab) is dropped (PR#3143 review).
    ///
    /// Fails when: `finish_cycle_drive` does not compare the active tab with the one the request
    /// was made from — the pane and the location both match, so the tab the user switched to would
    /// be moved to E:.
    #[test]
    fn finish_cycle_drive_drops_when_another_tab_is_active() {
        let window = HWND(std::ptr::null_mut());
        let (mut state, requested) = three_drive_state_at_c();
        NavigationController::cycle_drive(&mut state, window, true);
        let request = state
            .ui
            .drive_cycle_pending
            .clone()
            .expect("the key press leaves a request in flight");
        let pane = &mut state.ui.pane_manager.panes[0];
        let index = pane.add_tab(VirtualPath::from_physical(PathBuf::from("C:\\")));
        pane.set_active_tab_index(index);
        assert_eq!(
            *state.ui.pane_manager.panes[0].get_current_path(),
            request.origin,
            "precondition: the other tab is at the same location"
        );

        NavigationController::finish_cycle_drive(&mut state, window, request.seq, "E:\\".into());

        assert!(
            requested
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "the answer for the tab the user left must not move the tab now shown"
        );
    }

    /// A move requested while the cycle's answer is in flight wins, even before its listing
    /// completes (PR#3143 review). Until then the pane still reports the old place, so the
    /// location check alone would pass and the late answer would cancel the new listing.
    ///
    /// Fails when: `request_navigation` does not invalidate the pending drive cycle of its pane
    /// (`E:\` would be requested after `C:\test`, cancelling it).
    #[test]
    fn a_new_move_invalidates_the_pending_drive_cycle() {
        let window = HWND(std::ptr::null_mut());
        let (mut state, requested) = three_drive_state_at_c();
        NavigationController::cycle_drive(&mut state, window, true);
        let request = state
            .ui
            .drive_cycle_pending
            .clone()
            .expect("the key press leaves a request in flight");

        NavigationController::navigate_to_path(
            &mut state,
            window,
            0,
            VirtualPath::from_physical(PathBuf::from("C:\\test")),
            None,
        );
        let first = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the new move is submitted");
        assert_eq!(first, VirtualPath::from_physical(PathBuf::from("C:\\test")));
        assert!(state.ui.drive_cycle_pending.is_none());
        assert_eq!(
            *state.ui.pane_manager.panes[0].get_current_path(),
            request.origin,
            "precondition: the listing has not completed, so the pane still reports the origin"
        );

        NavigationController::finish_cycle_drive(
            &mut state,
            window,
            request.seq,
            "E:\\".to_string(),
        );

        assert!(
            requested
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "the late cycle answer must not replace the move the user asked for afterwards"
        );
    }

    #[test]
    fn test_go_up() {
        let fs = Arc::new(MockFileSystem::new(vec![
            "C:\\",
            "C:\\test",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        ]));
        let mut state = create_test_state_with_fs(fs);

        let path = VirtualPath::from_physical(PathBuf::from("C:\\test"));
        NavigationController::set_path(&mut state, 0, path).expect("set_path should succeed");

        let result = NavigationController::go_up(&mut state, 0);
        assert!(result.is_ok(), "go_up should return Ok");
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .get_current_path()
                .address_bar_path(),
            "C:\\"
        );

        // One more go_up leads to the Drives section (drives://, #656)
        let result = NavigationController::go_up(&mut state, 0);
        assert!(result.is_ok(), "Second go_up should return Ok");
        assert_eq!(
            state.ui.pane_manager.panes[0].get_current_path(),
            &VirtualPath::Physical(PathBuf::from("drives://"))
        );
    }

    /// Starting a new navigation (`request_navigation`) must **actually cancel** the old job that
    /// was in progress. It registers a real blocking listing job and observes that its completion
    /// notification arrives as `OperationCancelled` after `request_navigation`.
    #[test]
    fn request_navigation_cancels_old_inflight_job() {
        use crate::application::job_manager::ListDirectoryNotifier;
        use crate::application::navigator::NavigationRequest;
        use crate::domain::FileItem;
        use crate::domain::FileSystem;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        use std::time::Duration;

        // An FS that notifies that it has entered the listing and then stays running until the
        // cancel token is raised.
        struct BlockingUntilCancelFs {
            entered: Mutex<Option<mpsc::Sender<()>>>,
        }
        impl FileSystem for BlockingUntilCancelFs {
            fn list_directory(
                &self,
                _path: &std::path::Path,
                _sink: &mut dyn crate::domain::file_system::ListingSink,
                cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                if let Some(tx) = self.entered.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                // Stay running until canceled (= the token remains registered).
                loop {
                    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        return Err(AppError::OperationCancelled);
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            fn exists(&self, _: &std::path::Path) -> bool {
                true
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                Ok(vec![])
            }
            fn get_item(&self, _: &std::path::Path) -> Result<FileItem, AppError> {
                unimplemented!()
            }
        }

        // A test double that records listing completion notifications (it sends the job_id and
        // the OperationCancelled decision).
        struct CapturingListNotifier {
            tx: Mutex<mpsc::Sender<(JobId, bool)>>,
        }
        impl ListDirectoryNotifier for CapturingListNotifier {
            fn notify_list_complete(&self, completion: ListDirCompletion) {
                let cancelled = matches!(completion.result, Err(AppError::OperationCancelled));
                let _ = self.tx.lock().unwrap().send((completion.job_id, cancelled));
            }
        }

        let mut state = create_test_state();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let list_notifier = Arc::new(CapturingListNotifier {
            tx: Mutex::new(done_tx),
        });
        let jm = JobManager::new_with_ui_delegate(
            notifier,
            Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
            list_notifier,
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
            Arc::new(crate::application::job_manager::NoopShortcutResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopDuplicateNameResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
            state.services.archive_password.clone(),
        );
        state.services.job_manager = Some(jm);

        // Submit the old job with the blocking FS and make it running (token registered).
        let blocking_fs: Arc<dyn FileSystem> = Arc::new(BlockingUntilCancelFs {
            entered: Mutex::new(Some(entered_tx)),
        });
        let old_req = NavigationRequest {
            path: VirtualPath::from_physical(PathBuf::from("C:\\big")),
            fs: blocking_fs,
            kind: NavKind::Replace,
            target_name: None,
            visibility: Default::default(),
            file_opens_parent: false,
        };
        let old_id = state
            .services
            .job_manager
            .as_ref()
            .unwrap()
            .request_list_directory(old_req, 0)
            .expect("old list job should be submitted");
        // Wait until the worker enters the listing and starts polling the cancel token.
        entered_rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("old job should enter list_directory");

        // Put the active tab in the state of waiting for the old job.
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(old_id);
            tab.streaming_listing = Some(old_id);
        }

        // Start the new navigation. The old job gets request_cancel here.
        let new_req = NavigationRequest {
            path: VirtualPath::from_physical(PathBuf::from("C:\\")),
            fs: state.services.file_system.clone(),
            kind: NavKind::Replace,
            target_name: None,
            visibility: Default::default(),
            file_opens_parent: false,
        };
        NavigationController::request_navigation(&mut state, 0, new_req);

        // Observe that the old job's completion notification arrives as OperationCancelled (a
        // real observation of the cancellation).
        let mut saw_old_cancelled = false;
        while let Ok((jid, cancelled)) =
            done_rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        {
            if jid == old_id {
                saw_old_cancelled = cancelled;
                break;
            }
        }
        assert!(
            saw_old_cancelled,
            "starting a new navigation should make the old job OperationCancelled"
        );

        // Also check the replacement of in_flight and the streaming reset.
        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert!(tab.in_flight_listing.is_some());
        assert_ne!(tab.in_flight_listing, Some(old_id));
        assert_eq!(tab.streaming_listing, None);
    }

    /// Sets up a `JobManager` that can submit real jobs (completion notifications are discarded).
    /// The listing runs on another thread and does not return to the UI because of the Noop
    /// notification, so the state `request_navigation` set up can be observed as it is.
    fn install_noop_job_manager(state: &mut WindowState) {
        let jm = JobManager::new_with_ui_delegate(
            Arc::new(CapturingFileOperationNotifier::new()),
            Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
            Arc::new(crate::application::job_manager::NoopListDirectoryNotifier),
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
            Arc::new(crate::application::job_manager::NoopShortcutResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopDuplicateNameResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
            state.services.archive_password.clone(),
        );
        state.services.job_manager = Some(jm);
    }

    fn nav_request(
        state: &WindowState,
        path: &str,
        kind: crate::application::navigator::NavKind,
    ) -> crate::application::navigator::NavigationRequest {
        crate::application::navigator::NavigationRequest {
            path: VirtualPath::from_physical(PathBuf::from(path)),
            fs: state.services.file_system.clone(),
            kind,
            target_name: None,
            visibility: Default::default(),
            file_opens_parent: false,
        }
    }

    /// Only the panes marked as having failed the first synchronous listing are reopened after
    /// the HWND is settled (#1956).
    ///
    /// The observation point is **the requested path** (`attach_listing_job_manager`). If panes
    /// without the mark were also swept in, the listing would be doubled in all panes on every
    /// startup.
    #[test]
    fn retry_failed_initial_listings_reopens_only_the_marked_panes() {
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, push_second_pane,
        };

        let mut state = create_test_state();
        push_second_pane(&mut state);
        let requested = attach_listing_job_manager(&mut state);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .initial_listing_failed = true;

        NavigationController::retry_failed_initial_listings(&mut state);

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "a marked pane is reopened"
        );
        assert!(
            state.ui.pane_manager.panes[1]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "an unmarked pane is left alone (the listing would be doubled on every startup)"
        );
        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the reopening listing should be submitted");
        assert_eq!(path, *state.ui.pane_manager.panes[0].get_current_path());
        assert!(
            requested
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "only one is submitted"
        );
    }

    /// If there is a cursor position (#1405) remembered for that folder before the reopening
    /// (#1956), it is carried into `pending_selection`. The display before reopening stays empty
    /// because of the failed first listing, so the restore hint that `navigate_refresh` itself
    /// takes is always empty (`restore.name` is `None`) — unless it is swapped for the memory
    /// here, the reopened list would start from the first row.
    #[test]
    fn retry_failed_initial_listings_uses_the_remembered_cursor() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let mut state = create_test_state();
        let key = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .to_canonical_url();
        state.services.history_manager.record_cursor(
            key,
            crate::domain::config::SavedCursorPosition {
                name: "remembered.txt".to_string(),
                index: None,
                scroll_offset: None,
            },
        );
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .initial_listing_failed = true;
        let _requested = attach_listing_job_manager(&mut state);

        NavigationController::retry_failed_initial_listings(&mut state);

        let pending = state.ui.pane_manager.panes[0]
            .active_tab()
            .pending_selection
            .as_ref()
            .expect("the restore hint for the reopening should be tied");
        assert_eq!(
            pending.restore.name,
            Some("remembered.txt".to_string()),
            "the display before reopening is empty, so the remembered cursor position should be used"
        );
    }

    /// Reopening is `NavKind::Replace` = it does not push history. The mark is cleared just once
    /// (#1956).
    ///
    /// **It cannot be verified with `can_go_back()`** — history is pushed when the completion
    /// notification settles, not at submission, so even changing to `NavKind::Push` does not move
    /// the history right after submission (that mutation actually slipped through). The
    /// request's `kind` is carried by the worker into `PreparedListing` as is, so **read the real
    /// thing from the completion notification**.
    #[test]
    fn retry_failed_initial_listings_reopens_with_a_refresh_not_a_push() {
        use crate::application::job_manager::ListDirectoryNotifier;
        use std::sync::Mutex;
        use std::sync::mpsc;

        struct KindNotifier {
            tx: Mutex<mpsc::Sender<NavKind>>,
        }
        impl ListDirectoryNotifier for KindNotifier {
            fn notify_list_complete(&self, completion: ListDirCompletion) {
                if let Ok(prepared) = completion.result {
                    let _ = self.tx.lock().unwrap().send(prepared.kind);
                }
            }
        }

        // Unless the FS makes the listing succeed, no `PreparedListing` (= the carrier of kind)
        // arrives.
        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec!["C:\\"])));
        let (tx, rx) = mpsc::channel();
        state.services.job_manager = Some(JobManager::new_with_ui_delegate(
            Arc::new(CapturingFileOperationNotifier::new()),
            Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
            Arc::new(KindNotifier { tx: Mutex::new(tx) }),
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
            Arc::new(crate::application::job_manager::NoopShortcutResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopDuplicateNameResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
            state.services.archive_password.clone(),
        ));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .initial_listing_failed = true;

        NavigationController::retry_failed_initial_listings(&mut state);

        assert!(
            !state.ui.pane_manager.panes[0]
                .active_tab()
                .initial_listing_failed,
            "the mark is once only, at startup"
        );
        let kind = rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the reopening listing should complete");
        assert_eq!(
            kind,
            NavKind::Replace,
            "reopening is a re-listing. With Push, a history on which \"Back\" works would sprout just from starting"
        );
    }

    /// A move into a device folder is noted as a device wait, and a same-place re-listing and a
    /// local move are not (#3330).
    ///
    /// **Fails when**: the move is not noted — a locked phone's two-minute wait shows nothing
    /// (the list keeps the previous rows) — or a refresh is noted too.
    #[test]
    fn request_navigation_notes_a_move_into_a_device() {
        let mut state = create_test_state();
        install_noop_job_manager(&mut state);
        let device = VirtualPath::from_string("wpd://Phone/内部共有ストレージ/DCIM");

        let mut req = nav_request(&state, "C:\\target", NavKind::Push);
        NavigationController::request_navigation(&mut state, 0, req);
        assert!(state.ui.wpd_device_watch.waits.is_empty(), "a local move");

        req = nav_request(&state, "C:\\unused", NavKind::Push);
        req.path = device.clone();
        NavigationController::request_navigation(&mut state, 0, req);
        let job = state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .expect("the listing is submitted");
        let noted: Vec<_> = state
            .ui
            .wpd_device_watch
            .waits
            .iter()
            .map(|w| (w.job, w.device.clone()))
            .collect();
        assert_eq!(noted, vec![(job, "Phone".to_string())]);

        state.ui.wpd_device_watch.waits.clear();
        req = nav_request(&state, "C:\\unused", NavKind::Replace);
        req.path = device;
        NavigationController::request_navigation(&mut state, 0, req);
        assert!(
            state.ui.wpd_device_watch.waits.is_empty(),
            "a same-place re-listing"
        );
    }

    /// A listing that moves to another place (Push) shows "Loading…" (#897).
    #[test]
    fn request_navigation_announces_loading_for_new_location() {
        use crate::presentation::windows::window_state::pane_test_support::attach_mock_list_view_observed;

        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        install_noop_job_manager(&mut state);

        let req = nav_request(&state, "C:\\target", NavKind::Push);
        NavigationController::request_navigation(&mut state, 0, req);

        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::Loading);
    }

    /// A same-path re-listing (Replace = manual refresh, refresh after a file operation,
    /// watcher-originated) does not show "Loading…". Showing it would make the display of an empty
    /// folder blink "Empty -> Loading -> Empty" (the flicker condition of #897).
    #[test]
    fn request_navigation_keeps_placeholder_on_same_path_refresh() {
        use crate::presentation::windows::window_state::pane_test_support::attach_mock_list_view_observed;

        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        install_noop_job_manager(&mut state);
        // Start from the state of displaying an empty folder.
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.set_placeholder(ViewPlaceholder::EmptyFolder);
        }

        let req = nav_request(&state, "C:\\", NavKind::Replace);
        NavigationController::request_navigation(&mut state, 0, req);

        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::EmptyFolder);
    }

    /// Inserts a list with the cursor on row `index` into the active tab (for verifying the
    /// restore hint of #1049).
    fn attach_list_with_cursor(state: &mut WindowState, names: &[&str], index: i32) {
        use crate::domain::FileItem;
        use crate::domain::file_system::FileType;
        use crate::tests::mocks::MockListView;

        let lv = MockListView::new();
        {
            let mut items = lv.model_items.lock().unwrap();
            for name in names {
                items.push(FileItem::new(
                    name.to_string(),
                    PathBuf::from(format!("C:\\{name}")),
                    FileType::File,
                    0,
                    None,
                    0,
                ));
            }
        }
        *lv.item_count.lock().unwrap() = names.len() as i32;
        *lv.selected_index.lock().unwrap() = Some(index);
        // Give it a visible-range window. The mock imitates the scroll position with the first row
        // of this window, so without a window `scroll_offset()` always returns 0, and no
        // difference shows up even if the capture (#1407) is removed.
        lv.set_viewport(0, 3);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
    }

    /// `navigate_refresh` takes the restore hint from **the display before submission** and ties
    /// it to the numbered job (#1049). The name is in the priority order "explicit specification
    /// -> the post-rename name of a rename -> the current cursor row", and the position is always
    /// the current cursor row (a fallback when the name is not found).
    #[test]
    fn navigate_refresh_captures_selection_restore_before_dispatch() {
        struct Case {
            /// The caller's explicit specification.
            target: Option<&'static str>,
            /// The post-rename name queued when the rename was committed.
            after_op: Option<&'static str>,
            expected_name: Option<&'static str>,
            expected_index: Option<i32>,
            why: &'static str,
        }
        let cases = &[
            Case {
                target: None,
                after_op: None,
                expected_name: Some("b.txt"),
                expected_index: Some(2),
                why: "an ordinary refresh follows by the name of the cursor row",
            },
            Case {
                target: None,
                after_op: Some("z.txt"),
                expected_name: Some("z.txt"),
                expected_index: Some(2),
                why: "right after a rename, the post-rename name takes priority (the order changes)",
            },
            Case {
                target: Some("w.txt"),
                after_op: Some("z.txt"),
                expected_name: Some("w.txt"),
                expected_index: Some(2),
                why: "the caller's explicit specification wins (following a rename from a watcher difference #546)",
            },
            Case {
                target: Some(""),
                after_op: None,
                expected_name: None,
                expected_index: None,
                why: "an empty string is the existing convention for \"select the first item\"; nothing is restored",
            },
        ];

        for Case {
            target,
            after_op,
            expected_name,
            expected_index,
            why,
        } in cases
        {
            let mut state = create_test_state();
            install_noop_job_manager(&mut state);
            attach_list_with_cursor(&mut state, &["..", "a.txt", "b.txt"], 2);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .select_after_op = after_op.map(str::to_string);

            NavigationController::navigate_refresh(&mut state, 0, target.map(str::to_string));

            let tab = state.ui.pane_manager.panes[0].active_tab();
            let pending = tab
                .pending_selection
                .as_ref()
                .expect("once the job is submitted, the hint is tied");
            assert_eq!(
                pending.job,
                tab.in_flight_listing.expect("in_flight is set"),
                "the hint is tied to the submitted job (not diverted to the result of another job)"
            );
            assert_eq!(pending.restore.name.as_deref(), *expected_name, "{why}");
            assert_eq!(
                pending.restore.index, *expected_index,
                "the position is the cursor row before submission (re-reading at completion has collapsed it to 0): {why}"
            );
            assert!(
                tab.select_after_op.is_none(),
                "the post-rename name is used up in one go"
            );
        }
    }

    /// When a refresh could not be submitted because a listing was in progress,
    /// `select_after_op` is not consumed. Consuming it would lose the clue for following the
    /// rename in the re-listing after the user's move finishes.
    #[test]
    fn navigate_refresh_keeps_pending_name_when_skipped() {
        let mut state = create_test_state();
        install_noop_job_manager(&mut state);
        attach_list_with_cursor(&mut state, &["..", "a.txt"], 1);
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(crate::application::job_manager::JobId::from_raw(1));
            tab.select_after_op = Some("z.txt".to_string());
        }

        NavigationController::navigate_refresh(&mut state, 0, None);

        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert_eq!(tab.select_after_op.as_deref(), Some("z.txt"));
        assert!(tab.pending_selection.is_none());
    }

    /// Marks and the scroll position are also taken from **the display before submission**
    /// (#1407). Both are lost by the `set_model` at completion, so if they are not taken here they
    /// can never be known again.
    #[test]
    fn navigate_refresh_captures_marks_and_scroll() {
        let mut state = create_test_state();
        install_noop_job_manager(&mut state);
        attach_list_with_cursor(&mut state, &["..", "a.txt", "b.txt", "c.txt"], 2);
        {
            let lv = state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_ref()
                .expect("the inserted view");
            lv.toggle_selection(1); // a.txt
            lv.toggle_selection(3); // c.txt
            // Move the scroll to somewhere other than the top. If it stays 0, "it was captured"
            // and "it returns the default value" become the same value, and it stays green even
            // when the capture is removed.
            lv.set_scroll_offset(2);
        }

        NavigationController::navigate_refresh(&mut state, 0, None);

        let tab = state.ui.pane_manager.panes[0].active_tab();
        let restore = &tab
            .pending_selection
            .as_ref()
            .expect("the hint is tied")
            .restore;
        assert_eq!(
            restore.checked_paths,
            [PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\c.txt")]
                .into_iter()
                .collect::<std::collections::HashSet<_>>(),
            "marks are taken by real path (stable IDs are reassigned, and names are not unique in search results)"
        );
        assert_eq!(
            restore.scroll_offset,
            Some(2),
            "the scroll position is also taken (`set_model` resets it to 0)"
        );
    }

    /// It is normal to have no marks at all, so then it stays empty (the scan is skipped
    /// altogether).
    #[test]
    fn navigate_refresh_captures_no_marks_when_nothing_is_checked() {
        let mut state = create_test_state();
        install_noop_job_manager(&mut state);
        attach_list_with_cursor(&mut state, &["..", "a.txt"], 1);

        NavigationController::navigate_refresh(&mut state, 0, None);

        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert!(
            tab.pending_selection
                .as_ref()
                .expect("the hint is tied")
                .restore
                .checked_paths
                .is_empty()
        );
    }

    /// The first listing of a duplicated tab is submitted with `NavKind::Replace` (#1993).
    ///
    /// A change back to `Push` does harm in the form of the `history.push()` at listing
    /// **completion** truncating the forward side of the history that was just set, so the
    /// `tab_ops` tests, which look only at the state right after submission (whether the forward
    /// destination remains right after duplication), cannot catch this regression. The kind of
    /// the request itself is pinned here.
    #[test]
    fn the_seeded_listing_is_a_replace_so_the_copied_history_survives() {
        let state = create_test_state();
        let tab = state.ui.pane_manager.panes[0].active_tab();

        let req = NavigationController::seeded_listing_request(tab, None);

        assert_eq!(
            req.kind,
            NavKind::Replace,
            "with Push, the forward side vanishes at completion"
        );
    }

    /// The first listing of a new tab is submitted with `NavKind::Settle` (#2013).
    ///
    /// Submitting with `Push` would stack the same place once more on top of the single history
    /// entry that `Tab::new` staged, and "Back" would be enabled right after opening a new tab,
    /// only to return to the same place when pressed.
    #[test]
    fn the_new_tab_listing_settles_so_back_stays_disabled() {
        let mut state = create_test_state();
        let tab = state.ui.pane_manager.panes[0].active_tab_mut();

        let req = NavigationController::settle_listing_request(tab, None).unwrap();

        assert_eq!(
            req.kind,
            NavKind::Settle,
            "with Push, the same place stacks on the staged single entry and \"Back\" gets enabled"
        );
    }

    /// A `--new-window` argument tab (#3153) carries its mark onto the `Settle` of its first
    /// listing, so the worker asks the FS whether it names a file; a background tab without the
    /// mark does not pay that lookup.
    ///
    /// Fails when: `refresh_listing_request` does not copy `Tab::file_opens_parent` (the file is
    /// listed as a folder again), or copies something that is true for every deferred tab.
    #[test]
    fn a_new_window_argument_tab_refreshes_as_a_settle_that_asks_the_kind() {
        let mut state = create_test_state();
        let tab = state.ui.pane_manager.panes[0].active_tab_mut();
        tab.deferred_settle = true;
        tab.file_opens_parent = true;

        let req = NavigationController::refresh_listing_request(tab, None);
        assert_eq!(req.kind, NavKind::Settle);
        assert!(
            req.file_opens_parent,
            "the first listing of a --new-window argument should ask whether it is a file"
        );

        tab.file_opens_parent = false;
        let req = NavigationController::refresh_listing_request(tab, None);
        assert_eq!(req.kind, NavKind::Settle);
        assert!(
            !req.file_opens_parent,
            "an ordinary background tab should not pay the lookup"
        );
    }

    /// The re-listing of a marked tab is Settle, and **merely building the request does not
    /// clear the mark** (#2054, PR#2058 review P2). It is cleared when the listing succeeds
    /// (`handle_list_dir_complete`), and clearing it here would make the re-listing after a
    /// failure of the listing itself (a NAS fault, etc.) a Replace that is not put on the
    /// history.
    #[test]
    fn a_deferred_settle_tab_refreshes_as_settle_until_a_listing_lands() {
        let mut state = create_test_state();
        let tab = state.ui.pane_manager.panes[0].active_tab_mut();
        tab.deferred_settle = true;

        let req = NavigationController::refresh_listing_request(tab, None);

        assert_eq!(
            req.kind,
            NavKind::Settle,
            "the first listing of a background tab should be submitted as Settle"
        );
        assert!(
            tab.deferred_settle,
            "clearing the mark merely by building the request makes the retry after a failed listing a Replace"
        );

        let req = NavigationController::refresh_listing_request(tab, None);
        assert_eq!(
            req.kind,
            NavKind::Settle,
            "Settle any number of times until the listing settles (F5 after a failure becomes a retry of the history registration)"
        );
    }

    /// In a place where a Settle request cannot be built (here, the internal representation of
    /// the Recycle Bin, #1672; `prepare_set_path` gives `Err`), it falls to the safe side with
    /// Replace and **keeps the mark** (#2054). If it were cleared, even the re-listing after the
    /// cause is cleared would never become Settle, and that place would end up never put on the
    /// address history.
    #[test]
    fn a_deferred_settle_tab_keeps_the_mark_when_settle_cannot_be_prepared() {
        let mut state = create_test_state();
        let pane = &mut state.ui.pane_manager.panes[0];
        let index = pane.add_tab(VirtualPath::from_physical(PathBuf::from(
            "C:\\$Recycle.Bin\\S-1-5-21-1",
        )));
        let tab = &mut pane.tabs[index];
        tab.deferred_settle = true;

        let req = NavigationController::refresh_listing_request(tab, None);

        assert_eq!(
            req.kind,
            NavKind::Replace,
            "when Settle cannot be built, fall to the safe side with the conventional re-listing"
        );
        assert!(
            tab.deferred_settle,
            "clearing the mark means the re-listing after the cause is cleared does not become Settle either"
        );
    }

    #[test]
    fn an_ordinary_tab_refreshes_as_replace() {
        let mut state = create_test_state();
        let tab = state.ui.pane_manager.panes[0].active_tab_mut();

        let req = NavigationController::refresh_listing_request(tab, None);

        assert_eq!(
            req.kind,
            NavKind::Replace,
            "making the switch of an existing tab or F5 a Settle would put it on the address history and replace the history"
        );
    }

    /// The following of the continuous path sync (#1432): `follow_nav_sync`, called by the merge
    /// point of completion (`handle_list_dir_complete`), and the re-taking of the reference point
    /// by inter-pane commands.
    mod nav_sync_follow {
        use super::*;
        use crate::application::nav_sync::NavSyncBase;
        use crate::application::navigator::PreparedListing;
        use crate::presentation::windows::window_state::DirectoryListingController;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, push_second_pane,
        };
        use crate::presentation::windows::window_state::tab::{NavSyncJob, NavSyncJobOrigin};

        fn p(s: &str) -> VirtualPath {
            VirtualPath::from_physical(PathBuf::from(s))
        }

        fn hwnd() -> HWND {
            HWND(std::ptr::null_mut())
        }

        /// A state with two panes, left `left` / right `right`, with the sync turned on based on
        /// those two places. The receiver of listing jobs is set up **after the preparation** (so
        /// the preparation's listings are not mixed in).
        fn synced_state(
            left: &str,
            right: &str,
        ) -> (WindowState, std::sync::mpsc::Receiver<VirtualPath>) {
            let fs = Arc::new(MockFileSystem::new(vec![
                "C:\\", "C:\\a", "C:\\a\\x", "C:\\b", "C:\\b\\x",
            ]));
            let mut state = create_test_state_with_fs(fs);
            push_second_pane(&mut state);
            NavigationController::set_path(&mut state, 0, p(left)).expect("left should move");
            NavigationController::set_path(&mut state, 1, p(right)).expect("right should move");
            state.ui.nav_sync = Some(NavSyncBase::new(p(left), p(right)));
            let rx = attach_listing_job_manager(&mut state);
            (state, rx)
        }

        fn job(raw: u64) -> JobId {
            JobId::from_raw(raw)
        }

        fn mark_of(state: &WindowState, pane: usize) -> Option<NavSyncJob> {
            state.ui.pane_manager.panes[pane].active_tab().nav_sync_job
        }

        /// That the listing job of `pane`'s active tab carries the `origin` mark.
        fn assert_marked(state: &WindowState, pane: usize, origin: NavSyncJobOrigin) -> JobId {
            let tab = state.ui.pane_manager.panes[pane].active_tab();
            let job = tab
                .in_flight_listing
                .expect("a listing job should be loaded");
            assert_eq!(
                tab.nav_sync_job,
                Some(NavSyncJob { job, origin }),
                "the submitted job should carry the not-an-origin mark"
            );
            job
        }

        fn base_pair(state: &WindowState) -> (VirtualPath, VirtualPath) {
            let base = state.ui.nav_sync.as_ref().expect("the sync stays on");
            (base.left.clone(), base.right.clone())
        }

        /// By as much as the left entered from its base, the right also enters from its own base
        /// with the same name (relative replay). The followed job gets the mark — without it,
        /// that completion would chase the left and go back and forth.
        #[test]
        fn the_other_pane_follows_the_relative_move_and_the_job_is_marked() {
            let (mut state, rx) = synced_state("C:\\a", "C:\\b");
            NavigationController::set_path(&mut state, 0, p("C:\\a\\x")).unwrap();

            NavigationController::follow_nav_sync(
                &mut state,
                hwnd(),
                0,
                0,
                job(9001),
                NavKind::Push,
            );

            let requested = rx
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("a listing request to the right pane should be submitted");
            assert_eq!(
                requested,
                p("C:\\b\\x"),
                "the relative move from the base should be mirrored"
            );
            assert_marked(&state, 1, NavSyncJobOrigin::Follow);
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_none(),
                "the side that moved should not be moved by following"
            );
        }

        /// Following happens from the merge point of listing completion (the success side of
        /// `handle_list_dir_complete`). The test above calls `follow_nav_sync` directly, so the
        /// wiring from the merge point is checked here.
        #[test]
        fn a_successful_listing_completion_makes_the_other_pane_follow() {
            let (mut state, rx) = synced_state("C:\\a", "C:\\b");
            let fs = state.services.file_system.clone();
            let mine = job(42);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(mine);

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                hwnd(),
                ListDirCompletion {
                    job_id: mine,
                    pane_index: 0,
                    path: p("C:\\a\\x"),
                    result: Ok(PreparedListing {
                        path: p("C:\\a\\x"),
                        fs,
                        items: vec![],
                        kind: NavKind::Push,
                        target_name: None,
                        target_path: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            let requested = rx
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("a listing request to the right pane should be submitted");
            assert_eq!(requested, p("C:\\b\\x"));
            assert_marked(&state, 1, NavSyncJobOrigin::Follow);
        }

        /// If we go in and come right back, the opposite side's following has not settled yet (its
        /// current location is still the original), so it looks the same as the destination. In
        /// that case the following that is on its way is canceled — if left, it would settle later
        /// and the correspondence would shift, and because of the mark that completion does not
        /// follow again either (PR#2619 review P2).
        #[test]
        fn returning_before_the_follow_lands_cancels_the_pending_follow() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
            NavigationController::set_path(&mut state, 0, p("C:\\a\\x")).unwrap();
            NavigationController::follow_nav_sync(&mut state, hwnd(), 0, 0, job(1), NavKind::Push);
            assert_marked(&state, 1, NavSyncJobOrigin::Follow);

            NavigationController::set_path(&mut state, 0, p("C:\\a")).unwrap();
            NavigationController::follow_nav_sync(&mut state, hwnd(), 0, 0, job(2), NavKind::Back);

            let tab = state.ui.pane_manager.panes[1].active_tab();
            assert_eq!(
                tab.in_flight_listing, None,
                "the following that is on its way should be canceled"
            );
            assert_eq!(tab.nav_sync_job, None);
            assert_eq!(
                state.ui.pane_manager.panes[1].get_current_path(),
                &p("C:\\b")
            );
        }

        /// Only a listing that carries the follow mark is canceled. A move the user made on the
        /// opposite side is not stopped.
        #[test]
        fn an_already_there_follow_leaves_the_users_own_listing_alone() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
            state.ui.pane_manager.panes[1]
                .active_tab_mut()
                .in_flight_listing = Some(job(55));

            NavigationController::follow_nav_sync(&mut state, hwnd(), 0, 0, job(2), NavKind::Push);

            assert_eq!(
                state.ui.pane_manager.panes[1]
                    .active_tab()
                    .in_flight_listing,
                Some(job(55)),
                "a listing without the mark must not be canceled"
            );
        }

        /// The completion of the followed side is not made an origin (the mark is consumed).
        /// Making it an origin would let a late-arriving completion pull the original pane back
        /// when moves are stacked quickly.
        #[test]
        fn the_completion_of_a_follow_job_does_not_bounce_back() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
            NavigationController::set_path(&mut state, 1, p("C:\\b\\x")).unwrap();
            state.ui.pane_manager.panes[1].active_tab_mut().nav_sync_job = Some(NavSyncJob {
                job: job(7),
                origin: NavSyncJobOrigin::Follow,
            });

            NavigationController::follow_nav_sync(&mut state, hwnd(), 1, 0, job(7), NavKind::Push);

            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_none(),
                "the completion of a follow job must not move the left"
            );
            assert_eq!(
                mark_of(&state, 1),
                None,
                "the mark should be consumed by the completion"
            );
        }

        /// Even if following fails with "there is no corresponding folder on the opposite side",
        /// the sync is kept and the mark is consumed (the failure side of
        /// `handle_list_dir_complete`; the notice is a toast, not an error).
        #[test]
        fn a_follow_that_finds_no_folder_keeps_sync_on() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
            let follow = job(11);
            {
                let tab = state.ui.pane_manager.panes[1].active_tab_mut();
                tab.in_flight_listing = Some(follow);
                tab.nav_sync_job = Some(NavSyncJob {
                    job: follow,
                    origin: NavSyncJobOrigin::Follow,
                });
            }

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                hwnd(),
                ListDirCompletion {
                    job_id: follow,
                    pane_index: 1,
                    path: p("C:\\b\\missing"),
                    result: Err(AppError::PathNotFound("C:\\b\\missing".to_string())),
                },
            );

            assert_eq!(
                mark_of(&state, 1),
                None,
                "the mark should be consumed even on failure"
            );
            assert_eq!(
                base_pair(&state),
                (p("C:\\a"), p("C:\\b")),
                "the sync and the reference point should be kept even if following is impossible"
            );
            assert_eq!(
                state.ui.pane_manager.panes[1].get_current_path(),
                &p("C:\\b"),
                "the opposite side should stay at its original place"
            );
        }

        /// Tab switching / re-listing (Replace) and the first listing of a new tab (Settle) are
        /// not made origins.
        #[test]
        fn replace_and_settle_do_not_follow() {
            for kind in [NavKind::Replace, NavKind::Settle] {
                let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
                NavigationController::set_path(&mut state, 0, p("C:\\a\\x")).unwrap();

                NavigationController::follow_nav_sync(&mut state, hwnd(), 0, 0, job(1), kind);

                assert!(
                    state.ui.pane_manager.panes[1]
                        .active_tab()
                        .in_flight_listing
                        .is_none(),
                    "{kind:?} must not move the right"
                );
            }
        }

        /// It does not follow while off.
        #[test]
        fn nothing_follows_while_off() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
            state.ui.nav_sync = None;
            NavigationController::set_path(&mut state, 0, p("C:\\a\\x")).unwrap();

            NavigationController::follow_nav_sync(&mut state, hwnd(), 0, 0, job(1), NavKind::Push);

            assert!(
                state.ui.pane_manager.panes[1]
                    .active_tab()
                    .in_flight_listing
                    .is_none()
            );
        }

        /// If the opposite side is locked (#1395), it is not moved and no diverted new tab is
        /// opened either — opening one would add a tab to the opposite pane on every move. The
        /// notice is shown only once.
        #[test]
        fn a_locked_other_tab_is_left_alone_without_opening_a_tab() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
            state.ui.pane_manager.panes[1].active_tab_mut().attrs.locked = true;
            NavigationController::set_path(&mut state, 0, p("C:\\a\\x")).unwrap();

            NavigationController::follow_nav_sync(&mut state, hwnd(), 0, 0, job(1), NavKind::Push);

            let pane = &state.ui.pane_manager.panes[1];
            assert_eq!(pane.tabs.len(), 1, "a diverted tab must not be opened");
            assert!(pane.active_tab().in_flight_listing.is_none());
            assert_eq!(pane.get_current_path(), &p("C:\\b"));
            assert!(
                state.ui.nav_sync.as_ref().unwrap().blocked_notified,
                "the notified flag should be set (so the next move does not notify again)"
            );
        }

        /// When the corresponding place cannot be decided, it is not moved, and the notice is
        /// shown only once until we return to a place where following is possible (here, we
        /// cannot go up from the right base `C:\`).
        #[test]
        fn an_unreachable_target_is_reported_once_until_it_recovers() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\");
            NavigationController::set_path(&mut state, 0, p("C:\\")).unwrap();

            NavigationController::follow_nav_sync(&mut state, hwnd(), 0, 0, job(1), NavKind::Push);

            assert!(
                state.ui.pane_manager.panes[1]
                    .active_tab()
                    .in_flight_listing
                    .is_none()
            );
            let base = state
                .ui
                .nav_sync
                .as_ref()
                .expect("the sync should be kept even if following is impossible");
            assert!(
                base.blocked_notified,
                "the notified flag should be set (so the next move does not notify again)"
            );

            // Returning to a place with a correspondence clears the flag (it notifies again the
            // next time it breaks).
            NavigationController::set_path(&mut state, 0, p("C:\\a\\x")).unwrap();
            NavigationController::follow_nav_sync(&mut state, hwnd(), 0, 0, job(2), NavKind::Push);
            assert!(!state.ui.nav_sync.as_ref().unwrap().blocked_notified);
        }

        /// `O` (align the opposite pane to this pane) does not change the base at the time it is
        /// commanded, and sets the mark. When it completes, the actual locations of both panes
        /// (here the same place = absolute sync) become the new base.
        #[test]
        fn sync_pane_path_rebases_to_the_same_location_on_completion() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");

            NavigationController::sync_pane_path(&mut state, hwnd(), true);

            assert_eq!(
                base_pair(&state),
                (p("C:\\a"), p("C:\\b")),
                "not re-taken at the time it is commanded (on failure it would never be reached)"
            );
            let sent = assert_marked(&state, 1, NavSyncJobOrigin::PaneCommand);

            // Completed (the right arrived at C:\a).
            NavigationController::set_path(&mut state, 1, p("C:\\a")).unwrap();
            state.ui.pane_manager.panes[1]
                .active_tab_mut()
                .in_flight_listing = None;
            NavigationController::follow_nav_sync(&mut state, hwnd(), 1, 0, sent, NavKind::Push);

            assert!(state.ui.nav_sync.as_ref().unwrap().is_absolute());
            assert_eq!(base_pair(&state), (p("C:\\a"), p("C:\\a")));
            assert_eq!(mark_of(&state, 1), None);
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_none(),
                "the completion of an inter-pane command must not be made an origin of following"
            );
        }

        /// If it is already the same place, nothing moves, so the base is re-taken on the spot
        /// (the operation of going back from relative to absolute).
        #[test]
        fn sync_pane_path_at_the_same_location_rebases_immediately() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
            NavigationController::set_path(&mut state, 1, p("C:\\a")).unwrap();

            NavigationController::sync_pane_path(&mut state, hwnd(), true);

            assert_eq!(base_pair(&state), (p("C:\\a"), p("C:\\a")));
        }

        /// If the navigation of an inter-pane command fails, the place that was never reached is
        /// not made the base, and the base is re-taken from the actual locations of both panes.
        #[test]
        fn a_failed_pane_command_rebases_to_where_the_panes_actually_are() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");

            NavigationController::open_path_in_other_pane(&mut state, hwnd(), p("C:\\nowhere"));
            let sent = assert_marked(&state, 1, NavSyncJobOrigin::PaneCommand);
            // Move the base after the preparation, so that it can be distinguished that a re-take
            // happened.
            state.ui.nav_sync = Some(NavSyncBase::new(p("C:\\b"), p("C:\\b\\x")));

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                hwnd(),
                ListDirCompletion {
                    job_id: sent,
                    pane_index: 1,
                    path: p("C:\\nowhere"),
                    result: Err(AppError::PathNotFound("C:\\nowhere".to_string())),
                },
            );

            assert_eq!(
                base_pair(&state),
                (p("C:\\a"), p("C:\\b")),
                "on failure the actual locations of both panes should be the base"
            );
            assert_eq!(mark_of(&state, 1), None);
        }

        /// A swap sets the mark on both navigations and makes the actual locations the base on
        /// each completion.
        #[test]
        fn swap_marks_both_jobs_and_rebases_to_the_swapped_pair() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");

            NavigationController::swap_pane_paths(&mut state, hwnd());

            let left_job = assert_marked(&state, 0, NavSyncJobOrigin::PaneCommand);
            let right_job = assert_marked(&state, 1, NavSyncJobOrigin::PaneCommand);
            NavigationController::set_path(&mut state, 0, p("C:\\b")).unwrap();
            NavigationController::set_path(&mut state, 1, p("C:\\a")).unwrap();
            NavigationController::follow_nav_sync(
                &mut state,
                hwnd(),
                0,
                0,
                left_job,
                NavKind::Push,
            );
            NavigationController::follow_nav_sync(
                &mut state,
                hwnd(),
                1,
                0,
                right_job,
                NavKind::Push,
            );

            assert_eq!(base_pair(&state), (p("C:\\b"), p("C:\\a")));
        }

        /// Toggle: with two panes, both panes at that moment are recorded as the base. With a
        /// single pane it is not turned on, but it can be turned off (even if a route that
        /// collapses to a single pane forgot to turn it off, the user can turn it off themselves).
        #[test]
        fn toggling_captures_the_base_and_can_always_turn_off() {
            let (mut state, _rx) = synced_state("C:\\a", "C:\\b");
            state.ui.nav_sync = None;

            NavigationController::toggle_nav_sync(&mut state, hwnd());
            assert_eq!(base_pair(&state), (p("C:\\a"), p("C:\\b")));

            state.ui.pane_manager.panes.truncate(1);
            NavigationController::toggle_nav_sync(&mut state, hwnd());
            assert!(
                state.ui.nav_sync.is_none(),
                "it should be possible to turn it off even with a single pane"
            );

            NavigationController::toggle_nav_sync(&mut state, hwnd());
            assert!(
                state.ui.nav_sync.is_none(),
                "it is not turned on with a single pane"
            );
        }
    }

    /// "Open in the other pane" (#1714; the merge point shared with #1496).
    mod open_path_in_other_pane {
        use super::*;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, push_second_pane,
        };

        /// Builds a two-pane state with the active pane `C:\test` / the opposite pane `C:\`.
        ///
        /// Returns the receiver of listing jobs. It is set up **after arranging the panes** so
        /// that the listing thrown by the preparatory `set_path` is not mixed into what is being
        /// verified.
        fn dual_pane_state() -> (WindowState, std::sync::mpsc::Receiver<VirtualPath>) {
            let fs = Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\test", "C:\\target"]));
            let mut state = create_test_state_with_fs(fs);
            push_second_pane(&mut state);
            NavigationController::set_path(
                &mut state,
                0,
                VirtualPath::from_physical(PathBuf::from("C:\\test")),
            )
            .expect("should be able to move the active pane to another path");
            let rx = attach_listing_job_manager(&mut state);
            (state, rx)
        }

        /// **Only the opposite pane** moves to the given path. The active pane does not move (the
        /// same convention as #869 / #1393). If this were reversed, the display of the side whose
        /// breadcrumb was right-clicked would jump.
        #[test]
        fn the_other_pane_navigates_to_the_given_path() {
            let (mut state, rx) = dual_pane_state();
            let target = VirtualPath::from_physical(PathBuf::from("C:\\target"));

            NavigationController::open_path_in_other_pane(
                &mut state,
                HWND(std::ptr::null_mut()),
                target.clone(),
            );

            let requested = rx
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("a listing request to the opposite pane should be submitted");
            assert_eq!(requested, target, "it should navigate to the given path");
            assert!(
                state.ui.pane_manager.panes[1]
                    .active_tab()
                    .in_flight_listing
                    .is_some(),
                "a listing job should be loaded on the opposite pane's active tab"
            );
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_none(),
                "the active pane should not move"
            );
            assert_eq!(
                state.ui.pane_manager.active_pane_index(),
                0,
                "the active pane should not switch"
            );
        }

        /// **In single-pane display, it creates a pane and then opens** (#1496). The first
        /// version of #1714 stopped here with a warning toast, but a user who arrived from a
        /// right-click could not proceed other than by "pressing `2` first", which is a dead end.
        /// Only the container is missing, and the caller passes the target.
        ///
        /// **The active pane does not move** — if this breaks, an item pressed meaning "the other
        /// one" would make the display at hand jump.
        #[test]
        fn a_single_pane_gets_a_second_pane_and_opens_there() {
            let fs = Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\target"]));
            let mut state = create_test_state_with_fs(fs);
            assert_eq!(
                state.ui.pane_manager.panes.len(),
                1,
                "precondition is a single pane"
            );
            let rx = attach_listing_job_manager(&mut state);
            let target = VirtualPath::from_physical(PathBuf::from("C:\\target"));

            NavigationController::open_path_in_other_pane(
                &mut state,
                HWND(std::ptr::null_mut()),
                target.clone(),
            );

            assert_eq!(
                state.ui.pane_manager.panes.len(),
                2,
                "it should be created if there is nowhere to open it"
            );
            assert_eq!(
                state.ui.pane_manager.active_pane_index(),
                0,
                "the active pane should not switch"
            );
            assert!(
                state.ui.pane_manager.panes[1]
                    .active_tab()
                    .in_flight_listing
                    .is_some(),
                "the created pane should start listing"
            );
            // **The place of the active pane does not change.** What is checked is the path, not
            // `in_flight_listing` — switching to two panes itself (`set_dual_mode`) re-lists all
            // panes (the same as pressing `1` / `2`), so the presence of a job cannot distinguish
            // "the place jumped".
            assert_eq!(
                state.ui.pane_manager.panes[0].get_current_path(),
                &VirtualPath::from_physical(PathBuf::from("C:\\")),
                "the place of the active pane should not move"
            );

            // The side that creates the container (`set_dual_mode`) also throws a first listing,
            // so two or more flow into the receiver. The order depends on the asynchrony of
            // completion notifications, so check by **the given path being included**.
            let mut requested = Vec::new();
            while let Ok(path) = rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT) {
                let done = path == target;
                requested.push(path);
                if done {
                    break;
                }
            }
            assert!(
                requested.contains(&target),
                "the created pane should open the given path (what was requested is {requested:?})"
            );
        }

        /// If the opposite pane already has that place open, nothing is done (the history is not
        /// extended on its own).
        #[test]
        fn nothing_happens_when_the_other_pane_is_already_there() {
            let (mut state, rx) = dual_pane_state();
            let already = state.ui.pane_manager.panes[1].get_current_path().clone();

            NavigationController::open_path_in_other_pane(
                &mut state,
                HWND(std::ptr::null_mut()),
                already,
            );

            assert!(
                state.ui.pane_manager.panes[1]
                    .active_tab()
                    .in_flight_listing
                    .is_none(),
                "a re-navigation to the same place should not be submitted"
            );
            assert!(
                rx.try_recv().is_err(),
                "no listing request should be issued"
            );
        }

        /// "The other one" is the opposite side of the active pane. When the active one is the
        /// right (index 1), it opens on the left (index 0). Hard-coding the index would make the
        /// pane itself move when pressed from the right pane.
        #[test]
        fn the_other_pane_is_relative_to_the_active_pane() {
            let (mut state, rx) = dual_pane_state();
            state.ui.pane_manager.set_active_pane_index(1);
            let target = VirtualPath::from_physical(PathBuf::from("C:\\target"));

            NavigationController::open_path_in_other_pane(
                &mut state,
                HWND(std::ptr::null_mut()),
                target.clone(),
            );

            let requested = rx
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("a listing request to the left pane should be submitted");
            assert_eq!(requested, target);
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_some(),
                "if the active one is the right, the left pane should move"
            );
            assert!(
                state.ui.pane_manager.panes[1]
                    .active_tab()
                    .in_flight_listing
                    .is_none(),
                "the active pane itself should not move"
            );
        }
    }

    /// Diversion of a locked tab's navigation (#1395 M3).
    mod locked_tab_diversion {
        use super::*;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, push_second_pane,
        };

        fn target() -> VirtualPath {
            VirtualPath::from_physical(PathBuf::from("D:\\target"))
        }

        /// Every branch of `divert_plan` (#1395). The history position of Forward / Jump, and the
        /// out-of-bounds case and the pass-through of Replace / Settle, are checked in a table.
        /// Push and Back are also covered by the integration tests below.
        #[test]
        fn divert_plan_covers_every_nav_kind() {
            use crate::application::navigator::NavigationRequest;

            let p = |s: &str| VirtualPath::from_physical(PathBuf::from(s));
            let history = vec![p("C:\\a"), p("C:\\b"), p("C:\\c")];
            let req = |kind: NavKind, path: &str| NavigationRequest {
                path: p(path),
                fs: Arc::new(MockFileSystem::new(vec![])),
                kind,
                target_name: None,
                visibility: Default::default(),
                file_opens_parent: false,
            };
            // (kind, destination, current position, expected: None = pass-through /
            // Some(None) = diversion without history / Some(Some(i)) = diversion at history
            // position i)
            let cases: [(NavKind, &str, usize, Option<Option<usize>>); 8] = [
                (NavKind::Push, "C:\\x", 1, Some(None)),
                (NavKind::Back, "C:\\a", 1, Some(Some(0))),
                (NavKind::Back, "C:\\a", 0, None),
                (NavKind::Forward, "C:\\c", 1, Some(Some(2))),
                (NavKind::Forward, "C:\\c", 2, None),
                (NavKind::Jump(2), "C:\\c", 0, Some(Some(2))),
                (NavKind::Replace, "C:\\b", 1, None),
                (NavKind::Settle, "C:\\b", 1, None),
            ];
            for (kind, path, current, expected) in cases {
                let label = format!("{kind:?} @ {current}");
                let got = match NavigationController::divert_plan(
                    req(kind, path),
                    &history,
                    current,
                    7,
                ) {
                    PreparedDispatch::Normal(_) => None,
                    PreparedDispatch::Diverted { path: to, seed, .. } => {
                        assert_eq!(to, p(path), "{label}: destination");
                        Some(seed.map(|s| {
                            assert!(
                                matches!(s.origin, SeedOrigin::Divert { source_index: 7 }),
                                "{label}: insert next to the source tab"
                            );
                            assert_eq!(s.history, history, "{label}: carry the history over as is");
                            s.history_index
                        }))
                    }
                };
                assert_eq!(got, expected, "{label}");
            }
        }

        /// The diverted destination is built **relative to the locked tab**. A root-relative input
        /// (`\Windows`) is completed with that tab's drive, and the raw input is not passed to the
        /// new tab.
        #[test]
        fn diverted_root_relative_input_resolves_against_the_locked_tab() {
            let mut state = create_test_state();
            {
                let tab = state.ui.pane_manager.panes[0].active_tab_mut();
                tab.navigator
                    .relocate_without_listing(VirtualPath::from_physical(PathBuf::from(
                        "D:\\data",
                    )));
                tab.attrs.locked = true;
            }

            NavigationController::navigate_to_path(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                VirtualPath::from_physical(PathBuf::from("\\Windows")),
                None,
            );

            assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 2);
            assert_eq!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .navigator
                    .get_current_path(),
                &VirtualPath::from_physical(PathBuf::from("D:\\Windows")),
                "root-relative is completed with the locked tab's drive"
            );
        }

        /// A Push to a locked tab (opening a folder, etc.) does not move that tab and opens in a
        /// new tab.
        #[test]
        fn push_on_locked_tab_diverts_to_new_tab() {
            let mut state = create_test_state();
            state.ui.pane_manager.panes[0].active_tab_mut().attrs.locked = true;
            let locked_path = state.ui.pane_manager.panes[0].get_current_path().clone();
            let (locked_history_before, locked_index_before) = {
                let nav = &state.ui.pane_manager.panes[0].active_tab().navigator;
                let (h, i) = nav.get_history();
                (h.to_vec(), i)
            };

            NavigationController::navigate_to_path(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                target(),
                None,
            );

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                2,
                "the destination should be added as a new tab"
            );
            assert_eq!(
                state.ui.pane_manager.panes[0].active_tab_index(),
                1,
                "the added new tab should become active"
            );
            assert_eq!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .navigator
                    .get_current_path(),
                &target(),
                "the new tab should point at the destination"
            );
            assert!(
                !state.ui.pane_manager.panes[0].active_tab().attrs.locked,
                "the new tab should not be locked"
            );

            let locked_tab = &state.ui.pane_manager.panes[0].tabs[0];
            assert!(
                locked_tab.attrs.locked,
                "the original locked tab stays locked"
            );
            assert_eq!(
                locked_tab.navigator.get_current_path(),
                &locked_path,
                "the locked tab's current location does not move"
            );
            let (locked_history_after, locked_index_after) = locked_tab.navigator.get_history();
            assert_eq!(locked_history_after, locked_history_before.as_slice());
            assert_eq!(
                locked_index_after, locked_index_before,
                "the locked tab's history does not move either"
            );
        }

        /// "Back" on a locked tab carries the history over to a new tab and opens there, and does
        /// not move the original tab's history position.
        #[test]
        fn back_on_locked_tab_diverts_with_history() {
            let mut state = create_test_state();
            {
                let tab = state.ui.pane_manager.panes[0].active_tab_mut();
                tab.navigator
                    .relocate_without_listing(VirtualPath::from_physical(PathBuf::from("C:\\a")));
                tab.navigator
                    .relocate_without_listing(VirtualPath::from_physical(PathBuf::from("C:\\b")));
                tab.attrs.locked = true;
            }
            let (history_before, index_before) = {
                let nav = &state.ui.pane_manager.panes[0].active_tab().navigator;
                let (h, i) = nav.get_history();
                (h.to_vec(), i)
            };
            assert!(index_before >= 1, "a history that can go back is needed");

            NavigationController::navigate_go_back(&mut state, HWND(std::ptr::null_mut()), 0);

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                2,
                "the back destination should be added as a new tab"
            );
            let new_tab = &state.ui.pane_manager.panes[0].tabs[1];
            let (new_history, new_index) = new_tab.navigator.get_history();
            assert_eq!(
                new_history,
                history_before.as_slice(),
                "the new tab holds the original history as is"
            );
            assert_eq!(
                new_index,
                index_before - 1,
                "the new tab's current position is the back destination"
            );
            assert_eq!(
                new_tab.navigator.get_current_path(),
                &history_before[index_before - 1]
            );

            let locked_tab = &state.ui.pane_manager.panes[0].tabs[0];
            let (locked_history_after, locked_index_after) = locked_tab.navigator.get_history();
            assert_eq!(locked_history_after, history_before.as_slice());
            assert_eq!(
                locked_index_after, index_before,
                "the locked tab's history index is unchanged"
            );
        }

        /// Even for a diverted "Back" (the `SelectionRestore::default()` that `divert_plan`
        /// pushes), if there is a cursor position (#1405) remembered for the destination folder,
        /// it is used instead. A hole found in self-review — an empty hint with no memory is
        /// always pushed as `Some`, so unless it is swapped for the memory unconditionally, the
        /// memory would never take effect.
        #[test]
        fn back_on_locked_tab_uses_remembered_cursor_when_no_selection_to_carry() {
            let mut state = create_test_state();
            {
                let tab = state.ui.pane_manager.panes[0].active_tab_mut();
                tab.navigator
                    .relocate_without_listing(VirtualPath::from_physical(PathBuf::from("C:\\a")));
                tab.navigator
                    .relocate_without_listing(VirtualPath::from_physical(PathBuf::from("C:\\b")));
                tab.attrs.locked = true;
            }
            let key = VirtualPath::from_physical(PathBuf::from("C:\\a")).to_canonical_url();
            state.services.history_manager.record_cursor(
                key,
                crate::domain::config::SavedCursorPosition {
                    name: "remembered.txt".to_string(),
                    index: None,
                    scroll_offset: None,
                },
            );
            let _rx = attach_listing_job_manager(&mut state);

            NavigationController::navigate_go_back(&mut state, HWND(std::ptr::null_mut()), 0);

            let new_tab = &state.ui.pane_manager.panes[0].tabs[1];
            let restore = new_tab
                .pending_selection
                .as_ref()
                .expect("there should be a restore hint tied to the job that was submitted")
                .restore
                .clone();
            assert_eq!(
                restore.name.as_deref(),
                Some("remembered.txt"),
                "no selection could be taken from the duplication / diversion source, so the remembered cursor position should be used"
            );
        }

        /// A same-path re-listing (refresh) is done in that tab as before without looking at the
        /// lock — it is not diverted.
        #[test]
        fn refresh_on_locked_tab_is_not_diverted() {
            let mut state = create_test_state();
            state.ui.pane_manager.panes[0].active_tab_mut().attrs.locked = true;

            NavigationController::navigate_refresh(&mut state, 0, None);

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                1,
                "refresh does not add a tab"
            );
        }

        /// `navigate_to_path_as_fallback`, dedicated to system-originated set-asides, submits the
        /// request to that tab itself even for a locked tab (it is not diverted).
        #[test]
        fn fallback_navigation_bypasses_lock() {
            let mut state = create_test_state();
            state.ui.pane_manager.panes[0].active_tab_mut().attrs.locked = true;
            let _rx = attach_listing_job_manager(&mut state);

            NavigationController::navigate_to_path_as_fallback(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                target(),
                None,
            );

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                1,
                "a system-originated set-aside does not create a new tab"
            );
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_some(),
                "the listing should be submitted to that tab itself"
            );
        }

        /// Even when a navigation to a locked tab of an inactive pane is diverted, the active pane
        /// is not moved.
        #[test]
        fn divert_into_inactive_pane_keeps_active_pane() {
            let mut state = create_test_state();
            push_second_pane(&mut state);
            state.ui.pane_manager.set_active_pane_index(0);
            state.ui.pane_manager.panes[1].active_tab_mut().attrs.locked = true;

            NavigationController::navigate_to_path(
                &mut state,
                HWND(std::ptr::null_mut()),
                1,
                target(),
                None,
            );

            assert_eq!(
                state.ui.pane_manager.panes[1].tabs.len(),
                2,
                "a tab is added to the target pane"
            );
            assert_eq!(
                state.ui.pane_manager.active_pane_index(),
                0,
                "the active pane is not moved"
            );
        }

        /// Even for a locked tab, if the destination is the place we are already in, no new tab
        /// is created (it would only add a tab of the same place).
        #[test]
        fn navigating_to_current_path_on_locked_tab_is_not_diverted() {
            let mut state = create_test_state();
            state.ui.pane_manager.panes[0].active_tab_mut().attrs.locked = true;
            let here = state.ui.pane_manager.panes[0].get_current_path().clone();

            NavigationController::navigate_to_path(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                here,
                None,
            );

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                1,
                "a move to the current location does not create a new tab"
            );
        }

        /// Contrast: an unlocked tab moves in place as usual (it is not diverted).
        #[test]
        fn unlocked_tab_navigates_in_place() {
            let mut state = create_test_state();

            NavigationController::navigate_to_path(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                target(),
                None,
            );

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                1,
                "without a lock, no new tab is created"
            );
        }
    }
}
