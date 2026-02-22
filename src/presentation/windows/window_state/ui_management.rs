use super::WindowState;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::listview::ListView;
use crate::presentation::components::pane::Pane;
use crate::presentation::components::specs::{
    AddressBarOperation, DriveBarOperation, ListViewOperation, TabControlOperation,
};
use crate::presentation::icon_helper;
use chrono::{DateTime, Local};
use windows::Win32::Foundation::HWND;

// Constant for the second List View ID
// No local constant needed, use crate::presentation::constants::id::LIST_VIEW_2

impl WindowState {
    pub fn refresh_active_pane(
        &mut self,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        self.refresh_pane(self.pane_manager.active_pane_index, target_name)
    }

    pub fn refresh_all_panes(&mut self) -> Result<(), windows::core::Error> {
        for i in 0..self.pane_manager.panes.len() {
            self.refresh_pane(i, None)?;
        }
        Ok(())
    }

    pub fn update_ui_state(&mut self) {
        let pane_index = self.pane_manager.active_pane_index;
        if let Some(pane) = self.pane_manager.panes.get(pane_index) {
            // Update Address Bar
            if let Some(ab) = &self.ui_components.address_bar {
                let path = pane.get_current_path();

                // 表示名を取得
                let display_name = if let VirtualPath::Shell(s) = path {
                    self.shell_fs
                        .get_display_name(&std::path::PathBuf::from(s))
                        .unwrap_or_else(|| path.to_string_lossy())
                } else {
                    path.to_string_lossy()
                };

                ab.set_path(&display_name);

                // Synch drive bar
                if let Some(tb) = &self.ui_components.toolbar
                    && let Some(db) = tb.get_drive_bar()
                {
                    db.select_drive_from_path(&path.to_string_lossy());
                }
            }

            // Update Status Bar
            self.update_status_bar();
        }
    }

    pub fn update_status_bar(&mut self) {
        if let Some(pane) = self
            .pane_manager
            .panes
            .get(self.pane_manager.active_pane_index)
            && let Some(sb) = &self.ui_components.status_bar
        {
            if self.processing_tasks_count > 0 {
                let text = crate::fl!("status-processing", count = self.processing_tasks_count);
                sb.set_text(&text);
            } else {
                let count = pane.active_tab().current_items.len();
                let text = crate::fl!("status-items", count = count);
                sb.set_text(&text);
            }
        }
    }

    pub fn refresh_pane(
        &mut self,
        pane_index: usize,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        if let Some(pane) = self.pane_manager.panes.get_mut(pane_index) {
            let tab = pane.active_tab_mut();
            if let Some(lv) = &tab.list_view {
                // Determine selection strategy
                let mut pending_selection = None;

                // Priority 1: Explicit target name (e.g. after mkdir)
                if target_name.is_some() {
                    // Will look for name match later
                }
                // Priority 2: Temp focused index (e.g. after delete)
                else if let Some(idx) = tab.temp_focused_index {
                    pending_selection = Some(idx);
                }
                // Priority 3: Current selection (e.g. reload)
                else {
                    pending_selection = lv.get_selected_item_index();
                }

                // Clear existing items
                lv.delete_all_items();

                // Note: list_current() returns items from the current path
                tab.current_items = tab
                    .navigator
                    .list_current()
                    .map_err(|_| windows::core::Error::from_thread())?;

                let mut index_to_select = 0; // Default to first item
                let mut target_index_found = None;

                for (i, item) in tab.current_items.iter().enumerate() {
                    if let Some(target) = target_name
                        && item.name == target
                    {
                        target_index_found = Some(i as i32);
                    }

                    let size_str = if item.file_type.is_dir() {
                        " <DIR>".to_string()
                    } else {
                        format_with_commas(item.size)
                    };

                    let type_str = if item.file_type.is_dir() {
                        crate::fl!("file-type-dir")
                    } else if let Some(ext) = item.path.extension() {
                        crate::fl!(
                            "file-type-file",
                            ext = ext.to_string_lossy().to_string().to_uppercase()
                        )
                    } else {
                        crate::fl!("file-type-file-generic")
                    };

                    let date_str = if let Some(modified) = item.last_modified {
                        let dt: DateTime<Local> = modified.into();
                        dt.format("%Y/%m/%d %H:%M").to_string()
                    } else {
                        crate::fl!("file-date-unknown")
                    };

                    let icon_index = icon_helper::get_file_icon_index(&item.path);
                    lv.add_item(
                        i as i32, &item.name, &size_str, &type_str, &date_str, icon_index,
                    );
                }

                // Determine final selection index
                if let Some(idx) = target_index_found {
                    index_to_select = idx;
                } else if let Some(idx) = tab.temp_focused_index {
                    // Restore index with bounds checking (handle deletion case)
                    let count = tab.current_items.len() as i32;
                    if count > 0 {
                        if idx >= count {
                            index_to_select = count - 1;
                        } else {
                            index_to_select = idx;
                        }
                    }
                    tab.temp_focused_index = None; // Consumed
                } else if let Some(idx) = pending_selection {
                    // Restore old selection if valid
                    if (idx as usize) < tab.current_items.len() {
                        index_to_select = idx;
                    }
                } else if target_name == Some("") {
                    // Explicit request to reset to 0 (Enter key on folder)
                    index_to_select = 0;
                }

                // Apply selection
                if !tab.current_items.is_empty() {
                    lv.set_selected_item(index_to_select);
                    lv.ensure_visible(index_to_select);
                }

                // Update tab text to reflect current folder name
                pane.update_active_tab_text();
            }
        }

        // After refreshing pane, if it's the active one, update chrome
        if pane_index == self.pane_manager.active_pane_index {
            self.update_ui_state();
            // Ensure status bar reflects processing state
            self.update_status_bar();
        }

        Ok(())
    }

    pub fn set_dual_mode(&mut self, enable: bool, window: HWND) {
        if enable {
            if self.pane_manager.panes.len() < 2 {
                let current_path = self.pane_manager.panes[self.pane_manager.active_pane_index]
                    .get_current_path()
                    .to_path_buf();
                let fs = self.file_system.clone();
                let shell_fs = self.shell_fs.clone();
                let factory = self.archive_factory.clone_box();
                let providers = self.archive_providers.clone();
                let mut pane = Pane::new(current_path, fs, shell_fs, factory, providers);

                // Init ListView with ID 6 (LIST_VIEW_2)
                if let Ok(lv) =
                    ListView::new(window, crate::presentation::constants::id::LIST_VIEW_2)
                {
                    let boxed_lv: Box<dyn ListViewOperation> = Box::new(lv);
                    boxed_lv.set_columns();
                    if let Some(font) = self.theme_state.ui_font {
                        boxed_lv.apply_theme(&self.theme_state.theme, font);
                    }

                    pane.active_tab_mut().list_view = Some(boxed_lv);
                }

                // Initialize TabControl for Pane 1
                if let Ok(tc2) = crate::presentation::components::tab_control::TabControl::new(
                    window,
                    crate::presentation::constants::id::TAB_CONTROL_2,
                ) {
                    let boxed_tc: Box<dyn TabControlOperation> = Box::new(tc2);
                    boxed_tc.apply_font(self.theme_state.ui_font.unwrap_or_default());

                    pane.tab_control = Some(boxed_tc);
                    pane.sync_tabs();
                }

                self.pane_manager.panes.push(pane);

                // Populate the new pane
                let old_index = self.pane_manager.active_pane_index;
                self.pane_manager.active_pane_index = 1;
                let _ = self.refresh_active_pane(None);
                self.pane_manager.active_pane_index = old_index;
            }
        } else if self.pane_manager.panes.len() > 1 {
            // 2ペイン目を削除（RAIIにより自動的にリソース解放される）
            self.pane_manager.panes.truncate(1);
            self.pane_manager.active_pane_index = 0;
        }

        // Ensure UI update
        let _ = self.refresh_all_panes();
    }

    pub fn close_tab(&mut self, window: HWND, pane_index: usize, tab_index: usize) {
        if let Some(pane) = self.pane_manager.panes.get_mut(pane_index) {
            if pane.tabs.len() > 1 {
                // RAIIによりTabがドロップされる際にListViewも自動破棄される
                pane.remove_tab(tab_index);

                // Switch focus to this pane if it wasn't active
                self.pane_manager.active_pane_index = pane_index;

                // Refresh UI
                let _ = self.refresh_pane(pane_index, None);

                // Ensure the active tab's list view is visible
                if let Some(pane) = self.pane_manager.panes.get(pane_index)
                    && let Some(lv) = &pane.active_tab().list_view
                {
                    lv.set_visible(true);
                }

                self.update_ui_state();

                // Layout update for new tab button positions
                use crate::presentation::windows::main_window_layout::MainWindowLayout;
                unsafe {
                    let mut rect = windows::Win32::Foundation::RECT::default();
                    let _ =
                        windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
                    MainWindowLayout::layout(
                        window,
                        self,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                    );
                }

                // Restore focus to list view
                self.restore_active_pane_focus();
            } else {
                // Last tab in the pane
                if self.pane_manager.panes.len() > 1 {
                    // 2-pane mode: Close the targeted pane
                    let removed_index = pane_index;
                    self.pane_manager.panes.remove(removed_index);

                    // If we removed the first pane (left), the second pane (right) becomes pane 0.
                    // We must update its control IDs to match the primary pane IDs.
                    if removed_index == 0
                        && let Some(pane) = self.pane_manager.panes.first()
                    {
                        unsafe {
                            use windows::Win32::UI::WindowsAndMessaging::{
                                GWLP_ID, SetWindowLongPtrW,
                            };
                            if let Some(tc) = &pane.tab_control {
                                SetWindowLongPtrW(
                                    tc.get_handle(),
                                    GWLP_ID,
                                    crate::presentation::constants::id::TAB_CONTROL_1 as isize,
                                );
                            }
                            if let Some(lv) = &pane.active_tab().list_view {
                                SetWindowLongPtrW(
                                    lv.get_handle(),
                                    GWLP_ID,
                                    crate::presentation::constants::id::LIST_VIEW as isize,
                                );
                            }
                        }
                    }

                    self.pane_manager.active_pane_index = 0;

                    // レイアウトを強制更新（view_mode.rs のパターンに合わせる）
                    use windows::Win32::Foundation::{RECT, TRUE};
                    use windows::Win32::Graphics::Gdi::InvalidateRect;
                    use windows::Win32::UI::WindowsAndMessaging::{
                        GetClientRect, SendMessageW, WM_SIZE,
                    };
                    let mut rect = RECT::default();
                    unsafe {
                        let _ = GetClientRect(window, &mut rect);
                        let _ = SendMessageW(
                            window,
                            WM_SIZE,
                            Some(windows::Win32::Foundation::WPARAM(0)),
                            Some(windows::Win32::Foundation::LPARAM(
                                (((rect.bottom - rect.top) as isize) << 16)
                                    | ((rect.right - rect.left) as isize),
                            )),
                        );
                        let _ = InvalidateRect(Some(window), None, TRUE.into());
                    }

                    // Focus should already be on pane 0
                    self.restore_active_pane_focus();
                } else {
                    // 1-pane mode: Keep the last tab
                    // NOP as per requirements, but restore focus to list view
                    self.restore_active_pane_focus();
                }
            }
        }
    }
}

fn format_with_commas(n: u64) -> String {
    let mut s = n.to_string();
    let mut i = s.len() as isize - 3;
    while i > 0 {
        s.insert(i as usize, ',');
        i -= 3;
    }
    s
}
