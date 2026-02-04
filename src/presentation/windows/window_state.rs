use crate::application::file_service::FileService;
use crate::application::history_manager::HistoryManager;
use crate::domain::FileSystem;
use crate::domain::config::AppConfig;
use crate::infrastructure::config_repository::ConfigRepository;
use crate::presentation::components::treeview::TreeView;

use crate::presentation::components::address_bar::AddressBar;
use crate::presentation::components::listview::ListView;
use crate::presentation::components::pane::Pane;
use crate::presentation::components::status_bar::StatusBar;
use crate::presentation::components::toolbar::Toolbar;
use crate::presentation::icon_helper;
use chrono::{DateTime, Local};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

// Constant for the second List View ID
const ID_LISTVIEW_2: i32 = 5;

// ... imports ...
use std::collections::HashMap;

pub struct WindowState {
    pub panes: Vec<Pane>,
    pub active_pane_index: usize,
    pub splitter_pos: f32, // Ratio 0.0 - 1.0 (Between Panes)
    pub is_dragging_splitter: bool,
    pub language: Option<String>,

    pub tree_view: Option<TreeView>,
    pub tree_splitter_pos: f32, // Ratio 0.0 - 1.0 (Between Tree and Panes)
    pub is_dragging_tree_splitter: bool,
    pub show_tree_view: bool,
    pub tree_item_map: HashMap<isize, PathBuf>,

    pub address_bar: Option<AddressBar>,
    // drive_bar field removed
    pub toolbar: Option<Toolbar>,
    pub status_bar: Option<StatusBar>,
    pub file_service: Option<FileService>,
    pub history_manager: Arc<HistoryManager>,
    pub config_repository: Option<ConfigRepository>,
    pub file_system: Arc<dyn FileSystem>,
    pub archive_factory: Box<dyn crate::domain::archive_provider::ArchiveFileSystemFactory>,
    pub archive_providers: Vec<Arc<dyn crate::domain::archive_provider::ArchiveProvider>>,
    pub theme: crate::presentation::theme::Theme,

    // ... fields remain the same ...
    pub is_searching: bool,
    pub search_query: String,
    pub search_last_input: Instant,
    pub search_last_match_index: Option<i32>,

    // File Operation Status
    pub processing_tasks_count: usize,

    pub h_font: Option<windows::Win32::Graphics::Gdi::HFONT>,
    pub ui_font: Option<windows::Win32::Graphics::Gdi::HFONT>,
}

impl Drop for WindowState {
    fn drop(&mut self) {
        if let Some(h_font) = self.h_font {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::DeleteObject(h_font.into());
            }
        }
        if let Some(ui_font) = self.ui_font {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::DeleteObject(ui_font.into());
            }
        }
    }
}

impl WindowState {
    pub fn new(
        config: &AppConfig,
        fs: Arc<dyn FileSystem>,
        history_manager: Arc<HistoryManager>,
        factory: Box<dyn crate::domain::archive_provider::ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn crate::domain::archive_provider::ArchiveProvider>>,
    ) -> Self {
        use crate::presentation::components::pane::Pane;

        let start_path = std::path::PathBuf::from("C:\\");
        // We need to clone factory and providers for the second pane if needed.
        // Factory is Box, so it cannot be cloned easily unless we use Arc or clone method.
        // Changing Factory to Arc<dyn ...> might be better.
        // For now, let's assume we can change the signature to Arc.

        let pane = Pane::new(
            start_path.clone(),
            fs.clone(),
            factory.clone_box(),
            providers.clone(),
        );

        let mut panes = vec![pane];
        if config.window.is_dual_pane {
            let start_path2 = std::path::PathBuf::from("C:\\");
            let pane2 = Pane::new(
                start_path2,
                fs.clone(),
                factory.clone_box(),
                providers.clone(),
            );
            panes.push(pane2);
        }

        Self {
            panes,
            active_pane_index: 0,
            splitter_pos: config.window.splitter_pos,
            is_dragging_splitter: false,
            language: config.language.clone(),

            tree_view: None,
            tree_splitter_pos: 0.25, // Default 25% for tree view
            is_dragging_tree_splitter: false,
            show_tree_view: true,
            tree_item_map: HashMap::new(),

            address_bar: None,
            // drive_bar: None,
            toolbar: None,
            status_bar: None,
            file_service: None,
            history_manager,
            config_repository: None,
            file_system: fs,
            archive_factory: factory,
            archive_providers: providers,
            theme: crate::presentation::theme::Theme::new(&config.theme),
            // ...
            h_font: None,
            ui_font: None,
            is_searching: false,
            search_query: String::new(),
            search_last_input: Instant::now(),
            search_last_match_index: None,
            processing_tasks_count: 0,
        }
    }

    pub fn refresh_active_pane(
        &mut self,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        self.refresh_pane(self.active_pane_index, target_name)
    }

    pub fn refresh_all_panes(&mut self) -> Result<(), windows::core::Error> {
        for i in 0..self.panes.len() {
            self.refresh_pane(i, None)?;
        }
        Ok(())
    }

    pub fn update_ui_state(&mut self) {
        let pane_index = self.active_pane_index;
        if let Some(pane) = self.panes.get(pane_index) {
            // Update Address Bar
            if let Some(ab) = &self.address_bar {
                let path = pane.get_current_path();
                let path_str = path.to_string_lossy();
                ab.set_path(&path_str);
                // Synch drive bar
                if let Some(tb) = &self.toolbar {
                    if let Some(db) = tb.get_drive_bar() {
                        db.select_drive_from_path(&path_str);
                    }
                }
            }

            // Update Status Bar
            self.update_status_bar();
        }
    }

    pub fn update_status_bar(&mut self) {
        if let Some(pane) = self.panes.get(self.active_pane_index) {
            if let Some(sb) = &self.status_bar {
                if self.processing_tasks_count > 0 {
                    let text = crate::fl!("status-processing", count = self.processing_tasks_count);
                    sb.set_text(&text);
                } else {
                    let count = pane.current_items.len();
                    let text = crate::fl!("status-items", count = count);
                    sb.set_text(&text);
                }
            }
        }
    }

    pub fn refresh_pane(
        &mut self,
        pane_index: usize,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        if let Some(pane) = self.panes.get_mut(pane_index) {
            if let Some(lv) = &pane.list_view {
                // Determine selection strategy
                let mut pending_selection = None;

                // Priority 1: Explicit target name (e.g. after mkdir)
                if target_name.is_some() {
                    // Will look for name match later
                }
                // Priority 2: Temp focused index (e.g. after delete)
                else if let Some(idx) = pane.temp_focused_index {
                    pending_selection = Some(idx);
                }
                // Priority 3: Current selection (e.g. reload)
                else {
                    pending_selection = lv.get_selected_item_index();
                }

                // Clear existing items
                lv.delete_all_items();

                // Note: list_current() returns items from the current path
                pane.current_items = pane
                    .navigator
                    .list_current()
                    .map_err(|_| windows::core::Error::from_win32())?;

                if pane_index == self.active_pane_index {
                    // This block was empty in original code, logic moved after loop
                }

                let mut index_to_select = 0; // Default to first item
                let mut target_index_found = None;

                for (i, item) in pane.current_items.iter().enumerate() {
                    if let Some(target) = target_name {
                        if item.name == target {
                            target_index_found = Some(i as i32);
                        }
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
                } else if let Some(idx) = pane.temp_focused_index {
                    // Restore index with bounds checking (handle deletion case)
                    let count = pane.current_items.len() as i32;
                    if count > 0 {
                        if idx >= count {
                            index_to_select = count - 1;
                        } else {
                            index_to_select = idx;
                        }
                    }
                    pane.temp_focused_index = None; // Consumed
                } else if let Some(idx) = pending_selection {
                    // Restore old selection if valid
                    if (idx as usize) < pane.current_items.len() {
                        index_to_select = idx;
                    }
                } else if target_name == Some("") {
                    // Explicit request to reset to 0 (Enter key on folder)
                    index_to_select = 0;
                }

                // Apply selection
                if !pane.current_items.is_empty() {
                    lv.set_selected_item(index_to_select);
                    lv.ensure_visible(index_to_select);
                }
            }
        }

        // After refreshing pane, if it's the active one, update chrome
        if pane_index == self.active_pane_index {
            self.update_ui_state();
            // Ensure status bar reflects processing state
            self.update_status_bar();
        }

        Ok(())
    }

    pub fn set_dual_mode(&mut self, enable: bool, window: HWND) {
        if enable {
            if self.panes.len() < 2 {
                let current_path = self.panes[self.active_pane_index]
                    .get_current_path()
                    .to_path_buf();
                let fs = self.file_system.clone();
                let factory = self.archive_factory.clone_box();
                let providers = self.archive_providers.clone();
                let mut pane = Pane::new(current_path, fs, factory, providers);

                // Init ListView with ID 5
                if let Ok(lv) = ListView::new(window, ID_LISTVIEW_2) {
                    lv.set_columns();
                    pane.list_view = Some(lv);
                }

                self.panes.push(pane);

                // Populate the new pane
                let old_index = self.active_pane_index;
                self.active_pane_index = 1;
                let _ = self.refresh_active_pane(None);
                self.active_pane_index = old_index;
            }
        } else if self.panes.len() > 1 {
            // Destroy ListView of 2nd pane
            if let Some(lv) = &self.panes[1].list_view {
                unsafe {
                    let _ = DestroyWindow(lv.get_handle());
                }
            }
            self.panes.truncate(1);
            self.active_pane_index = 0;
        }
    }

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
                        use windows::core::PCWSTR;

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
        let item_data = if let Some(lv) = &self.panes[active_idx].list_view {
            if let Some(index) = lv.get_focused_item_index() {
                self.panes[active_idx]
                    .current_items
                    .get(index as usize)
                    .map(|item| (item.path.clone(), item.name.clone()))
            } else {
                None
            }
        } else {
            None
        };

        if let Some((path, _name)) = item_data {
            use windows::Win32::UI::Shell::{
                SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW, ShellExecuteExW,
            };
            use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;
            use windows::core::PCWSTR;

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
    }

    pub fn handle_duplicate_file(&mut self, active_idx: usize, window: HWND) {
        let item_data = if let Some(lv) = &self.panes[active_idx].list_view {
            if let Some(index) = lv.get_focused_item_index() {
                self.panes[active_idx]
                    .current_items
                    .get(index as usize)
                    .map(|item| (item.name.clone(), item.path.clone()))
            } else {
                None
            }
        } else {
            None
        };

        if let Some((current_name, path)) = item_data {
            let dialog =
                crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
                    window,
                    self.history_manager.clone(),
                );
            let title = crate::fl!("op-duplicate-title");
            if let Some(new_name) =
                dialog.show(&title, &current_name, self.ui_font.unwrap_or_default())
            {
                if self.file_service.is_some() {
                    self.processing_tasks_count += 1;
                    self.update_status_bar();
                    if let Some(fs) = &self.file_service {
                        fs.request_duplicate_item(path, new_name);
                    }
                }
            }
            self.restore_active_pane_focus();
        }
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

        // We want the user to input the FULL path for destination?
        // FileOperationDialog currently takes an initial value and returns a String.
        // It uses "edit_value" which was "Go to Location" path or "New Name".
        // Here we want to specify the destination ZIP path.
        // Let's pass the default full path string.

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
        // Only support single item extraction for now or iterate?
        // Plan said: "Select a zip file".
        // Let's handle the first selected item if it looks like a zip.

        if let Some(src_path) = paths.first() {
            // Check extension? Optional but good for UX.
            // We can just try to extract.

            // Default destination: current folder?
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

        if self.file_service.is_some() {
            self.processing_tasks_count += 1;
            self.update_status_bar();

            if let Some(fs) = &self.file_service {
                fs.request_delete_items(paths_to_delete);
            }
        }
    }

    pub fn handle_batch_copy_move(&mut self, active_idx: usize, is_move: bool, window: HWND) {
        let paths = self.panes[active_idx].get_selected_paths();

        if !paths.is_empty() {
            let pane_count = self.panes.len();
            if pane_count > 1 {
                // Dual Pane: Direct Copy/Move
                let dest_idx = (active_idx + 1) % pane_count;
                let dest_path_buf = self.panes[dest_idx].get_current_path().to_path_buf();

                if self.file_service.is_some() {
                    self.processing_tasks_count += 1;
                    self.update_status_bar();
                    if let Some(fs) = &self.file_service {
                        if !is_move {
                            fs.request_copy_items(paths, dest_path_buf);
                        } else {
                            fs.request_move_items(paths, dest_path_buf);
                        }
                    }
                }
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
            }
            self.restore_active_pane_focus();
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
            self.restore_active_pane_focus();
        }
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
                                // item.last_modified is Option<SystemTime>
                                // If None, maybe use now or UNKNOWN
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
        self.restore_active_pane_focus();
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
                use windows::core::{HSTRING, PCWSTR};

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
        self.restore_active_pane_focus();
    }

    pub fn handle_file_op_complete(&mut self, _op_type: usize) {
        if self.processing_tasks_count > 0 {
            self.processing_tasks_count -= 1;
        }
        self.update_status_bar();
        // Refresh active pane to show changes
        let _ = self.refresh_active_pane(None);

        // Restore focus to active list view
        self.restore_active_pane_focus();
    }

    /// アクティブなペインのリストビューにフォーカスを戻す
    pub fn restore_active_pane_focus(&self) {
        if let Some(lv) = &self.panes[self.active_pane_index].list_view {
            use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
            unsafe {
                let _ = SetFocus(Some(lv.get_handle()));
            }
        }
    }

    // ========== インクリメンタルサーチ ==========

    /// 検索モードを開始し、最初の文字を設定
    pub fn start_search(&mut self, c: char) {
        self.is_searching = true;
        self.search_query.clear();
        self.search_query.push(c.to_ascii_lowercase());
        self.search_last_input = Instant::now();
        self.search_last_match_index = None;
    }

    /// 検索文字列に文字を追加 (タイムアウト時は検索終了)
    #[allow(dead_code)]
    pub fn append_search_char(&mut self, c: char) {
        use std::time::Duration;
        let now = Instant::now();
        if now.duration_since(self.search_last_input) > Duration::from_secs(1) {
            // タイムアウト: 検索終了
            self.end_search();
            return;
        }
        self.search_query.push(c.to_ascii_lowercase());
        self.search_last_input = now;
    }

    /// 検索モードを終了
    pub fn end_search(&mut self) {
        self.is_searching = false;
        self.search_query.clear();
        self.search_last_match_index = None;
    }

    /// 検索文字列がタイムアウトしているかチェック
    pub fn check_search_timeout(&mut self) -> bool {
        use std::time::Duration;
        if self.is_searching {
            let now = Instant::now();
            if now.duration_since(self.search_last_input) > Duration::from_secs(3) {
                self.end_search();
                return true;
            }
        }
        false
    }

    /// アクティブペインで前方一致するアイテムのインデックスを返す
    /// start_after: このインデックスの次から検索を開始 (Noneなら先頭から)
    pub fn find_matching_item_from(&self, start_after: Option<i32>) -> Option<i32> {
        let pane = self.panes.get(self.active_pane_index)?;
        let query_lower = self.search_query.to_lowercase();
        let item_count = pane.current_items.len() as i32;

        if item_count == 0 {
            return None;
        }

        let start_idx = match start_after {
            Some(idx) => (idx + 1) % item_count,
            None => 0,
        };

        // start_idxから先頭に戻って一周検索
        for offset in 0..item_count {
            let i = ((start_idx + offset) % item_count) as usize;
            if pane.current_items[i]
                .name
                .to_lowercase()
                .starts_with(&query_lower)
            {
                return Some(i as i32);
            }
        }
        None
    }

    /// 前方一致するアイテムを検索 (後方互換用)
    #[allow(dead_code)]
    pub fn find_matching_item(&self) -> Option<i32> {
        self.find_matching_item_from(None)
    }

    pub fn find_tree_item_by_path(&self, path: &std::path::Path) -> Option<isize> {
        for (h_item, p) in &self.tree_item_map {
            if p == path {
                return Some(*h_item);
            }
        }
        None
    }

    pub fn sync_tree_with_current_path(&mut self) {
        if !self.show_tree_view {
            return;
        }

        let current_path = self.panes[self.active_pane_index]
            .navigator
            .get_current_path()
            .to_path_buf();

        if let Some(tv) = &self.tree_view {
            // ルートから順に展開していく
            let mut components = Vec::new();
            let mut p = current_path.as_path();
            while let Some(parent) = p.parent() {
                components.push(p);
                p = parent;
            }
            components.push(p); // ルート (C:\等) を追加
            components.reverse();

            for path in components {
                if let Some(h_item) = self.find_tree_item_by_path(path) {
                    // TreeView の expand はダミーを消して中身を埋める処理が必要
                    // MainWindowActions::handle_wm_notify で TVN_ITEMEXPANDINGW は処理しているが
                    // プログラムからの展開（TVM_EXPAND）では TVN_ITEMEXPANDING は送られないことがある（TVE_EXPANDフラグに依存）
                    // 確実に展開させるため、TVM_EXPAND を送る
                    tv.expand(h_item);

                    // 注意: expand(h_item) を呼び出しただけでは TVN_ITEMEXPANDINGW が発火せず、
                    // dummy ノードの削除と子ノードの追加が行われない可能性がある。
                    // その場合は手動でダミー処理を呼ぶか、メッセージを偽装する必要がある。
                    // とりあえず expand を呼び出し、次に進む。
                }
            }

            // 最後に選択
            if let Some(h_item) = self.find_tree_item_by_path(&current_path) {
                tv.select_item(h_item);
            }
        }
    }

    /// 全コントロールに現在のテーマとフォントを適用する
    pub fn apply_theme_all(&mut self, _window: HWND) {
        self.h_font = self.theme.create_font().ok();

        // UIフォントの更新 (システムメニューフォント)
        if let Some(old_ui_font) = self.ui_font {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::DeleteObject(old_ui_font.into());
            }
        }
        self.ui_font = self.theme.create_system_menu_font().ok();

        // 各コントロールへの適用
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_SETFONT};

        let h_font = self.h_font.unwrap_or_default();
        let w_font = WPARAM(h_font.0 as usize);

        let ui_font = self.ui_font.unwrap_or_default();
        // let w_ui_font = WPARAM(ui_font.0 as usize);

        // Panes (ListViews)
        for pane in &self.panes {
            if let Some(lv) = &pane.list_view {
                let hwnd = lv.get_handle();
                self.theme.apply_theme_to_listview(hwnd);
                unsafe {
                    let _ = SendMessageW(hwnd, WM_SETFONT, Some(w_font), Some(LPARAM(1)));
                }
            }
        }

        // TreeView
        if let Some(tv) = &self.tree_view {
            let hwnd = tv.get_handle();
            self.theme.apply_dark_mode_to_window(hwnd);
            unsafe {
                let _ = SendMessageW(hwnd, WM_SETFONT, Some(w_font), Some(LPARAM(1)));
            }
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
