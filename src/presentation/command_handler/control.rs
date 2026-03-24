use crate::presentation::components::specs::{AddressBarOperation, DriveBarOperation};
use crate::presentation::windows::window_state::{
    WindowState, pane_controller::PaneController, search_controller::SearchController,
};
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::WindowsAndMessaging::{CBN_SELCHANGE, CBN_SETFOCUS};

pub struct ControlEventHandler;

impl ControlEventHandler {
    pub fn handle(window: HWND, state: &mut WindowState, id: u32, code: u32) -> Option<LRESULT> {
        // AddressBar ID (1), DriveBar ID (2) - constants::id に合わせる
        const ID_ADDRESSBAR: u32 = 1;
        const ID_DRIVEBAR: u32 = 2;

        if id == ID_DRIVEBAR {
            if code == CBN_SELCHANGE
                && let Some(tb) = &state.ui.ui_components.toolbar
                && let Some(db) = tb.get_drive_bar()
                && let Some(drive_str) = db.get_selected_drive()
            {
                let active_idx = state.ui.pane_manager.active_pane_index;
                let vpath = crate::domain::virtual_path::VirtualPath::from_string(&drive_str);
                if state.ui.pane_manager.panes[active_idx]
                    .active_tab_mut()
                    .navigator
                    .set_path(vpath)
                    .is_ok()
                {
                    if state.ui.search_state.is_searching {
                        SearchController::end_search(state, window);
                    }
                    let normalized_path = state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .address_bar_path();

                    state
                        .services
                        .history_manager
                        .add_history(normalized_path.clone());
                    if let Some(ab) = &state.ui.ui_components.address_bar {
                        ab.add_history(&normalized_path);
                    }
                    let _ = PaneController::refresh_active_pane(state, Some(""));
                    if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .list_view
                    {
                        lv.set_focus();
                    }
                }
            }
            return Some(LRESULT(0));
        }

        if id == ID_ADDRESSBAR {
            if code == CBN_SETFOCUS {
                return Some(LRESULT(0));
            }

            if code == CBN_SELCHANGE {
                if let Some(ab) = &state.ui.ui_components.address_bar
                    && let Some(history) = ab.get_selected_history()
                {
                    let active_idx = state.ui.pane_manager.active_pane_index;
                    let vpath = crate::domain::virtual_path::VirtualPath::from_string(&history);
                    if state.ui.pane_manager.panes[active_idx]
                        .active_tab_mut()
                        .navigator
                        .set_path(vpath)
                        .is_ok()
                    {
                        if state.ui.search_state.is_searching {
                            SearchController::end_search(state, window);
                        }
                        let _ = PaneController::refresh_active_pane(state, None);
                        if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
                            .active_tab()
                            .list_view
                        {
                            lv.set_focus();
                        }
                    }
                }
                return Some(LRESULT(0));
            }
        }

        None
    }
}
