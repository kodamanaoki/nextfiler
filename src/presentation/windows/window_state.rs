//! ウィンドウ状態管理モジュール
//!
//! このモジュールはメインウィンドウの状態管理を担当します。

pub mod dir_watcher_controller;
pub mod directory_listing_controller;
pub mod disk_space;
pub mod duplicate_finder_controller;
pub mod file_execute_controller;
pub mod file_operation_controller;
mod file_operation_logic;
pub mod file_ops_properties;
pub mod file_verify_controller;
pub mod folder_compare_controller;
pub mod folder_existence;
pub mod folder_size_controller;
pub mod folder_sync_controller;
pub mod fs_event_stat;
pub mod home_controller;
mod initialization;
pub mod jump_list_controller;
pub mod layout_controller;
pub mod navigation_controller;
pub mod omnibar_controller;
pub mod overlay_controller;
pub mod pane_controller;
pub mod pane_lifecycle_controller;
#[cfg(test)]
pub(crate) mod pane_test_support;
pub mod preview_controller;
pub mod quick_look_controller;
pub mod roles_controller;
pub mod search_controller;
mod state;
pub mod status_ui_controller;
pub mod tab;
pub mod tree_controller;
pub mod undo_controller;
pub mod user_command_controller;
pub mod view_settings_controller;

pub mod layout_state;
pub mod pane_manager;
pub mod search_state;
pub mod theme_state;
pub mod tree_view_state;
pub mod ui_components;

pub use dir_watcher_controller::DirWatcherController;
pub use directory_listing_controller::DirectoryListingController;
pub use disk_space::DiskSpaceState;
pub use duplicate_finder_controller::{DuplicateFinderController, PendingDuplicateScan};
pub use file_execute_controller::FileExecuteController;
pub use file_operation_controller::FileOperationController;
pub use file_ops_properties::FilePropertiesController;
pub use file_verify_controller::{FileVerifyController, PendingVerify};
pub use folder_compare_controller::FolderCompareController;
pub use folder_existence::FolderExistenceState;
pub use folder_size_controller::{FolderSizeController, FolderSizeState};
pub use folder_sync_controller::{FolderSyncController, PendingSync};
pub use home_controller::{HomeController, HomeLoadState};
pub use jump_list_controller::JumpListController;
pub use layout_controller::LayoutController;
pub use navigation_controller::NavigationController;
pub use omnibar_controller::OmnibarController;
pub use overlay_controller::{OverlayController, OverlayScanState};
pub use pane_controller::PaneController;
pub use pane_lifecycle_controller::PaneLifecycleController;
pub use preview_controller::PreviewController;
pub use quick_look_controller::QuickLookController;
pub use roles_controller::RolesController;
pub use search_controller::SearchController;
pub use state::{FocusedPane, UIState, WindowServices, WindowState};
pub use status_ui_controller::StatusUiController;
pub use tab::{PendingSelection, SelectionRestore};
pub use tree_controller::TreeController;
pub use undo_controller::{OperationRecord, UndoController};
pub use user_command_controller::UserCommandController;
pub use view_settings_controller::ViewSettingsController;
