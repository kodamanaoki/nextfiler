use super::WindowState;
use super::layout_state::LayoutState;
use super::pane_manager::PaneManager;
use super::search_state::SearchState;
use super::theme_state::ThemeState;
use super::tree_view_state::TreeViewState;
use super::ui_components::UIComponents;
use crate::application::history_manager::HistoryManager;
use crate::domain::FileSystem;
use crate::domain::config::AppConfig;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::pane::Pane;
use crate::presentation::theme::Theme;
use std::path::PathBuf;
use std::sync::Arc;
use windows::Win32::Graphics::Gdi::DeleteObject;

// Constant for the second List View ID
// Duplicate definition removed

impl Drop for WindowState {
    fn drop(&mut self) {
        if let Some(h_font) = self.theme_state.h_font {
            unsafe {
                let _ = DeleteObject(h_font.into());
            }
        }
        if let Some(ui_font) = self.theme_state.ui_font {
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
        notifier: Arc<dyn crate::application::file_service::FileOperationNotifier>,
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

        let mut pane_manager = PaneManager::new(pane);

        // Restore history if available
        if let Some(history_config) = &config.history {
            if !history_config.history.is_empty() {
                let mut v_history = Vec::new();
                for path_str in &history_config.history {
                    // Currently only supports physical paths for history restoration
                    v_history.push(VirtualPath::from_physical(PathBuf::from(path_str)));
                }

                if !pane_manager.panes.is_empty() {
                    let tab = pane_manager.panes[0].active_tab_mut();
                    tab.navigator
                        .restore_history(v_history, history_config.current_index);
                }
            }
        }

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
            pane_manager.panes.push(pane2);
        }

        let layout_state = LayoutState {
            pane_splitter_pos: config.window.splitter_pos.unwrap_or(0.5),
            tree_splitter_pos: 0.25,
            show_tree_view: config.window.show_tree_view,
            ..Default::default()
        };

        let mut theme_state = ThemeState::new(Theme::new(&config.theme));
        theme_state.language = config.language.clone();

        let tree_view_state = TreeViewState::new(fs.clone());
        let ui_components = UIComponents::default();
        let search_state = SearchState::default();
        let config_repository = None; // Assuming this is initialized elsewhere or is optional
        let file_system = fs;
        let archive_factory = factory;
        let archive_providers = providers;

        WindowState {
            pane_manager,
            tree_view_state,
            layout_state,
            ui_components,
            theme_state,
            search_state,
            file_service: None,
            history_manager,
            config_repository,
            file_system,
            file_operation_notifier: notifier,
            archive_factory,
            archive_providers,
            processing_tasks_count: 0,
        }
    }
}
