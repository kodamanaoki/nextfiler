use crate::presentation::components::menu;
use crate::presentation::dialogs::settings_dialog::SettingsDialog;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::main_window::app_message::{AppMessage, send_app_message};
use crate::presentation::windows::window_state::{NavigationController, ViewSettingsController};
use crate::presentation::windows::window_state::{
    WindowState, layout_controller::LayoutController,
};
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_BACK;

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

        if id_val == menu::IDM_VIEW_REFRESH {
            let _ = NavigationController::refresh_active_pane(state, None);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_OMNIBAR_SEARCH {
            use crate::presentation::windows::window_state::OmnibarController;
            OmnibarController::activate_search(state, window);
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

        // 詳細表示の可視カラム（#836）: 列ヘッダー右クリックメニューの各列項目。表示/非表示を
        // トグルしてフォルダー単位で `ViewProperties.visible_columns`（#478 経路）へ永続化する。
        // Name 列は必須のため無効項目（コマンドを発火しない）で扱う。
        {
            use crate::presentation::itemviews::layouter::Column;
            let column = if id_val == menu::IDM_VIEW_COL_SIZE {
                Some(Column::Size)
            } else if id_val == menu::IDM_VIEW_COL_TYPE {
                Some(Column::Type)
            } else if id_val == menu::IDM_VIEW_COL_MODIFIED {
                Some(Column::Modified)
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
            // 親フォルダーへ移動。他のコマンド（copy/move/delete/rename/mkdir）と同じく
            // 合成キーイベントで発火する。VK_BACK はキーボードディスパッチの
            // handle_navigation で navigate_go_up に解決される。
            send_app_message(window, AppMessage::KeyEvent { vkey: VK_BACK.0 });
            return Some(LRESULT(0));
        }

        None
    }
}
