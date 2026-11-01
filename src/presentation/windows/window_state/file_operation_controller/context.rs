use crate::application::history_manager::HistoryManager;
use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::FileSystem;
use crate::presentation::dialogs::service::DialogService;
use crate::presentation::windows::window_state::state::WindowState;
use std::sync::Arc;
use windows::Win32::Graphics::Gdi::HFONT;

/// A struct that gathers the services the file-operation methods all need.
/// It collects the tuple-destructuring + multiple `.clone()` pattern in this one place.
pub struct OperationContext {
    pub active_fs: Arc<dyn FileSystem>,
    pub history: Vec<String>,
    pub font: HFONT,
    pub history_manager: Arc<HistoryManager>,
    pub dialog_service: Arc<dyn DialogService>,
    pub registered_folder_manager: Arc<RegisteredFolderManager>,
}

impl OperationContext {
    pub fn from_state(state: &WindowState) -> Self {
        let active_idx = state.ui.pane_manager.active_pane_index();
        Self {
            active_fs: state.ui.pane_manager.panes[active_idx].get_current_fs(),
            history: state
                .services
                .history_manager
                .get_history()
                .unwrap_or_default(),
            font: state.ui.theme_state.ui_font.unwrap_or_default(),
            history_manager: state.services.history_manager.clone(),
            dialog_service: state.services.dialog_service.clone(),
            registered_folder_manager: state.services.registered_folder_manager.clone(),
        }
    }
}
