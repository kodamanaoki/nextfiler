use super::WindowState;
use crate::presentation::windows::window_state::FocusedPane;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_SETFONT};

impl WindowState {
    /// 全コントロールに現在のテーマとフォントを適用する
    pub fn apply_theme_all(&mut self, _window: HWND) {
        self.h_font = self.theme.create_font().ok();

        // UIフォントの更新 (システムメニューフォント)
        if let Some(old_ui_font) = self.ui_font {
            unsafe {
                let _ = DeleteObject(old_ui_font.into());
            }
        }
        self.ui_font = self.theme.create_system_menu_font().ok();

        let h_font = self.h_font.unwrap_or_default();
        let ui_font = self.ui_font.unwrap_or_default();

        // Panes (ListViews and TabControls)
        for pane in &self.panes {
            if let Some(lv) = &pane.active_tab().list_view {
                lv.apply_theme(&self.theme, h_font);
            }
            if let Some(tc) = &pane.tab_control {
                tc.apply_font(ui_font);
            }
        }

        // TreeView
        if let Some(tv) = &self.tree_view {
            tv.apply_theme(&self.theme, h_font);
        }

        // StatusBar
        if let Some(sb) = &self.status_bar {
            let hwnd = sb.get_handle();
            self.theme.apply_dark_mode_to_window(hwnd);
            unsafe {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETFONT,
                    Some(WPARAM(ui_font.0 as usize)),
                    Some(LPARAM(1)),
                );
            }
        }

        // Address Bar
        if let Some(ab) = &self.address_bar {
            ab.set_font(ui_font);
        }

        // Toolbar (includes DriveBar)
        if let Some(tb) = &self.toolbar {
            tb.set_font(ui_font);
        }
    }

    /// 現在のフォーカス位置を保存する
    pub fn save_focus(&mut self) {
        unsafe {
            let focus_hwnd = GetFocus();
            if let Some(tv) = &self.tree_view {
                if focus_hwnd == tv.get_handle() {
                    self.last_focused_pane = FocusedPane::TreeView;
                    return;
                }
            }
            // デフォルトはListViewとする
            self.last_focused_pane = FocusedPane::ListView;
        }
    }

    /// 現在フォーカスがあるコントロールを考慮してフォーカスを戻す
    pub fn restore_focus(&self) {
        unsafe {
            let focus_hwnd = GetFocus();

            // TreeViewにフォーカスがある、またはTreeView自体がフォーカスされていた場合は維持
            if let Some(tv) = &self.tree_view {
                if focus_hwnd == tv.get_handle() {
                    let _ = SetFocus(Some(tv.get_handle()));
                    return;
                }
            }

            // それ以外はListViewに戻す
            self.restore_active_pane_focus();
        }
    }

    /// 保存されたフォーカス状態に基づいてフォーカスを戻す
    pub fn restore_active_pane_focus(&self) {
        match self.last_focused_pane {
            FocusedPane::TreeView => {
                if let Some(tv) = &self.tree_view {
                    unsafe {
                        let _ = SetFocus(Some(tv.get_handle()));
                    }
                } else {
                    // TreeViewがない場合はListViewに戻す
                    self.restore_listview_focus();
                }
            }
            FocusedPane::ListView => {
                self.restore_listview_focus();
            }
        }
    }

    pub fn restore_listview_focus(&self) {
        if let Some(lv) = &self.panes[self.active_pane_index].active_tab().list_view {
            unsafe {
                let _ = SetFocus(Some(lv.get_handle()));
            }
        }
    }

    pub fn save_config(&self, window_handle: Option<HWND>) {
        if let Some(repo) = &self.config_repository {
            let mut config = repo.load();
            config.window.is_dual_pane = self.panes.len() > 1;
            config.window.show_tree_view = self.show_tree_view;
            config.window.splitter_pos = Some(self.splitter_pos);

            if let Some(hwnd) = window_handle {
                use windows::Win32::UI::WindowsAndMessaging::{
                    GetWindowPlacement, SW_SHOWMAXIMIZED, WINDOWPLACEMENT,
                };
                let mut placement = WINDOWPLACEMENT {
                    length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                    ..Default::default()
                };
                if unsafe { GetWindowPlacement(hwnd, &mut placement) }.is_ok() {
                    config.window.x = placement.rcNormalPosition.left;
                    config.window.y = placement.rcNormalPosition.top;
                    config.window.width =
                        placement.rcNormalPosition.right - placement.rcNormalPosition.left;
                    config.window.height =
                        placement.rcNormalPosition.bottom - placement.rcNormalPosition.top;
                    config.window.is_maximized = placement.showCmd == SW_SHOWMAXIMIZED.0 as u32;
                }
            }

            // Save pane paths
            if !self.panes.is_empty() {
                config.window.left_pane_path =
                    Some(self.panes[0].get_current_path().to_string_lossy());
            }

            if self.panes.len() > 1 {
                config.window.right_pane_path =
                    Some(self.panes[1].get_current_path().to_string_lossy());
            } else {
                config.window.right_pane_path = None;
            }

            if let Err(e) = repo.save(&config) {
                log::error!("Failed to save config: {:?}", e);
            }
        }
    }
}
