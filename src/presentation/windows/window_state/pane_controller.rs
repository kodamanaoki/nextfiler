use super::{WindowState, layout_controller::LayoutController};
use crate::domain::error::AppError;
use crate::domain::file_system::FileType;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::pane::Pane;
use crate::presentation::components::specs::{AddressBarOperation, DriveBarOperation};
use crate::presentation::icon_helper;
use crate::presentation::utils::format_with_commas;
use chrono::{DateTime, Local};
use windows::Win32::Foundation::{HWND, LPARAM};

pub struct PaneController;

impl PaneController {
    fn with_pane_mut<T, F>(state: &mut WindowState, pane_index: usize, f: F) -> Result<T, AppError>
    where
        F: FnOnce(&mut Pane) -> Result<T, AppError>,
    {
        state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .ok_or_else(|| AppError::PathNotFound("Pane not found".to_string()))
            .and_then(f)
    }

    pub fn go_up(
        state: &mut WindowState,
        pane_index: usize,
    ) -> Result<Vec<crate::domain::FileItem>, AppError> {
        Self::with_pane_mut(state, pane_index, |pane| {
            pane.active_tab_mut().navigator.go_up()
        })
    }

    pub fn set_path(
        state: &mut WindowState,
        pane_index: usize,
        path: VirtualPath,
    ) -> Result<Vec<crate::domain::FileItem>, AppError> {
        Self::with_pane_mut(state, pane_index, |pane| {
            pane.active_tab_mut().navigator.set_path(path)
        })
    }

    pub fn get_focused_item(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<&crate::domain::FileItem> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let lv = pane.active_tab().list_view.as_ref()?;
        let index = lv.get_focused_item_index()?;
        pane.active_tab().current_items.get(index as usize)
    }

    pub fn refresh_active_pane(
        state: &mut WindowState,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        Self::refresh_pane(state, state.ui.pane_manager.active_pane_index, target_name)
    }

    pub fn refresh_all_panes(state: &mut WindowState) -> Result<(), windows::core::Error> {
        for i in 0..state.ui.pane_manager.panes.len() {
            Self::refresh_pane(state, i, None)?;
        }
        Ok(())
    }

    /// ナビゲーション成功時に取得済みの items を使って描画する。
    /// `refresh_pane` と異なり `list_current()` を呼ばないため二重取得を防ぐ。
    pub fn apply_items_to_active_pane(
        state: &mut WindowState,
        items: Vec<crate::domain::FileItem>,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        Self::apply_items_to_pane(
            state,
            state.ui.pane_manager.active_pane_index,
            items,
            target_name,
        )
    }

    /// 指定ペインに取得済みの items を描画する（再取得なし）。
    pub fn apply_items_to_pane(
        state: &mut WindowState,
        pane_index: usize,
        items: Vec<crate::domain::FileItem>,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            let tab = pane.active_tab_mut();
            if let Some(lv) = &tab.list_view {
                // Determine selection strategy
                let strategy = if let Some(target) = target_name {
                    if target.is_empty() {
                        SelectionStrategy::Index(0)
                    } else {
                        SelectionStrategy::Name(target.to_string())
                    }
                } else if let Some(idx) = tab.temp_focused_index {
                    SelectionStrategy::TempIndex(idx)
                } else {
                    SelectionStrategy::Restore(lv.get_selected_item_index())
                };

                lv.delete_all_items();
                tab.current_items = items;

                for (i, item) in tab.current_items.iter().enumerate() {
                    let size_str = if item.file_type.is_dir() {
                        format!(" {}", crate::fl!("file-size-dir"))
                    } else {
                        format_with_commas(item.size)
                    };

                    let type_str = if item.file_type == FileType::ParentDir {
                        String::new()
                    } else if item.file_type.is_dir() {
                        crate::fl!("file-type-dir")
                    } else if let Some(ext) = item.path.extension() {
                        crate::fl!(
                            "file-type-file",
                            ext = ext.to_string_lossy().to_string().to_uppercase()
                        )
                    } else {
                        crate::fl!("file-type-file-generic")
                    };

                    let date_str = if item.file_type == FileType::ParentDir {
                        String::new()
                    } else if let Some(modified) = item.last_modified {
                        let dt: DateTime<Local> = modified.into();
                        dt.format("%Y/%m/%d %H:%M").to_string()
                    } else {
                        crate::fl!("file-date-unknown")
                    };

                    let icon_index = {
                        let path_str = item.path.to_string_lossy();
                        if path_str.starts_with("https://")
                            || (item.path.is_relative()
                                && !VirtualPath::is_shell_parsing_name(&path_str))
                        {
                            icon_helper::get_file_icon_index_virtual(&item.file_type, &item.name)
                        } else {
                            icon_helper::get_file_icon_index(&item.path)
                        }
                    };
                    lv.add_item(
                        i as i32, &item.name, &size_str, &type_str, &date_str, icon_index,
                    );
                    lv.set_item_state_image(i as i32, 0);
                }

                let index_to_select = strategy.determine_index(&tab.current_items);

                if !tab.current_items.is_empty() {
                    lv.set_selected_item(index_to_select);
                    lv.ensure_visible(index_to_select);
                }

                if let SelectionStrategy::TempIndex(_) = strategy {
                    tab.temp_focused_index = None;
                }

                pane.update_active_tab_text();
            }
        }

        if pane_index == state.ui.pane_manager.active_pane_index {
            Self::update_ui_state(state);
            Self::update_status_bar(state);
        }

        Ok(())
    }

    pub fn update_ui_state(state: &mut WindowState) {
        let pane_index = state.ui.pane_manager.active_pane_index;
        if let Some(pane) = state.ui.pane_manager.panes.get(pane_index) {
            // Update Address Bar
            if let Some(ab) = &state.ui.ui_components.address_bar {
                let path = pane.get_current_path();

                // 表示名を取得
                let display_name = if let VirtualPath::Shell(s) = path {
                    state
                        .services
                        .shell_fs
                        .get_display_name(&std::path::PathBuf::from(s))
                        .unwrap_or_else(|| path.to_string_lossy())
                } else {
                    path.address_bar_path()
                };

                ab.set_path(&display_name);

                // Synch drive bar
                if let Some(tb) = &state.ui.ui_components.toolbar
                    && let Some(db) = tb.get_drive_bar()
                {
                    db.select_drive_from_path(&path.to_string_lossy());
                }
            }

            // Update Status Bar
            Self::update_status_bar(state);
        }
    }

    pub fn update_status_bar(state: &mut WindowState) {
        if let Some(pane) = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index)
            && let Some(sb) = &state.ui.ui_components.status_bar
        {
            // Part 0: Item count or processing status
            if state.ui.processing_tasks_count > 0 {
                let text = crate::fl!("status-processing", count = state.ui.processing_tasks_count);
                sb.set_text(&text);
            } else {
                let count = pane.active_tab().current_items.len();
                let text = crate::fl!("status-items", count = count);
                sb.set_text(&text);
            }

            // Part 1: Microsoft 365 connection status (SharePoint + OneDrive for Business)
            if let Some(auth) = &state.services.auth_service {
                if auth.is_authenticated().unwrap_or_else(|e| {
                    log::error!("is_authenticated failed: {e}");
                    false
                }) {
                    let msg = if let Some(user_display) =
                        auth.get_user_display().unwrap_or_else(|e| {
                            log::error!("get_user_display failed: {e}");
                            None
                        }) {
                        crate::fl!("status-m365-connected", user = user_display)
                    } else {
                        crate::fl!("status-m365-connected-anonymous")
                    };
                    sb.set_part_text(1, &msg);
                } else {
                    sb.set_part_text(1, "");
                }
            }

            // Part 2: OneDrive Personal connection status
            if let Some(auth) = &state.services.onedrive_personal_auth_service {
                if auth.is_authenticated().unwrap_or_else(|e| {
                    log::error!("is_authenticated failed: {e}");
                    false
                }) {
                    let msg = if let Some(user_display) =
                        auth.get_user_display().unwrap_or_else(|e| {
                            log::error!("get_user_display failed: {e}");
                            None
                        }) {
                        crate::fl!("status-odp-connected", user = user_display)
                    } else {
                        crate::fl!("status-odp-connected-anonymous")
                    };
                    sb.set_part_text(2, &msg);
                } else {
                    sb.set_part_text(2, "");
                }
            }

            // Part 3: Google Drive connection status
            if let Some(auth) = &state.services.google_drive_auth_service {
                if auth.is_authenticated().unwrap_or_else(|e| {
                    log::error!("is_authenticated failed: {e}");
                    false
                }) {
                    let msg = if let Some(user_display) =
                        auth.get_user_display().unwrap_or_else(|e| {
                            log::error!("get_user_display failed: {e}");
                            None
                        }) {
                        crate::fl!("status-gd-connected", user = user_display)
                    } else {
                        crate::fl!("status-gd-connected-anonymous")
                    };
                    sb.set_part_text(3, &msg);
                } else {
                    sb.set_part_text(3, "");
                }
            }
        }
    }

    pub fn refresh_pane(
        state: &mut WindowState,
        pane_index: usize,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        let items = if let Some(pane) = state.ui.pane_manager.panes.get(pane_index) {
            pane.active_tab()
                .navigator
                .list_current()
                .map_err(|_| windows::core::Error::from_thread())?
        } else {
            return Ok(());
        };

        Self::apply_items_to_pane(state, pane_index, items, target_name)
    }

    pub fn set_dual_mode(state: &mut WindowState, enable: bool, window: HWND) {
        if enable {
            if state.ui.pane_manager.panes.len() < 2 {
                let current_path = state.ui.pane_manager.panes
                    [state.ui.pane_manager.active_pane_index]
                    .get_current_path()
                    .clone();
                let fs = state.services.file_system.clone();
                let shell_fs = state.services.shell_fs.clone();
                let sharepoint_fs = state.services.sharepoint_fs.clone();
                let auth_service = state.services.auth_service.clone();
                let onedrive_business_auth_service =
                    state.services.onedrive_business_auth_service.clone();
                let onedrive_personal_auth_service =
                    state.services.onedrive_personal_auth_service.clone();
                let google_drive_auth_service = state.services.google_drive_auth_service.clone();
                let factory = state.services.archive_factory.clone_box();
                let providers = state.services.archive_providers.clone();
                let mut pane = crate::presentation::components::pane::Pane::new(
                    current_path,
                    fs,
                    shell_fs,
                    sharepoint_fs,
                    auth_service,
                    onedrive_business_auth_service,
                    onedrive_personal_auth_service,
                    google_drive_auth_service,
                    factory,
                    providers,
                );

                // Init ListView with ID 6 (LIST_VIEW_2)
                if let Ok(boxed_lv) = state
                    .services
                    .view_factory
                    .create_list_view(window, crate::presentation::constants::id::LIST_VIEW_2)
                {
                    boxed_lv.set_columns(&state.ui.theme_state.theme);
                    if let Some(font) = state.ui.theme_state.h_font {
                        boxed_lv.apply_theme(&state.ui.theme_state.theme, font);
                    }

                    pane.active_tab_mut().list_view = Some(boxed_lv);
                }

                // Initialize TabControl for Pane 2
                if let Ok(mut boxed_tc) = state
                    .services
                    .view_factory
                    .create_tab_control(window, crate::presentation::constants::id::TAB_CONTROL_2)
                {
                    if let Some(ui_font) = state.ui.theme_state.ui_font {
                        boxed_tc.apply_theme(&state.ui.theme_state.theme, ui_font);
                    } else if let Some(h_font) = state.ui.theme_state.h_font {
                        boxed_tc.apply_theme(&state.ui.theme_state.theme, h_font);
                    }
                    boxed_tc.set_dpi(state.ui.theme_state.theme.dpi);

                    pane.tab_control = Some(boxed_tc);
                    pane.sync_tabs();
                }

                state.ui.pane_manager.panes.push(pane);

                // Populate the new pane
                let old_index = state.ui.pane_manager.active_pane_index;
                state.ui.pane_manager.active_pane_index = 1;
                let _ = Self::refresh_active_pane(state, None);
                state.ui.pane_manager.active_pane_index = old_index;
            }
        } else if state.ui.pane_manager.panes.len() > 1 {
            // 2ペイン目を削除（RAIIにより自動的にリソース解放される）
            state.ui.pane_manager.panes.truncate(1);
            state.ui.pane_manager.active_pane_index = 0;
        }

        // Ensure UI update
        let _ = Self::refresh_all_panes(state);
    }

    pub fn close_tab(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        tab_identifier: LPARAM,
    ) {
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            let tab_idx = tab_identifier.0 as usize;

            if pane.tabs.len() > 1 {
                // RAIIによりTabがドロップされる際にListViewも自動破棄される
                pane.remove_tab(tab_idx);

                // Switch focus to this pane if it wasn't active
                state.ui.pane_manager.active_pane_index = pane_index;

                // Refresh UI
                let _ = Self::refresh_pane(state, pane_index, None);

                // Ensure the active tab's list view is visible
                if let Some(pane) = state.ui.pane_manager.panes.get(pane_index)
                    && let Some(lv) = &pane.active_tab().list_view
                {
                    lv.set_visible(true);
                }

                Self::update_ui_state(state);

                // Layout update for new tab button positions
                use crate::presentation::windows::main_window_layout::MainWindowLayout;
                unsafe {
                    let mut rect = windows::Win32::Foundation::RECT::default();
                    let _ =
                        windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
                    MainWindowLayout::layout(
                        window,
                        state,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                    );
                }

                // Restore focus to list view
                LayoutController::restore_active_pane_focus(state);
            } else {
                // Last tab in the pane
                if state.ui.pane_manager.panes.len() > 1 {
                    // 2-pane mode: Close the targeted pane
                    let removed_index = pane_index;
                    state.ui.pane_manager.panes.remove(removed_index);

                    // If we removed the first pane (left), the second pane (right) becomes pane 0.
                    // We must update its control IDs to match the primary pane IDs.
                    if removed_index == 0
                        && let Some(pane) = state.ui.pane_manager.panes.first()
                    {
                        unsafe {
                            use windows::Win32::UI::WindowsAndMessaging::{
                                GWLP_ID, SetWindowLongPtrW,
                            };
                            if let Some(tc) = &pane.tab_control {
                                SetWindowLongPtrW(
                                    tc.get_handle(),
                                    GWLP_ID,
                                    crate::presentation::constants::id::TAB_CONTROL_1 as isize,
                                );
                            }
                            if let Some(lv) = &pane.active_tab().list_view {
                                SetWindowLongPtrW(
                                    lv.get_handle(),
                                    GWLP_ID,
                                    crate::presentation::constants::id::LIST_VIEW as isize,
                                );
                            }
                        }
                    }

                    state.ui.pane_manager.active_pane_index = 0;

                    // レイアウトを強制更新（view_mode.rs のパターンに合わせる）
                    use windows::Win32::Foundation::{RECT, TRUE};
                    use windows::Win32::Graphics::Gdi::InvalidateRect;
                    use windows::Win32::UI::WindowsAndMessaging::{
                        GetClientRect, SendMessageW, WM_SIZE,
                    };
                    let mut rect = RECT::default();
                    unsafe {
                        let _ = GetClientRect(window, &mut rect);
                        let _ = SendMessageW(
                            window,
                            WM_SIZE,
                            Some(windows::Win32::Foundation::WPARAM(0)),
                            Some(windows::Win32::Foundation::LPARAM(
                                (((rect.bottom - rect.top) as isize) << 16)
                                    | ((rect.right - rect.left) as isize),
                            )),
                        );
                        let _ = InvalidateRect(Some(window), None, TRUE.into());
                    }

                    // Focus should already be on pane 0
                    LayoutController::restore_active_pane_focus(state);
                } else {
                    // 1-pane mode: Keep the last tab
                    // NOP as per requirements, but restore focus to list view
                    LayoutController::restore_active_pane_focus(state);
                }
            }
        }
    }
}

#[derive(Debug)]
enum SelectionStrategy {
    Name(String),
    TempIndex(i32),
    Index(i32),
    Restore(Option<i32>),
}

impl SelectionStrategy {
    fn determine_index(&self, items: &[crate::domain::FileItem]) -> i32 {
        if items.is_empty() {
            return 0;
        }

        match self {
            SelectionStrategy::Name(name) => {
                if let Some(idx) = items.iter().position(|item| &item.name == name) {
                    return idx as i32;
                }
                0 // Default to 0 if not found
            }
            SelectionStrategy::TempIndex(idx) | SelectionStrategy::Index(idx) => {
                let idx = *idx;
                let count = items.len() as i32;
                if idx >= count {
                    count - 1
                } else if idx < 0 {
                    0
                } else {
                    idx
                }
            }
            SelectionStrategy::Restore(Some(idx)) => {
                let idx = *idx;
                if (idx as usize) < items.len() { idx } else { 0 }
            }
            SelectionStrategy::Restore(None) => 0,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::archive_provider::ArchiveFileSystemFactory;
    use crate::presentation::components::pane::Pane;
    use crate::presentation::theme::Theme;
    use crate::presentation::windows::window_state::UIState;
    use crate::presentation::windows::window_state::layout_state::LayoutState;
    use crate::presentation::windows::window_state::pane_manager::PaneManager;
    use crate::presentation::windows::window_state::search_state::SearchState;
    use crate::presentation::windows::window_state::state::WindowServices;
    use crate::presentation::windows::window_state::theme_state::ThemeState;
    use crate::presentation::windows::window_state::tree_view_state::TreeViewState;
    use crate::presentation::windows::window_state::ui_components::UIComponents;
    use crate::tests::mocks::{
        CapturingFileOperationNotifier, MockDialogService, MockFactory, MockFileSystem,
        MockViewFactory,
    };
    use std::path::PathBuf;
    use std::sync::Arc;
    use windows::Win32::Foundation::HWND;

    fn create_test_state() -> WindowState {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let history_manager = Arc::new(crate::application::history_manager::HistoryManager::new());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let dialog_service = Arc::new(MockDialogService::new());
        let view_factory = Arc::new(MockViewFactory);
        let archive_factory = Box::new(MockFactory {});

        let pane = Pane::new(
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            None,
            archive_factory.clone_box(),
            Vec::new(),
        );

        WindowState {
            ui: UIState {
                pane_manager: PaneManager::new(pane),
                tree_view_state: TreeViewState::default(),
                layout_state: LayoutState::default(),
                ui_components: UIComponents::default(),
                theme_state: ThemeState::new(Theme::new(&None)),
                search_state: SearchState::default(),
                processing_tasks_count: 0,
                progress_dialog: None,
                progress_dialog_shown: false,
                current_op_label: None,
                last_focused_hwnd: None,
                toast_manager: None,
            },
            services: WindowServices {
                file_service: None,
                auth_service: None,
                onedrive_business_auth_service: None,
                onedrive_personal_auth_service: None,
                google_drive_auth_service: None,
                history_manager,
                registered_folder_manager: Arc::new(
                    crate::application::registered_folder_manager::RegisteredFolderManager::new(),
                ),
                config_repository: None,
                file_system: fs.clone(),
                shell_fs: fs,
                sharepoint_fs: None,
                onedrive_business_fs: None,
                onedrive_personal_fs: None,
                google_drive_fs: None,
                file_operation_notifier: notifier,
                archive_factory,
                archive_providers: Vec::new(),
                dialog_service,
                view_factory,
            },
        }
    }

    #[test]
    fn test_go_up() {
        let fs = Arc::new(MockFileSystem::new(vec![
            "C:\\",
            "C:\\test",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        ]));
        let history_manager = Arc::new(crate::application::history_manager::HistoryManager::new());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let dialog_service = Arc::new(MockDialogService::new());
        let view_factory = Arc::new(MockViewFactory);
        let archive_factory = Box::new(MockFactory {});

        // Use the SAME fs for both Pane and WindowServices
        let pane = Pane::new(
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            fs.clone(),
            fs.clone(),
            None,
            None,
            None,
            None,
            None,
            archive_factory.clone_box(),
            Vec::new(),
        );

        let mut state = WindowState {
            ui: UIState {
                pane_manager: PaneManager::new(pane),
                tree_view_state: TreeViewState::default(),
                layout_state: LayoutState::default(),
                ui_components: UIComponents::default(),
                theme_state: ThemeState::new(Theme::new(&None)),
                search_state: SearchState::default(),
                processing_tasks_count: 0,
                progress_dialog: None,
                progress_dialog_shown: false,
                current_op_label: None,
                last_focused_hwnd: None,
                toast_manager: None,
            },
            services: WindowServices {
                file_service: None,
                auth_service: None,
                onedrive_business_auth_service: None,
                onedrive_personal_auth_service: None,
                google_drive_auth_service: None,
                history_manager,
                registered_folder_manager: Arc::new(
                    crate::application::registered_folder_manager::RegisteredFolderManager::new(),
                ),
                config_repository: None,
                file_system: fs.clone(),
                shell_fs: fs,
                sharepoint_fs: None,
                onedrive_business_fs: None,
                onedrive_personal_fs: None,
                google_drive_fs: None,
                file_operation_notifier: notifier,
                archive_factory,
                archive_providers: Vec::new(),
                dialog_service,
                view_factory,
            },
        };

        let path = VirtualPath::from_physical(PathBuf::from("C:\\test"));
        PaneController::set_path(&mut state, 0, path).expect("set_path should succeed");

        let result = PaneController::go_up(&mut state, 0);
        assert!(result.is_ok(), "go_up should return Ok");
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .get_current_path()
                .display_path(),
            "C:\\"
        );

        // One more go_up leads to My Computer
        let result = PaneController::go_up(&mut state, 0);
        assert!(result.is_ok(), "Second go_up should return Ok");
        assert!(state.ui.pane_manager.panes[0].get_current_path().is_shell());
    }

    #[test]
    fn test_set_dual_mode_enables_second_pane() {
        let mut state = create_test_state();
        let dummy_hwnd = HWND(std::ptr::null_mut());

        PaneController::set_dual_mode(&mut state, true, dummy_hwnd);

        assert_eq!(state.ui.pane_manager.panes.len(), 2);
        assert!(
            state.ui.pane_manager.panes[1]
                .active_tab()
                .list_view
                .is_some()
        );
        assert!(state.ui.pane_manager.panes[1].tab_control.is_some());
    }

    #[test]
    fn test_set_dual_mode_disables_second_pane() {
        let mut state = create_test_state();
        let dummy_hwnd = HWND(std::ptr::null_mut());

        PaneController::set_dual_mode(&mut state, true, dummy_hwnd);
        assert_eq!(state.ui.pane_manager.panes.len(), 2);

        PaneController::set_dual_mode(&mut state, false, dummy_hwnd);
        assert_eq!(state.ui.pane_manager.panes.len(), 1);
    }
}
