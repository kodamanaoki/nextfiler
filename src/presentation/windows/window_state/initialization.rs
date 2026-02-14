use super::WindowState;
use crate::application::history_manager::HistoryManager;
use crate::domain::FileSystem;
use crate::domain::config::AppConfig;
use crate::presentation::components::pane::Pane;
use crate::presentation::theme::Theme;
use crate::presentation::windows::window_state::FocusedPane;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use windows::Win32::Graphics::Gdi::DeleteObject;

// Constant for the second List View ID
// Duplicate definition removed

impl Drop for WindowState {
    fn drop(&mut self) {
        if let Some(h_font) = self.h_font {
            unsafe {
                let _ = DeleteObject(h_font.into());
            }
        }
        if let Some(ui_font) = self.ui_font {
            unsafe {
                let _ = DeleteObject(ui_font.into());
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
        let start_path = config
            .window
            .left_pane_path
            .clone()
            .map(std::path::PathBuf::from)
            .filter(|p| p.exists())
            .unwrap_or_else(|| std::path::PathBuf::from("C:\\"));

        let pane = Pane::new(
            start_path.clone(),
            fs.clone(),
            factory.clone_box(),
            providers.clone(),
        );

        let mut panes = vec![pane];
        if config.window.is_dual_pane {
            let start_path2 = config
                .window
                .right_pane_path
                .clone()
                .map(std::path::PathBuf::from)
                .filter(|p| p.exists())
                .unwrap_or_else(|| std::path::PathBuf::from("C:\\"));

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
            toolbar: None,
            status_bar: None,
            file_service: None,
            history_manager,
            config_repository: None,
            file_system: fs,
            archive_factory: factory,
            archive_providers: providers,
            theme: Theme::new(&config.theme),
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
}
