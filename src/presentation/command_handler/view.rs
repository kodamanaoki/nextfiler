use crate::presentation::components::menu;
use crate::presentation::components::toolbar;
use crate::presentation::dialogs::settings_dialog::SettingsDialog;
use crate::presentation::windows::main_window::WM_APP_KEY_EVENT;
use crate::presentation::windows::window_state::{
    WindowState, layout_controller::LayoutController, pane_controller::PaneController,
    tree_controller::TreeController,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_BACK;
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

pub struct ViewHandler;

impl ViewHandler {
    pub fn handle(window: HWND, state: &mut WindowState, id: u32) -> Option<LRESULT> {
        let id_val = id as usize;

        if id_val == menu::IDM_SETTINGS_OPEN {
            let h_font = state.ui.theme_state.h_font.unwrap_or_default();
            if let Some(repo) = &state.services.config_repository {
                let dialog = SettingsDialog::new(
                    window,
                    repo.clone(),
                    state.services.registered_folder_manager.clone(),
                );
                let _ = dialog.show(h_font);
            }
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_VIEW_REFRESH {
            let _ = PaneController::refresh_active_pane(state, None);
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
                TreeController::sync_tree_with_current_path(state);
            } else {
                state.ui.layout_state.last_focused_pane =
                    crate::presentation::windows::window_state::FocusedPane::ListView;
                LayoutController::restore_active_pane_focus(state);
            }
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_SETTINGS_THEME_SYSTEM
            || id_val == menu::IDM_SETTINGS_THEME_LIGHT
            || id_val == menu::IDM_SETTINGS_THEME_DARK
        {
            let mode = if id_val == menu::IDM_SETTINGS_THEME_SYSTEM {
                "system"
            } else if id_val == menu::IDM_SETTINGS_THEME_LIGHT {
                "light"
            } else {
                "dark"
            };

            state.ui.theme_state.theme =
                crate::presentation::theme::Theme::new(&Some(crate::domain::config::ThemeConfig {
                    mode: mode.to_string(),
                    font_family: state.ui.theme_state.theme.font_family.clone(),
                    font_size: state.ui.theme_state.theme.font_size,
                }));

            LayoutController::apply_theme_all(state, window);

            if let Some(repo) = &state.services.config_repository {
                let mut config = repo.load();
                config.theme = Some(crate::domain::config::ThemeConfig {
                    mode: mode.to_string(),
                    font_family: state.ui.theme_state.theme.font_family.clone(),
                    font_size: state.ui.theme_state.theme.font_size,
                });
                let _ = repo.save(&config);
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
