use crate::presentation::components::omnibar::OmnibarMode;
use crate::presentation::components::specs::{AddressBarOperation, DriveBarOperation};
use crate::presentation::windows::window_state::{
    OmnibarController, WindowState, pane_controller::PaneController,
    search_controller::SearchController,
};
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::WindowsAndMessaging::{
    CBN_DROPDOWN, CBN_EDITCHANGE, CBN_SELCHANGE, CBN_SELENDOK, CBN_SETFOCUS,
};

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
                if state.ui.search_state.is_searching {
                    SearchController::end_search(state, window);
                }
                PaneController::navigate_to_path(
                    state,
                    window,
                    active_idx,
                    vpath,
                    Some(String::new()),
                );
            }
            return Some(LRESULT(0));
        }

        if id == ID_ADDRESSBAR {
            // フィルタモード（#644）中は COMBOBOX の意味が「照合語入力」になる。
            let filter_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Filter;
            // コマンドパレット（#42）中は COMBOBOX の意味が「コマンド照合語入力」になる。
            let command_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Command;
            // 検索モード（#649）中は COMBOBOX の意味が「検索語入力」になる。
            let search_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Search;

            // コマンドモード: 入力でコマンド候補を絞り込み、リスト確定（クリック/Enter-in-list）で実行。
            if command_mode {
                match code {
                    CBN_EDITCHANGE => {
                        OmnibarController::on_command_query_changed(state);
                        return Some(LRESULT(0));
                    }
                    // リスト項目の確定（マウスクリック等）。矢印での選択変更（CBN_SELCHANGE）は
                    // 実行せず素通しし、確定シグナルの CBN_SELENDOK でのみ実行する。
                    CBN_SELENDOK => {
                        OmnibarController::execute_selected_command(state, window);
                        return Some(LRESULT(0));
                    }
                    // 選択変更・フォーカスは飲み込む（下の履歴ナビゲート経路に落とさない）。
                    CBN_SELCHANGE | CBN_SETFOCUS => return Some(LRESULT(0)),
                    _ => {}
                }
            }

            // 入力変更で表示中リストを絞り込む（COMBOBOX の EDIT 部変更は CBN_EDITCHANGE）。
            if filter_mode {
                if code == CBN_EDITCHANGE {
                    OmnibarController::on_query_changed(state);
                    return Some(LRESULT(0));
                }
                // フィルタ中は履歴ドロップダウンを抑止する（パス履歴とモードの意味衝突を避ける）。
                if code == CBN_DROPDOWN
                    && let Some(ab) = &state.ui.ui_components.address_bar
                {
                    ab.close_dropdown();
                    return Some(LRESULT(0));
                }
            }

            // 検索モード（#649）中も履歴ドロップダウンを抑止する（検索語入力とパス履歴の意味衝突を
            // 避ける。フィルタと同じ理由）。入力は Enter 確定まで何もしない。
            if search_mode
                && code == CBN_DROPDOWN
                && let Some(ab) = &state.ui.ui_components.address_bar
            {
                ab.close_dropdown();
                return Some(LRESULT(0));
            }

            if code == CBN_SETFOCUS {
                return Some(LRESULT(0));
            }

            // 履歴選択によるナビゲートはパスモードのみ（フィルタ/コマンド/検索中は対象外）。
            if code == CBN_SELCHANGE && !filter_mode && !command_mode && !search_mode {
                if let Some(ab) = &state.ui.ui_components.address_bar
                    && let Some(history) = ab.get_selected_history()
                {
                    let active_idx = state.ui.pane_manager.active_pane_index;
                    let vpath = crate::domain::virtual_path::VirtualPath::from_string(&history);

                    // Google Drive: 未ログイン時はログイン確認ダイアログを表示する
                    if matches!(
                        vpath,
                        crate::domain::virtual_path::VirtualPath::GoogleDrive { .. }
                    ) && state.services.cloud_fs.google_drive().is_none()
                        && state.services.google_drive_auth_service.is_some()
                    {
                        use crate::presentation::dialogs::dialog_helper::DialogHelper;
                        if DialogHelper::show_login_confirm(window, "Google Drive")
                            && let Some(auth) = state.services.google_drive_auth_service.clone()
                        {
                            state.ui.tree_view_state.pending_cloud_nav = Some(vpath);
                            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                            use crate::presentation::constants::msg::*;
                            use windows::Win32::UI::WindowsAndMessaging::WM_APP;
                            AuthenticationOrchestrator::run_login(
                                window.0 as isize,
                                state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                                auth,
                                "Google Drive",
                                WM_APP + WM_APP_OFFSET_GD_LOGIN_SUCCESS,
                                WM_APP + WM_APP_OFFSET_GD_LOGIN_ERROR,
                            );
                        }
                        return Some(LRESULT(0));
                    }

                    // Box: 未ログイン時はログイン確認ダイアログを表示する
                    if matches!(vpath, crate::domain::virtual_path::VirtualPath::Box { .. })
                        && state.services.cloud_fs.box_storage().is_none()
                        && state.services.box_auth_service.is_some()
                    {
                        use crate::presentation::dialogs::dialog_helper::DialogHelper;
                        if DialogHelper::show_login_confirm(window, "Box")
                            && let Some(auth) = state.services.box_auth_service.clone()
                        {
                            state.ui.tree_view_state.pending_cloud_nav = Some(vpath);
                            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                            use crate::presentation::constants::msg::*;
                            use windows::Win32::UI::WindowsAndMessaging::WM_APP;
                            AuthenticationOrchestrator::run_login(
                                window.0 as isize,
                                state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                                auth,
                                "Box",
                                WM_APP + WM_APP_OFFSET_BOX_LOGIN_SUCCESS,
                                WM_APP + WM_APP_OFFSET_BOX_LOGIN_ERROR,
                            );
                        }
                        return Some(LRESULT(0));
                    }

                    if state.ui.search_state.is_searching {
                        SearchController::end_search(state, window);
                    }
                    PaneController::navigate_to_path(state, window, active_idx, vpath, None);
                }
                return Some(LRESULT(0));
            }
        }

        None
    }
}
