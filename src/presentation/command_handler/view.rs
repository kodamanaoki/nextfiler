use crate::presentation::components::menu;
use crate::presentation::dialogs::settings_dialog::SettingsDialog;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::window_state::{NavigationController, ViewSettingsController};
use crate::presentation::windows::window_state::{
    WindowState, layout_controller::LayoutController,
};
use windows::Win32::Foundation::{HWND, LRESULT};

pub struct ViewHandler;

impl ViewHandler {
    pub fn handle(window: HWND, state: &mut WindowState, id: u32) -> Option<LRESULT> {
        let id_val = id as usize;

        if id_val == menu::IDM_SETTINGS_OPEN {
            let ui_font = state.ui.theme_state.ui_font.unwrap_or_default();
            if let Some(repo) = &state.services.config_repository {
                let dialog = SettingsDialog::new(
                    window,
                    repo.clone(),
                    state.services.registered_folder_manager.clone(),
                );
                let _ = dialog.show(ui_font);
            }
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_HELP_SHORTCUTS {
            // キーボードショートカット一覧（#906、`F1` / ヘルプメニュー / コマンドパレット）。
            // 中身は束縛テーブルとコマンドレジストリから毎回組み立てるので、開くたびに
            // 現在の割当（`config.toml` の `[keybindings]` 込み）が出る。
            use crate::presentation::dialogs::shortcut_help_dialog::ShortcutHelpDialog;
            let ui_font = state.ui.theme_state.ui_font.unwrap_or_default();
            if let Err(e) = ShortcutHelpDialog::new(window).show(ui_font) {
                log::error!("ショートカット一覧ダイアログの表示に失敗: {e}");
            }
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_HELP_ABOUT {
            // バージョン情報（#1183、メニュー専用）。id 定義・メニューバー掲載・コマンド
            // レジストリ登録はあったのに、ここが無かったので押しても何も起きなかった。
            use crate::presentation::dialogs::about_dialog::AboutDialog;
            let ui_font = state.ui.theme_state.ui_font.unwrap_or_default();
            if let Err(e) = AboutDialog::new(window).show(ui_font) {
                log::error!("バージョン情報ダイアログの表示に失敗: {e}");
            }
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_VIEW_REFRESH {
            let _ = NavigationController::refresh_active_pane(state, None);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_OMNIBAR_SEARCH {
            use crate::presentation::windows::window_state::OmnibarController;
            OmnibarController::activate_search(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_TOOLS_FIND_EMPTY_FOLDERS {
            // 現在フォルダー配下の空フォルダーを検索結果として開く（#941）。条件が固定のため
            // Omnibar へは入らず、そのまま `search://...?empty=folders` へナビゲートする。
            use crate::presentation::windows::window_state::OmnibarController;
            OmnibarController::search_empty_folders(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_VIEW_GRID {
            // アクティブコンテンツペインを詳細 ⇄ グリッド（大アイコン）でトグルし、サムネイル
            // 生成ゲートを連動させる（#535）。
            ViewSettingsController::toggle_content_view_mode(state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_VIEW_SHOW_HIDDEN {
            // 隠しファイル表示をトグルし、フォルダー単位で永続化して現在フォルダーを再列挙する（#835）。
            ViewSettingsController::toggle_show_hidden(state);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_VIEW_APPLY_VIEWPROPS {
            // 現在フォルダーの表示設定を、その配下すべてのサブフォルダーへ再帰適用する（#485）。
            use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;
            FileOperationController::apply_view_props_to_subtree(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_VIEW_PREVIEW {
            // プレビューペインの表示をトグルする（#795）。ホスト生成・レイアウト・初回生成投入は
            // コントローラに集約する。
            crate::presentation::windows::window_state::PreviewController::toggle(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_VIEW_QUICK_LOOK {
            // Quick Look ポップアップの表示をトグルする（#40）。ウィンドウ自身の `×`・`Esc`・`F3`
            // からもこの経路を通る（後始末をコントローラ 1 か所に集約するため）。
            crate::presentation::windows::window_state::QuickLookController::toggle(state, window);
            return Some(LRESULT(0));
        }

        // 詳細表示の可視カラム（#836）: 列ヘッダー右クリックメニューの各列項目。表示/非表示を
        // トグルしてフォルダー単位で `ViewProperties.visible_columns`（#478 経路）へ永続化する。
        // Name 列は必須のため無効項目（コマンドを発火しない）で扱う。
        {
            use crate::presentation::itemviews::columns;
            let column = if id_val == menu::IDM_VIEW_COL_SIZE {
                Some(columns::SIZE)
            } else if id_val == menu::IDM_VIEW_COL_TYPE {
                Some(columns::TYPE)
            } else if id_val == menu::IDM_VIEW_COL_MODIFIED {
                Some(columns::MODIFIED)
            } else if id_val == menu::IDM_VIEW_COL_STATUS {
                // クラウド同期状態（#1105）。ON にすると可視範囲へ解決が投入され始める。
                Some(columns::STATUS)
            } else {
                None
            };
            if let Some(column) = column {
                ViewSettingsController::toggle_column(state, column);
                return Some(LRESULT(0));
            }
        }

        if id_val == menu::IDM_VIEW_TREE {
            state.ui.layout_state.show_tree_view = !state.ui.layout_state.show_tree_view;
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
            if state.ui.layout_state.show_tree_view {
                // ツリー表示 ON: 同一 URL でも強制的に現在パスへ同期する。
                PanelHost::reload(state, window);
            } else {
                state.ui.layout_state.last_focused_pane =
                    crate::presentation::windows::window_state::FocusedPane::ListView;
                LayoutController::restore_active_pane_focus(state);
            }
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_NAV_UP {
            // 親フォルダーへ移動。かつては KeyEvent{VK_BACK} を合成してキーボードの
            // handle_navigation へ戻していたが、コントローラを直接呼ぶ（合成撤廃・#878）。
            let active_idx = state.ui.pane_manager.active_pane_index;
            NavigationController::navigate_go_up(state, window, active_idx);
            return Some(LRESULT(0));
        }

        // ===== 表示モード / Omnibar（#878 キーボード束縛）=====
        if id_val == menu::IDM_VIEW_SINGLE_PANE {
            Self::set_pane_mode(state, window, false);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_VIEW_DUAL_PANE {
            Self::set_pane_mode(state, window, true);
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_OMNIBAR_EDIT {
            // アドレスバーへフォーカス。既定はパンくずが可視なので、まず編集モードへ
            // 切り替えて COMBOBOX を出す（#676）。フォーカスと全選択は activate_edit が行う。
            crate::presentation::windows::window_state::OmnibarController::activate_edit(
                state, window,
            );
            return Some(LRESULT(0));
        }

        None
    }

    /// 単一 ⇄ 2 ペイン表示を切り替え（[`menu::IDM_VIEW_SINGLE_PANE`] / [`IDM_VIEW_DUAL_PANE`]）。
    /// レイアウト再計算のため `WM_SIZE` を自己送出し、再描画する。単一化時は（ツリーに
    /// フォーカスが無ければ）左ペインのリストへフォーカスを戻す。
    fn set_pane_mode(state: &mut WindowState, window: HWND, dual: bool) {
        use crate::presentation::windows::window_state::{FocusedPane, PaneLifecycleController};
        use windows::Win32::Foundation::{LPARAM, RECT, TRUE, WPARAM};
        use windows::Win32::Graphics::Gdi::InvalidateRect;
        use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
        use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, SendMessageW, WM_SIZE};

        PaneLifecycleController::set_dual_mode(state, dual, window);
        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(window, &mut rect);
            let _ = SendMessageW(
                window,
                WM_SIZE,
                Some(WPARAM(0)),
                Some(LPARAM(
                    (((rect.bottom - rect.top) as isize) << 16)
                        | ((rect.right - rect.left) as isize),
                )),
            );
            let _ = InvalidateRect(Some(window), None, TRUE.into());
        }
        if !dual
            && state.ui.layout_state.last_focused_pane != FocusedPane::TreeView
            && let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view
        {
            let _ = unsafe { SetFocus(Some(lv.get_handle())) };
        }
    }
}
