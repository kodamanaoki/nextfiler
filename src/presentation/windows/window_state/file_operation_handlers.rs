use super::WindowState;
use std::path::PathBuf;
use std::time::SystemTime;
use windows::Win32::Foundation::HWND;
use windows::core::PCWSTR;

impl WindowState {
    pub fn handle_create_dir(&mut self, active_idx: usize) {
        if self.file_service.is_some() {
            self.processing_tasks_count += 1;
            self.update_status_bar();

            if let Some(fs) = &self.file_service {
                let current_path = self.panes[active_idx].get_current_path();
                fs.request_create_dir(current_path.to_path_buf());
            }
        }
    }

    pub fn handle_edit_file(&self, active_idx: usize, window: HWND) {
        if let Some(lv) = &self.panes[active_idx].list_view {
            if let Some(index) = lv.get_focused_item_index() {
                if let Some(item) = self.panes[active_idx].current_items.get(index as usize) {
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

    pub fn handle_show_file_properties(&mut self, active_idx: usize, window: HWND) {
        let path = if let Some(lv) = &self.panes[active_idx].list_view {
            if let Some(index) = lv.get_focused_item_index() {
                self.panes[active_idx]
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
        use windows::Win32::UI::Shell::{
            SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW, ShellExecuteExW,
        };
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;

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

    pub fn handle_duplicate_file(&mut self, active_idx: usize, window: HWND) {
        let item_data = if let Some(lv) = &self.panes[active_idx].list_view {
            if let Some(index) = lv.get_focused_item_index() {
                self.panes[active_idx]
                    .current_items
                    .get(index as usize)
                    .map(|item| item.path.clone())
            } else {
                None
            }
        } else {
            None
        };

        if let Some(path) = item_data {
            self.handle_duplicate_path(path, window);
        }
    }

    pub fn handle_duplicate_path(&mut self, path: PathBuf, window: HWND) {
        let current_name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            window,
            self.history_manager.clone(),
        );
        let title = crate::fl!("op-duplicate-title");
        if let Some(new_name) = dialog.show(&title, &current_name, self.ui_font.unwrap_or_default())
        {
            if self.file_service.is_some() {
                self.processing_tasks_count += 1;
                self.update_status_bar();
                if let Some(fs) = &self.file_service {
                    fs.request_duplicate_item(path, new_name);
                }
            }
        }
        self.restore_focus();
    }

    pub fn handle_rename_path(&mut self, path: PathBuf, window: HWND) {
        let current_name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            window,
            self.history_manager.clone(),
        );
        if let Some(new_name) =
            dialog.show("Rename", &current_name, self.ui_font.unwrap_or_default())
        {
            if new_name != current_name {
                if self.file_service.is_some() {
                    let new_path = path
                        .parent()
                        .unwrap_or(path.parent().unwrap())
                        .join(&new_name);
                    self.pending_tree_selection_path = Some(new_path);

                    self.processing_tasks_count += 1;
                    self.update_status_bar();
                    if let Some(fs) = &self.file_service {
                        fs.request_rename(path, new_name);
                    }
                }
            }
        }
        self.restore_focus();
    }

    pub fn handle_compress(&mut self, active_idx: usize, window: HWND) {
        let paths = self.panes[active_idx].get_selected_paths();
        if paths.is_empty() {
            return;
        }

        // Determine default zip name
        let default_name = if paths.len() == 1 {
            let stem = paths[0].file_stem().unwrap_or_default().to_string_lossy();
            format!("{}.zip", stem)
        } else {
            // Use the name of the parent folder or just "Archive.zip"
            // For now, let's use the first item's name + .zip or "Archive.zip"
            if let Some(first) = paths.first() {
                let stem = first.file_stem().unwrap_or_default().to_string_lossy();
                format!("{}.zip", stem)
            } else {
                "Archive.zip".to_string()
            }
        };

        let current_path = self.panes[active_idx].get_current_path();
        let default_dest = current_path.join(&default_name);

        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            window,
            self.history_manager.clone(),
        );
        // title: "Compress" (TODO: i18n)
        let title = "Compress";

        if let Some(dest_str) = dialog.show(
            title,
            &default_dest.to_string_lossy(),
            self.ui_font.unwrap_or_default(),
        ) {
            let dest_path = PathBuf::from(dest_str);
            if self.file_service.is_some() {
                self.processing_tasks_count += 1;
                self.update_status_bar();
                if let Some(fs) = &self.file_service {
                    fs.request_compress_items(paths, dest_path);
                }
            }
        }
        self.restore_active_pane_focus();
    }

    pub fn handle_extract(&mut self, active_idx: usize, window: HWND) {
        let paths = self.panes[active_idx].get_selected_paths();
        if let Some(src_path) = paths.first() {
            let current_path = self.panes[active_idx].get_current_path();

            // Suggest extracting to a folder with the same name as the zip
            let stem = src_path.file_stem().unwrap_or_default().to_string_lossy();
            let default_dest = current_path.join(&stem);

            let dialog =
                crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
                    window,
                    self.history_manager.clone(),
                );
            let title = "Extract"; // TODO: i18n

            if let Some(dest_str) = dialog.show(
                title,
                &default_dest.to_string_lossy(),
                self.ui_font.unwrap_or_default(),
            ) {
                let dest_path = PathBuf::from(dest_str);

                if self.file_service.is_some() {
                    self.processing_tasks_count += 1;
                    self.update_status_bar();
                    if let Some(fs) = &self.file_service {
                        fs.request_extract_items(src_path.clone(), dest_path);
                    }
                }
            }
        }
        self.restore_active_pane_focus();
    }

    pub fn handle_create_file(&mut self, active_idx: usize) {
        if self.file_service.is_some() {
            self.processing_tasks_count += 1;
            self.update_status_bar();

            if let Some(fs) = &self.file_service {
                let current_path = self.panes[active_idx].get_current_path();
                fs.request_create_file(current_path.to_path_buf());
            }
        }
    }

    pub fn handle_batch_delete(&mut self, active_idx: usize) {
        let focused_index_to_save = self.panes[active_idx].get_focused_index();
        let paths_to_delete = self.panes[active_idx].get_selected_paths();

        if let Some(index) = focused_index_to_save {
            self.panes[active_idx].set_temp_focused_index(Some(index));
        }

        self.handle_delete_paths(paths_to_delete);
    }

    pub fn handle_delete_path(&mut self, path: PathBuf) {
        self.handle_delete_paths(vec![path]);
    }
    pub fn handle_delete_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }

        if self.file_service.is_some() {
            self.processing_tasks_count += 1;
            self.update_status_bar();

            if let Some(fs) = &self.file_service {
                fs.request_delete_items(paths);
            }
        }
    }

    pub fn handle_copy_move_path(&mut self, path: PathBuf, is_move: bool, window: HWND) {
        self.handle_batch_copy_move_generic(vec![path], is_move, window);
    }

    pub fn handle_batch_copy_move(&mut self, active_idx: usize, is_move: bool, window: HWND) {
        let paths = self.panes[active_idx].get_selected_paths();
        self.handle_batch_copy_move_generic(paths, is_move, window);
    }

    fn handle_batch_copy_move_generic(&mut self, paths: Vec<PathBuf>, is_move: bool, window: HWND) {
        if !paths.is_empty() {
            let active_idx = self.active_pane_index;
            let pane_count = self.panes.len();
            if pane_count > 1 {
                // Dual Pane: Direct Copy/Move
                let dest_idx = (active_idx + 1) % pane_count;
                let dest_path_buf = self.panes[dest_idx].get_current_path().to_path_buf();

                self.handle_copy_move_paths(paths, dest_path_buf, is_move);
            } else {
                // Single Pane: Dialog
                let title = if !is_move {
                    crate::fl!("op-copy-title")
                } else {
                    crate::fl!("op-move-title")
                };
                let current_path_str = self.panes[active_idx]
                    .get_current_path()
                    .to_string_lossy()
                    .to_string();

                let dialog =
                    crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
                        window,
                        self.history_manager.clone(),
                    );
                if let Some(dest_str) =
                    dialog.show(&title, &current_path_str, self.ui_font.unwrap_or_default())
                {
                    // Add to history
                    self.history_manager.add_history(dest_str.clone());
                    if let Some(ab) = &self.address_bar {
                        ab.add_history(&dest_str);
                    }

                    let dest_path = PathBuf::from(dest_str);
                    self.handle_copy_move_paths(paths, dest_path, is_move);
                }
            }
            self.restore_focus();
        }
    }

    pub fn handle_copy_move_paths(
        &mut self,
        paths: Vec<PathBuf>,
        dest_path: PathBuf,
        is_move: bool,
    ) {
        if paths.is_empty() {
            return;
        }

        if self.file_service.is_some() {
            self.processing_tasks_count += 1;
            self.update_status_bar();
            if let Some(fs) = &self.file_service {
                if !is_move {
                    fs.request_copy_items(paths, dest_path);
                } else {
                    fs.request_move_items(paths, dest_path);
                }
            }
        }
    }

    pub fn handle_show_properties(&mut self, active_idx: usize, window: HWND) {
        let item_data = if let Some(lv) = &self.panes[active_idx].list_view {
            if let Some(index) = lv.get_focused_item_index() {
                self.panes[active_idx]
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
        if let Some(new_attributes) =
            dialog.show(&name, attributes, self.ui_font.unwrap_or_default())
        {
            if new_attributes != attributes {
                if self.file_service.is_some() {
                    self.processing_tasks_count += 1;
                    self.update_status_bar();

                    if let Some(fs) = &self.file_service {
                        fs.request_change_attributes(path, new_attributes);
                    }
                }
            }
        }
        self.restore_focus();
    }

    pub fn handle_update_timestamp(&mut self, active_idx: usize, window: HWND) {
        let (targets, default_time) = {
            let pane = &self.panes[active_idx];
            let mut targets = Vec::new();
            let mut default_time = SystemTime::now();

            if let Some(lv) = &pane.list_view {
                // Check selection first
                let indices = lv.get_selected_item_indices();
                if !indices.is_empty() {
                    for idx in indices {
                        if let Some(item) = pane.current_items.get(idx as usize) {
                            targets.push(item.path.clone());
                            // Use the first item's time as default
                            if targets.len() == 1 {
                                if let Some(t) = item.last_modified {
                                    default_time = t;
                                }
                            }
                        }
                    }
                } else {
                    // Fallback to focused item
                    if let Some(idx) = lv.get_focused_item_index() {
                        if let Some(item) = pane.current_items.get(idx as usize) {
                            targets.push(item.path.clone());
                            if let Some(t) = item.last_modified {
                                default_time = t;
                            }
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
        if let Ok(metadata) = std::fs::metadata(&path) {
            if let Ok(modified) = metadata.modified() {
                default_time = modified;
            }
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
        if let Some(system_time) =
            dialog.show(&title, default_time, self.ui_font.unwrap_or_default())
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

    pub fn handle_execute_file(&mut self, _active_idx: usize, window: HWND) {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            window,
            self.history_manager.clone(),
        );
        let title = "Run"; // TODO: i18n
        // Use empty string as default
        if let Some(command) = dialog.show(title, "", self.ui_font.unwrap_or_default()) {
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

    pub fn handle_file_op_complete(&mut self, _op_type: usize) {
        if self.processing_tasks_count > 0 {
            self.processing_tasks_count -= 1;
        }
        self.update_status_bar();
        // Refresh all panes and sync tree to show changes
        let _ = self.refresh_all_panes();

        // Suppress auto-navigation during refresh
        self.ignore_tree_selection_change = true;

        // Update TreeView content (Active path and its parent)
        if let Some(pane) = self.panes.get(self.active_pane_index) {
            let path = pane.get_current_path().to_path_buf();
            self.refresh_tree_path(&path);
            if let Some(parent) = path.parent() {
                self.refresh_tree_path(parent);
            }
        }

        self.ignore_tree_selection_change = false;

        // Sync Logic
        // Check if there is a pending tree selection (e.g. from rename)
        if let Some(pending_path) = self.pending_tree_selection_path.take() {
            // Expand parent first to ensure node exists
            if let Some(parent) = pending_path.parent() {
                self.refresh_tree_path(parent);
            }

            if let Some(h_item) = self.find_tree_item_by_path(&pending_path) {
                if let Some(tv) = &self.tree_view {
                    tv.select_item(h_item);
                }
            }
        } else {
            let current_pane_path = if let Some(pane) = self.panes.get(self.active_pane_index) {
                pane.get_current_path().to_path_buf()
            } else {
                PathBuf::new()
            };

            if self.find_tree_item_by_path(&current_pane_path).is_some() {
                // Path exists (Copy/Properties), restore selection
                self.sync_tree_with_current_path();
            } else {
                // Path gone (Delete), sync pane to whatever Tree selected (Parent)
                if let Some(tree_path) = self.get_tree_selected_path() {
                    if let Some(pane) = self.panes.get_mut(self.active_pane_index) {
                        use crate::domain::virtual_path::VirtualPath;
                        if pane
                            .navigator
                            .set_path(VirtualPath::from_physical(tree_path))
                            .is_ok()
                        {
                            let _ = self.refresh_active_pane(None);
                        }
                    }
                }
            }
        }

        // Restore focus
        self.restore_focus();
    }

    /// 保存されたフォーカス状態に基づいてフォーカスを戻す
    pub fn restore_active_pane_focus(&self) {
        use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
        match self.last_focused_pane {
            super::FocusedPane::TreeView => {
                if let Some(tv) = &self.tree_view {
                    unsafe {
                        let _ = SetFocus(Some(tv.get_handle()));
                        // Ensure we invalidate to redraw correctly if needed
                        // windows::Win32::Graphics::Gdi::InvalidateRect(tv.get_handle(), None, true);
                    }
                } else {
                    // TreeViewがない場合はListViewに戻す
                    self.restore_listview_focus();
                }
            }
            super::FocusedPane::ListView => {
                self.restore_listview_focus();
            }
        }
    }

    fn restore_listview_focus(&self) {
        if let Some(lv) = &self.panes[self.active_pane_index].list_view {
            use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
            unsafe {
                let _ = SetFocus(Some(lv.get_handle()));
            }
        }
    }
}
