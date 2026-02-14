use super::WindowState;
use windows::Win32::Foundation::HWND;
use windows::core::PCWSTR;

impl WindowState {
    pub fn handle_edit_file(&self, active_idx: usize, window: HWND) {
        if let Some(lv) = &self.panes[active_idx].active_tab().list_view {
            if let Some(index) = lv.get_focused_item_index() {
                if let Some(item) = self.panes[active_idx]
                    .active_tab()
                    .current_items
                    .get(index as usize)
                {
                    if !item.file_type.is_dir() {
                        use windows::Win32::UI::Shell::ShellExecuteW;
                        use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;

                        let path_hstring =
                            windows::core::HSTRING::from(&item.path.to_string_lossy().to_string());
                        let operation = windows::core::w!("edit");

                        unsafe {
                            let result = ShellExecuteW(
                                Some(window),
                                operation,
                                PCWSTR(path_hstring.as_ptr()),
                                PCWSTR::null(),
                                PCWSTR::null(),
                                SW_SHOW,
                            );
                            let result_int = result.0 as isize;

                            // If 'edit' fails (<=32), try 'open'
                            if result_int <= 32 {
                                let operation_open = windows::core::w!("open");
                                let _ = ShellExecuteW(
                                    Some(window),
                                    operation_open,
                                    PCWSTR(path_hstring.as_ptr()),
                                    PCWSTR::null(),
                                    PCWSTR::null(),
                                    SW_SHOW,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn handle_execute_file(&mut self, _active_idx: usize, window: HWND) {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            window,
            self.history_manager.clone(),
        );
        let title = crate::fl!("op-run-title");
        // Use empty string as default
        if let Some(command) = dialog
            .show(
                &title,
                "",
                self.history_manager.get_history(),
                self.ui_font.unwrap_or_default(),
            )
            .unwrap_or_else(|e| {
                log::error!("FileOperationDialog::show failed: {}", e);
                None
            })
        {
            if !command.is_empty() {
                use windows::Win32::UI::Shell::ShellExecuteW;
                use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;
                use windows::core::HSTRING;

                let command_hstring = HSTRING::from(&command);
                let operation = windows::core::w!("open");

                unsafe {
                    let _ = ShellExecuteW(
                        Some(window),
                        operation,
                        PCWSTR(command_hstring.as_ptr()),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        SW_SHOW,
                    );
                }
            }
        }
        self.restore_focus();
    }
}
