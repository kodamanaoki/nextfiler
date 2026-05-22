use super::layout_state::LayoutState;
use super::pane_manager::PaneManager;
use super::search_state::SearchState;
use super::theme_state::ThemeState;
use super::tree_view_state::TreeViewState;
use super::ui_components::UIComponents;
use crate::application::auth_service::AuthService;
use crate::application::file_service::{FileOperationNotifier, FileService};
use crate::application::history_manager::HistoryManager;
use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::FileSystem;
use crate::domain::config::ConfigStore;
use crate::presentation::dialogs::service::{DialogService, ProgressDialog};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusedPane {
    ListView,
    TreeView,
}

pub struct WindowServices {
    pub file_service: Option<FileService>,
    pub auth_service: Option<Arc<AuthService>>,
    pub onedrive_business_auth_service: Option<Arc<AuthService>>,
    pub onedrive_personal_auth_service: Option<Arc<AuthService>>,
    pub google_drive_auth_service: Option<Arc<AuthService>>,
    pub dropbox_auth_service: Option<Arc<AuthService>>,
    pub history_manager: Arc<HistoryManager>,
    pub registered_folder_manager: Arc<RegisteredFolderManager>,
    pub config_repository: Option<Arc<dyn ConfigStore>>,
    pub file_system: Arc<dyn FileSystem>,
    pub shell_fs: Arc<dyn FileSystem>,
    pub sharepoint_fs: Option<Arc<dyn FileSystem>>,
    pub onedrive_business_fs: Option<Arc<dyn FileSystem>>,
    pub onedrive_personal_fs: Option<Arc<dyn FileSystem>>,
    pub google_drive_fs: Option<Arc<dyn FileSystem>>,
    pub dropbox_fs: Option<Arc<dyn FileSystem>>,
    pub file_operation_notifier: Arc<dyn FileOperationNotifier>,
    pub archive_factory: Box<dyn crate::domain::archive_provider::ArchiveFileSystemFactory>,
    pub archive_providers: Vec<Arc<dyn crate::domain::archive_provider::ArchiveProvider>>,
    pub dialog_service: Arc<dyn DialogService>,
    pub view_factory: Arc<dyn crate::presentation::components::view_factory::ViewFactory>,
}

pub struct UIState {
    pub pane_manager: PaneManager,
    pub tree_view_state: TreeViewState,
    pub layout_state: LayoutState,
    pub ui_components: UIComponents,
    pub theme_state: ThemeState,
    pub search_state: SearchState,

    // File Operation Status
    pub processing_tasks_count: usize,
    pub progress_dialog: Option<Box<dyn ProgressDialog>>,
    /// progress_dialog が ShowWindow(SW_SHOW) 済みかどうか
    pub progress_dialog_shown: bool,
    pub current_op_label: Option<String>,

    /// 各ペイン（ListView/TreeView）がフォーカスを得た際に保存されるハンドル。
    /// Tabキー等での復帰に使用する。
    pub last_focused_hwnd: Option<windows::Win32::Foundation::HWND>,

    /// トースト通知マネージャー。メインウィンドウ生成後に初期化される。
    pub toast_manager: Option<crate::presentation::components::toast_notification::ToastManager>,
}

pub struct WindowState {
    pub ui: UIState,
    pub services: WindowServices,
}

impl WindowState {}
