use super::FileOperationController;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::state::WindowState;
use windows::Win32::Foundation::HWND;

impl FileOperationController {
    /// `Q` キー: アクティブペインのカレントフォルダーを登録フォルダーにトグル追加/削除する。
    /// Shell パスは登録不可のため何もしない。
    pub fn handle_toggle_registered_folder(state: &mut WindowState, _window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index;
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

        LayoutController::restore_focus(state);
    }

    /// 右クリック: リストビューで選択中のフォルダーアイテムを登録フォルダーにトグル追加/削除する。
    /// 選択アイテムがディレクトリでない場合、またはShellパスの場合は何もしない。
    pub fn handle_toggle_registered_folder_item(state: &mut WindowState, _window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index;

        let item_path = {
            let tab = state.ui.pane_manager.panes[active_idx].active_tab();
            let Some(lv) = &tab.list_view else {
                return;
            };
            let Some(index) = lv.get_focused_item_index() else {
                return;
            };
            let Some(item) = tab.current_items.get(index as usize) else {
                return;
            };
            if item.file_type != crate::domain::FileType::Directory {
                return;
            }
            let current = state.ui.pane_manager.panes[active_idx].get_current_path();
            if current.is_shell() {
                return;
            }
            current.join(&item.name).to_canonical_url()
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

        LayoutController::restore_focus(state);
    }
}
