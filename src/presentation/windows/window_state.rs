//! ウィンドウ状態管理モジュール
//!
//! このモジュールはメインウィンドウの状態管理を担当します。

mod file_operation_handlers;
mod search_controller;
mod state;

pub use state::FocusedPane;
pub use state::WindowState;
