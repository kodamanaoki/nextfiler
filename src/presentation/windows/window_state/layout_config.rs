use super::WindowState;
use crate::presentation::components::specs::{AddressBarOperation, TreeViewOperation};
use crate::presentation::windows::window_state::FocusedPane;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::WindowsAndMessaging::{IsChild, SendMessageW, WM_SETFONT};

impl WindowState {
    /// 全コントロールに現在のテーマとフォントを適用する
    pub fn apply_theme_all(&mut self, _window: HWND) {
        self.theme_state.h_font = self.theme_state.theme.create_font().ok();

        // UIフォントの更新 (システムメニューフォント)
        if let Some(old_ui_font) = self.theme_state.ui_font {
            unsafe {
                let _ = DeleteObject(old_ui_font.into());
            }
        }
        self.theme_state.ui_font = self.theme_state.theme.create_system_menu_font().ok();

        let h_font = self.theme_state.h_font.unwrap_or_default();
        let ui_font = self.theme_state.ui_font.unwrap_or_default();

        // Panes (ListViews and TabControls)
        for pane in &self.pane_manager.panes {
            if let Some(lv) = &pane.active_tab().list_view {
                lv.apply_theme(&self.theme_state.theme, h_font);
            }
            if let Some(tc) = &pane.tab_control {
                tc.apply_font(ui_font);
            }
        }

        // TreeView
        if let Some(tv) = &self.tree_view_state.view {
            tv.apply_theme(&self.theme_state.theme, h_font);
        }

        // StatusBar
        if let Some(sb) = &self.ui_components.status_bar {
            let hwnd = sb.get_handle();
            self.theme_state.theme.apply_dark_mode_to_window(hwnd);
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
        if let Some(ab) = &self.ui_components.address_bar {
            ab.apply_font(ui_font);
        }

        // Toolbar (includes DriveBar)
        if let Some(tb) = &self.ui_components.toolbar {
            tb.set_font(ui_font);
        }
    }

    /// 現在のフォーカス位置を保存する
    pub fn save_focus(&mut self) {
        unsafe {
            let focus_hwnd = GetFocus();

            // アドレスバー（およびその子コントロール）にフォーカスがある場合は保存をスキップする
            if let Some(ab) = &self.ui_components.address_bar {
                let ab_hwnd = ab.get_handle();
                if focus_hwnd == ab_hwnd || IsChild(ab_hwnd, focus_hwnd).as_bool() {
                    return;
                }
            }

            if let Some(tv) = &self.tree_view_state.view
                && focus_hwnd == tv.get_handle()
            {
                self.layout_state.last_focused_pane = FocusedPane::TreeView;
                self.last_focused_hwnd = Some(focus_hwnd);
                return;
            }

            // リストビューにフォーカスがあるか確認
            let mut is_list_view = false;
            for pane in &self.pane_manager.panes {
                if let Some(lv) = &pane.active_tab().list_view
                    && focus_hwnd == lv.get_handle()
                {
                    is_list_view = true;
                    break;
                }
            }

            if is_list_view {
                self.layout_state.last_focused_pane = FocusedPane::ListView;
                self.last_focused_hwnd = Some(focus_hwnd);
            }
        }
    }

    /// 現在フォーカスがあるコントロールを考慮してフォーカスを戻す
    pub fn restore_focus(&self) {
        let focus_hwnd = unsafe { GetFocus() };

        // TreeViewにフォーカスがある、またはTreeView自体がフォーカスされていた場合は維持
        if let Some(tv) = &self.tree_view_state.view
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
        match self.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                if let Some(tv) = &self.tree_view_state.view {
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
        if let Some(lv) = &self.pane_manager.panes[self.pane_manager.active_pane_index]
            .active_tab()
            .list_view
        {
            lv.set_focus();
        }
    }

    pub fn save_config(&self, window_handle: Option<HWND>) {
        if let Some(repo) = &self.config_repository {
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

            config.window.is_dual_pane = self.pane_manager.panes.len() > 1;
            config.window.show_tree_view = self.layout_state.show_tree_view;
            config.window.splitter_pos = Some(self.layout_state.pane_splitter_pos);

            config.window.splitter_pos = Some(self.layout_state.pane_splitter_pos);

            // Save navigation history from active pane
            if !self.pane_manager.panes.is_empty() {
                // Determine active pane and tab
                let pane_index = self.pane_manager.active_pane_index;
                if pane_index < self.pane_manager.panes.len() {
                    let pane = &self.pane_manager.panes[pane_index];
                    let tab = pane.active_tab();
                    let (history, index) = tab.navigator.get_history();
                    let history_strings: Vec<String> =
                        history.iter().map(|p| p.display_path()).collect();
                    self.history_manager
                        .save_navigation_history(history_strings, index);
                }
            }

            // Save pane paths
            if !self.pane_manager.panes.is_empty() {
                // Left Pane (Index 0)
                config.window.left_pane_path = Some(
                    self.pane_manager.panes[0]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .to_string_lossy(),
                );
                config.window.left_tabs = Some(self.pane_manager.panes[0].get_tab_paths());
                config.window.left_active_tab_index =
                    Some(self.pane_manager.panes[0].active_tab_index);
            }

            if self.pane_manager.panes.len() > 1 {
                // Right Pane (Index 1)
                config.window.right_pane_path = Some(
                    self.pane_manager.panes[1]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .to_string_lossy(),
                );
                config.window.right_tabs = Some(self.pane_manager.panes[1].get_tab_paths());
                config.window.right_active_tab_index =
                    Some(self.pane_manager.panes[1].active_tab_index);
            } else {
                config.window.right_pane_path = None;
                config.window.right_tabs = None;
                config.window.right_active_tab_index = None;
            }

            // Save history
            config.history = Some(self.history_manager.to_config());

            if let Err(e) = repo.save(&config) {
                log::error!("Failed to save config: {:?}", e);
            }
        }
    }
}
