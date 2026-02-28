use super::WindowState;
use crate::presentation::components::specs::{AddressBarOperation, TreeViewOperation};
use crate::presentation::windows::window_state::FocusedPane;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_SETFONT};

impl WindowState {
    /// 全コントロールに現在のテーマとフォントを適用する
    pub fn apply_theme_all(&mut self, _window: HWND) {
        self.ui.theme_state.h_font = self.ui.theme_state.theme.create_font().ok();

        // UIフォントの更新 (システムメニューフォント)
        if let Some(old_ui_font) = self.ui.theme_state.ui_font {
            unsafe {
                let _ = DeleteObject(old_ui_font.into());
            }
        }
        self.ui.theme_state.ui_font = self.ui.theme_state.theme.create_system_menu_font().ok();

        let h_font = self.ui.theme_state.h_font.unwrap_or_default();
        let ui_font = self.ui.theme_state.ui_font.unwrap_or_default();

        // Panes (ListViews and TabControls)
        for pane in self.ui.pane_manager.panes.iter_mut() {
            for tab in &pane.tabs {
                if let Some(lv) = &tab.list_view {
                    lv.set_columns(&self.ui.theme_state.theme);
                    lv.apply_theme(&self.ui.theme_state.theme, h_font);
                }
            }
            if let Some(tc) = &mut pane.tab_control {
                tc.apply_theme(&self.ui.theme_state.theme, h_font);
            }
        }

        // TreeView
        if let Some(tv) = &self.ui.tree_view_state.view {
            tv.apply_theme(&self.ui.theme_state.theme, h_font);
        }

        // StatusBar
        if let Some(sb) = &self.ui.ui_components.status_bar {
            let hwnd = sb.get_handle();
            self.ui.theme_state.theme.apply_dark_mode_to_window(hwnd);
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
        if let Some(ab) = &self.ui.ui_components.address_bar {
            ab.apply_font(ui_font);
        }

        // Toolbar (includes DriveBar)
        if let Some(tb) = &self.ui.ui_components.toolbar {
            tb.set_font(ui_font);
        }
    }

    /// 現在フォーカスがあるコントロールを考慮してフォーカスを戻す
    pub fn restore_focus(&self) {
        let focus_hwnd = unsafe { GetFocus() };

        // TreeViewにフォーカスがある、またはTreeView自体がフォーカスされていた場合は維持
        if let Some(tv) = &self.ui.tree_view_state.view
            && focus_hwnd == tv.get_handle()
        {
            tv.set_focus();
            return;
        }

        // それ以外はListViewに戻す
        self.restore_active_pane_focus();
    }

    /// 保存されたフォーカス状態に基づいてフォーカスを戻す
    pub fn restore_active_pane_focus(&self) {
        match self.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                if let Some(tv) = &self.ui.tree_view_state.view {
                    tv.set_focus();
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
        if let Some(lv) = &self.ui.pane_manager.panes[self.ui.pane_manager.active_pane_index]
            .active_tab()
            .list_view
        {
            lv.set_focus();
        }
    }

    pub fn save_config(&self, window_handle: Option<HWND>) {
        if let Some(repo) = &self.services.config_repository {
            let mut config = repo.load();

            let _x = config.window.x;
            let _y = config.window.y;
            let _width = config.window.width;
            let _height = config.window.height;
            let _is_maximized = config.window.is_maximized;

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

            config.window.is_dual_pane = self.ui.pane_manager.panes.len() > 1;
            config.window.show_tree_view = self.ui.layout_state.show_tree_view;
            config.window.splitter_pos = Some(self.ui.layout_state.pane_splitter_pos);

            // Save navigation history from active pane
            if !self.ui.pane_manager.panes.is_empty() {
                // Determine active pane and tab
                let pane_index = self.ui.pane_manager.active_pane_index;
                if pane_index < self.ui.pane_manager.panes.len() {
                    let pane = &self.ui.pane_manager.panes[pane_index];
                    let tab = pane.active_tab();
                    let (history, index) = tab.navigator.get_history();
                    let history_strings: Vec<String> =
                        history.iter().map(|p| p.display_path()).collect();
                    self.services
                        .history_manager
                        .save_navigation_history(history_strings, index);
                }
            }

            // Save pane paths
            if !self.ui.pane_manager.panes.is_empty() {
                // Left Pane (Index 0)
                config.window.left_pane_path = Some(
                    self.ui.pane_manager.panes[0]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .to_string_lossy(),
                );
                config.window.left_tabs = Some(self.ui.pane_manager.panes[0].get_tab_paths());
                config.window.left_active_tab_index =
                    Some(self.ui.pane_manager.panes[0].active_tab_index);
            }

            if self.ui.pane_manager.panes.len() > 1 {
                // Right Pane (Index 1)
                config.window.right_pane_path = Some(
                    self.ui.pane_manager.panes[1]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .to_string_lossy(),
                );
                config.window.right_tabs = Some(self.ui.pane_manager.panes[1].get_tab_paths());
                config.window.right_active_tab_index =
                    Some(self.ui.pane_manager.panes[1].active_tab_index);
            } else {
                config.window.right_pane_path = None;
                config.window.right_tabs = None;
                config.window.right_active_tab_index = None;
            }

            // Save history
            config.history = Some(self.services.history_manager.to_config());

            if let Err(e) = repo.save(&config) {
                log::error!("Failed to save config: {:?}", e);
            }
        }
    }
}
