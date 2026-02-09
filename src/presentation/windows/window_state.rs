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
use std::time::Instant;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

// Constant for the second List View ID
const ID_LISTVIEW_2: i32 = 5;

// ... imports ...
use std::collections::HashMap;

mod file_operation_handlers;
mod search_controller;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusedPane {
    ListView,
    TreeView,
}

pub struct WindowState {
    pub panes: Vec<Pane>,
    pub active_pane_index: usize,
    pub splitter_pos: f32, // Ratio 0.0 - 1.0 (Between Panes)
    pub is_dragging_splitter: bool,
    pub language: Option<String>,

    pub tree_view: Option<TreeView>,
    pub tree_splitter_pos: f32, // Ratio 0.0 - 1.0 (Between Tree and Panes)
    pub is_dragging_tree_splitter: bool,
    pub ignore_tree_selection_change: bool,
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
    pub last_focused_pane: FocusedPane,

    // Pending selection for tree view after file operations (e.g. rename)
    pub pending_tree_selection_path: Option<PathBuf>,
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

        log::info!(
            "WindowState initialized with: is_dual_pane={}, show_tree_view={}",
            config.window.is_dual_pane,
            config.window.show_tree_view
        );

        Self {
            panes,
            active_pane_index: 0,
            splitter_pos: config.window.splitter_pos.unwrap_or(0.5),
            is_dragging_splitter: false,
            language: config.language.clone(),

            tree_view: None,
            tree_splitter_pos: 0.25, // Default 25% for tree view
            is_dragging_tree_splitter: false,
            ignore_tree_selection_change: false,
            show_tree_view: config.window.show_tree_view,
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
            last_focused_pane: FocusedPane::ListView,
            pending_tree_selection_path: None,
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
        log::info!(
            "set_dual_mode called with enable={}. Current panes count={}",
            enable,
            self.panes.len()
        );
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

        // Ensure UI update
        let _ = self.refresh_all_panes();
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

    pub fn refresh_tree_path(&mut self, path: &std::path::Path) {
        if let Some(h_item) = self.find_tree_item_by_path(path) {
            if let Some(tv) = &self.tree_view {
                tv.delete_children(h_item);
                // Clean up map
                self.tree_item_map
                    .retain(|_, p| !p.starts_with(path) || p == path);

                // Repopulate
                if let Ok(items) = self.file_system.list_directory(path) {
                    let mut dirs: Vec<_> =
                        items.into_iter().filter(|i| i.file_type.is_dir()).collect();
                    dirs.sort_by(|a, b| a.name.cmp(&b.name));

                    for dir in dirs {
                        if dir.name == "." || dir.name == ".." {
                            continue;
                        }
                        let icon_index =
                            crate::presentation::icon_helper::get_file_icon_index(&dir.path);
                        let h_new = tv.insert_item(&dir.name, Some(h_item), 0, icon_index);
                        self.tree_item_map.insert(h_new, dir.path.clone());
                        // Add dummy to child
                        tv.insert_item("", Some(h_new), 0, -1);
                    }
                }
                // Ensure expanded
                tv.expand(h_item);
            }
        }
    }

    /// ツリービューで選択されているアイテムのパスを取得する
    pub fn get_tree_selected_path(&self) -> Option<PathBuf> {
        let tv = self.tree_view.as_ref()?;
        let h_item = tv.get_selected_item();
        if h_item == 0 {
            return None;
        }
        self.tree_item_map.get(&h_item).cloned()
    }

    /// 現在フォーカスがあるコントロールを考慮してフォーカスを戻す
    pub fn restore_focus(&self) {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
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
        let ui_font = self.ui_font.unwrap_or_default();

        // Panes (ListViews)
        for pane in &self.panes {
            if let Some(lv) = &pane.list_view {
                lv.apply_theme(&self.theme, h_font);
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
        use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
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

    pub fn save_config(&self, window_handle: Option<windows::Win32::Foundation::HWND>) {
        if let Some(repo) = &self.config_repository {
            let mut config = repo.load();
            config.window.is_dual_pane = self.panes.len() > 1;
            config.window.show_tree_view = self.show_tree_view;
            config.window.splitter_pos = Some(self.splitter_pos);

            if let Some(hwnd) = window_handle {
                let mut placement = windows::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT {
                    length: std::mem::size_of::<
                        windows::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT,
                    >() as u32,
                    ..Default::default()
                };
                if unsafe {
                    windows::Win32::UI::WindowsAndMessaging::GetWindowPlacement(
                        hwnd,
                        &mut placement,
                    )
                }
                .is_ok()
                {
                    config.window.x = placement.rcNormalPosition.left;
                    config.window.y = placement.rcNormalPosition.top;
                    config.window.width =
                        placement.rcNormalPosition.right - placement.rcNormalPosition.left;
                    config.window.height =
                        placement.rcNormalPosition.bottom - placement.rcNormalPosition.top;
                    config.window.is_maximized = placement.showCmd
                        == windows::Win32::UI::WindowsAndMessaging::SW_SHOWMAXIMIZED.0 as u32;
                }
            }

            log::info!(
                "Saving config. dual_pane={}, show_tree={}",
                config.window.is_dual_pane,
                config.window.show_tree_view
            );
            if let Err(e) = repo.save(&config) {
                log::error!("Failed to save config: {:?}", e);
            } else {
                log::info!("Config saved successfully.");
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
