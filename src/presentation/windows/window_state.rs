//! ウィンドウ状態管理モジュール
//!
//! このモジュールはメインウィンドウの状態管理を担当します。

pub mod file_execute_controller;
pub mod file_operation_controller;
mod file_operation_logic;
pub mod file_ops_properties;
mod initialization;
pub mod layout_controller;
pub mod omnibar_controller;
pub mod pane_controller;
pub mod preview_controller;
pub mod search_controller;
mod state;
pub mod tab;
pub mod tree_controller;
pub mod undo_controller;

pub mod layout_state;
pub mod pane_manager;
pub mod search_state;
pub mod theme_state;
pub mod tree_view_state;
pub mod ui_components;

pub use file_execute_controller::FileExecuteController;
pub use file_operation_controller::FileOperationController;
pub use file_ops_properties::FilePropertiesController;
pub use layout_controller::LayoutController;
pub use omnibar_controller::OmnibarController;
pub use pane_controller::PaneController;
pub use preview_controller::PreviewController;
pub use search_controller::SearchController;
pub use state::{FocusedPane, UIState, WindowServices, WindowState};
pub use tree_controller::TreeController;
pub use undo_controller::{OperationRecord, UndoController};
