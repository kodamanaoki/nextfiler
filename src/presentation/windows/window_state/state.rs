use crate::application::file_service::FileService;
use crate::application::history_manager::HistoryManager;
use crate::domain::FileSystem;
use crate::infrastructure::config_repository::ConfigRepository;
use crate::presentation::components::address_bar::AddressBar;
use crate::presentation::components::pane::Pane;
use crate::presentation::components::status_bar::StatusBar;
use crate::presentation::components::toolbar::Toolbar;
use crate::presentation::components::treeview::TreeView;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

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
    pub toolbar: Option<Toolbar>,
    pub status_bar: Option<StatusBar>,
    pub file_service: Option<FileService>,
    pub history_manager: Arc<HistoryManager>,
    pub config_repository: Option<ConfigRepository>,
    pub file_system: Arc<dyn FileSystem>,
    pub archive_factory: Box<dyn crate::domain::archive_provider::ArchiveFileSystemFactory>,
    pub archive_providers: Vec<Arc<dyn crate::domain::archive_provider::ArchiveProvider>>,
    pub theme: crate::presentation::theme::Theme,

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
