use super::WindowState;
use super::layout_controller::LayoutController;
use super::{
    DirWatcherController, HomeController, MetadataSortController, NavigationController,
    RolesController,
};
use crate::presentation::panels::PanelHost;
use windows::Win32::Foundation::{HWND, LPARAM};

pub struct PaneLifecycleController;

impl PaneLifecycleController {
    pub fn set_dual_mode(state: &mut WindowState, enable: bool, window: HWND) {
        if enable {
            if state.ui.pane_manager.panes.len() < 2 {
                let current_path = state.ui.pane_manager.panes
                    [state.ui.pane_manager.active_pane_index()]
                .get_current_path()
                .clone();
                let fs = state.services.file_system.clone();
                let shell_fs = state.services.shell_fs.clone();
                let cloud_fs = state.services.cloud_fs.clone();
                let auth_services = state.services.auth_services.clone();
                let sftp_connections = state.services.sftp_connections.clone();
                let ftp_connections = state.services.ftp_connections.clone();
                let webdav_connections = state.services.webdav_connections.clone();
                let s3_connections = state.services.s3_connections.clone();
                let seafile_connections = state.services.seafile_connections.clone();
                let mega_connections = state.services.mega_connections.clone();
                let wpd_devices = state.services.wpd_devices.clone();
                let factory = state.services.archive_factory.clone_box();
                let providers = state.services.archive_providers.clone();
                let mut pane = crate::presentation::components::pane::Pane::new(
                    current_path,
                    fs,
                    shell_fs,
                    cloud_fs,
                    auth_services,
                    sftp_connections,
                    ftp_connections,
                    webdav_connections,
                    s3_connections,
                    seafile_connections,
                    mega_connections,
                    wpd_devices,
                    factory,
                    providers,
                    state.services.tab_decoration_manager.clone(),
                );

                // Init ListView with ID 6 (LIST_VIEW_2)
                if let Ok(boxed_lv) = state.services.view_factory.create_list_view(
                    window,
                    crate::presentation::constants::id::LIST_VIEW_2,
                    &state.ui.theme_state.theme,
                ) {
                    pane.active_tab_mut().list_view = Some(boxed_lv);
                }

                // The Home view (#681). The second pane needs one too (so that `home://` can be
                // opened in the right pane as well). It is hidden at creation, and
                // `HomeController` switches its visibility.
                if let Ok(hv) = crate::presentation::components::home_view::HomeView::new(
                    window,
                    crate::presentation::constants::id::HOME_VIEW_2,
                    &state.ui.theme_state.theme,
                ) {
                    pane.home_view = Some(hv);
                }

                // Initialize TabControl for Pane 2
                if let Ok(mut boxed_tc) = state
                    .services
                    .view_factory
                    .create_tab_control(window, crate::presentation::constants::id::TAB_CONTROL_2)
                {
                    if let Some(ui_font) = state.ui.theme_state.ui_font {
                        boxed_tc.apply_theme(&state.ui.theme_state.theme, ui_font);
                    } else if let Some(h_font) = state.ui.theme_state.h_font {
                        boxed_tc.apply_theme(&state.ui.theme_state.theme, h_font);
                    }
                    boxed_tc.set_dpi(state.ui.theme_state.theme.dpi);

                    pane.tab_control = Some(boxed_tc);
                    pane.sync_tabs();
                }

                state.ui.pane_manager.panes.push(pane);

                // Populate the new pane
                let old_index = state.ui.pane_manager.active_pane_index();
                state.ui.pane_manager.set_active_pane_index(1);
                let _ = NavigationController::refresh_active_pane(state, None);
                state.ui.pane_manager.set_active_pane_index(old_index);
            }
        } else if state.ui.pane_manager.panes.len() > 1 {
            // Remove the second pane (its resources are released automatically by RAII).
            // Collect the view_id of every tab of the pane being removed and clean up the
            // RolesUpdater.
            let view_ids: Vec<_> = state.ui.pane_manager.panes[1]
                .tabs
                .iter()
                .map(|t| t.view_id)
                .collect();
            for view_id in view_ids {
                RolesController::cleanup_roles_for_view(state, view_id);
            }
            // #1405: Before collapsing the pane, remember the last cursor position of the folder
            // that every tab on the disappearing side was showing.
            for tab_index in 0..state.ui.pane_manager.panes[1].tabs.len() {
                NavigationController::remember_tab_cursor(state, 1, tab_index);
            }
            state.ui.pane_manager.panes.truncate(1);
            state.ui.pane_manager.set_active_pane_index(0);
            // The opposite pane is gone, so the continuous path sync (#1432) is turned off too.
            if state.ui.nav_sync.is_some() {
                NavigationController::disable_nav_sync(state);
                super::StatusUiController::update_status_info(state);
            }
            // Discard the Home load state of the vanished pane too (#681). The pane number
            // remains, but the pane it corresponded to no longer exists.
            state.ui.home_load.remove(&1);
            // If the removed right pane is the origin of an Omnibar temporary mode, dismiss it
            // here without waiting for the `refresh_all_panes` below (#2216). When a listing is
            // in progress on the remaining left pane, `navigate_refresh` returns without
            // submitting a re-listing, so leaving it to the check at rebuild time
            // (`on_model_rebuilt`) would keep the matching word of the band and the path display
            // until the listing completes (until the next rebuild on the failure route).
            super::OmnibarController::dismiss_if_origin_gone(state, window);
        }

        // Ensure UI update
        let _ = NavigationController::refresh_all_panes(state);

        // Re-attach the watchers of all panes to match the pane addition/removal (#536).
        DirWatcherController::reattach_all_watchers(state, window);
    }

    /// Reflects a tab reordered by drag (#901) in both the model and the tab bar.
    ///
    /// Only the order changes and **the displayed tab does not change** ([`Pane::move_tab`]
    /// makes the active tab follow by identity), so unlike `close_tab` / `on_tab_selected`, none
    /// of re-listing, re-attaching watchers, the URL notification to Panels or the layout
    /// recalculation is needed. The tab bar redraws itself inside
    /// [`move_tab`](crate::presentation::components::specs::TabControlOperation::move_tab).
    ///
    /// The active pane is not moved either. Only the drop target was decided, and neither the
    /// focus nor the displayed content has changed.
    ///
    /// [`Pane::move_tab`]: crate::presentation::components::pane::Pane::move_tab
    pub fn reorder_tab(state: &mut WindowState, pane_index: usize, from: usize, to: usize) {
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            pane.move_tab(from, to);
        }
    }

    pub fn close_tab(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        tab_identifier: LPARAM,
    ) {
        // A locked tab (#1395) refuses an explicit close (×, middle click, right-click "Close
        // Tab"). Including the case of the last tab in a 2-pane layout (the `else` branch below),
        // it is rejected here first — if it were not rejected, the last tab would collapse the
        // whole pane.
        {
            let tab_idx = tab_identifier.0 as usize;
            let locked = state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .and_then(|p| p.tabs.get(tab_idx))
                .is_some_and(|tab| tab.attrs.locked);
            if locked {
                use crate::presentation::components::toast_notification::ToastOptions;
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::warning(crate::fl!("toast-tab-locked")));
                }
                return;
            }
        }

        // Collect the view_id of the tab to be removed first (the indexes shift after
        // `pane.remove_tab`, so pick it up beforehand). Every tab/pane removal route calls
        // `cleanup_roles_for_view` to discard the resolution state and the in-flight jobs (#477 PR
        // review finding 2).
        let tab_idx = tab_identifier.0 as usize;
        let removed_view_id = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| p.tabs.get(tab_idx))
            .map(|t| t.view_id);

        // **Fix the tab to display after the removal by identity, before the removal** (#1992).
        // If the tab being closed is the active tab, the landing spot is the setting
        // (`window.close_tab_focus`), and the decision is held by **the single**
        // `tab_ops::next_active_after_close` — if this were left to the rounding of
        // `Pane::remove_tab`, the setting would not apply to the middle-click / right-click
        // "Close Tab" only.
        //
        // If the tab being closed is a **non-active** tab, the displayed tab must not change.
        // `remove_tab` keeps the active tab by number, so removing a tab before it would, as it
        // is, swap it for the tab one position later (the same problem that `tab_ops::close_tabs`
        // solved in #1734).
        let next_active_view_id = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .filter(|pane| pane.tabs.len() > 1)
            .and_then(|pane| {
                let active = pane.active_tab_index();
                if active != tab_idx {
                    return pane.tabs.get(active).map(|tab| tab.view_id);
                }
                let view_ids: Vec<_> = pane.tabs.iter().map(|tab| tab.view_id).collect();
                let recent_first: Vec<_> = pane.activation_history_recent_first().collect();
                crate::presentation::keyboard::tab_ops::next_active_after_close(
                    crate::presentation::keyboard::tab_ops::close_tab_focus(state),
                    &[tab_idx],
                    &view_ids,
                    active,
                    &recent_first,
                )
                .and_then(|index| pane.tabs.get(index).map(|tab| tab.view_id))
            });

        let Some(pane_has_multiple_tabs) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.tabs.len() > 1)
        else {
            return;
        };

        if pane_has_multiple_tabs {
            // Once the tab is removed nobody holds the JobId of the scan, so stop the scan before
            // removing it (#1385).
            if let Some(view_id) = removed_view_id {
                MetadataSortController::cancel_for_view(state, view_id);
            }
            // #1405: Before closing, remember the last cursor position of the folder that tab was
            // showing.
            NavigationController::remember_tab_cursor(state, pane_index, tab_idx);
            // The ListView is destroyed automatically by RAII when the Tab is dropped. The record
            // (#1343) is made by `PaneManager::remove_tab`.
            state.ui.pane_manager.remove_tab(pane_index, tab_idx);
            if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index)
                && let Some(index) = next_active_view_id
                    .and_then(|view_id| pane.tabs.iter().position(|tab| tab.view_id == view_id))
            {
                pane.switch_tab(index);
            }
            if let Some(view_id) = removed_view_id {
                RolesController::cleanup_roles_for_view(state, view_id);
            }

            // Switch focus to this pane if it wasn't active
            state.ui.pane_manager.set_active_pane_index(pane_index);

            // Refresh UI
            let _ = NavigationController::refresh_pane(state, pane_index, None);

            // Removing the tab changes the active tab, so re-attach the watcher to the folder of
            // the new tab immediately (#536). This prevents staleness without waiting for the
            // async refresh to complete or for the in_flight skip.
            DirWatcherController::reattach_watcher(state, window, pane_index);

            // Settle the visibility of the new active tab. Do it **before the focus restore**
            // (#681): if the next tab is `home://`, what is shown is the Home view, and the file
            // list stays hidden. If only the file list were made visible here,
            // `HomeView::set_focus`, which the `restore_active_pane_focus` below calls, would be
            // a no-op because it is "still hidden", and the keyboard focus would not return
            // anywhere (the refresh is `NavKind::Replace`, so it does not place the focus on
            // completion either).
            HomeController::sync(state, window, pane_index);

            // Removing the tab changes the URL of the active tab, so notify all Panels.
            PanelHost::url_changed(state, window);

            // Layout update for new tab button positions
            use crate::presentation::windows::main_window_layout::MainWindowLayout;
            unsafe {
                let mut rect = windows::Win32::Foundation::RECT::default();
                let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
                MainWindowLayout::layout(
                    window,
                    state,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                );
            }

            // Restore focus to list view
            LayoutController::restore_active_pane_focus(state);
        } else {
            // Last tab in the pane
            if state.ui.pane_manager.panes.len() > 1 {
                // 2-pane mode: Close the targeted pane.
                // Collect the view_id of every tab of the pane being removed and clean up the
                // RolesUpdater.
                let removed_index = pane_index;
                let view_ids: Vec<_> = state.ui.pane_manager.panes[removed_index]
                    .tabs
                    .iter()
                    .map(|t| t.view_id)
                    .collect();
                for view_id in view_ids {
                    RolesController::cleanup_roles_for_view(state, view_id);
                }
                // #1405: Remember the last cursor position of the folder that every tab of the
                // disappearing pane was showing.
                for tab_index in 0..state.ui.pane_manager.panes[removed_index].tabs.len() {
                    NavigationController::remember_tab_cursor(state, removed_index, tab_index);
                }
                state.ui.pane_manager.remove_pane(removed_index);
                // The opposite pane is gone, so the continuous path sync (#1432) is turned off too
                // (the same as `set_dual_mode(false)`). If it were left on, closing the left pane
                // would move the right one up to index 0 and swap the left and right of the
                // reference point.
                if state.ui.nav_sync.is_some() {
                    NavigationController::disable_nav_sync(state);
                    super::StatusUiController::update_status_info(state);
                }

                // If we removed the first pane (left), the second pane (right) becomes pane 0.
                // We must update its control IDs to match the primary pane IDs.
                if removed_index == 0
                    && let Some(pane) = state.ui.pane_manager.panes.first()
                {
                    unsafe {
                        use windows::Win32::UI::WindowsAndMessaging::{GWLP_ID, SetWindowLongPtrW};
                        if let Some(tc) = &pane.tab_control {
                            SetWindowLongPtrW(
                                tc.get_handle(),
                                GWLP_ID,
                                crate::presentation::constants::id::TAB_CONTROL_1 as isize,
                            );
                        }
                        // Renumber the ListView of **all tabs** of the promoted pane to LIST_VIEW.
                        // ItemListView reads GetDlgCtrlID at notification time, so if only the
                        // active_tab were renumbered, the hidden tabs would stay at LIST_VIEW_2,
                        // and an ILVN_* notification after switching would be interpreted as the
                        // removed pane 1 and panic (review finding P1).
                        for tab in &pane.tabs {
                            if let Some(lv) = &tab.list_view {
                                SetWindowLongPtrW(
                                    lv.get_handle(),
                                    GWLP_ID,
                                    crate::presentation::constants::id::LIST_VIEW as isize,
                                );
                            }
                        }
                        // Renumber the Home view (#681) likewise. `home_view_notify_handler` looks
                        // up the pane number from the ID, so if it stayed `HOME_VIEW_2`, a click
                        // or Enter on a card after the promotion would be sent to the
                        // nonexistent pane 1 and open nothing, and the focus notification would
                        // also set an invalid active index.
                        if let Some(hv) = &pane.home_view {
                            SetWindowLongPtrW(
                                hv.handle(),
                                GWLP_ID,
                                crate::presentation::constants::id::HOME_VIEW_1 as isize,
                            );
                        }
                    }
                }

                // The Home load state (held by pane number) is **discarded, not carried over**.
                //
                // A worker in progress still holds the pane number from when it was submitted, so
                // if the left pane is closed while the right pane is collecting, the completion
                // notification still arrives addressed to pane 1 after the promotion. If only the
                // state were moved from 1 to 0, that notification would be dropped as "the
                // nonexistent pane 1", while the occasion to consume the `pending` of the
                // destination, and the occasion to lower `in_flight`, would both be lost.
                // Discarding the number instead of carrying it over, and **always re-reading**
                // after the promotion, is more reliable. The `in_flight` that the old worker holds
                // is the `Arc` on the discarded side, so even if it becomes false later it does
                // not touch the new state.
                state.ui.home_load.clear();

                state.ui.pane_manager.set_active_pane_index(0);

                // If the removed pane is the origin of an Omnibar temporary mode (instant filter
                // / search / mark), dismiss it (#2216). This route does not involve rebuilding
                // the remaining pane, so leaving it to the check at rebuild time
                // (`on_model_rebuilt`) would keep the matching word in the band and the path
                // display would not follow either.
                super::OmnibarController::dismiss_if_origin_gone(state, window);

                // Force a layout update (call the same merge point as `set_pane_mode`).
                use windows::Win32::Foundation::TRUE;
                use windows::Win32::Graphics::Gdi::InvalidateRect;
                LayoutController::relayout(state, window);
                unsafe {
                    let _ = InvalidateRect(Some(window), None, TRUE.into());
                }

                // To match the pane removal (when the left pane is removed, the index shifts from
                // pane 1 to 0), re-attach the watchers of all panes to the correct displayed
                // folders (#536).
                DirWatcherController::reattach_all_watchers(state, window);

                // Settle both the visibility and the content of the Home (#681) of the promoted
                // pane. The load state was discarded above, so for Home a re-read always runs
                // here (the result of the collection that was in progress is dropped because it
                // is addressed to the old pane number, so without this it would stay empty).
                // Place it before the focus restore (`HomeView::set_focus` is a no-op while
                // hidden).
                HomeController::sync(state, window, 0);

                // Focus should already be on pane 0
                LayoutController::restore_active_pane_focus(state);
            } else {
                // 1-pane mode: Keep the last tab
                // NOP as per requirements, but restore focus to list view
                LayoutController::restore_active_pane_focus(state);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use windows::Win32::Foundation::HWND;

    #[test]
    fn test_set_dual_mode_enables_second_pane() {
        let mut state = create_test_state();
        let dummy_hwnd = HWND(std::ptr::null_mut());

        PaneLifecycleController::set_dual_mode(&mut state, true, dummy_hwnd);

        assert_eq!(state.ui.pane_manager.panes.len(), 2);
        assert!(
            state.ui.pane_manager.panes[1]
                .active_tab()
                .list_view
                .is_some()
        );
        assert!(state.ui.pane_manager.panes[1].tab_control.is_some());
    }

    #[test]
    fn test_set_dual_mode_disables_second_pane() {
        let mut state = create_test_state();
        let dummy_hwnd = HWND(std::ptr::null_mut());

        PaneLifecycleController::set_dual_mode(&mut state, true, dummy_hwnd);
        assert_eq!(state.ui.pane_manager.panes.len(), 2);

        PaneLifecycleController::set_dual_mode(&mut state, false, dummy_hwnd);
        assert_eq!(state.ui.pane_manager.panes.len(), 1);
    }

    /// The test state used by the band click route (middle click / right-click "Close Tab").
    /// The tabs are `[C:\, one, two, three]`, and `active` is the displayed one.
    fn state_with_tabs(active: usize) -> WindowState {
        let mut state = create_test_state();
        for name in [r"D:\one", r"D:\two", r"D:\three"] {
            state.ui.pane_manager.panes[0].add_tab(
                crate::domain::virtual_path::VirtualPath::from_physical(std::path::PathBuf::from(
                    name,
                )),
            );
        }
        state.ui.pane_manager.panes[0].switch_tab(active);
        state
    }

    fn active_path(state: &WindowState) -> String {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .to_string_lossy()
    }

    fn tab_paths(state: &WindowState) -> Vec<String> {
        state.ui.pane_manager.panes[0]
            .tabs
            .iter()
            .map(|tab| tab.navigator.get_current_path().to_string_lossy())
            .collect()
    }

    /// Sets the landing policy in `state` (#1992).
    fn set_close_tab_focus(state: &mut WindowState, value: &str) {
        use crate::domain::config::{AppConfig, ConfigStore, WindowConfig};

        struct FixedConfigStore(AppConfig);
        impl ConfigStore for FixedConfigStore {
            fn load(&self) -> AppConfig {
                self.0.clone()
            }
            fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
                Ok(())
            }
        }

        let config = AppConfig {
            window: WindowConfig {
                close_tab_focus: Some(value.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        state.services.config_repository = Some(std::sync::Arc::new(FixedConfigStore(config)));
    }

    /// **The configured landing applies to a band click too** (#1992).
    ///
    /// This route is a separate one that does not go through `tab_ops::close_tabs`, and until
    /// #1992 it was left to the rounding of `Pane::remove_tab` — this measures, separately from
    /// the command route, that the rule is confined to one place (`next_active_after_close`). The
    /// default (right) is lined up as the control.
    #[test]
    fn the_band_click_path_honours_the_configured_focus() {
        use crate::domain::config::{CLOSE_TAB_FOCUS_LEFT, CLOSE_TAB_FOCUS_RIGHT};

        // The expectation is written as **the path before closing**, not as an index. Written as
        // an index, a value that happened to match after the shift would be read as "correct".
        for (value, expected_index) in [(CLOSE_TAB_FOCUS_RIGHT, 3), (CLOSE_TAB_FOCUS_LEFT, 1)] {
            let mut state = state_with_tabs(2);
            set_close_tab_focus(&mut state, value);
            let expected = tab_paths(&state)[expected_index].clone();

            PaneLifecycleController::close_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                LPARAM(2),
            );

            assert_eq!(active_path(&state), expected, "{value}");
        }
    }

    /// **Closing a non-active tab from the band does not change the displayed tab** (#1992).
    ///
    /// `Pane::remove_tab` keeps the active tab by number, so removing a tab before it, as it
    /// is, swaps it for the tab one position later (the same problem that `tab_ops::close_tabs`
    /// solved in #1734 remained on this route). **Look at the path** — looking only at the index,
    /// the shifted value looks correct.
    #[test]
    fn closing_an_earlier_tab_from_the_band_keeps_the_visible_tab() {
        let mut state = state_with_tabs(2);
        let before = active_path(&state);

        PaneLifecycleController::close_tab(&mut state, HWND(std::ptr::null_mut()), 0, LPARAM(0));

        assert_eq!(active_path(&state), before, "the displayed tab was swapped");
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            1,
            "the number moves up by one"
        );
    }

    /// Closing a tab from the band is also recorded in the closed tab history (#1343).
    #[test]
    fn closing_a_tab_from_the_band_records_it() {
        let mut state = state_with_tabs(2);
        let path = tab_paths(&state)[0].clone();

        PaneLifecycleController::close_tab(&mut state, HWND(std::ptr::null_mut()), 0, LPARAM(0));

        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 1);
        let closed = state
            .ui
            .pane_manager
            .pop_closed_tab()
            .expect("it should be recorded");
        assert_eq!(closed.path.to_string_lossy(), path);
        assert_eq!(closed.tab_index, 0);
        assert_eq!(closed.pane_id, state.ui.pane_manager.panes[0].id);
    }

    /// The tabs of the right pane that disappear on the 2-pane → 1-pane mode switch are **not
    /// recorded** (#1343).
    ///
    /// It is a mode switch, not a "close", and recording them would push out the history of the
    /// left pane by the number of tabs of the right pane (see the explanation on
    /// `PaneManager::remove_pane`). A change that moves `truncate(1)` over to `remove_pane`
    /// would regress, reason included, so it is pinned here. The control is the band click above
    /// (which is recorded).
    #[test]
    fn switching_to_single_pane_does_not_record_the_dropped_tabs() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let mut state = state_with_tabs(0);
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1].add_tab(
            crate::domain::virtual_path::VirtualPath::from_physical(std::path::PathBuf::from(
                "E:\\x",
            )),
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].tabs.len(),
            2,
            "premise: 2 tabs in the right pane"
        );

        PaneLifecycleController::set_dual_mode(&mut state, false, HWND(std::ptr::null_mut()));

        assert_eq!(
            state.ui.pane_manager.panes.len(),
            1,
            "premise: it became 1 pane"
        );
        assert!(
            state.ui.pane_manager.closed_tabs().is_empty(),
            "tabs that disappeared on a mode switch are not recorded"
        );
    }

    /// Closing the last tab of a pane from the band, which collapses the whole pane, is also
    /// recorded (#1343).
    #[test]
    fn closing_the_last_tab_of_a_pane_records_it() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let mut state = state_with_tabs(0);
        push_second_pane(&mut state);
        let pane1_id = state.ui.pane_manager.panes[1].id;
        let pane1_path = state.ui.pane_manager.panes[1]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();

        PaneLifecycleController::close_tab(&mut state, HWND(std::ptr::null_mut()), 1, LPARAM(0));

        assert_eq!(
            state.ui.pane_manager.panes.len(),
            1,
            "the whole pane is collapsed"
        );
        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 1);
        let closed = state
            .ui
            .pane_manager
            .pop_closed_tab()
            .expect("it should be recorded");
        assert_eq!(closed.pane_id, pane1_id);
        assert_eq!(closed.path, pane1_path);
    }

    /// A state where the instant filter was entered with the right pane as the origin. The return
    /// value is the address bar mock.
    fn filter_started_on_pane1(state: &mut WindowState) -> crate::tests::mocks::MockAddressBar {
        use crate::presentation::components::specs::AddressBarOperation;
        use crate::presentation::windows::window_state::OmnibarController;

        let ab = crate::tests::mocks::MockAddressBar::new();
        state.ui.ui_components.address_bar = Some(Box::new(ab.clone()));
        state.ui.pane_manager.set_active_pane_index(1);
        OmnibarController::activate(state, HWND(std::ptr::null_mut()));
        ab.set_path("a");
        OmnibarController::on_query_changed(state);
        assert_eq!(
            state
                .ui
                .ui_components
                .omnibar_origin
                .as_ref()
                .map(|o| o.pane_id),
            Some(state.ui.pane_manager.panes[1].id),
            "premise: the origin is the right pane"
        );
        ab
    }

    /// When the origin right pane disappears on dual → single, it is dismissed on the spot
    /// without waiting for the following re-listing (#2216 PR review P2). If a listing is in
    /// progress on the remaining left pane, `refresh_all_panes` does not submit a re-listing,
    /// and leaving it to the check at rebuild time would keep the matching word of the band until
    /// the listing completes. No listing job is set up here, so no rebuild runs at all, and unless
    /// it is dismissed synchronously it stays `Filter`.
    #[test]
    fn leaving_dual_mode_folds_the_filter_whose_origin_was_the_removed_pane() {
        use crate::presentation::components::omnibar::OmnibarMode;

        let mut state = create_test_state();
        let dummy_hwnd = HWND(std::ptr::null_mut());
        PaneLifecycleController::set_dual_mode(&mut state, true, dummy_hwnd);
        let _ab = filter_started_on_pane1(&mut state);

        PaneLifecycleController::set_dual_mode(&mut state, false, dummy_hwnd);

        assert_eq!(state.ui.pane_manager.panes.len(), 1);
        assert_eq!(
            state.ui.ui_components.omnibar_mode,
            OmnibarMode::Breadcrumb,
            "the origin is gone, so it should be dismissed on the spot"
        );
        assert!(state.ui.ui_components.omnibar_origin.is_none());
    }

    /// The route that closes the last tab from the band and removes the whole pane is the same
    /// (this branch does not involve rebuilding the remaining pane at all).
    #[test]
    fn closing_the_last_tab_of_the_origin_pane_folds_the_filter() {
        use crate::presentation::components::omnibar::OmnibarMode;
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let mut state = state_with_tabs(0);
        push_second_pane(&mut state);
        let _ab = filter_started_on_pane1(&mut state);

        PaneLifecycleController::close_tab(&mut state, HWND(std::ptr::null_mut()), 1, LPARAM(0));

        assert_eq!(
            state.ui.pane_manager.panes.len(),
            1,
            "the whole pane is collapsed"
        );
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert!(state.ui.ui_components.omnibar_origin.is_none());
    }

    /// A locked tab (#1395) refuses an explicit close from the band (×, middle click, right
    /// click). The most ordinary case, aimed at one of several tabs.
    #[test]
    fn close_tab_refuses_locked_tab() {
        let mut state = state_with_tabs(2);
        state.ui.pane_manager.panes[0].tabs[0].attrs.locked = true;
        let before = tab_paths(&state);

        PaneLifecycleController::close_tab(&mut state, HWND(std::ptr::null_mut()), 0, LPARAM(0));

        assert_eq!(tab_paths(&state), before, "a locked tab does not disappear");
    }

    /// In a 2-pane layout, it also refuses when the last tab remaining in the target pane is
    /// locked.
    ///
    /// This branch (the `else` side) has a separate process that "collapses the whole pane", so
    /// it is checked apart from the case above — merely adding the rejection to the single place
    /// above may not take effect on this branch.
    #[test]
    fn close_tab_refuses_locked_last_tab_in_dual_pane() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let mut state = create_test_state();
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1].tabs[0].attrs.locked = true;

        PaneLifecycleController::close_tab(&mut state, HWND(std::ptr::null_mut()), 1, LPARAM(0));

        assert_eq!(
            state.ui.pane_manager.panes.len(),
            2,
            "the pane is not collapsed for a locked last tab"
        );
    }

    /// The recording routes of the cursor memory (#1405). Checks that each branch of `close_tab`
    /// / `set_dual_mode` actually calls `NavigationController::remember_tab_cursor` — removing
    /// the call makes every one of these tests fail.
    mod cursor_memory {
        use super::*;
        use crate::presentation::windows::window_state::DirectoryListingController;
        use crate::presentation::windows::window_state::NavigationController;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_mock_list_view_observed_on, mk_item, push_second_pane,
        };

        /// In the multiple-tab branch of `close_tab` (other tabs remain in the same pane), the last
        /// cursor position of the folder that the closed tab was showing is remembered.
        #[test]
        fn close_tab_records_the_cursor_of_the_closed_tab() {
            let mut state = state_with_tabs(2);
            // The target is D:\one (index 1). `attach_mock_list_view_observed_on` inserts into the
            // active tab, so switch to it first.
            state.ui.pane_manager.panes[0].switch_tab(1);
            attach_mock_list_view_observed_on(&mut state, 0);
            DirectoryListingController::apply_items_to_pane(
                &mut state,
                0,
                vec![mk_item("a.txt"), mk_item("b.txt")],
                Some("b.txt"),
                true,
            )
            .expect("apply should succeed");
            let path = state.ui.pane_manager.panes[0].tabs[1]
                .navigator
                .get_current_path()
                .clone();
            let key = NavigationController::cursor_memory_key(&path)
                .expect("a physical path is subject to memory");

            PaneLifecycleController::close_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                LPARAM(1),
            );

            let pos = state
                .services
                .history_manager
                .remembered_cursor(&key)
                .expect("the cursor position of the closed tab should be remembered");
            assert_eq!(pos.name, "b.txt");
        }

        /// In the branch of `close_tab` that collapses the whole pane (closing the last tab in a
        /// 2-pane layout) too, it is remembered before `remove_pane`.
        #[test]
        fn closing_the_last_tab_of_a_pane_records_the_cursor() {
            let mut state = state_with_tabs(0);
            push_second_pane(&mut state);
            attach_mock_list_view_observed_on(&mut state, 1);
            DirectoryListingController::apply_items_to_pane(
                &mut state,
                1,
                vec![mk_item("a.txt"), mk_item("b.txt")],
                Some("b.txt"),
                true,
            )
            .expect("apply should succeed");
            let path = state.ui.pane_manager.panes[1]
                .active_tab()
                .navigator
                .get_current_path()
                .clone();
            let key = NavigationController::cursor_memory_key(&path)
                .expect("a physical path is subject to memory");

            PaneLifecycleController::close_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                1,
                LPARAM(0),
            );

            assert_eq!(
                state.ui.pane_manager.panes.len(),
                1,
                "premise: the whole pane is collapsed"
            );
            let pos = state
                .services
                .history_manager
                .remembered_cursor(&key)
                .expect("the cursor position should be remembered before the collapse");
            assert_eq!(pos.name, "b.txt");
        }

        /// Closing the last tab in a 2-pane layout and collapsing the whole pane also turns off
        /// the continuous path sync (#1432). If it were left on, it would stay "syncing" in a
        /// single pane, and when the left one is closed the right one moves up to index 0 and the
        /// left and right of the reference point are swapped.
        #[test]
        fn closing_the_last_tab_of_a_pane_turns_nav_sync_off() {
            for closed in [0, 1] {
                // Both panes have 1 tab each (closing it collapses the whole pane).
                let mut state = create_test_state();
                push_second_pane(&mut state);
                let root = crate::domain::virtual_path::VirtualPath::from_physical(
                    std::path::PathBuf::from("C:\\"),
                );
                state.ui.nav_sync = Some(crate::application::nav_sync::NavSyncBase::new(
                    root.clone(),
                    root,
                ));

                PaneLifecycleController::close_tab(
                    &mut state,
                    HWND(std::ptr::null_mut()),
                    closed,
                    LPARAM(0),
                );

                assert_eq!(
                    state.ui.pane_manager.panes.len(),
                    1,
                    "premise: the whole pane is collapsed"
                );
                assert!(
                    state.ui.nav_sync.is_none(),
                    "the sync should be turned off when pane {closed} is collapsed"
                );
            }
        }

        /// When dual pane is turned off (`set_dual_mode(false)`), the cursor position of the
        /// active tab of the right pane is remembered before the right pane is collapsed.
        #[test]
        fn disabling_dual_mode_records_the_right_panes_cursor() {
            let mut state = create_test_state();
            let dummy_hwnd = HWND(std::ptr::null_mut());
            PaneLifecycleController::set_dual_mode(&mut state, true, dummy_hwnd);
            attach_mock_list_view_observed_on(&mut state, 1);
            DirectoryListingController::apply_items_to_pane(
                &mut state,
                1,
                vec![mk_item("a.txt"), mk_item("b.txt")],
                Some("b.txt"),
                true,
            )
            .expect("apply should succeed");
            let path = state.ui.pane_manager.panes[1]
                .active_tab()
                .navigator
                .get_current_path()
                .clone();
            let key = NavigationController::cursor_memory_key(&path)
                .expect("a physical path is subject to memory");

            PaneLifecycleController::set_dual_mode(&mut state, false, dummy_hwnd);

            assert_eq!(
                state.ui.pane_manager.panes.len(),
                1,
                "premise: it went back to 1 pane"
            );
            let pos = state
                .services
                .history_manager
                .remembered_cursor(&key)
                .expect("the right pane cursor position should be remembered before the collapse");
            assert_eq!(pos.name, "b.txt");
        }
    }
}
