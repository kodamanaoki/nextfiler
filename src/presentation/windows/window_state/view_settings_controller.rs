use super::WindowState;
use super::tree_controller::TreeController;
use super::{DirectoryListingController, NavigationController, RolesController};
use crate::application::item_model::{SortRole, SortSpec};
use windows::Win32::Foundation::HWND;

pub struct ViewSettingsController;

/// Lists with at least this many items sort as a background job (#540 Phase 2b route B). Below
/// this, the sort is synchronous (the fast keys of Phase 1 make it imperceptible). The threshold
/// exists so the UI is not blocked at the scale of a million items.
const ASYNC_SORT_THRESHOLD: i32 = 50_000;

/// The next (`forward`) / previous sort role after `role` (#1480). The cycle order is the
/// declaration order of `SortRole` (name -> size -> modified time -> created time -> type), and
/// it wraps around to the opposite end at the ends.
///
/// It is written as an exhaustive `match` rather than a table so that forgetting to add a role to
/// the cycle when one is added to `SortRole` becomes a compile error (with a table, a forgotten
/// role would merely make it impossible to advance past it, and nobody would notice).
fn cycled_sort_role(role: SortRole, forward: bool) -> SortRole {
    use SortRole::*;
    let (prev, next) = match role {
        Name => (Type, Size),
        Size => (Name, ModifiedTime),
        ModifiedTime => (Size, CreatedTime),
        CreatedTime => (ModifiedTime, Type),
        Type => (CreatedTime, Name),
        // Metadata (#1385) is not put in the cycle (decided in #2571). The cycle is for moving
        // quickly among the basic roles whose values are already at hand, and entering a metadata
        // role starts a full scan (it opens the Property Store for every item, which is heavy on
        // a NAS or the cloud). If the user merely passes through, the scan is canceled and wasted
        // as soon as the cycle moves on, and the order stays in the no-value state for six steps
        // until the values are gathered. Cycling from metadata returns to the end of the basic
        // roles.
        Metadata(_) => (Type, Name),
    };
    if forward { next } else { prev }
}

impl ViewSettingsController {
    /// Reflects the natural-sort setting (#1357) into the lists and the tree of all open panes and
    /// tabs. Returns `true` if it actually switched, and `false` without doing anything if this
    /// window already reflects `want`.
    ///
    /// The flag (`name_sort`) is process-wide, but the settings OK is delivered to all windows. The
    /// difference is taken against the per-window applied value (`applied_view`), not the flag —
    /// comparing with the flag would make the second and later windows, after the first window has
    /// flipped the flag, fail to reflect it into their own tabs (#2384). The flag is set
    /// unconditionally.
    ///
    /// Because this rebuilds the name check keys for all items, it runs **only when the value
    /// changes**. If it is not applied to both the list and the tree, the same folder appears in a
    /// different order in the left pane and in the list.
    ///
    /// It also advances each tab's `sort_generation`. A background sort in progress (#540 route B)
    /// computed its order from a snapshot of the keys from **before** the switch, and if the
    /// generation were left alone, the completion notification would be regarded as
    /// generation-matched and the order from the old comparison rule would be laid over the model
    /// with the new keys. `in_flight_sort` is left in place — `handle_sort_done`, which detects the
    /// generation mismatch, reapplies the role the user requested synchronously with the new keys
    /// (the request itself is not dropped).
    pub fn apply_natural_sort(state: &mut WindowState, want: bool) -> bool {
        use crate::application::name_sort;
        name_sort::set_natural_sort_enabled(want);
        if want == state.ui.applied_view.natural_sort {
            return false;
        }
        state.ui.applied_view.natural_sort = want;
        for pane in state.ui.pane_manager.panes.iter_mut() {
            for tab in &mut pane.tabs {
                if let Some(lv) = &tab.list_view {
                    lv.set_natural_sort(want);
                }
                tab.bump_sort_generation();
            }
        }
        if let Some(tree) = &state.ui.tree_view_state.view {
            tree.set_natural_sort(want);
        }
        // The display order changed, so re-fetch the order of the resolution layer in the new
        // display order too (the same practice as #540).
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            RolesController::seed_roles_updater_for_pane(state, pane_index);
        }
        true
    }

    /// Reflects the always-auto-fit setting (#1829) into the lists of all open panes and tabs.
    /// Returns `true` if it actually switched, and `false` without doing anything if this window
    /// already reflects `want`.
    ///
    /// The flag (`item_list_view`) is process-wide, but the settings OK is delivered to all
    /// windows. The difference is taken against the per-window applied value (`applied_view`), not
    /// the flag — comparing with the flag would make the second and later windows fail to reflect
    /// it (#2384). The flag is set unconditionally.
    ///
    /// **When switching to off, the saved column widths (#834) are re-fetched.** While it was on,
    /// the widths were determined from the contents and are not in the config, so merely lowering
    /// the flag would leave them "stuck at the fitted widths, not returning until the next
    /// navigation". The values re-fetched are the resolved values for the folder the tab is
    /// currently in (per-folder -> global default -> hard-coded default), the same ones that
    /// `seed_roles_updater_for_pane` applies at every navigation.
    ///
    /// When switching to on, each view is asked to refit (`request_auto_fit`).
    pub fn apply_auto_fit_columns(state: &mut WindowState, want: bool) -> bool {
        use crate::presentation::itemviews::item_list_view;
        item_list_view::set_auto_fit_columns_enabled(want);
        if want == state.ui.applied_view.auto_fit_columns {
            return false;
        }
        state.ui.applied_view.auto_fit_columns = want;
        if want {
            for pane in state.ui.pane_manager.panes.iter() {
                for tab in &pane.tabs {
                    if let Some(lv) = &tab.list_view {
                        lv.request_auto_fit();
                    }
                }
            }
            return true;
        }
        // Re-fetch the saved widths. **Read the settings file only once** —
        // `resolve_saved_column_widths` fires `repo.load()` (TOML read + parse + migration) for
        // each tab, so the more tabs there are, the more disk reads pile up at the moment OK is
        // pressed. The resolution rules (per-folder -> per-column overlay on the global default /
        // search results are not saved) are held on the `AppConfig` side, so all that is needed
        // here is to call the same function against the same config.
        let Some(config) = state.services.config_repository.as_ref().map(|r| r.load()) else {
            return true;
        };
        let empty = std::collections::BTreeMap::new();
        for pane in state.ui.pane_manager.panes.iter() {
            for tab in &pane.tabs {
                let Some(lv) = &tab.list_view else { continue };
                let path = tab.navigator.get_current_path();
                // Search results (`search://`) are a temporary view and are not saved; they use the
                // widths remembered in the tab (#3411), or else the hard-coded default (the same
                // convention as `resolve_saved_column_widths`).
                let widths = if path.search_base().is_some() {
                    tab.search_view_for(path)
                        .and_then(|m| m.column_widths.clone())
                } else {
                    config.resolved_column_widths(&path.to_canonical_url())
                };
                lv.apply_saved_column_widths(widths.as_ref().unwrap_or(&empty));
            }
        }
        true
    }

    /// Reflects the enabled/disabled state of automatic column hiding (#1422), and asks the lists
    /// of all panes and tabs of this window to redo the column-layout decision
    /// (`refresh_column_layout`). Returns `true` if the flag switched.
    ///
    /// Each tab has its own view for its list, so the request is delivered to background tabs too
    /// (so that an old column layout does not remain at the moment of switching to them).
    ///
    /// **The request to the lists is not stopped even if the flag has the same value.** A settings
    /// change is delivered to all windows as `SettingsChanged` (#798) and passes through here once
    /// per window, but the flag is one per process, so the second and later windows always see "the
    /// same value". Returning early on the difference would switch only the lists of the window
    /// processed first. The redo does nothing if the visible columns do not change, so calling it
    /// with the same value wastes almost nothing.
    pub fn apply_auto_hide_columns(state: &mut WindowState, want: bool) -> bool {
        use crate::presentation::itemviews::item_list_view;
        let changed = want != item_list_view::auto_hide_columns_enabled();
        item_list_view::set_auto_hide_columns_enabled(want);
        for pane in state.ui.pane_manager.panes.iter() {
            for tab in &pane.tabs {
                if let Some(lv) = &tab.list_view {
                    lv.refresh_column_layout();
                }
            }
        }
        changed
    }

    /// Switches the content view of the active pane between List and Grid (#535). If the result is
    /// the grid, the thumbnail-generation gate is turned ON; returning to details turns it OFF; and
    /// the current visible range is resubmitted (in the grid, generation of visible thumbnails
    /// starts; in details, submission of new thumbnails stops from then on). The settled display
    /// mode is saved immediately to this folder's `ViewProperties.view_mode` (the #478 route) and
    /// restored the next time this folder is opened (per folder; it rides on the save/apply of
    /// #478). Returns `true` if the result is the grid. Does nothing and returns `false` for the
    /// Tree (left pane) or when there is no list_view.
    pub fn toggle_content_view_mode(state: &mut WindowState) -> bool {
        use crate::presentation::itemviews::item_list_view::ViewMode;
        let pane_index = state.ui.pane_manager.active_pane_index();
        // The immutable borrow of pane/lv is closed within this block; only view_id and the new
        // mode are carried out, and then roles_updater is borrowed mutably.
        let (view_id, new_mode, column_roles) = {
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                return false;
            };
            let view_id = pane.active_tab().view_id;
            let Some(lv) = pane.active_tab().list_view.as_ref() else {
                return false;
            };
            let new_mode = match lv.view_mode() {
                Some(ViewMode::List) => ViewMode::Grid,
                Some(ViewMode::Grid) => ViewMode::List,
                // The Tree (left pane) and an uninitialized view are out of scope.
                _ => return false,
            };
            lv.set_view_mode(new_mode);
            (
                view_id,
                new_mode,
                super::roles_controller::column_roles_wanted(new_mode, &lv.visible_columns()),
            )
        };
        let is_grid = new_mode == ViewMode::Grid;
        state
            .ui
            .roles_updater
            .set_thumbnails_enabled(view_id, is_grid);
        // #1105 / #1373: The grid has no columns, so resolution of the visible columns is stopped
        // too. When returning to details, asynchronously resolved columns still in the visible set
        // are submitted again (the visible set is not lost on a mode switch).
        state
            .ui
            .roles_updater
            .set_column_roles(view_id, column_roles);
        // Resubmit for the current visible range (grid: start submitting thumbnails / list: stop
        // submitting new ones from then on).
        RolesController::update_roles_viewport_for_active_tab(state, pane_index);
        // #535: Save the settled mode to this folder immediately (the ViewProperties route of
        // #478). The next time this folder is opened, seed_roles_updater_for_pane restores it via
        // resolve_saved_view_mode. search:// is not saved.
        DirectoryListingController::persist_view_mode_for_pane(state, pane_index, new_mode);
        is_grid
    }

    /// Whether "Show Hidden Files" is currently ON for the active pane's current folder (#835).
    ///
    /// Search results (`search://`) cannot be persisted per folder, so the tab's transient
    /// override (valid only when the URL matches) takes precedence; otherwise it returns the
    /// config-resolved value (per-folder -> global default -> false). The source value that
    /// [`toggle_show_hidden`](Self::toggle_show_hidden) inverts and the menu's check mark (#1266)
    /// share this. Returns `false` when there is no pane (tests).
    ///
    /// The decision is left to the same [`VisibilitySource::resolve`] that the list enumeration
    /// uses (#2265). If it were held separately, fixing only one side would make the menu check
    /// and the actual list disagree (the same type of problem as #835).
    ///
    /// [`VisibilitySource::resolve`]: crate::application::visibility_filter::VisibilitySource::resolve
    pub fn current_show_hidden(state: &WindowState) -> bool {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let path = pane.active_tab().navigator.get_current_path();
        DirectoryListingController::tab_visibility_source(state, pane_index)
            .resolve(path)
            .show_hidden
    }

    /// The icon-size step the active pane's content view currently uses (#883).
    ///
    /// The single entry point for the View menu's check mark (the `Command::checked` route of
    /// #1266) to look up "which step is it now". The step is kept in modes other than Grid too, so
    /// it is returned as is (even while details are shown, the check goes on "the size for the
    /// next time it becomes a grid"). When there is no pane / view, the default = medium.
    pub fn current_icon_size(
        state: &WindowState,
    ) -> crate::presentation::itemviews::item_list_view::IconSize {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|p| p.active_tab().list_view.as_ref())
            .and_then(|lv| lv.icon_size())
            .unwrap_or_default()
    }

    /// Aligns the content view of `pane_index` to the specified display step (display mode + icon
    /// size) (#883). Both the menu's "Medium/Large/Extra Large Icons" and Ctrl+wheel converge
    /// here.
    ///
    /// The menu route means "make it a grid at this size", so it passes `mode = Grid`; the
    /// Ctrl+wheel route has the view side already applying the step, so it passes the settled
    /// `(mode, size)` as is (`already_applied` = `true`). On either route, it always goes through
    /// all of:
    ///
    /// 1. The view's geometry and the thumbnail LRU (discarded if the size changes)
    /// 2. The resolution gates for thumbnails / sync state
    /// 3. Resubmitting roles at the new requested size
    /// 4. Saving the display mode and icon size to `ViewProperties` (the #478 route)
    ///
    /// If this branched, it would create a hole per entry point, such as "restored by the menu but
    /// not restored by the wheel". Does nothing and returns `false` for the Tree (left pane) or
    /// when `list_view` is absent.
    ///
    /// The caller passes the pane. The wheel route must target **the pane that sent the
    /// notification**, and if the active pane were hard-coded here, at a moment when the sender is
    /// not active the state would be half-done: "the view already has the new step, but the save
    /// and the resubmission go to a different pane".
    pub fn set_display_ladder(
        state: &mut WindowState,
        pane_index: usize,
        mode: crate::presentation::itemviews::item_list_view::ViewMode,
        size: crate::presentation::itemviews::item_list_view::IconSize,
        already_applied: bool,
    ) -> bool {
        use crate::presentation::itemviews::item_list_view::ViewMode;
        let (view_id, column_roles) = {
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                return false;
            };
            let view_id = pane.active_tab().view_id;
            let Some(lv) = pane.active_tab().list_view.as_ref() else {
                return false;
            };
            // The Tree (left pane) and an uninitialized view are out of scope.
            if !matches!(lv.view_mode(), Some(ViewMode::List) | Some(ViewMode::Grid)) {
                return false;
            }
            if !already_applied {
                lv.set_view_mode(mode);
                // The stable IDs of discarded thumbnails need not be restored individually,
                // because `seed_role_items_for_pane` below rebuilds them along with the
                // resolution state through `set_items`.
                let _ = lv.set_icon_size(size);
            }
            (
                view_id,
                super::roles_controller::column_roles_wanted(mode, &lv.visible_columns()),
            )
        };
        state
            .ui
            .roles_updater
            .set_thumbnails_enabled(view_id, mode == ViewMode::Grid);
        // #1105 / #1373: The grid has no columns, so resolution of the visible columns is stopped
        // too (the same treatment as the #535 switch).
        state
            .ui
            .roles_updater
            .set_column_roles(view_id, column_roles);
        // Register all items again with the new requested size. With `update_viewport` alone,
        // rows already resolved stay "resolved" and are not resubmitted, so they remain at the
        // old size.
        RolesController::seed_role_items_for_pane(state, pane_index);
        DirectoryListingController::persist_view_mode_for_pane(state, pane_index, mode);
        DirectoryListingController::persist_icon_size_for_pane(state, pane_index, size);
        true
    }

    /// Sets the active pane's icon-size step to the specified step and switches to the grid
    /// display (#883). Called from the View menu's "Medium/Large/Extra Large Icons". It switches
    /// to the grid even while details are shown (choosing a size = switching to icon display, the
    /// same meaning as in Explorer).
    pub fn set_icon_size(
        state: &mut WindowState,
        size: crate::presentation::itemviews::item_list_view::IconSize,
    ) -> bool {
        Self::set_display_ladder(
            state,
            state.ui.pane_manager.active_pane_index(),
            crate::presentation::itemviews::item_list_view::ViewMode::Grid,
            size,
            false,
        )
    }

    /// The group-by role the active pane's content view currently uses (#880).
    ///
    /// The single entry point for the View menu's check mark (the `Command::checked` route of
    /// #1266) to look up "which role is it now". It is taken from the **actual state of the view**,
    /// not from the config (to prevent the check from failing to appear right after a toggle).
    /// When there is no pane / view, there is no grouping.
    pub fn current_group_role(state: &WindowState) -> Option<SortRole> {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|p| p.active_tab().list_view.as_ref())
            .and_then(|lv| lv.group_role())
    }

    /// The current sort of the active pane as the user sees it (#1480). The menu / palette checks
    /// and the "current value" of the sort commands read it from here. `None` if the view is not
    /// initialized.
    pub fn current_sort(state: &WindowState) -> Option<SortSpec> {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|p| p.active_tab().list_view.as_ref())
            .map(|lv| lv.current_sort())
    }

    /// Sets the active pane's primary-key role to `role` (#1480). The ascending/descending
    /// direction of the primary key is kept. Because the role changes, the secondary keys are
    /// cleared (#1462; if the primary key is already `role`, the secondary keys remain).
    pub fn set_sort_role(state: &mut WindowState, role: SortRole) {
        let Some(spec) = Self::current_sort(state) else {
            return;
        };
        let pane_index = state.ui.pane_manager.active_pane_index();
        Self::request_sort(state, pane_index, spec.with_primary_role(role));
    }

    /// Sets the ascending/descending direction of the active pane's primary key (#1480). The role
    /// and the secondary keys are kept.
    pub fn set_sort_descending(state: &mut WindowState, descending: bool) {
        let Some(spec) = Self::current_sort(state) else {
            return;
        };
        let pane_index = state.ui.pane_manager.active_pane_index();
        Self::request_sort(state, pane_index, spec.with_primary_descending(descending));
    }

    /// Cycles the active pane's primary-key role to the next (`forward`) / previous one (#1480).
    /// The ascending/descending direction is kept. Because the primary-key role changes, the
    /// secondary keys are cleared (#1462).
    pub fn cycle_sort_role(state: &mut WindowState, forward: bool) {
        let Some(spec) = Self::current_sort(state) else {
            return;
        };
        let pane_index = state.ui.pane_manager.active_pane_index();
        let next = cycled_sort_role(spec.primary().0, forward);
        Self::request_sort(state, pane_index, spec.with_primary_role(next));
    }

    /// Adds `role` to the active pane's secondary keys / cycles its direction / removes it (#1462,
    /// the rule of [`SortSpec::toggled_secondary`]).
    pub fn toggle_secondary_sort(state: &mut WindowState, role: SortRole) {
        let Some(spec) = Self::current_sort(state) else {
            return;
        };
        let pane_index = state.ui.pane_manager.active_pane_index();
        Self::request_sort(state, pane_index, spec.toggled_secondary(role));
    }

    /// Clears all secondary keys of the active pane (#1462). The primary key stays as is.
    pub fn clear_secondary_sort(state: &mut WindowState) {
        let Some(spec) = Self::current_sort(state) else {
            return;
        };
        let pane_index = state.ui.pane_manager.active_pane_index();
        Self::request_sort(state, pane_index, spec.cleared_secondary());
    }

    /// The only entry point that applies a sort the user requested (column header click #540 /
    /// sort commands #1480).
    ///
    /// A small list is applied immediately and synchronously; a large list
    /// ([`ASYNC_SORT_THRESHOLD`] items or more) is submitted as a `SortJob` (Concurrent lane) and
    /// applied on the completion notification (`handle_sort_done`) (the UI stays responsive
    /// meanwhile). On either route, the request is recorded as the view's toggle base — the
    /// header has already recorded it itself at the moment it was pressed, but if the command
    /// route did not record it here, the next header click would decide the direction from a
    /// stale value. For non-flat models (the tree), `set_sort` does nothing.
    pub fn request_sort(state: &mut WindowState, pane_index: usize, spec: SortSpec) {
        Self::dispatch_sort(state, pane_index, spec);
        // If sorting by metadata, read all not-yet-scanned files in the background (#1385). For
        // both synchronous and background sorts, decide by looking at the requested sort (do not
        // submit a duplicate if a scan is already in flight).
        let tab_index = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab_index());
        if let Some(tab_index) = tab_index {
            super::MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
        }
    }

    /// The body of [`request_sort`](Self::request_sort) (dispatching between synchronous and
    /// background sorts).
    fn dispatch_sort(state: &mut WindowState, pane_index: usize, spec: SortSpec) {
        let count = {
            let Some(lv) = state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .and_then(|p| p.active_tab().list_view.as_ref())
            else {
                return;
            };
            lv.note_requested_sort(spec);
            lv.get_item_count()
        };

        // A small list is applied immediately with a synchronous sort (avoiding the overhead and
        // the application delay of a background job).
        if count < ASYNC_SORT_THRESHOLD {
            RolesController::apply_sort_sync(state, pane_index, spec);
            return;
        }

        // A large list is sorted in the background. Take the snapshot (keys are shared via Arc, so
        // it is O(1)) and the view_id/generation.
        let prepared = {
            let tab = state.ui.pane_manager.panes[pane_index].active_tab();
            tab.list_view
                .as_ref()
                .and_then(|lv| lv.sort_snapshot())
                .map(|snap| (snap, tab.view_id, tab.sort_generation))
        };
        let (Some((snapshot, view_id, generation)), Some(jm)) =
            (prepared, state.services.job_manager.as_ref())
        else {
            // If a snapshot cannot be taken (non-flat) or the JobManager is absent, fall back to
            // the synchronous sort.
            RolesController::apply_sort_sync(state, pane_index, spec);
            return;
        };
        // If an older sort is in progress, cancel it before submitting the new job (a re-request
        // overwrites it).
        if let Some(old) = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .in_flight_sort
        {
            jm.request_cancel(old);
        }
        let job_id = jm.request_sort(view_id, generation, snapshot, spec);
        state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .in_flight_sort = Some(job_id);
    }

    /// Sets the active pane's group-by role (#880). `None` clears it.
    ///
    /// It is applied to the view immediately, and the same value is saved to this folder's
    /// `ViewProperties.group_role` (the #478 route). Re-listing is unnecessary (grouping reorders
    /// the enumeration result and the set of items does not change). Headings appear in both the
    /// details (List) display and the grid display (#1291). Search results (`search://`) are not
    /// saved by `persist_*`, so the switch stays temporary. A role on a metadata column (#2570)
    /// scans all not-yet-scanned files and rebuilds the groups
    /// (`MetadataSortController::ensure_metadata_scan`).
    pub fn set_group_role(state: &mut WindowState, role: Option<SortRole>) {
        let pane_index = state.ui.pane_manager.active_pane_index();
        {
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                return;
            };
            let Some(lv) = pane.active_tab().list_view.as_ref() else {
                return;
            };
            lv.set_group_role(role);
        }
        // The display order changed, so make the visible set of `roles_updater` follow it too. If
        // this is skipped, `entry.items` stays in the pre-change order and the visible index and
        // the resolution targets drift apart (#880).
        RolesController::resync_role_items_for_pane(state, pane_index);
        DirectoryListingController::persist_group_role_for_pane(state, pane_index, role);
        // If grouping by metadata, read all not-yet-scanned files in the background. If it is no
        // longer metadata and the sort is not metadata either, cancel the in-flight scan (#2570).
        let tab_index = state.ui.pane_manager.panes[pane_index].active_tab_index();
        super::MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
    }

    /// Toggles "Show Hidden Files" for the active pane (#835). It inverts the current resolved
    /// value (per-folder -> global default -> false), saves it immediately to this folder's
    /// `ViewProperties.show_hidden` (the #478 route), and re-lists the current folder. For the
    /// re-listing, `request_navigation` puts the saved new value into
    /// `NavigationRequest.show_hidden`, and `StreamingSink` excludes (or passes) hidden items.
    /// Returns the value after inversion (shown = `true`). Even when `config_repository` is unset
    /// (tests), the toggle has no effect but returns safely as a no-op. Search results
    /// (`search://`) are not persisted, so the switch stays temporary.
    pub fn toggle_show_hidden(state: &mut WindowState) -> bool {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let path = pane.active_tab().navigator.get_current_path().clone();
        let is_search = path.search_base().is_some();
        let url = path.to_canonical_url();
        // Invert the current effective value. The read is shared with `current_show_hidden` (if it
        // were not the same value as the menu's check mark, #1266, pressing it from the unchecked
        // state would change nothing, which is the kind of mismatch to avoid).
        let next = !Self::current_show_hidden(state);

        if is_search {
            // #835 P2: Search results (search://) cannot be persisted per folder, so the toggle
            // value is held transiently on the tab. In the refresh right after, request_navigation
            // uses the real value when the URL matches, and the display of hidden items in the
            // search results actually switches (the search result FileItem keeps the original
            // attributes).
            if let Some(tab) = state
                .ui
                .pane_manager
                .panes
                .get_mut(pane_index)
                .map(|p| p.active_tab_mut())
            {
                tab.show_hidden_override = Some((url, next));
            }
            NavigationController::navigate_refresh(state, pane_index, None);
            return next;
        }

        // Ordinary folder: persist to the config and clear the tab's transient override.
        if let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .map(|p| p.active_tab_mut())
        {
            tab.show_hidden_override = None;
        }
        DirectoryListingController::persist_show_hidden_for_pane(state, pane_index, next);
        NavigationController::navigate_refresh(state, pane_index, None);
        // #835 P1: If the current folder is already loaded in the tree, re-fetch its child nodes
        // with the new setting (reflecting the show/hide of hidden directories). Does nothing for
        // unloaded folders, the cloud, etc.
        if let Some(p) = path.as_physical_path() {
            let p = p.clone();
            TreeController::reload_loaded_folder_node(state, &p);
        }
        next
    }

    /// Toggles the temporary suspension of the always-hidden patterns (#1457). Returns the state
    /// after the switch (suspended = `true`).
    ///
    /// It lasts for the session only and is not written to the config (see the module
    /// documentation of `GlobalHideState`). It is reflected in the same two steps as the settings
    /// OK — re-listing all panes, and re-fetching the tree node of each pane's current folder (the
    /// same as the `apply_config` branch in `app_messages.rs`). The flag is inverted even when no
    /// pattern is set (`effective()` is `None` to begin with, so the display does not change).
    pub fn toggle_global_hide(state: &mut WindowState, window: HWND) -> bool {
        let suspended = state.ui.global_hide.toggle_suspended();
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            let _ = NavigationController::refresh_pane(state, pane_index, None);
        }
        TreeController::reload_current_folder_nodes(state, window);
        suspended
    }

    /// **Discards the per-folder view settings of the active pane's current folder and returns to
    /// the defaults** (#1492). Returns `true` if something was actually discarded, and `false` if
    /// there were no per-folder settings to begin with (or if saving failed).
    ///
    /// What it returns to is not the hard-coded default but the **global default
    /// (`view_defaults`)**. It only removes the per-folder entry, so from then on this folder goes
    /// through exactly the same resolution route as an unconfigured folder (the #478 fallback).
    ///
    /// It is reflected by **re-listing**. It is not written back to the view item by item because
    /// the hidden-file display alone changes the item set itself — `request_navigation` puts the
    /// saved value into the `NavigationRequest`, and `StreamingSink` decides the exclusion.
    ///
    /// Returning all 7 items is done by the **completion route**. `apply_items_to_pane` calls
    /// `seed_roles_updater_for_pane` at its end, which re-resolves the display mode, icon size,
    /// visible columns and column widths and applies them to the view (the sort and the group-by
    /// role are handled by `build_list_model` in the same function). That the first streaming batch
    /// (`handle_list_dir_partial`) applies the same 4 items earlier is an **optimization to start
    /// drawing sooner**, and even for a FS that does not call `push_batch`, or when the tab was
    /// discarded while hidden, the completion route alone fully returns to the defaults (PR#1815
    /// review P2; the gatekeeper is
    /// `the_completion_after_a_reset_restores_defaults_without_any_partial_batch`).
    ///
    /// Search results (`search://`) are not saved per folder (`persist_*` returns early), so all
    /// that can be cleared is the tab's transient override (the hidden-file display of #835 P2).
    ///
    /// Whether it took effect is reported with a toast. Pressing it on a folder where nothing is
    /// saved changes the screen not at all, so ending silently would look like a "command that
    /// does nothing" (the same treatment as #1502). It is not indicated by enabled/disabled
    /// because the decision needs a config read — `CommandContext` is a hot path evaluated every
    /// time the selection moves (#1266), and file I/O cannot be brought into it.
    pub fn reset_folder_view(state: &mut WindowState) -> bool {
        use crate::presentation::components::toast_notification::ToastOptions;

        let pane_index = state.ui.pane_manager.active_pane_index();
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let path = pane.active_tab().navigator.get_current_path().clone();

        if path.search_base().is_some() {
            // Drop only the override **of the search result being viewed now**. The readers
            // (`current_show_hidden` / `request_navigation`) use it only when the URL matches, so
            // dropping a leftover from a different search result changes the display not at all —
            // calling that "reset" would be a lie, and it would even run a pointless re-listing.
            let url = path.to_canonical_url();
            let cleared = state
                .ui
                .pane_manager
                .panes
                .get_mut(pane_index)
                .map(|p| p.active_tab_mut())
                .is_some_and(|tab| {
                    let hidden = tab
                        .show_hidden_override
                        .as_ref()
                        .is_some_and(|(k, _)| *k == url);
                    if hidden {
                        tab.show_hidden_override = None;
                    }
                    // #3411: The remembered view of this search goes too.
                    let remembered = tab.search_view_for(&path).is_some();
                    if remembered {
                        tab.search_view = None;
                    }
                    // A sort still in flight is part of the view too: on a fresh search it is
                    // the only change, and its completion would remember the order (#3411).
                    let pending = tab.in_flight_sort.is_some();
                    hidden || remembered || pending
                });
            if cleared {
                Self::discard_pending_sort(state, pane_index);
                NavigationController::navigate_refresh(state, pane_index, None);
            }
            Self::notify_reset(state, cleared);
            return cleared;
        }

        let Some(repo) = state.services.config_repository.clone() else {
            return false;
        };
        let mut config = repo.load();
        if !config.clear_folder_view(&path.to_canonical_url()) {
            Self::notify_reset(state, false);
            return false;
        }
        // If saving fails, the entry has not been removed. Re-listing here would just re-read the
        // same settings and the screen would not change, so do not treat it as a success; report
        // the reason.
        if let Err(e) = repo.save(&config) {
            log::error!("failed to save the discarded per-folder view settings: {e}");
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-view-props-reset-failed"
                )));
            }
            return false;
        }

        Self::discard_pending_sort(state, pane_index);
        NavigationController::navigate_refresh(state, pane_index, None);
        // The tree side also looks up the same per-folder hidden-file display (the same cleanup
        // as #835 P1).
        if let Some(p) = path.as_physical_path() {
            let p = p.clone();
            TreeController::reload_loaded_folder_node(state, &p);
        }
        Self::notify_reset(state, true);
        true
    }

    /// Cancels the active tab's background sort still in flight (#3411). Its completion would
    /// otherwise save the pre-reset sort again (`persist_sort_for_pane`) and the re-listing would
    /// restore it. With `in_flight_sort` empty, `handle_sort_done` drops the late completion. The
    /// view's requested sort goes with it, so the menu check and the header toggle stop showing
    /// an order that will never be applied (the same cleanup as `forget_discarded_sort`).
    fn discard_pending_sort(state: &mut WindowState, pane_index: usize) {
        let Some(job) = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .and_then(|p| {
                let tab = p.active_tab_mut();
                let job = tab.in_flight_sort.take()?;
                if let Some(lv) = tab.list_view.as_ref() {
                    lv.forget_requested_sort();
                }
                Some(job)
            })
        else {
            return;
        };
        if let Some(jm) = state.services.job_manager.as_ref() {
            jm.request_cancel(job);
        }
    }

    /// Reports the result of [`reset_folder_view`](Self::reset_folder_view) with a toast.
    /// `cleared` being false = "this folder had no per-folder settings".
    fn notify_reset(state: &mut WindowState, cleared: bool) {
        use crate::presentation::components::toast_notification::ToastOptions;
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(if cleared {
                crate::fl!("toast-view-props-reset")
            } else {
                crate::fl!("toast-view-props-none")
            }));
        }
    }

    /// Toggles the show/hide of the specified column `column` in the active pane's details view
    /// (#836). It takes the current set of visible columns from the view, inverts `column` (removes
    /// it if present, adds it if absent), applies it to the view immediately, and persists it to
    /// this folder's `ViewProperties.visible_columns` (the #478 route). The next time this folder
    /// is opened, `seed_roles_updater_for_pane` restores it via `resolve_saved_visible_columns`.
    ///
    /// Only the column layout changes and the item set is unchanged, so re-listing is unnecessary
    /// (the view repaints from the existing `ItemRoles`). The Name column is required, so it is not
    /// a toggle target (a no-op even if called). It is also a no-op outside List mode (Tree/Grid)
    /// or when list_view is absent. `search://` (search results) is not saved by `persist_*`, so
    /// the switch stays temporary.
    pub fn toggle_column(
        state: &mut WindowState,
        column: crate::presentation::itemviews::columns::ColumnId,
    ) {
        use crate::presentation::itemviews::columns;
        use crate::presentation::itemviews::item_list_view::ViewMode;
        // Name is required (prevents zero columns). Not a toggle target.
        if column == columns::NAME {
            return;
        }
        let pane_index = state.ui.pane_manager.active_pane_index();
        // Take the current visible set from the view, toggle it and apply it. The normalized set
        // after applying is used for saving (so the view's actual display and the config agree).
        let (view_id, normalized) = {
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                return;
            };
            let view_id = pane.active_tab().view_id;
            let Some(lv) = pane.active_tab().list_view.as_ref() else {
                return;
            };
            // Only the details (List) mode has columns. A column toggle is meaningless in
            // Tree/Grid.
            if lv.view_mode() != Some(ViewMode::List) {
                return;
            }
            let mut cols = lv.visible_columns();
            if let Some(pos) = cols.iter().position(|c| *c == column) {
                cols.remove(pos);
            } else {
                cols.push(column);
            }
            lv.set_visible_columns(Some(cols));
            (view_id, lv.visible_columns())
        };
        // #1105 / #1373: Follow the adding and removing of columns by switching the resolution
        // gates, and resubmit for the current visible range. Without this, even if a column is
        // added, its values are not filled in until the folder is reopened.
        state.ui.roles_updater.set_column_roles(
            view_id,
            super::roles_controller::column_roles_wanted(ViewMode::List, &normalized),
        );
        RolesController::update_roles_viewport_for_active_tab(state, pane_index);
        DirectoryListingController::persist_visible_columns_for_pane(
            state,
            pane_index,
            &normalized,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::itemviews::columns;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, enable_role_resolve_jobs, mk_item, seed_list_with_viewport,
        sync_status_role_submitted,
    };

    /// Puts `count` files into the displayed folder and makes only the first `rows` rows visible.
    fn seed(state: &mut WindowState, count: usize, rows: usize) {
        let items: Vec<crate::domain::FileItem> =
            (0..count).map(|i| mk_item(&format!("f{i}.txt"))).collect();
        seed_list_with_viewport(state, items, rows);
    }

    /// The canonical URL of the active folder (the save key).
    fn active_url(state: &WindowState) -> String {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .to_canonical_url()
    }

    // ─── Sort commands (#1480) ─────────────────────────────────────────────

    /// The cycle goes once around all roles and returns to the start, and cycling backward gives
    /// the reverse order (#1480).
    #[test]
    fn sort_role_cycle_visits_every_role_and_reverses() {
        let all = [
            SortRole::Name,
            SortRole::Size,
            SortRole::ModifiedTime,
            SortRole::CreatedTime,
            SortRole::Type,
        ];
        let mut role = SortRole::Name;
        for expected in all.iter().skip(1).chain(std::iter::once(&SortRole::Name)) {
            role = cycled_sort_role(role, true);
            assert_eq!(role, *expected);
        }
        for r in all {
            assert_eq!(cycled_sort_role(cycled_sort_role(r, true), false), r);
        }
    }

    /// Metadata (#1385) is not in the cycle, and cycling from metadata returns to the end of the
    /// basic roles.
    #[test]
    fn sort_role_cycle_leaves_metadata_for_the_base_roles() {
        use crate::domain::item_metadata::MetadataField;
        for field in MetadataField::ALL {
            let role = SortRole::Metadata(field);
            assert_eq!(cycled_sort_role(role, true), SortRole::Name);
            assert_eq!(cycled_sort_role(role, false), SortRole::Type);
        }
    }

    /// A role command keeps the direction, a direction command keeps the role, and both apply to
    /// the view and save. If the save is dropped, the state reverts on revisit; if the apply is
    /// dropped, only the menu's check changes.
    #[test]
    fn sort_commands_apply_one_axis_and_persist() {
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use std::sync::Arc;

        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        let store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(store.clone());
        let url = active_url(&state);
        let saved = || {
            use crate::domain::config::ConfigStore;
            store.load().resolved_sort(&url)
        };

        ViewSettingsController::set_sort_descending(&mut state, true);
        assert_eq!(
            ViewSettingsController::current_sort(&state),
            Some(SortSpec::single(SortRole::Name, true))
        );
        assert_eq!(saved(), Some(("name".to_string(), true, Vec::new())));

        ViewSettingsController::set_sort_role(&mut state, SortRole::Size);
        assert_eq!(
            ViewSettingsController::current_sort(&state),
            Some(SortSpec::single(SortRole::Size, true)),
            "descending is kept even when the role changes"
        );
        assert_eq!(saved(), Some(("size".to_string(), true, Vec::new())));

        ViewSettingsController::cycle_sort_role(&mut state, true);
        assert_eq!(
            ViewSettingsController::current_sort(&state),
            Some(SortSpec::single(SortRole::ModifiedTime, true))
        );
        ViewSettingsController::cycle_sort_role(&mut state, false);
        ViewSettingsController::cycle_sort_role(&mut state, false);
        assert_eq!(
            ViewSettingsController::current_sort(&state),
            Some(SortSpec::single(SortRole::Name, true))
        );
        // The model itself has been reordered too (the synchronous route).
        let model_sort = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| lv.model_sort());
        assert_eq!(model_sort, Some(SortSpec::single(SortRole::Name, true)));

        // The request is recorded as the toggle base separately from the model. Create the state
        // before a background sort completes (model unchanged) by writing back only the model.
        ViewSettingsController::set_sort_role(&mut state, SortRole::Size);
        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("list view");
        lv.set_sort(SortSpec::single(SortRole::Name, false));
        assert_eq!(
            lv.current_sort(),
            SortSpec::single(SortRole::Size, true),
            "the command's request is recorded as the header's toggle base"
        );
    }

    /// The sort the active pane's view actually holds (the model side).
    fn model_sort_of(state: &WindowState) -> Option<SortSpec> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| lv.model_sort())
    }

    /// An operation that changes the role (`sort-by-*` / cycling) clears the secondary keys, and
    /// an operation that changes only the direction keeps them. Both are applied to the model (the
    /// actual order, not just the recording of the request).
    #[test]
    fn set_sort_role_clears_secondaries_and_set_descending_keeps_them() {
        let mut state = create_test_state();
        seed(&mut state, 20, 5);

        ViewSettingsController::toggle_secondary_sort(&mut state, SortRole::Size);
        let with_secondary =
            SortSpec::single(SortRole::Name, false).toggled_secondary(SortRole::Size);
        assert_eq!(
            ViewSettingsController::current_sort(&state),
            Some(with_secondary)
        );
        assert_eq!(model_sort_of(&state), Some(with_secondary));

        ViewSettingsController::set_sort_descending(&mut state, true);
        let expected = with_secondary.with_primary_descending(true);
        assert_eq!(ViewSettingsController::current_sort(&state), Some(expected));
        assert_eq!(
            model_sort_of(&state),
            Some(expected),
            "changing only the direction keeps the secondary keys"
        );

        ViewSettingsController::set_sort_role(&mut state, SortRole::Type);
        let single = SortSpec::single(SortRole::Type, true);
        assert_eq!(ViewSettingsController::current_sort(&state), Some(single));
        assert_eq!(
            model_sort_of(&state),
            Some(single),
            "changing the role clears the secondary keys"
        );

        // Cycling is also an operation that changes the primary-key role, so it clears the
        // secondary keys.
        ViewSettingsController::toggle_secondary_sort(&mut state, SortRole::Name);
        ViewSettingsController::cycle_sort_role(&mut state, true);
        assert_eq!(
            model_sort_of(&state),
            Some(SortSpec::single(SortRole::Name, true)),
            "after Type it returns to the start of the cycle (Name), and the secondary keys are cleared"
        );
    }

    /// Adding a secondary key saves it to the config's `sort_then`, and resolving the same folder
    /// returns the same `SortSpec`.
    #[test]
    fn then_by_command_applies_and_persists_secondary() {
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use std::sync::Arc;

        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        let store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(store.clone());
        let url = active_url(&state);

        ViewSettingsController::set_sort_role(&mut state, SortRole::Type);
        ViewSettingsController::toggle_secondary_sort(&mut state, SortRole::ModifiedTime);
        ViewSettingsController::toggle_secondary_sort(&mut state, SortRole::ModifiedTime);
        let expected = SortSpec::single(SortRole::Type, false)
            .toggled_secondary(SortRole::ModifiedTime)
            .toggled_secondary(SortRole::ModifiedTime);

        use crate::domain::config::ConfigStore;
        let saved = store.load().resolved_sort(&url).expect("already saved");
        assert_eq!(saved.2, vec!["modified:desc".to_string()]);
        let role = SortRole::from_config_str(&saved.0).expect("role");
        assert_eq!(SortSpec::from_config(role, saved.1, &saved.2), expected);
        assert_eq!(model_sort_of(&state), Some(expected));
    }

    /// The command that clears secondary keys keeps the primary key and removes only the secondary
    /// keys, and the result is applied to the model.
    #[test]
    fn clear_secondary_sort_keeps_only_the_primary() {
        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        ViewSettingsController::set_sort_role(&mut state, SortRole::Size);
        ViewSettingsController::toggle_secondary_sort(&mut state, SortRole::Type);
        ViewSettingsController::toggle_secondary_sort(&mut state, SortRole::Type);
        assert_eq!(
            model_sort_of(&state).map(|s| s.secondary().to_vec()),
            Some(vec![(SortRole::Type, true)]),
            "a secondary key was added and cycled to descending (precondition)"
        );

        ViewSettingsController::clear_secondary_sort(&mut state);
        let single = SortSpec::single(SortRole::Size, false);
        assert_eq!(ViewSettingsController::current_sort(&state), Some(single));
        assert_eq!(model_sort_of(&state), Some(single));
    }

    /// The synchronous fallback for a generation mismatch (the model changed during a background
    /// sort) reapplies the whole specification, including the secondary keys and not just the
    /// primary key.
    #[test]
    fn stale_background_sort_reapplies_the_full_spec() {
        use crate::application::job_manager::{JobId, SortDoneCompletion};
        use crate::presentation::windows::window_state::RolesController;

        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let job = JobId::from_raw(9);
        let (view_id, generation) = {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_sort = Some(job);
            (tab.view_id, tab.sort_generation)
        };
        let spec = SortSpec::single(SortRole::Type, false).toggled_secondary(SortRole::Size);
        RolesController::handle_sort_done(
            &mut state,
            SortDoneCompletion {
                job_id: job,
                view_id,
                generation: generation.wrapping_add(1),
                spec,
                order: Vec::new(),
            },
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab().in_flight_sort,
            None
        );
        assert_eq!(model_sort_of(&state), Some(spec));
    }

    /// When discarding the result of a background sort addressed to a tab that has become
    /// inactive, that tab's request is discarded too (#1480). If it were kept, then when the user
    /// returns to the tab, the menu's check (the requested value) would disagree with the list
    /// still in the old order. If it has been overwritten by a later request (`in_flight_sort` is
    /// a different job), it is left alone.
    #[test]
    fn discarded_background_sort_forgets_the_request_of_its_tab() {
        use crate::application::job_manager::{JobId, SortDoneCompletion};
        use crate::presentation::windows::window_state::RolesController;
        use std::path::PathBuf;

        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        // Create the state right after a background sort was submitted (request recorded, model
        // unchanged).
        let job = JobId::from_raw(7);
        let (view_id, generation) = {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_sort = Some(job);
            (tab.view_id, tab.sort_generation)
        };
        let completion = |job_id| SortDoneCompletion {
            job_id,
            view_id,
            generation,
            spec: SortSpec::single(SortRole::Size, true),
            order: Vec::new(),
        };
        let request = |state: &WindowState| {
            state.ui.pane_manager.panes[0].tabs[0]
                .list_view
                .as_ref()
                .expect("list view")
                .note_requested_sort(SortSpec::single(SortRole::Size, true))
        };
        request(&state);
        // Move to another tab before completion.
        let other = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from(r"C:\other")));
        state.ui.pane_manager.panes[0].set_active_tab_index(other);

        // The completion of an old, already overwritten job does not clear the later request.
        RolesController::handle_sort_done(&mut state, completion(JobId::from_raw(6)));
        let tab = &state.ui.pane_manager.panes[0].tabs[0];
        assert_eq!(tab.in_flight_sort, Some(job));
        assert_eq!(
            tab.list_view.as_ref().map(|lv| lv.current_sort()),
            Some(SortSpec::single(SortRole::Size, true))
        );

        RolesController::handle_sort_done(&mut state, completion(job));
        let tab = &state.ui.pane_manager.panes[0].tabs[0];
        assert_eq!(tab.in_flight_sort, None);
        assert_eq!(
            tab.list_view.as_ref().map(|lv| lv.current_sort()),
            Some(SortSpec::single(SortRole::Name, false)),
            "the request is discarded, and the check returns to the model's actual order"
        );
    }

    // ─── Natural-order sort (#1357) ────────────────────────────────────────

    /// The switch of natural order reaches **the lists of inactive tabs too**.
    ///
    /// Each tab has its own model for its list. If only the active tab were switched, background
    /// tabs would remain in the old mode's order. The substance of the reordering is verified on
    /// the `FileItemModel::set_natural_sort` side, so here we look at "which tabs it reached".
    #[test]
    fn apply_natural_sort_reaches_every_tab() {
        use crate::application::name_sort::NaturalSortGuard;
        use crate::tests::mocks::ui_mock::MockListView;
        use std::path::PathBuf;

        let _guard = NaturalSortGuard::set(false);
        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let hidden = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from("C:\\other")));
        let mock = MockListView::new();
        let hidden_calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].tabs[hidden].list_view = Some(Box::new(mock));

        assert!(ViewSettingsController::apply_natural_sort(&mut state, true));
        assert!(
            hidden_calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "set_natural_sort(true)"),
            "it reaches the lists of background tabs too"
        );

        assert!(
            !ViewSettingsController::apply_natural_sort(&mut state, true),
            "false with no action for the same value"
        );
    }

    /// The settings OK is delivered to all windows, and the flag is one per process. Even after
    /// the first window has flipped the flag, natural order reaches the tabs of the second window
    /// (returning early by comparing with the flag would make the second window not reflect it,
    /// #2384).
    #[test]
    fn natural_sort_reaches_the_second_window_too() {
        use crate::application::name_sort::NaturalSortGuard;
        use crate::tests::mocks::ui_mock::MockListView;

        let _guard = NaturalSortGuard::set(false);
        let mut first = create_test_state();
        let mut second = create_test_state();
        seed(&mut second, 5, 5);
        let mock = MockListView::new();
        let calls = mock.calls.clone();
        second.ui.pane_manager.panes[0].tabs[0].list_view = Some(Box::new(mock));

        assert!(ViewSettingsController::apply_natural_sort(&mut first, true));
        assert!(
            ViewSettingsController::apply_natural_sort(&mut second, true),
            "true because the second window has not reflected it yet, even though the first window already flipped the flag"
        );
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "set_natural_sort(true)"),
            "it reaches the lists of the second window's tabs"
        );
        assert!(
            !ViewSettingsController::apply_natural_sort(&mut second, true),
            "false if already reflected"
        );
    }

    /// A window whose natural order has not changed does not re-sort all items on every OK (the
    /// `applied_view` starts from the flag; if it were fixed at false, a window with the flag on
    /// would re-sort needlessly).
    #[test]
    fn unchanged_natural_sort_does_not_resort_the_window() {
        use crate::application::name_sort::NaturalSortGuard;
        use crate::tests::mocks::ui_mock::MockListView;

        let _guard = NaturalSortGuard::set(true);
        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let mock = MockListView::new();
        let calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].tabs[0].list_view = Some(Box::new(mock));
        let before = state.ui.pane_manager.panes[0].tabs[0].sort_generation;

        assert!(!ViewSettingsController::apply_natural_sort(
            &mut state, true
        ));
        assert!(
            !calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.starts_with("set_natural_sort")),
            "it is reflected into the list even though nothing changed"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[0].sort_generation, before,
            "the generation is not advanced either"
        );
    }

    /// Even if this window has already applied it, the flag is set again to `want` (#2384). The
    /// flag is shared across windows, so if this window's OK arrives after another window handled
    /// the opposite value, the applied value and the flag disagree. If it were set after the early
    /// return, the flag would remain `!want`, and models created afterward would be in the old
    /// mode.
    #[test]
    fn flags_follow_want_even_when_the_window_already_applied_it() {
        use crate::application::name_sort::{self, NaturalSortGuard};
        use crate::presentation::itemviews::item_list_view::{self, AutoFitGuard};

        let _natural = NaturalSortGuard::set(false);
        let _fit = AutoFitGuard::set(false);
        let mut state = create_test_state();
        state.ui.applied_view.natural_sort = true;
        state.ui.applied_view.auto_fit_columns = true;

        assert!(!ViewSettingsController::apply_natural_sort(
            &mut state, true
        ));
        assert!(
            name_sort::natural_sort_enabled(),
            "the natural-order flag returns to want"
        );
        assert!(!ViewSettingsController::apply_auto_fit_columns(
            &mut state, true
        ));
        assert!(
            item_list_view::auto_fit_columns_enabled(),
            "the auto-fit flag returns to want"
        );
    }

    // ─── Always auto-fit (#1829) ───────────────────────────────────────────

    /// A window whose always-auto-fit has not changed does not fire a refit at all tabs on every
    /// OK (the `applied_view` starts from the flag; if it were fixed at false, a window with the
    /// flag on would call `request_auto_fit` every time).
    #[test]
    fn unchanged_auto_fit_does_not_refit_the_window() {
        use crate::presentation::itemviews::item_list_view::AutoFitGuard;
        use crate::tests::mocks::ui_mock::MockListView;

        let _guard = AutoFitGuard::set(true);
        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let mock = MockListView::new();
        let calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].tabs[0].list_view = Some(Box::new(mock));

        assert!(!ViewSettingsController::apply_auto_fit_columns(
            &mut state, true
        ));
        assert!(
            !calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "request_auto_fit"),
            "a refit is requested even though nothing changed"
        );
    }

    /// The switch to on reaches **the lists of inactive tabs too**.
    ///
    /// Each tab has its own view for its list. If only the active tab were refit, background tabs
    /// would remain at the old widths even though the setting was turned on, and even switching to
    /// such a tab would not fit them (because the contents do not change).
    #[test]
    fn turning_auto_fit_on_reaches_every_tab() {
        use crate::presentation::itemviews::item_list_view::AutoFitGuard;
        use crate::tests::mocks::ui_mock::MockListView;
        use std::path::PathBuf;

        let _guard = AutoFitGuard::set(false);
        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let hidden = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from("C:\\other")));
        let mock = MockListView::new();
        let hidden_calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].tabs[hidden].list_view = Some(Box::new(mock));

        assert!(ViewSettingsController::apply_auto_fit_columns(
            &mut state, true
        ));
        assert!(
            hidden_calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "request_auto_fit"),
            "it reaches the lists of background tabs too"
        );
        assert!(
            !ViewSettingsController::apply_auto_fit_columns(&mut state, true),
            "false with no action for the same value"
        );
    }

    /// Returning to off re-fetches the saved column widths (#834) **of the folder the tab is
    /// currently in**.
    ///
    /// The widths while on are determined from the contents and are not in the config
    /// (`stage_pending_widths` stops saving them), so merely lowering the flag would leave them
    /// "stuck at the fitted widths, not returning until the next navigation" — exactly the failure
    /// the doc takes care to describe. **The code compiles even if the whole re-fetch loop is
    /// deleted**, so it is pinned down here.
    ///
    /// It also checks that the current folder differs per tab (if the widths of another folder
    /// were handed to a background tab, the widths would look unfamiliar at the moment of
    /// switching to it).
    #[test]
    fn turning_auto_fit_off_restores_each_tab_saved_widths() {
        use crate::domain::config::ConfigStore;
        use crate::presentation::itemviews::item_list_view::AutoFitGuard;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use crate::tests::mocks::ui_mock::MockListView;
        use std::path::PathBuf;
        use std::sync::Arc;

        let _guard = AutoFitGuard::set(true);
        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let hidden = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from("C:\\other")));
        let mock = MockListView::new();
        let hidden_calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].tabs[hidden].list_view = Some(Box::new(mock));

        // Save widths only for the background tab's folder.
        let store = Arc::new(RecordingConfigStore::new());
        let hidden_url = state.ui.pane_manager.panes[0].tabs[hidden]
            .navigator
            .get_current_path()
            .to_canonical_url();
        {
            let mut config = store.load();
            config.set_folder_column_widths(
                hidden_url,
                std::collections::BTreeMap::from([("name".to_string(), 321)]),
            );
            store.save(&config).expect("cannot save");
        }
        state.services.config_repository = Some(store.clone());

        assert!(ViewSettingsController::apply_auto_fit_columns(
            &mut state, false
        ));

        let calls = hidden_calls.lock().unwrap().clone();
        assert!(
            calls
                .iter()
                .any(|c| c.starts_with("apply_saved_column_widths") && c.contains("\"name\": 321")),
            "after returning to off, the saved widths of that tab's folder were not re-fetched: {calls:?}"
        );
    }

    /// The switch of automatic column hiding reaches **the lists of inactive tabs too** (#1422).
    #[test]
    fn applying_auto_hide_reaches_every_tab() {
        use crate::presentation::itemviews::item_list_view::AutoHideGuard;
        use crate::tests::mocks::ui_mock::MockListView;
        use std::path::PathBuf;

        let _guard = AutoHideGuard::set(true);
        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let hidden = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from(r"C:\other")));
        let mock = MockListView::new();
        let hidden_calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].tabs[hidden].list_view = Some(Box::new(mock));

        assert!(ViewSettingsController::apply_auto_hide_columns(
            &mut state, false
        ));
        assert!(
            hidden_calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "refresh_column_layout"),
            "it reaches the lists of background tabs too"
        );
    }

    /// A settings change is delivered to all windows and passes through here once per window
    /// (#798). The flag is one per process, so **the second window is always called with "the same
    /// value"** — and it still reaches the lists (#1422). Returning early on the difference would
    /// switch the column layout of only the window processed first.
    #[test]
    fn applying_auto_hide_reaches_the_second_window_too() {
        use crate::presentation::itemviews::item_list_view::AutoHideGuard;
        use crate::tests::mocks::ui_mock::MockListView;

        let _guard = AutoHideGuard::set(true);
        let mut first = create_test_state();
        seed(&mut first, 5, 5);
        let mut second = create_test_state();
        seed(&mut second, 5, 5);
        let mock = MockListView::new();
        let second_calls = mock.calls.clone();
        second.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));

        assert!(
            ViewSettingsController::apply_auto_hide_columns(&mut first, false),
            "the flag switches in the first window"
        );
        assert!(
            !ViewSettingsController::apply_auto_hide_columns(&mut second, false),
            "in the second window the flag already has the same value"
        );
        assert!(
            second_calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "refresh_column_layout"),
            "it reaches the second window's lists even with the same value"
        );
    }

    /// Always-auto-fit on also reaches the tabs of the second window after the first window has
    /// flipped the flag (#2384).
    #[test]
    fn turning_auto_fit_on_reaches_the_second_window_too() {
        use crate::presentation::itemviews::item_list_view::AutoFitGuard;
        use crate::tests::mocks::ui_mock::MockListView;

        let _guard = AutoFitGuard::set(false);
        let mut first = create_test_state();
        let mut second = create_test_state();
        seed(&mut second, 5, 5);
        let mock = MockListView::new();
        let calls = mock.calls.clone();
        second.ui.pane_manager.panes[0].tabs[0].list_view = Some(Box::new(mock));

        assert!(ViewSettingsController::apply_auto_fit_columns(
            &mut first, true
        ));
        assert!(ViewSettingsController::apply_auto_fit_columns(
            &mut second,
            true
        ));
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "request_auto_fit"),
            "the refit reaches the second window's tabs"
        );
    }

    /// On the side that returns to off, the re-fetch of saved widths also runs in the second
    /// window (#2384).
    #[test]
    fn turning_auto_fit_off_reaches_the_second_window_too() {
        use crate::presentation::itemviews::item_list_view::AutoFitGuard;
        use crate::tests::mocks::ui_mock::MockListView;

        let _guard = AutoFitGuard::set(true);
        let mut first = create_test_state();
        let mut second = create_test_state();
        seed(&mut second, 5, 5);
        let mock = MockListView::new();
        let calls = mock.calls.clone();
        second.ui.pane_manager.panes[0].tabs[0].list_view = Some(Box::new(mock));
        second.services.config_repository = Some(std::sync::Arc::new(
            crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore::new(),
        ));

        assert!(ViewSettingsController::apply_auto_fit_columns(
            &mut first, false
        ));
        assert!(ViewSettingsController::apply_auto_fit_columns(
            &mut second,
            false
        ));
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.starts_with("apply_saved_column_widths(")),
            "the re-fetch of saved widths reaches the second window's tabs"
        );
    }

    /// The switch of natural order advances each tab's `sort_generation`.
    ///
    /// A background sort in progress (#540 route B) computed its order from a snapshot of the
    /// keys from **before** the switch. If the generation were left alone, the completion
    /// notification would be regarded as generation-matched and the order from the old comparison
    /// rule would be laid over the model with the new keys (the generation guard of
    /// `handle_sort_done` would be passed through).
    #[test]
    fn apply_natural_sort_invalidates_in_flight_background_sorts() {
        use crate::application::job_manager::JobId;
        use crate::application::name_sort::NaturalSortGuard;
        use std::path::PathBuf;

        let _guard = NaturalSortGuard::set(false);
        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let hidden = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from("C:\\other")));

        // Create the state right after a background sort was submitted.
        let job = JobId::from_raw(3);
        for tab in &mut state.ui.pane_manager.panes[0].tabs {
            tab.in_flight_sort = Some(job);
        }
        let before: Vec<u64> = state.ui.pane_manager.panes[0]
            .tabs
            .iter()
            .map(|t| t.sort_generation)
            .collect();

        assert!(ViewSettingsController::apply_natural_sort(&mut state, true));

        for (i, tab) in state.ui.pane_manager.panes[0].tabs.iter().enumerate() {
            assert_ne!(
                tab.sort_generation, before[i],
                "the generation of tab {i} did not advance (the order from the old keys would be laid over)"
            );
            assert_eq!(
                tab.in_flight_sort,
                Some(job),
                "the request itself is not dropped (it is reapplied synchronously on the generation mismatch)"
            );
        }
        let _ = hidden;
    }

    /// Choosing an icon size from the menu saves **both the display mode and the size** to that
    /// folder and also applies them to the view (#883).
    ///
    /// If only the size were saved and the display mode forgotten, a folder where "Large Icons"
    /// was chosen while showing details would open next time still in details, with only the
    /// chosen size not taking effect. Conversely, if it were not applied to the view, it would be
    /// saved but the screen being viewed now would not change.
    #[test]
    fn choosing_an_icon_size_applies_and_persists_both_the_mode_and_the_size() {
        use crate::presentation::itemviews::item_list_view::{IconSize, ViewMode};
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use std::sync::Arc;

        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        let store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(store.clone());
        let url = active_url(&state);

        assert!(ViewSettingsController::set_icon_size(
            &mut state,
            IconSize::ExtraLarge
        ));

        // View side: it switched from details to the grid, and the step is applied.
        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("list view");
        assert_eq!(lv.view_mode(), Some(ViewMode::Grid));
        assert_eq!(lv.icon_size(), Some(IconSize::ExtraLarge));

        // Config side: both are in the entry for the same folder.
        let saved = {
            use crate::domain::config::ConfigStore;
            store.load()
        };
        assert_eq!(saved.resolved_view_mode(&url), Some("grid".to_string()));
        assert_eq!(
            saved.resolved_icon_size(&url),
            Some("extra-large".to_string())
        );
        // The saved value returns as is to the step through the resolution route on revisit
        // (#478).
        assert_eq!(
            saved
                .resolved_icon_size(&url)
                .as_deref()
                .and_then(IconSize::from_config_str),
            Some(IconSize::ExtraLarge)
        );
    }

    /// The Ctrl+wheel route (already applied on the view side) performs the same save as the menu
    /// route (#883).
    ///
    /// If the save were written per entry point, one of them would surely be dropped, so this pins
    /// down that both routes go through the same `set_display_ladder`. Because
    /// `already_applied = true`, it is not reapplied to the view.
    #[test]
    fn the_wheel_path_persists_without_reapplying_to_the_view() {
        use crate::presentation::itemviews::item_list_view::{IconSize, ViewMode};
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use std::sync::Arc;

        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        let store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(store.clone());
        let url = active_url(&state);

        assert!(ViewSettingsController::set_display_ladder(
            &mut state,
            0,
            ViewMode::Grid,
            IconSize::Large,
            true,
        ));

        let saved = {
            use crate::domain::config::ConfigStore;
            store.load()
        };
        assert_eq!(saved.resolved_view_mode(&url), Some("grid".to_string()));
        assert_eq!(saved.resolved_icon_size(&url), Some("large".to_string()));
        // The view has not been touched (on the wheel route the view has already applied it
        // itself first).
        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("list view");
        assert_eq!(
            lv.icon_size(),
            Some(IconSize::Medium),
            "it must not be reapplied to the view when already_applied"
        );
    }

    /// Choosing a group-by role from the menu applies it to the view, and the same value is saved
    /// to the folder (#880).
    ///
    /// If it only saved without applying to the view, it would "not take effect until next open";
    /// conversely, if it only applied without saving, it would "revert on revisit". As with #883,
    /// this pins down that both go through one entry point.
    #[test]
    fn choosing_a_group_role_applies_and_persists_it() {
        use crate::application::item_model::SortRole;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use std::sync::Arc;

        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        let store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(store.clone());
        let url = active_url(&state);

        ViewSettingsController::set_group_role(&mut state, Some(SortRole::Type));

        assert_eq!(
            ViewSettingsController::current_group_role(&state),
            Some(SortRole::Type),
            "it is applied to the view (the menu's check reads from here)"
        );
        let saved = {
            use crate::domain::config::ConfigStore;
            store.load()
        };
        assert_eq!(saved.resolved_group_role(&url), Some("type".to_string()));
        // The saved value returns as is to the role through the resolution route on revisit
        // (#478).
        assert_eq!(
            saved
                .resolved_group_role(&url)
                .as_deref()
                .and_then(SortRole::from_config_str),
            Some(SortRole::Type)
        );
    }

    /// Changing the group-by role also rebuilds the visible set of `roles_updater` (#880).
    ///
    /// The position in `entry.items` is used as is as the visible index for choosing the
    /// resolution targets, so without going through here the screen rows and the resolution
    /// targets of Icon/Thumbnail/SyncStatus drift apart. The implementation (`set_visible_items`)
    /// and the wiring (being called from `ViewSettingsController`) are separate things, so the
    /// wiring side is pinned down here.
    ///
    /// The observation is made as "move the window far away and then change the role, and the
    /// rows of that window get submitted". If the resync is dropped, `update_viewport` itself does
    /// not run, and the rows at the destination of the move stay unsubmitted.
    #[test]
    fn changing_the_group_role_resyncs_the_roles_updater_viewport() {
        use crate::application::item_model::SortRole;
        use crate::presentation::windows::window_state::pane_test_support::icon_role_submitted;

        let mut state = create_test_state();
        let viewport = {
            let items: Vec<crate::domain::FileItem> =
                (0..60).map(|i| mk_item(&format!("f{i}.txt"))).collect();
            crate::presentation::windows::window_state::pane_test_support::seed_list_with_viewport(
                &mut state, items, 5,
            )
        };
        assert!(
            !icon_role_submitted(&state, 50),
            "the initial window is at the top, so row 50 has not been submitted (precondition)"
        );

        // Move only the view's window far away (without notifying the parent, i.e. the state
        // where the resync has not run yet).
        *viewport.lock().unwrap() = Some((50, 55));

        ViewSettingsController::set_group_role(&mut state, Some(SortRole::Type));
        assert!(
            icon_role_submitted(&state, 50),
            "a role change rebuilds the visible set and resubmits for the current window"
        );
    }

    /// Choosing "no grouping" clears it in the view, and **the clear is saved too** (#880).
    ///
    /// When grouping is on in the global default, an implementation that clears by deleting the
    /// key would revert on revisit.
    #[test]
    fn choosing_no_grouping_clears_the_view_and_persists_the_clear() {
        use crate::application::item_model::SortRole;
        use crate::domain::config::GROUP_ROLE_NONE;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use std::sync::Arc;

        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        let store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(store.clone());
        let url = active_url(&state);

        ViewSettingsController::set_group_role(&mut state, Some(SortRole::Name));
        ViewSettingsController::set_group_role(&mut state, None);

        assert_eq!(ViewSettingsController::current_group_role(&state), None);
        let saved = {
            use crate::domain::config::ConfigStore;
            store.load()
        };
        assert_eq!(
            saved.resolved_group_role(&url),
            Some(GROUP_ROLE_NONE.to_string()),
            "the clear is saved explicitly too"
        );
    }

    /// Choosing a grid icon size raises the thumbnail-generation gate (#883 / #535). If this is
    /// dropped when entering from the details display, the cells get bigger but thumbnails never
    /// appear.
    #[test]
    fn choosing_an_icon_size_from_details_enables_the_thumbnail_gate() {
        use crate::presentation::itemviews::item_list_view::IconSize;
        use crate::presentation::windows::window_state::pane_test_support::thumbnail_role_submitted;

        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        assert!(
            !thumbnail_role_submitted(&state, 0),
            "thumbnails are not submitted in the details display"
        );
        ViewSettingsController::set_icon_size(&mut state, IconSize::Large);
        assert!(
            thumbnail_role_submitted(&state, 0),
            "once switched to the grid, thumbnails are submitted for the visible rows"
        );
    }

    /// By default there is no "Status" column, so the resolution of sync status is not submitted
    /// (#1105). It is a column that opens the shell's property store for every item, so not
    /// running by default is the requirement itself.
    #[test]
    fn sync_status_is_not_resolved_without_the_status_column() {
        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        assert!(
            !sync_status_role_submitted(&state, 0),
            "the default visible columns have no \"Status\" column, so nothing is submitted"
        );
    }

    /// The "Created" column (#1500) can be shown and hidden from the header menu, and the
    /// visible set is saved to the folder. It does not appear by default, so both directions of
    /// showing and hiding are measured.
    ///
    /// The save key is `"created"` from `ColumnId::as_str()`, and if it changes, the column
    /// settings of existing configs can no longer be read — the string itself is pinned down here.
    #[test]
    fn toggling_the_created_column_applies_and_persists_it() {
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use std::sync::Arc;

        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        let store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(store.clone());
        let url = active_url(&state);

        let visible = |state: &WindowState| {
            state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_ref()
                .expect("details view")
                .visible_columns()
        };
        assert!(
            !visible(&state).contains(&columns::CREATED),
            "the default visible columns have no \"Created\" column (precondition)"
        );

        ViewSettingsController::toggle_column(&mut state, columns::CREATED);
        assert!(
            visible(&state).contains(&columns::CREATED),
            "applied to the view"
        );
        let saved = {
            use crate::domain::config::ConfigStore;
            store.load()
        };
        let cols = saved
            .resolved_visible_columns(&url)
            .expect("the column settings are saved");
        assert!(
            cols.contains(&"created".to_string()),
            "saved value: {cols:?}"
        );

        // Pressing it again removes it, and the set without it is saved (preventing "removed but
        // comes back").
        ViewSettingsController::toggle_column(&mut state, columns::CREATED);
        assert!(!visible(&state).contains(&columns::CREATED));
        let saved = {
            use crate::domain::config::ConfigStore;
            store.load()
        };
        let cols = saved
            .resolved_visible_columns(&url)
            .expect("column settings");
        assert!(
            !cols.contains(&"created".to_string()),
            "saved value: {cols:?}"
        );
    }

    /// Adding the "Status" column immediately submits the resolution of sync status for the
    /// visible range (#1105). Without resubmitting right after the column toggle, the values are
    /// not filled in until the folder is reopened.
    #[test]
    fn toggling_the_status_column_on_submits_sync_status_for_visible_rows() {
        let mut state = create_test_state();
        seed(&mut state, 20, 5);
        ViewSettingsController::toggle_column(&mut state, columns::STATUS);
        assert!(
            sync_status_role_submitted(&state, 0),
            "submitted for the visible rows right after the column is added"
        );
    }

    /// Removing the "Status" column stops submissions for rows that become newly visible from then
    /// on (#1105).
    #[test]
    fn toggling_the_status_column_off_stops_new_submissions() {
        let mut state = create_test_state();
        seed(&mut state, 60, 5);
        ViewSettingsController::toggle_column(&mut state, columns::STATUS);
        assert!(sync_status_role_submitted(&state, 0));

        ViewSettingsController::toggle_column(&mut state, columns::STATUS);
        // Scroll far away to create "rows that become newly visible".
        if let Some(lv) = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
        {
            lv.ensure_visible(50);
        }
        RolesController::update_roles_viewport_for_active_tab(&mut state, 0);
        assert!(
            !sync_status_role_submitted(&state, 50),
            "rows made visible after the column was removed are not submitted"
        );
    }

    /// The grid display has no columns, so the resolution of sync status is stopped. Returning to
    /// details resumes it (#1105).
    #[test]
    fn grid_mode_suspends_sync_status_and_list_mode_resumes_it() {
        use crate::presentation::itemviews::item_list_view::ViewMode;
        let mut state = create_test_state();
        seed(&mut state, 60, 5);
        ViewSettingsController::toggle_column(&mut state, columns::STATUS);

        // Details -> grid. Rows that become newly visible from then on are not submitted.
        assert!(ViewSettingsController::toggle_content_view_mode(&mut state));
        if let Some(lv) = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
        {
            assert_eq!(lv.view_mode(), Some(ViewMode::Grid));
            lv.ensure_visible(50);
        }
        RolesController::update_roles_viewport_for_active_tab(&mut state, 0);
        assert!(
            !sync_status_role_submitted(&state, 50),
            "the grid has no columns, so nothing is submitted"
        );

        // Grid -> details. The "Status" column in the visible set is kept, so it resumes.
        assert!(!ViewSettingsController::toggle_content_view_mode(
            &mut state
        ));
        RolesController::update_roles_viewport_for_active_tab(&mut state, 0);
        assert!(
            sync_status_role_submitted(&state, 50),
            "returning to details resumes it according to the \"Status\" column in the visible set"
        );
    }

    #[test]
    fn toggle_show_hidden_sets_transient_override_in_search() {
        // #835 P2: A toggle on search results (search://) is not persisted to the config, and a
        // transient override keyed by URL is put on the tab. In the refresh right after,
        // request_navigation uses it.
        let mut state = create_test_state();
        let search = VirtualPath::from_string("search://file:///C:/pics?q=report");
        assert!(search.search_base().is_some(), "search:// was constructed");
        let url = search.to_canonical_url();
        let pane = &mut state.ui.pane_manager.panes[0];
        let idx = pane.add_tab(search);
        pane.set_active_tab_index(idx);

        // Toggle from the default (config unset = false) -> override=(url, true) is set.
        let next = ViewSettingsController::toggle_show_hidden(&mut state);
        assert!(next, "inverting from false gives true");
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .show_hidden_override,
            Some((url, true)),
            "a toggle on search results puts a URL-keyed transient override"
        );
    }

    #[test]
    fn toggle_global_hide_flips_the_session_flag_and_relists_every_pane() {
        // #1457: Inverts the session-only flag and re-lists all panes. It does not touch the
        // config (it does not panic even for a state whose `config_repository` is `None`).
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        assert!(
            !state.ui.global_hide.is_suspended(),
            "precondition: the default is not suspended"
        );
        let in_flight = |state: &WindowState| {
            state
                .ui
                .pane_manager
                .panes
                .iter()
                .all(|p| p.active_tab().in_flight_listing.is_some())
        };
        assert!(
            !in_flight(&state),
            "precondition: no listing has been submitted yet"
        );

        let suspended =
            ViewSettingsController::toggle_global_hide(&mut state, HWND(std::ptr::null_mut()));
        assert!(suspended, "inverting from false gives true (suspended)");
        assert!(state.ui.global_hide.is_suspended());
        // The value of the toggle is that "the list changes". Looking only at the flag would stay
        // green even if the re-listing loop were deleted.
        assert!(in_flight(&state), "a re-listing is submitted to all panes");

        let suspended =
            ViewSettingsController::toggle_global_hide(&mut state, HWND(std::ptr::null_mut()));
        assert!(!suspended, "once more gives false (back to the original)");
        assert!(!state.ui.global_hide.is_suspended());
    }

    #[test]
    fn current_show_hidden_uses_search_transient_override() {
        // #1266: The menu's check comes from this read. For search results, the transient
        // override matching the URL takes precedence over the config resolution (preventing the
        // check from failing to appear right after a toggle).
        let mut state = create_test_state();
        let search = VirtualPath::from_string("search://file:///C:/pics?q=report");
        let url = search.to_canonical_url();
        let pane = &mut state.ui.pane_manager.panes[0];
        let idx = pane.add_tab(search);
        pane.set_active_tab_index(idx);

        assert!(
            !ViewSettingsController::current_show_hidden(&state),
            "with no override set, the config resolution applies (default false)"
        );

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .show_hidden_override = Some((url, true));
        assert!(
            ViewSettingsController::current_show_hidden(&state),
            "an override matching the URL takes precedence over the config resolution"
        );

        // A leftover for a different URL has no effect (the narrowing by URL key works).
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .show_hidden_override = Some(("search://other?q=x".to_string(), true));
        assert!(
            !ViewSettingsController::current_show_hidden(&state),
            "an override with a different URL is ignored"
        );
    }

    #[test]
    fn toggle_show_hidden_flips_current_show_hidden() {
        // #1266: The source value that the toggle inverts and the menu's check mark share the same
        // read. If this drifts, it becomes "pressing it does not check it even though it is
        // unchecked (it is already treated as true)".
        let mut state = create_test_state(); // The active one is C:\ (an ordinary folder)
        let before = ViewSettingsController::current_show_hidden(&state);
        let next = ViewSettingsController::toggle_show_hidden(&mut state);
        assert_eq!(
            next, !before,
            "the return value of the toggle is the inversion of the current value"
        );
    }

    #[test]
    fn toggle_show_hidden_clears_transient_override_on_normal_folder() {
        // A toggle on an ordinary folder is persisted to the config, and clears a transient left
        // over from an earlier search.
        let mut state = create_test_state(); // The active one is C:\ (an ordinary folder)
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .show_hidden_override = Some(("search://stale?q=x".to_string(), true));

        let next = ViewSettingsController::toggle_show_hidden(&mut state);
        assert!(next, "inverting from false gives true");
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .show_hidden_override,
            None,
            "a toggle on an ordinary folder clears the transient"
        );
    }

    // ─── Return to defaults (#1492) ────────────────────────────────────────

    /// Looks **synchronously** at "whether a navigation (re-listing) was started". Submitting the
    /// listing job is asynchronous, so checking "has not arrived" with `try_recv` would be a mere
    /// race (#1690).
    fn listing_in_flight(state: &WindowState) -> bool {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .is_some()
    }

    /// Sets up a store with per-folder settings for all 7 items stacked on the active folder.
    fn store_with_full_entry(
        state: &mut WindowState,
    ) -> std::sync::Arc<
        crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore,
    > {
        use crate::domain::config::{AppConfig, GROUP_ROLE_NONE, ViewProperties};
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use std::collections::BTreeMap;
        use std::sync::Arc;

        let url = active_url(state);
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([
                (
                    url,
                    ViewProperties {
                        view_mode: Some("grid".to_string()),
                        icon_size: Some("extra-large".to_string()),
                        sort_role: Some("size".to_string()),
                        sort_descending: Some(true),
                        show_hidden: Some(true),
                        visible_columns: Some(vec!["name".to_string(), "size".to_string()]),
                        column_widths: Some(BTreeMap::from([("name".to_string(), 480)])),
                        sort_then: None,
                        // Sentinel (the explicit save of "no grouping"). An implementation that
                        // keeps the key does not return to the default.
                        group_role: Some(GROUP_ROLE_NONE.to_string()),
                    },
                ),
                (
                    "C:\\other".to_string(),
                    ViewProperties {
                        view_mode: Some("grid".to_string()),
                        ..Default::default()
                    },
                ),
            ])),
            view_defaults: Some(ViewProperties {
                group_role: Some("type".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let store = Arc::new(RecordingConfigStore(std::sync::Mutex::new(config)));
        state.services.config_repository = Some(store.clone());
        store
    }

    /// Returning to defaults removes only that folder's entry and **starts a re-listing**
    /// (#1492).
    ///
    /// The re-listing is the crux. The hidden-file display changes the item set itself, so it does
    /// not return by writing values back to the view. If only "the save was removed" were checked
    /// here, an implementation that leaves the screen with the old settings would slip through.
    #[test]
    fn resetting_a_folder_drops_its_entry_and_re_enumerates() {
        use crate::domain::config::ConfigStore;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let mut state = create_test_state();
        let store = store_with_full_entry(&mut state);
        let url = active_url(&state);
        let requested = attach_listing_job_manager(&mut state);

        assert!(ViewSettingsController::reset_folder_view(&mut state));

        let saved = store.load();
        assert_eq!(
            saved.folder_view(&url),
            None,
            "this folder's entry is removed"
        );
        // The grouping that the sentinel had suppressed returns to the global default (an
        // implementation that keeps the key would stay at "none").
        assert_eq!(
            saved.resolved_group_role(&url),
            Some("type".to_string()),
            "after removal it falls to the global default"
        );
        assert_eq!(
            saved.resolved_view_mode("C:\\other"),
            Some("grid".to_string()),
            "other folders' per-folder settings are not caught up"
        );
        assert!(
            saved.view_defaults.is_some(),
            "the global default is not caught up either"
        );

        assert!(listing_in_flight(&state), "a re-listing should start");
        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("a listing request for the current folder should be submitted");
        assert_eq!(
            path.to_canonical_url(),
            url,
            "the folder re-listed is the current folder"
        );
    }

    /// For a folder with no per-folder settings, neither saving nor re-listing happens (#1492).
    ///
    /// If "there is nothing to reset" were papered over with a re-listing, listing I/O would run
    /// on every press. This stops an implementation that makes only the return value false and
    /// continues the processing.
    #[test]
    fn resetting_a_folder_without_saved_settings_does_nothing() {
        use crate::domain::config::{AppConfig, ConfigStore, ViewProperties};
        use crate::presentation::windows::window_state::pane_test_support::{
            RecordingConfigStore, attach_listing_job_manager,
        };
        use std::collections::BTreeMap;
        use std::sync::Arc;

        let mut state = create_test_state();
        let config = AppConfig {
            folder_views: Some(BTreeMap::from([(
                "C:\\other".to_string(),
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        let store = Arc::new(RecordingConfigStore(std::sync::Mutex::new(config)));
        state.services.config_repository = Some(store.clone());
        let _requested = attach_listing_job_manager(&mut state);

        assert!(!ViewSettingsController::reset_folder_view(&mut state));

        assert!(!listing_in_flight(&state), "no re-listing is started");
        assert_eq!(
            store.load().resolved_view_mode("C:\\other"),
            Some("grid".to_string()),
            "other folders' entries remain"
        );
    }

    /// If saving fails, it is not treated as a success and no re-listing happens (#1492).
    ///
    /// Re-listing although the entry has not been removed would re-read the same settings and the
    /// screen would not change. It is cut off here so as not to silently create "reset but did
    /// not return".
    #[test]
    fn a_failed_save_does_not_re_enumerate() {
        use crate::domain::config::{AppConfig, ConfigStore, ViewProperties};
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use std::collections::BTreeMap;
        use std::sync::Arc;

        struct FailingSaveStore(AppConfig);
        impl ConfigStore for FailingSaveStore {
            fn load(&self) -> AppConfig {
                self.0.clone()
            }
            fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
                Err("disk full".into())
            }
        }

        let mut state = create_test_state();
        let url = active_url(&state);
        state.services.config_repository = Some(Arc::new(FailingSaveStore(AppConfig {
            folder_views: Some(BTreeMap::from([(
                url,
                ViewProperties {
                    view_mode: Some("grid".to_string()),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        })));
        let _requested = attach_listing_job_manager(&mut state);

        assert!(!ViewSettingsController::reset_folder_view(&mut state));
        assert!(
            !listing_in_flight(&state),
            "no re-listing if it could not be saved"
        );
    }

    /// Even if the re-listing after a reset **completes without any partial**, the display mode,
    /// icon size and visible columns return to the defaults (PR#1815 review P2).
    ///
    /// The first streaming batch (`handle_list_dir_partial`) is an optional optimization, and
    /// there can be a FS that never calls `push_batch`. This goes through only the completion
    /// route (`apply_items_to_pane`) and pins down that `seed_roles_updater_for_pane` at its end
    /// re-resolves the saved values and applies them to the view. This invariant belongs to
    /// #535/#836/#883, but **no test covered it** — the reset entrusts everything to the single
    /// route of re-listing, so if this breaks, it becomes "the entry is removed and the success
    /// toast appears, yet the screen stays with the old settings".
    #[test]
    fn the_completion_after_a_reset_restores_defaults_without_any_partial_batch() {
        use crate::presentation::itemviews::columns;
        use crate::presentation::itemviews::item_list_view::{IconSize, ViewMode};
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let mut state = create_test_state();
        seed(&mut state, 5, 5);
        let _store = store_with_full_entry(&mut state);
        let _requested = attach_listing_job_manager(&mut state);

        // The state the user is looking at = grid, extra large, and only name and size, as in the
        // saved values.
        {
            let lv = state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_ref()
                .expect("list view");
            lv.set_view_mode(ViewMode::Grid);
            let _ = lv.set_icon_size(IconSize::ExtraLarge);
            lv.set_visible_columns(Some(vec![columns::NAME, columns::SIZE]));
        }

        assert!(ViewSettingsController::reset_folder_view(&mut state));

        // Feed only the completion without ever passing a partial (the merge point of
        // `handle_list_dir_complete`).
        let items: Vec<crate::domain::FileItem> =
            (0..5).map(|i| mk_item(&format!("f{i}.txt"))).collect();
        DirectoryListingController::apply_items_to_pane(&mut state, 0, items, None, true)
            .expect("the completion route goes through");

        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("list view");
        assert_eq!(
            lv.view_mode(),
            Some(ViewMode::List),
            "the display mode returns to the default"
        );
        assert_eq!(
            lv.icon_size(),
            Some(IconSize::default()),
            "the icon size returns to the default"
        );
        assert_eq!(
            lv.visible_columns(),
            columns::default_columns().collect::<Vec<_>>(),
            "the visible columns return to the default"
        );
    }

    /// For search results (`search://`), all that can be reset is the hidden-file display that was
    /// temporarily toggled for that search result (#1492). They have no per-folder save
    /// (`persist_*` returns early), so what can be cleared is limited to the tab's transient
    /// override (#835 P2).
    #[test]
    fn resetting_a_search_view_clears_the_transient_override() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let mut state = create_test_state();
        let search = VirtualPath::from_string("search://file:///C:/pics?q=report");
        let url = search.to_canonical_url();
        let pane = &mut state.ui.pane_manager.panes[0];
        let idx = pane.add_tab(search);
        pane.set_active_tab_index(idx);
        let requested = attach_listing_job_manager(&mut state);

        // With no override there is nothing to reset (no silent re-listing).
        assert!(!ViewSettingsController::reset_folder_view(&mut state));
        assert!(
            !listing_in_flight(&state),
            "no re-listing if there is nothing to reset"
        );

        // A leftover from a different search result is not "something to reset" either. The
        // readers use it only when the URL matches, so dropping it does not change the display —
        // calling it reset would be a false success.
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .show_hidden_override = Some(("search://file:///C:/other?q=x".to_string(), true));
        assert!(!ViewSettingsController::reset_folder_view(&mut state));
        assert!(
            !listing_in_flight(&state),
            "no re-listing for a leftover with a different URL"
        );

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .show_hidden_override = Some((url, true));

        assert!(ViewSettingsController::reset_folder_view(&mut state));
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .show_hidden_override,
            None,
            "the temporary toggle is dropped"
        );
        assert!(listing_in_flight(&state), "re-list with the dropped value");
        let _ = requested.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT);
    }

    // ─── The view of a search result tab (#3411) ───────────────────────────

    const SEARCH_URL: &str = "search://file:///C:/pics?q=report";

    /// A state whose active tab shows a search, with a mock list view whose call log is returned.
    fn search_state() -> (WindowState, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use crate::tests::mocks::ui_mock::MockListView;
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_string(SEARCH_URL));
        let mock = MockListView::new();
        mock.set_viewport(0, 5);
        let calls = mock.calls.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        enable_role_resolve_jobs(&mut state);
        let items: Vec<crate::domain::FileItem> =
            (0..20).map(|i| mk_item(&format!("f{i}.txt"))).collect();
        DirectoryListingController::apply_items_to_pane(&mut state, 0, items, None, true)
            .expect("apply_items_to_pane should succeed");
        (state, calls)
    }

    fn lv_of(
        state: &WindowState,
    ) -> &dyn crate::presentation::components::specs::ListViewOperation {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_deref()
            .expect("list view")
    }

    fn search_items() -> Vec<crate::domain::FileItem> {
        (0..20).map(|i| mk_item(&format!("g{i}.txt"))).collect()
    }

    /// Adds Created, removes Type and sorts by Size in the search tab.
    fn change_search_columns_and_sort(state: &mut WindowState) {
        ViewSettingsController::toggle_column(state, columns::CREATED);
        ViewSettingsController::toggle_column(state, columns::TYPE);
        ViewSettingsController::request_sort(state, 0, SortSpec::single(SortRole::Size, false));
    }

    fn assert_columns_changed(state: &WindowState) {
        let cols = lv_of(state).visible_columns();
        assert!(cols.contains(&columns::CREATED), "columns: {cols:?}");
        assert!(!cols.contains(&columns::TYPE), "columns: {cols:?}");
    }

    /// Sorting must not put the default columns back (the sort re-seeds the view from the config,
    /// where a search has nothing saved).
    #[test]
    fn sorting_search_results_keeps_the_changed_columns() {
        let (mut state, _calls) = search_state();
        ViewSettingsController::toggle_column(&mut state, columns::CREATED);
        ViewSettingsController::toggle_column(&mut state, columns::TYPE);
        ViewSettingsController::request_sort(
            &mut state,
            0,
            SortSpec::single(SortRole::Size, false),
        );
        assert_columns_changed(&state);
        assert_eq!(lv_of(&state).current_sort().primary().0, SortRole::Size);
    }

    /// A refresh (`apply_items_to_pane`) must keep the columns and the sort of the search.
    #[test]
    fn refreshing_search_results_keeps_columns_and_sort() {
        let (mut state, _calls) = search_state();
        change_search_columns_and_sort(&mut state);
        DirectoryListingController::apply_items_to_pane(&mut state, 0, search_items(), None, true)
            .expect("apply");
        assert_columns_changed(&state);
        assert_eq!(lv_of(&state).current_sort().primary().0, SortRole::Size);
    }

    /// The first streaming batch of a refresh builds a new model and re-applies the columns; it
    /// must use the remembered view too.
    #[test]
    fn the_first_batch_of_a_search_refresh_keeps_columns_and_sort() {
        use crate::application::job_manager::{JobId, ListDirPartial};
        let (mut state, _calls) = search_state();
        change_search_columns_and_sort(&mut state);
        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: search_items(),
                nav: None,
            },
        );
        assert_columns_changed(&state);
        assert_eq!(lv_of(&state).current_sort().primary().0, SortRole::Size);
    }

    /// Widths, grouping, the grid mode and the icon size survive a refresh.
    #[test]
    fn refreshing_search_results_keeps_widths_grouping_and_view_mode() {
        use crate::presentation::itemviews::item_list_view::{IconSize, ViewMode};
        let (mut state, calls) = search_state();
        let widths: std::collections::BTreeMap<String, i32> =
            [("name".to_string(), 321)].into_iter().collect();
        DirectoryListingController::persist_column_widths_for_pane(&mut state, 0, widths.clone());
        ViewSettingsController::set_group_role(&mut state, Some(SortRole::Size));
        assert!(ViewSettingsController::set_icon_size(
            &mut state,
            IconSize::Large
        ));
        calls.lock().unwrap().clear();

        DirectoryListingController::apply_items_to_pane(&mut state, 0, search_items(), None, true)
            .expect("apply");

        let lv = lv_of(&state);
        assert_eq!(lv.view_mode(), Some(ViewMode::Grid));
        assert_eq!(lv.icon_size(), Some(IconSize::Large));
        assert_eq!(lv.group_role(), Some(SortRole::Size));
        let last_widths = calls
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|c| c.starts_with("apply_saved_column_widths("))
            .cloned()
            .expect("the widths are applied again");
        assert_eq!(
            last_widths,
            format!("apply_saved_column_widths({widths:?})")
        );
    }

    /// The listing completion of a tab that is not shown builds its model from the remembered sort.
    #[test]
    fn a_hidden_search_tab_keeps_its_sort_after_refresh() {
        use crate::application::job_manager::{JobId, ListDirCompletion};
        use crate::application::navigator::{NavKind, PreparedListing};
        use crate::tests::mocks::ui_mock::MockListView;
        let mut state = create_test_state();
        let search = VirtualPath::from_string(SEARCH_URL);
        let hidden = state.ui.pane_manager.panes[0].add_tab(search.clone());
        assert_ne!(state.ui.pane_manager.panes[0].active_tab_index(), hidden);
        {
            let tab = &mut state.ui.pane_manager.panes[0].tabs[hidden];
            tab.list_view = Some(Box::new(MockListView::new()));
            tab.search_view_mut_for(&search).sort = Some(SortSpec::single(SortRole::Size, true));
            tab.in_flight_listing = Some(JobId::from_raw(3));
        }
        let fs = state.services.file_system.clone();
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: JobId::from_raw(3),
                pane_index: 0,
                path: search.clone(),
                result: Ok(PreparedListing {
                    path: search,
                    fs,
                    items: search_items(),
                    kind: NavKind::Replace,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );
        let lv = state.ui.pane_manager.panes[0].tabs[hidden]
            .list_view
            .as_deref()
            .expect("list view");
        assert_eq!(lv.current_sort().primary(), (SortRole::Size, true));
    }

    /// The remembered view lives only in the tab: nothing about a search reaches the config.
    #[test]
    fn search_view_changes_are_not_saved_to_the_config() {
        use crate::domain::config::ConfigStore;
        use crate::presentation::itemviews::item_list_view::IconSize;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        let (mut state, _calls) = search_state();
        let store = std::sync::Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(store.clone());
        change_search_columns_and_sort(&mut state);
        ViewSettingsController::set_group_role(&mut state, Some(SortRole::Size));
        ViewSettingsController::set_icon_size(&mut state, IconSize::Large);
        DirectoryListingController::persist_column_widths_for_pane(
            &mut state,
            0,
            [("name".to_string(), 200)].into_iter().collect(),
        );
        let saved = store.load().folder_views.unwrap_or_default();
        assert!(
            saved.keys().all(|k| !k.starts_with("search://")),
            "saved keys: {:?}",
            saved.keys().collect::<Vec<_>>()
        );
        assert!(saved.is_empty(), "nothing was saved: {saved:?}");
        // The memory itself works even though a config store is present.
        assert_columns_changed(&state);
    }

    /// Lands a listing of `path` for the active tab through the real completion route.
    fn land_listing(
        state: &mut WindowState,
        path: &str,
        kind: crate::application::navigator::NavKind,
    ) {
        use crate::application::job_manager::{JobId, ListDirCompletion};
        use crate::application::navigator::PreparedListing;
        let job = JobId::from_raw(77);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        let path = VirtualPath::from_string(path);
        let fs = state.services.file_system.clone();
        DirectoryListingController::handle_list_dir_complete(
            state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: path.clone(),
                result: Ok(PreparedListing {
                    path,
                    fs,
                    items: search_items(),
                    kind,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );
    }

    fn search_view_remembered(state: &WindowState) -> bool {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .search_view
            .is_some()
    }

    /// A move elsewhere forgets the remembered view when its listing lands (not when it is
    /// requested), whatever the kind (a new search, the same search run again, Back, Jump), while
    /// a refresh keeps it.
    #[test]
    fn a_new_search_starts_with_the_default_view() {
        use crate::application::navigator::{NavKind, NavigationRequest};
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        let (mut state, _calls) = search_state();
        let _requested = attach_listing_job_manager(&mut state);
        change_search_columns_and_sort(&mut state);
        assert!(search_view_remembered(&state));

        // Requesting a move does not forget it: the tab still shows the search.
        let req = NavigationRequest {
            path: VirtualPath::from_string(SEARCH_URL),
            fs: state.services.file_system.clone(),
            kind: NavKind::Push,
            target_name: None,
            visibility: DirectoryListingController::tab_visibility_source(&state, 0),
            file_opens_parent: false,
        };
        NavigationController::request_navigation(&mut state, 0, req);
        assert!(
            search_view_remembered(&state),
            "a request alone forgets nothing"
        );

        // A refresh landing keeps it.
        land_listing(&mut state, SEARCH_URL, NavKind::Replace);
        assert!(
            search_view_remembered(&state),
            "a refresh keeps the remembered view"
        );

        // The same search run again (Push) forgets it, and the columns start from the defaults.
        land_listing(&mut state, SEARCH_URL, NavKind::Push);
        assert!(
            !search_view_remembered(&state),
            "the same search again starts fresh"
        );
        assert_eq!(
            lv_of(&state).visible_columns(),
            columns::default_columns().collect::<Vec<_>>()
        );
        assert_eq!(lv_of(&state).current_sort().primary().0, SortRole::Name);

        // A different search, Back and Jump forget it too.
        for (url, kind) in [
            ("search://file:///C:/other?q=x", NavKind::Push),
            (SEARCH_URL, NavKind::Back),
            (SEARCH_URL, NavKind::Jump(0)),
        ] {
            change_search_columns_and_sort(&mut state);
            assert!(search_view_remembered(&state));
            land_listing(&mut state, url, kind);
            assert!(
                !search_view_remembered(&state),
                "{kind:?} to {url} starts fresh"
            );
            // Back to the search the memory belongs to.
            land_listing(&mut state, SEARCH_URL, NavKind::Replace);
        }
    }

    /// A reset while a background sort is in flight must cancel it: its completion would save the
    /// pre-reset sort again and the re-listing would restore it.
    #[test]
    fn resetting_a_search_view_discards_a_pending_sort() {
        use crate::application::job_manager::{JobId, SortDoneCompletion};
        let (mut state, _calls) = search_state();
        change_search_columns_and_sort(&mut state);
        assert!(search_view_remembered(&state));
        let job = JobId::from_raw(91);
        let (view_id, generation) = {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_sort = Some(job);
            (tab.view_id, tab.sort_generation)
        };

        assert!(ViewSettingsController::reset_folder_view(&mut state));
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab().in_flight_sort,
            None,
            "the pending sort is dropped by the reset"
        );

        RolesController::handle_sort_done(
            &mut state,
            SortDoneCompletion {
                job_id: job,
                view_id,
                generation,
                spec: SortSpec::single(SortRole::Size, false),
                order: (0..20).collect(),
            },
        );
        assert!(
            !search_view_remembered(&state),
            "the late completion must not bring the reset view back"
        );
    }

    /// On a fresh search the first background sort is the only change: nothing is remembered and
    /// no hidden-file override exists yet. A reset must still cancel it and drop the requested
    /// order, or the completion would apply and remember the order the user asked to reset.
    #[test]
    fn resetting_a_fresh_search_discards_its_first_pending_sort() {
        use crate::application::job_manager::{JobId, SortDoneCompletion};
        let (mut state, _calls) = search_state();
        let requested = SortSpec::single(SortRole::Size, false);
        let job = JobId::from_raw(93);
        let (view_id, generation) = {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            assert!(tab.search_view.is_none() && tab.show_hidden_override.is_none());
            tab.list_view
                .as_ref()
                .expect("search_state installs a list view")
                .note_requested_sort(requested);
            tab.in_flight_sort = Some(job);
            (tab.view_id, tab.sort_generation)
        };

        assert!(
            ViewSettingsController::reset_folder_view(&mut state),
            "a pending sort counts as something to reset"
        );
        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert_eq!(tab.in_flight_sort, None, "the pending sort is dropped");
        assert_ne!(
            tab.list_view.as_ref().unwrap().current_sort(),
            requested,
            "the requested order is forgotten with the job"
        );

        RolesController::handle_sort_done(
            &mut state,
            SortDoneCompletion {
                job_id: job,
                view_id,
                generation,
                spec: requested,
                order: (0..20).collect(),
            },
        );
        assert!(
            !search_view_remembered(&state),
            "the late completion must not remember the reset order"
        );
    }

    /// A new search landing in a tab that is not shown gets the default layout, not the layout of
    /// the search the tab showed before.
    #[test]
    fn a_new_search_landing_in_a_hidden_tab_gets_the_default_layout() {
        use crate::application::job_manager::{JobId, ListDirCompletion};
        use crate::application::navigator::{NavKind, PreparedListing};
        use crate::presentation::itemviews::item_list_view::{IconSize, ViewMode};
        use crate::tests::mocks::ui_mock::MockListView;
        let (mut state, _calls) = search_state();
        change_search_columns_and_sort(&mut state);
        assert!(ViewSettingsController::set_icon_size(
            &mut state,
            IconSize::Large
        ));
        assert_eq!(lv_of(&state).view_mode(), Some(ViewMode::Grid));
        // Show another tab, so the search tab (index 0) is hidden.
        let other = state.ui.pane_manager.panes[0].add_tab(VirtualPath::from_physical(
            std::path::PathBuf::from("C:\\other"),
        ));
        state.ui.pane_manager.panes[0].tabs[other].list_view = Some(Box::new(MockListView::new()));
        state.ui.pane_manager.panes[0].set_active_tab_index(other);

        let job = JobId::from_raw(92);
        state.ui.pane_manager.panes[0].tabs[0].in_flight_listing = Some(job);
        let path = VirtualPath::from_string("search://file:///C:/other?q=x");
        let fs = state.services.file_system.clone();
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: path.clone(),
                result: Ok(PreparedListing {
                    path,
                    fs,
                    items: search_items(),
                    kind: NavKind::Push,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        let lv = state.ui.pane_manager.panes[0].tabs[0]
            .list_view
            .as_deref()
            .expect("list view");
        assert_eq!(lv.view_mode(), Some(ViewMode::List));
        assert_eq!(
            lv.visible_columns(),
            columns::default_columns().collect::<Vec<_>>()
        );
    }

    /// The first streaming batch of a move elsewhere forgets the remembered view before it is read,
    /// so the first batch already shows the defaults (no flicker).
    #[test]
    fn the_first_batch_of_a_new_search_uses_the_default_view() {
        use crate::application::job_manager::{JobId, ListDirPartial};
        use crate::application::navigator::{NavCommit, NavKind};
        let (mut state, _calls) = search_state();
        change_search_columns_and_sort(&mut state);
        let job = JobId::from_raw(78);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        let fs = state.services.file_system.clone();
        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: search_items(),
                nav: Some(NavCommit {
                    path: VirtualPath::from_string(SEARCH_URL),
                    fs,
                    kind: NavKind::Push,
                    target_name: None,
                }),
            },
        );
        assert!(!search_view_remembered(&state));
        assert_eq!(
            lv_of(&state).visible_columns(),
            columns::default_columns().collect::<Vec<_>>()
        );
    }

    /// A move that fails leaves the tab on the search, so the remembered view stays and a later
    /// sort keeps the changed columns.
    #[test]
    fn a_failed_move_keeps_the_remembered_search_view() {
        use crate::application::job_manager::ListDirCompletion;
        use crate::application::navigator::{NavKind, NavigationRequest};
        use crate::domain::error::AppError;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        let (mut state, _calls) = search_state();
        let _requested = attach_listing_job_manager(&mut state);
        change_search_columns_and_sort(&mut state);
        let elsewhere = "search://file:///C:/other?q=x";
        let req = NavigationRequest {
            path: VirtualPath::from_string(elsewhere),
            fs: state.services.file_system.clone(),
            kind: NavKind::Push,
            target_name: None,
            visibility: DirectoryListingController::tab_visibility_source(&state, 0),
            file_opens_parent: false,
        };
        NavigationController::request_navigation(&mut state, 0, req);
        let job = state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .expect("the move is in flight");
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_string(elsewhere),
                result: Err(AppError::OperationCancelled),
            },
        );
        assert!(
            search_view_remembered(&state),
            "the failed move keeps the memory"
        );
        ViewSettingsController::request_sort(&mut state, 0, SortSpec::single(SortRole::Name, true));
        assert_columns_changed(&state);
    }

    /// The reset command drops the remembered view and re-lists.
    #[test]
    fn resetting_a_search_view_drops_the_remembered_view() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        let (mut state, _calls) = search_state();
        let requested = attach_listing_job_manager(&mut state);
        change_search_columns_and_sort(&mut state);
        assert!(!listing_in_flight(&state));

        assert!(ViewSettingsController::reset_folder_view(&mut state));
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .search_view
                .is_none(),
            "the remembered view is dropped"
        );
        assert!(listing_in_flight(&state), "re-list with the default view");
        let _ = requested.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT);
    }
}
