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
                NavigationController::navigate_to_path(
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
            // フィルターモード（#644）中は COMBOBOX の意味が「照合語入力」になる。
            let filter_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Filter;
            // コマンドパレット（#42）中は COMBOBOX の意味が「コマンド照合語入力」になる。
            let command_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Command;
            // 検索モード（#649）中は COMBOBOX の意味が「検索語入力」になる。
            let search_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Search;
            // マークモード（#860）中は COMBOBOX の意味が「マークするパターン入力」になり、
            // ドロップダウンはプリセット一覧（#1487）になる。
            let mark_mode = state.ui.ui_components.omnibar_mode == OmnibarMode::Mark;

            // マークモード: リストから選んだプリセットのパターンを入力欄へ入れる。適用は
            // しない（確定は Enter のまま）。矢印での選択変更（CBN_SELCHANGE）でも入れるのは、
            // COMBOBOX がそのタイミングで行の見出しを入力欄へ写してしまうためで、
            // ここで上書きしないと `名前 — パターン` がそのまま確定対象になる。
            if mark_mode {
                match code {
                    CBN_SELENDOK | CBN_SELCHANGE => {
                        OmnibarController::apply_selected_mark_preset(state);
                        return Some(LRESULT(0));
                    }
                    CBN_SETFOCUS => return Some(LRESULT(0)),
                    _ => {}
                }
            }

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
            // 検索モード（#649）の入力は Enter 確定まで何もしない。
            if filter_mode && code == CBN_EDITCHANGE {
                OmnibarController::on_query_changed(state);
                return Some(LRESULT(0));
            }

            // フィルター/検索中は履歴ドロップダウンを抑止する（照合語・検索語の入力とパス履歴の
            // 意味衝突を避ける）。
            if (filter_mode || search_mode)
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
            // どこかへ移動する」帯になる——マークモードは #1487 でプリセットを載せるまで、
            // まさにその状態で残っていた。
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
                        use crate::presentation::dialogs::dialog_helper::DialogHelper;
                        if DialogHelper::show_login_confirm(window, "Google Drive")
                            && let Some(auth) =
                                state.services.auth_services.get(ServiceType::GoogleDrive)
                        {
                            state.ui.tree_view_state.pending_cloud_nav = Some(vpath);
                            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                            AuthenticationOrchestrator::run_login(
                                window.0 as isize,
                                state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                                auth,
                                "Google Drive",
                                ServiceType::GoogleDrive,
                            );
                        }
                        return Some(LRESULT(0));
                    }

                    // Box: 未ログイン時はログイン確認ダイアログを表示する
                    if matches!(vpath, crate::domain::virtual_path::VirtualPath::Box { .. })
                        && state.services.cloud_fs.box_storage().is_none()
                        && state.services.auth_services.get(ServiceType::Box).is_some()
                    {
                        use crate::presentation::dialogs::dialog_helper::DialogHelper;
                        if DialogHelper::show_login_confirm(window, "Box")
                            && let Some(auth) = state.services.auth_services.get(ServiceType::Box)
                        {
                            state.ui.tree_view_state.pending_cloud_nav = Some(vpath);
                            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
                            AuthenticationOrchestrator::run_login(
                                window.0 as isize,
                                state.ui.theme_state.h_font.unwrap_or_default().0 as isize,
                                auth,
                                "Box",
                                ServiceType::Box,
                            );
                        }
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
