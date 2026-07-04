use crate::presentation::components::menu;
use crate::presentation::components::toolbar;
use crate::presentation::dialogs::settings_dialog::SettingsDialog;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::main_window::WM_APP_KEY_EVENT;
use crate::presentation::windows::window_state::{
    WindowState, layout_controller::LayoutController, pane_controller::PaneController,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_BACK;
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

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
            let _ = PaneController::refresh_active_pane(state, None);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_OMNIBAR_SEARCH {
            use crate::presentation::windows::window_state::OmnibarController;
            OmnibarController::activate_search(state, window);
            return Some(LRESULT(0));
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
        if id_val == toolbar::ID_BTN_UP as usize {
            unsafe {
                SendMessageW(
                    window,
                    WM_APP_KEY_EVENT,
                    Some(WPARAM(VK_BACK.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
            return Some(LRESULT(0));
        }

        None
    }
}
