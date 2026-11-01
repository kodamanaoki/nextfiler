use super::FileOperationController;
use crate::presentation::windows::window_state::NavigationController;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::state::WindowState;
use windows::Win32::Foundation::HWND;

impl FileOperationController {
    /// `Q` key: toggles the active pane's current folder in the bookmarks (adds or removes it).
    /// Shell paths cannot be registered, so nothing happens for them.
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
        // Rebuild the folder bar (#1431) in every window.
        crate::presentation::windows::window_state::FolderBarController::notify_changed();

        LayoutController::restore_focus(state);
    }

    /// Right click: toggles the folder item selected in the list view in the bookmarks (adds or
    /// removes it). Nothing happens if the selected item is not a directory or is a Shell path.
    pub fn handle_toggle_registered_folder_item(state: &mut WindowState, _window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();

        // Canonical URL of the focused item (#657 review). In a pinned:// listing, joining with the
        // pseudo root would register a garbage path, so this goes through the same derivation
        // helper as the menu-label check (main_window_actions) to get the real path (which also
        // gives the ID mapping of GD/Box listings).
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
