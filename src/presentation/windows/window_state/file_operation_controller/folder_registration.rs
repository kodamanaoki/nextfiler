use super::FileOperationController;
use crate::presentation::windows::window_state::NavigationController;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::state::WindowState;
use windows::Win32::Foundation::HWND;

impl FileOperationController {
    /// `Q` キー: アクティブペインのカレントフォルダーを登録フォルダーにトグル追加/削除する。
    /// Shell パスは登録不可のため何もしない。
    pub fn handle_toggle_registered_folder(state: &mut WindowState, _window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let current_path = state.ui.pane_manager.panes[active_idx].get_current_path();

        if current_path.is_shell() {
            LayoutController::restore_focus(state);
            return;
        }

        let path_str = current_path.to_canonical_url();
        let already_registered = state
            .services
            .registered_folder_manager
            .get()
            .iter()
            .any(|f| f.path == path_str);

        use crate::presentation::components::toast_notification::ToastOptions;
        if already_registered {
            state.services.registered_folder_manager.remove(&path_str);
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::success(crate::fl!(
                    "toast-folder-unregistered"
                )));
            }
        } else {
            state.services.registered_folder_manager.add(path_str);
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::success(crate::fl!("toast-folder-registered")));
            }
        }
        // フォルダーバー（#1431）を全窓で張り替える。
        crate::presentation::windows::window_state::FolderBarController::notify_changed();

        LayoutController::restore_focus(state);
    }

    /// 右クリック: リストビューで選択中のフォルダーアイテムを登録フォルダーにトグル追加/削除する。
    /// 選択アイテムがディレクトリでない場合、またはShellパスの場合は何もしない。
    pub fn handle_toggle_registered_folder_item(state: &mut WindowState, _window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();

        // フォーカス項目の正規 URL（#657 レビュー）。pinned:// 一覧では疑似ルートとの join が
        // ゴミパスを登録してしまうため、メニューラベル判定（main_window_actions）と同一の
        // 導出ヘルパーに合流して実体パスを取る（GD/Box 一覧の ID 対応も同時に得る）。
        let Some(item_path) = NavigationController::focused_dir_canonical_url(state, active_idx)
        else {
            return;
        };

        let already_registered = state
            .services
            .registered_folder_manager
            .get()
            .iter()
            .any(|f| f.path == item_path);

        use crate::presentation::components::toast_notification::ToastOptions;
        if already_registered {
            state.services.registered_folder_manager.remove(&item_path);
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::success(crate::fl!(
                    "toast-folder-unregistered"
                )));
            }
        } else {
            state.services.registered_folder_manager.add(item_path);
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::success(crate::fl!("toast-folder-registered")));
            }
        }
        crate::presentation::windows::window_state::FolderBarController::notify_changed();

        LayoutController::restore_focus(state);
    }
}
