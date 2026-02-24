use super::layout_state::LayoutState;
use super::pane_manager::PaneManager;
use super::search_state::SearchState;
use super::theme_state::ThemeState;
use super::tree_view_state::TreeViewState;
use super::ui_components::UIComponents;
use crate::application::file_service::{FileOperationNotifier, FileService};
use crate::application::history_manager::HistoryManager;
use crate::domain::FileSystem;
use crate::infrastructure::config_repository::ConfigRepository;
use crate::presentation::dialogs::file_progress_dialog::FileProgressDialog;
use crate::presentation::dialogs::service::DialogService;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusedPane {
    ListView,
    TreeView,
}

pub struct WindowState {
    pub pane_manager: PaneManager,
    pub pane_controller: super::pane_controller::PaneController,
    pub tree_view_state: TreeViewState,
    pub tree_controller: super::tree_controller::TreeController,
    pub layout_state: LayoutState,
    pub ui_components: UIComponents,
    pub theme_state: ThemeState,
    pub search_state: SearchState,

    pub file_service: Option<FileService>,
    pub history_manager: Arc<HistoryManager>,
    pub config_repository: Option<ConfigRepository>,
    pub file_system: Arc<dyn FileSystem>,
    pub shell_fs: Arc<dyn FileSystem>,
    pub file_operation_notifier: Arc<dyn FileOperationNotifier>,
    pub archive_factory: Box<dyn crate::domain::archive_provider::ArchiveFileSystemFactory>,
    pub archive_providers: Vec<Arc<dyn crate::domain::archive_provider::ArchiveProvider>>,
    pub dialog_service: Arc<dyn DialogService>,

    // File Operation Status
    pub processing_tasks_count: usize,
    pub progress_dialog: Option<FileProgressDialog>,

    /// 各ペイン（ListView/TreeView）がフォーカスを得た際に保存されるハンドル。
    /// Tabキー等での復帰に使用する。
    pub last_focused_hwnd: Option<windows::Win32::Foundation::HWND>,
}

impl WindowState {}
