use super::WindowState;
use std::path::PathBuf;
use std::time::SystemTime;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;
use windows::core::PCWSTR;

impl WindowState {
    pub fn handle_show_file_properties(&mut self, active_idx: usize, window: HWND) {
        let path = if let Some(lv) = &self.pane_manager.panes[active_idx].active_tab().list_view {
            if let Some(index) = lv.get_focused_item_index() {
                self.pane_manager.panes[active_idx]
                    .active_tab()
                    .current_items
                    .get(index as usize)
                    .map(|item| item.path.clone())
            } else {
                None
            }
        } else {
            None
        };

        if let Some(path) = path {
            self.handle_show_path_properties(path, window);
        }
    }

    pub fn handle_show_path_properties(&mut self, path: PathBuf, window: HWND) {
        let path_hstring = windows::core::HSTRING::from(&path.to_string_lossy().to_string());

        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_INVOKEIDLIST,
            hwnd: window,
            lpVerb: windows::core::w!("properties"),
            lpFile: PCWSTR(path_hstring.as_ptr()),
            nShow: SW_SHOW.0,
            ..Default::default()
        };

        unsafe {
            if let Err(e) = ShellExecuteExW(&mut info) {
                log::error!("ShellExecuteExW failed: {:?}", e);
            }
        }
    }

    pub fn handle_show_properties(&mut self, active_idx: usize, window: HWND) {
        let item_data =
            if let Some(lv) = &self.pane_manager.panes[active_idx].active_tab().list_view {
                if let Some(index) = lv.get_focused_item_index() {
                    self.pane_manager.panes[active_idx]
                        .active_tab()
                        .current_items
                        .get(index as usize)
                        .map(|item| (item.path.clone(), item.name.clone(), item.attributes))
                } else {
                    None
                }
            } else {
                None
            };

        if let Some((path, name, attributes)) = item_data {
            self.handle_show_path_attributes(path, name, attributes, window);
        }
    }

    pub fn handle_show_path_attributes(
        &mut self,
        path: PathBuf,
        name: String,
        attributes: u32,
        window: HWND,
    ) {
        let dialog = crate::presentation::dialogs::property_dialog::PropertyDialog::new(window);
        if let Some(new_attributes) = dialog
            .show(
                &name,
                attributes,
                self.theme_state.ui_font.unwrap_or_default(),
            )
            .unwrap_or_else(|e| {
                log::error!("PropertyDialog::show failed: {}", e);
                self.dialog_service.show_error_message(
                    Some(window),
                    &crate::fl!("error-property-change-title"),
                    &crate::fl!("error-dialog-show-failed", message = e.to_string()),
                );
                None
            })
            && new_attributes != attributes
            && self.file_service.is_some()
        {
            self.processing_tasks_count += 1;
            self.update_status_bar();

            if let Some(fs) = &self.file_service {
                fs.request_change_attributes(path, new_attributes);
            }
        }
        self.restore_focus();
    }

    pub fn handle_update_timestamp(&mut self, active_idx: usize, window: HWND) {
        let (targets, default_time) = {
            let pane = &self.pane_manager.panes[active_idx];
            let mut targets = Vec::new();
            let mut default_time = SystemTime::now();

            if let Some(lv) = &pane.active_tab().list_view {
                // Check selection first
                let indices = lv.get_selected_item_indices();
                if !indices.is_empty() {
                    for idx in indices {
                        if let Some(item) = pane.active_tab().current_items.get(idx as usize) {
                            targets.push(item.path.clone());
                            // Use the first item's time as default
                            if targets.len() == 1
                                && let Some(t) = item.last_modified
                            {
                                default_time = t;
                            }
                        }
                    }
                } else {
                    // Fallback to focused item
                    if let Some(idx) = lv.get_focused_item_index()
                        && let Some(item) = pane.active_tab().current_items.get(idx as usize)
                    {
                        targets.push(item.path.clone());
                        if let Some(t) = item.last_modified {
                            default_time = t;
                        }
                    }
                }
            }
            (targets, default_time)
        };

        self.handle_update_paths_timestamp(targets, default_time, window);
    }

    pub fn handle_update_path_timestamp(&mut self, path: PathBuf, window: HWND) {
        let mut default_time = SystemTime::now();
        if let Ok(metadata) = std::fs::metadata(&path)
            && let Ok(modified) = metadata.modified()
        {
            default_time = modified;
        }
        self.handle_update_paths_timestamp(vec![path], default_time, window);
    }

    fn handle_update_paths_timestamp(
        &mut self,
        targets: Vec<PathBuf>,
        default_time: SystemTime,
        window: HWND,
    ) {
        if targets.is_empty() {
            return;
        }

        let dialog = crate::presentation::dialogs::timestamp_dialog::TimestampDialog::new(window);
        let title = crate::fl!("dialog-timestamp-title");
        if let Some(system_time) = dialog
            .show(
                &title,
                default_time,
                self.theme_state.ui_font.unwrap_or_default(),
            )
            .unwrap_or_else(|e| {
                log::error!("TimestampDialog::show failed: {}", e);
                self.dialog_service.show_error_message(
                    Some(window),
                    &title,
                    &crate::fl!("error-dialog-show-failed", message = e.to_string()),
                );
                None
            })
        {
            // Apply to all targets
            for path in targets {
                if let Err(e) = self.file_system.update_last_modified(&path, system_time) {
                    log::error!("Failed to update timestamp for {:?}: {:?}", path, e);
                }
            }
            // Refresh pane
            let _ = self.refresh_active_pane(None);
        }
        self.restore_focus();
    }
}
