//! ウィンドウ状態管理モジュール
//!
//! このモジュールはメインウィンドウの状態管理を担当します。

mod file_operation_controller;
mod file_operation_handlers;
mod file_operation_logic;
mod file_ops_crud;
mod file_ops_execute;
mod file_ops_properties;
mod file_ops_transfer;
mod initialization;
mod layout_config;
mod pane_controller;
mod search_controller;
mod state;
pub mod tab;
mod tree_controller;
mod tree_view_management;
mod ui_management;

// 新しいコンポーネントモジュール
pub mod layout_state;
pub mod pane_manager;
pub mod search_state;
pub mod theme_state;
pub mod tree_view_state;
pub mod ui_components;

pub use state::FocusedPane;
pub use state::WindowState;
