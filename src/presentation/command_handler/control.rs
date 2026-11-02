use crate::domain::auth::ServiceType;
use crate::presentation::components::omnibar::OmnibarMode;
use crate::presentation::windows::window_state::NavigationController;
use crate::presentation::windows::window_state::{
    OmnibarController, WindowState, search_controller::SearchController,
};
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::WindowsAndMessaging::{
    CBN_DROPDOWN, CBN_EDITCHANGE, CBN_KILLFOCUS, CBN_SELCHANGE, CBN_SELENDOK, CBN_SETFOCUS,
};

pub struct ControlEventHandler;

impl ControlEventHandler {
    pub fn handle(window: HWND, state: &mut WindowState, id: u32, code: u32) -> Option<LRESULT> {
        // AddressBar ID (1), DriveBar ID (2) - match constants::id
        const ID_ADDRESSBAR: u32 = 1;
        const ID_DRIVEBAR: u32 = 2;

        if id == ID_DRIVEBAR {
            if code == CBN_SELCHANGE
                && let Some(tb) = &state.ui.ui_components.toolbar
                && let Some(db) = tb.get_drive_bar()
                && let Some(drive_str) = db.get_selected_drive()
            {
                let active_idx = state.ui.pane_manager.active_pane_index();
                let vpath = crate::domain::virtual_path::VirtualPath::from_string(&drive_str);
                if state.ui.search_state.is_searching {
                    SearchController::end_search(state, window);
                }
                // Selecting in the drive bar is entering the drive (#1350). The lookup of the
                // remembered location and the placing of the set-aside mark are unified into
                // `navigate_to_drive`.
                NavigationController::navigate_to_drive(state, window, active_idx, vpath);
            }
            return Some(LRESULT(0));
        }

        if id == ID_ADDRESSBAR {
            // While in filter mode (#644), the COMBOBOX means "matching-word input".
            let filter_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Filter;
            // While in tree filter (#1447), the COMBOBOX means "matching-word input for the tree".
            let tree_filter_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::TreeFilter;
            // While in the command palette (#42), the COMBOBOX means "command matching-word input".
            let command_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Command;
            // While in search mode (#649), the COMBOBOX means "search word input".
            let search_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Search;
            // While in the tab list (#1392), the COMBOBOX means "matching-word input for tabs".
            let tabs_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Tabs;
            // While in Go to place (#1425), the COMBOBOX means "matching-word input for places".
            let go_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Go;

            // Command mode: the input filters the command candidates, and a list confirmation
            // (click / Enter-in-list) executes.
            if command_mode {
                match code {
                    CBN_EDITCHANGE => {
                        OmnibarController::on_command_query_changed(state);
                        return Some(LRESULT(0));
                    }
                    // Confirmation of a list item (mouse click, etc.). A selection change with
                    // the arrows (CBN_SELCHANGE) is passed through without executing, and only the
                    // confirmation signal CBN_SELENDOK executes.
                    CBN_SELENDOK => {
                        OmnibarController::execute_selected_command(state, window);
                        return Some(LRESULT(0));
                    }
                    // Swallow selection changes and focus (do not let them fall into the history
                    // navigation route below).
                    CBN_SELCHANGE | CBN_SETFOCUS => return Some(LRESULT(0)),
                    _ => {}
                }
            }

            // Tab list (#1392): the same notification mapping as command mode.
            if tabs_mode {
                match code {
                    CBN_EDITCHANGE => {
                        OmnibarController::on_tabs_query_changed(state);
                        return Some(LRESULT(0));
                    }
                    CBN_SELENDOK => {
                        OmnibarController::execute_selected_tab(state, window);
                        return Some(LRESULT(0));
                    }
                    CBN_SELCHANGE | CBN_SETFOCUS => return Some(LRESULT(0)),
                    _ => {}
                }
            }

            // Go to place (#1425): the same notification mapping as the tab list.
            if go_mode {
                match code {
                    CBN_EDITCHANGE => {
                        OmnibarController::on_go_query_changed(state);
                        return Some(LRESULT(0));
                    }
                    CBN_SELENDOK => {
                        OmnibarController::execute_selected_go(state, window);
                        return Some(LRESULT(0));
                    }
                    CBN_SELCHANGE | CBN_SETFOCUS => return Some(LRESULT(0)),
                    _ => {}
                }
            }

            // Path editing (#1377): a change of the input shows subfolder completion candidates.
            // While the candidates are listed, a list selection means "a candidate was chosen", not
            // a move through the history, so it is not let fall into the history navigation below
            // (`CBN_SELCHANGE`). Confirming by click (`CBN_SELENDOK`) is the same as `Tab`.
            if state.ui.ui_components.omnibar_mode == OmnibarMode::Edit {
                match code {
                    CBN_EDITCHANGE => {
                        OmnibarController::on_edit_query_changed(state);
                        return Some(LRESULT(0));
                    }
                    CBN_SELCHANGE if OmnibarController::path_candidates_shown(state) => {
                        return Some(LRESULT(0));
                    }
                    CBN_SELENDOK if OmnibarController::path_candidates_shown(state) => {
                        OmnibarController::accept_path_completion(state);
                        return Some(LRESULT(0));
                    }
                    _ => {}
                }
            }

            // A change of the input filters the list being shown (a change of the COMBOBOX's EDIT
            // part is CBN_EDITCHANGE). The input of search mode (#649) does nothing until Enter
            // confirms it.
            if filter_mode && code == CBN_EDITCHANGE {
                OmnibarController::on_query_changed(state);
                return Some(LRESULT(0));
            }

            // Tree filter (#1447): applies the matching word to the tree at every keystroke.
            if tree_filter_mode && code == CBN_EDITCHANGE {
                OmnibarController::on_tree_query_changed(state);
                return Some(LRESULT(0));
            }

            // While filtering / searching, the history dropdown is suppressed (to avoid a clash of
            // meaning between the input of the matching / search word and the path history).
            if (filter_mode || tree_filter_mode || search_mode)
                && code == CBN_DROPDOWN
                && let Some(ab) = &state.ui.ui_components.address_bar
            {
                ab.close_dropdown();
                return Some(LRESULT(0));
            }

            if code == CBN_SETFOCUS {
                return Some(LRESULT(0));
            }

            // Losing the focus in edit mode (#676) returns to the breadcrumb. Filter / command /
            // search have their own exit routes per mode (Esc, confirmation), so they are not
            // folded away here. `on_edit_focus_lost` does nothing unless mode == Edit.
            if code == CBN_KILLFOCUS {
                OmnibarController::on_edit_focus_lost(state, window);
                return Some(LRESULT(0));
            }

            // Navigation by selecting from the history applies only in edit mode (not while in
            // filter / command / search / mark). In breadcrumb mode the COMBOBOX itself is hidden,
            // so no notification arrives (#676).
            //
            // **Write the form that is allowed, not a list of exclusions** (#1487). If the form
            // were to add `!xxx_mode` here every time a mode is added, the dropdown of a new mode
            // where it was forgotten would become an address bar where "choosing moves somewhere" —
            // mark mode could not open the dropdown with a key, but the address bar still held the
            // history, and it actually remained in that state.
            if code == CBN_SELCHANGE
                && matches!(
                    state.ui.ui_components.omnibar_mode,
                    OmnibarMode::Edit | OmnibarMode::Breadcrumb
                )
            {
                if let Some(ab) = &state.ui.ui_components.address_bar
                    && let Some(history) = ab.get_selected_history()
                {
                    let active_idx = state.ui.pane_manager.active_pane_index();
                    let vpath = crate::domain::virtual_path::VirtualPath::from_string(&history);

                    // Google Drive: when not signed in, show the sign-in confirmation dialog
                    if matches!(
                        vpath,
                        crate::domain::virtual_path::VirtualPath::GoogleDrive { .. }
                    ) && state.services.cloud_fs.google_drive().is_none()
                        && state
                            .services
                            .auth_services
                            .get(ServiceType::GoogleDrive)
                            .is_some()
                    {
                        use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                        use crate::presentation::windows::main_window::app_message::{
                            CloudLoginRequest, PendingAfterLogin,
                        };
                        AuthenticationOrchestrator::post_login_confirm(
                            window,
                            CloudLoginRequest {
                                auth_service: ServiceType::GoogleDrive,
                                login_service: ServiceType::GoogleDrive,
                                label: "Google Drive".to_string(),
                                log_name: "Google Drive",
                                pending: PendingAfterLogin::CloudNav(vpath),
                            },
                        );
                        return Some(LRESULT(0));
                    }

                    // Box: when not signed in, show the sign-in confirmation dialog
                    if matches!(vpath, crate::domain::virtual_path::VirtualPath::Box { .. })
                        && state.services.cloud_fs.box_storage().is_none()
                        && state.services.auth_services.get(ServiceType::Box).is_some()
                    {
                        use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                        use crate::presentation::windows::main_window::app_message::{
                            CloudLoginRequest, PendingAfterLogin,
                        };
                        AuthenticationOrchestrator::post_login_confirm(
                            window,
                            CloudLoginRequest {
                                auth_service: ServiceType::Box,
                                login_service: ServiceType::Box,
                                label: "Box".to_string(),
                                log_name: "Box",
                                pending: PendingAfterLogin::CloudNav(vpath),
                            },
                        );
                        return Some(LRESULT(0));
                    }

                    // pCloud: when not signed in, show the sign-in confirmation dialog
                    if matches!(
                        vpath,
                        crate::domain::virtual_path::VirtualPath::PCloud { .. }
                    ) && state.services.cloud_fs.pcloud().is_none()
                        && state
                            .services
                            .auth_services
                            .get(ServiceType::PCloud)
                            .is_some()
                    {
                        use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                        use crate::presentation::windows::main_window::app_message::{
                            CloudLoginRequest, PendingAfterLogin,
                        };
                        AuthenticationOrchestrator::post_login_confirm(
                            window,
                            CloudLoginRequest {
                                auth_service: ServiceType::PCloud,
                                login_service: ServiceType::PCloud,
                                label: "pCloud".to_string(),
                                log_name: "pCloud",
                                pending: PendingAfterLogin::CloudNav(vpath),
                            },
                        );
                        return Some(LRESULT(0));
                    }

                    if state.ui.search_state.is_searching {
                        SearchController::end_search(state, window);
                    }
                    NavigationController::navigate_to_path(state, window, active_idx, vpath, None);
                }
                return Some(LRESULT(0));
            }
        }

        None
    }
}
