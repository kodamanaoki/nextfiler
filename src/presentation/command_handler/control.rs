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
        // AddressBar ID (1), DriveBar ID (2) - constants::id に合わせる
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
                // ドライブバーでの選択はドライブへの入場（#1350）。記憶の照会・退避印の付与は
                // `navigate_to_drive` に一本化する。
                NavigationController::navigate_to_drive(state, window, active_idx, vpath);
            }
            return Some(LRESULT(0));
        }

        if id == ID_ADDRESSBAR {
            // フィルターモード（#644）中は COMBOBOX の意味が「照合語入力」になる。
            let filter_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Filter;
            // ツリー絞り込み（#1447）中は COMBOBOX の意味が「ツリーの照合語入力」になる。
            let tree_filter_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::TreeFilter;
            // コマンドパレット（#42）中は COMBOBOX の意味が「コマンド照合語入力」になる。
            let command_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Command;
            // 検索モード（#649）中は COMBOBOX の意味が「検索語入力」になる。
            let search_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Search;
            // タブ一覧（#1392）中は COMBOBOX の意味が「タブの照合語入力」になる。
            let tabs_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Tabs;
            // 場所へ移動（#1425）中は COMBOBOX の意味が「場所の照合語入力」になる。
            let go_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Go;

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

            // タブ一覧（#1392）: コマンドモードと同じ通知の割り当て。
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

            // 場所へ移動（#1425）: タブ一覧と同じ通知の割り当て。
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

            // パス編集（#1377）: 入力の変化でサブフォルダー補完の候補を出す。候補を並べている間の
            // リスト選択は「候補を選んだ」であって履歴への移動ではないので、下の履歴ナビゲート
            // （`CBN_SELCHANGE`）へ落とさない。クリックでの確定（`CBN_SELENDOK`）は `Tab` と同じ。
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

            // 入力変更で表示中リストを絞り込む（COMBOBOX の EDIT 部変更は CBN_EDITCHANGE）。
            // 検索モード（#649）の入力は Enter 確定まで何もしない。
            if filter_mode && code == CBN_EDITCHANGE {
                OmnibarController::on_query_changed(state);
                return Some(LRESULT(0));
            }

            // ツリー絞り込み（#1447）: 打鍵のたびにツリーへ照合語を適用する。
            if tree_filter_mode && code == CBN_EDITCHANGE {
                OmnibarController::on_tree_query_changed(state);
                return Some(LRESULT(0));
            }

            // フィルター/検索中は履歴ドロップダウンを抑止する（照合語・検索語の入力とパス履歴の
            // 意味衝突を避ける）。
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

            // 編集モード（#676）でフォーカスを失ったらパンくずへ戻す。フィルター/コマンド/
            // 検索は各モードの解除経路（Esc・確定）を持つため、ここでは畳まない。
            // `on_edit_focus_lost` は mode==Edit 以外では何もしない。
            if code == CBN_KILLFOCUS {
                OmnibarController::on_edit_focus_lost(state, window);
                return Some(LRESULT(0));
            }

            // 履歴選択によるナビゲートは編集モードのみ（フィルター/コマンド/検索/マーク中は
            // 対象外）。パンくずモードでは COMBOBOX 自体が隠れているため通知が来ない（#676）。
            //
            // **除外を並べるのではなく、許す姿を書く**（#1487）。モードを足すたびにここへ
            // `!xxx_mode` を書き足す形だと、書き忘れた新モードのドロップダウンが「選んだら
            // どこかへ移動する」帯になる——マークモードは、キーでは開けないものの帯には
            // 履歴が載ったままで、実際にその状態で残っていた。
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

                    // Google Drive: 未ログイン時はログイン確認ダイアログを表示する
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

                    // Box: 未ログイン時はログイン確認ダイアログを表示する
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

                    // pCloud: 未ログイン時はログイン確認ダイアログを表示する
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
