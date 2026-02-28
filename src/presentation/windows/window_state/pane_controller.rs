use super::{WindowState, layout_controller::LayoutController};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::listview::ListView;
use crate::presentation::components::specs::{
    AddressBarOperation, DriveBarOperation, ListViewOperation, TabControlOperation,
};
use crate::presentation::icon_helper;
use crate::presentation::utils::format_with_commas;
use chrono::{DateTime, Local};
use windows::Win32::Foundation::{HWND, LPARAM};

pub struct PaneController;

impl PaneController {
    pub fn go_up(
        state: &mut WindowState,
        pane_index: usize,
    ) -> Result<Vec<crate::domain::FileItem>, crate::domain::error::AppError> {
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            pane.active_tab_mut().navigator.go_up()
        } else {
            Err(crate::domain::error::AppError::PathNotFound(
                "Pane not found".to_string(),
            ))
        }
    }

    pub fn set_path(
        state: &mut WindowState,
        pane_index: usize,
        path: VirtualPath,
    ) -> Result<Vec<crate::domain::FileItem>, crate::domain::error::AppError> {
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            pane.active_tab_mut().navigator.set_path(path)
        } else {
            Err(crate::domain::error::AppError::PathNotFound(
                "Pane not found".to_string(),
            ))
        }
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
                    path.to_string_lossy()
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
            if state.ui.processing_tasks_count > 0 {
                let text = crate::fl!("status-processing", count = state.ui.processing_tasks_count);
                sb.set_text(&text);
            } else {
                let count = pane.active_tab().current_items.len();
                let text = crate::fl!("status-items", count = count);
                sb.set_text(&text);
            }
        }
    }

    pub fn refresh_pane(
        state: &mut WindowState,
        pane_index: usize,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            let tab = pane.active_tab_mut();
            if let Some(lv) = &tab.list_view {
                // Determine selection strategy
                let strategy = if let Some(target) = target_name {
                    if target.is_empty() {
                        SelectionStrategy::Index(0) // Explicit reset
                    } else {
                        SelectionStrategy::Name(target.to_string())
                    }
                } else if let Some(idx) = tab.temp_focused_index {
                    SelectionStrategy::TempIndex(idx)
                } else {
                    SelectionStrategy::Restore(lv.get_selected_item_index())
                };

                // Clear existing items
                lv.delete_all_items();

                // Note: list_current() returns items from the current path
                tab.current_items = tab
                    .navigator
                    .list_current()
                    .map_err(|_| windows::core::Error::from_thread())?;

                for (i, item) in tab.current_items.iter().enumerate() {
                    let size_str = if item.file_type.is_dir() {
                        " <DIR>".to_string()
                    } else {
                        format_with_commas(item.size)
                    };

                    let type_str = if item.file_type.is_dir() {
                        crate::fl!("file-type-dir")
                    } else if let Some(ext) = item.path.extension() {
                        crate::fl!(
                            "file-type-file",
                            ext = ext.to_string_lossy().to_string().to_uppercase()
                        )
                    } else {
                        crate::fl!("file-type-file-generic")
                    };

                    let date_str = if let Some(modified) = item.last_modified {
                        let dt: DateTime<Local> = modified.into();
                        dt.format("%Y/%m/%d %H:%M").to_string()
                    } else {
                        crate::fl!("file-date-unknown")
                    };

                    let icon_index = icon_helper::get_file_icon_index(&item.path);
                    lv.add_item(
                        i as i32, &item.name, &size_str, &type_str, &date_str, icon_index,
                    );
                    if item.name == ".." {
                        lv.set_item_state_image(i as i32, 0);
                    } else {
                        lv.set_item_state_image(i as i32, 1);
                    }
                }

                // Determine final selection index
                let index_to_select = strategy.determine_index(&tab.current_items);

                // Apply selection
                if !tab.current_items.is_empty() {
                    lv.set_selected_item(index_to_select);
                    lv.ensure_visible(index_to_select);
                }

                if let SelectionStrategy::TempIndex(_) = strategy {
                    tab.temp_focused_index = None; // Correctly consumed
                }

                // Update tab text to reflect current folder name
                pane.update_active_tab_text();
            }
        }

        // After refreshing pane, if it's the active one, update chrome
        if pane_index == state.ui.pane_manager.active_pane_index {
            Self::update_ui_state(state);
            // Ensure status bar reflects processing state
            Self::update_status_bar(state);
        }

        Ok(())
    }

    pub fn set_dual_mode(state: &mut WindowState, enable: bool, window: HWND) {
        if enable {
            if state.ui.pane_manager.panes.len() < 2 {
                let current_path = state.ui.pane_manager.panes
                    [state.ui.pane_manager.active_pane_index]
                    .get_current_path()
                    .to_path_buf();
                let fs = state.services.file_system.clone();
                let shell_fs = state.services.shell_fs.clone();
                let factory = state.services.archive_factory.clone_box();
                let providers = state.services.archive_providers.clone();
                let mut pane = crate::presentation::components::pane::Pane::new(
                    current_path,
                    fs,
                    shell_fs,
                    factory,
                    providers,
                );

                // Init ListView with ID 6 (LIST_VIEW_2)
                if let Ok(lv) =
                    ListView::new(window, crate::presentation::constants::id::LIST_VIEW_2)
                {
                    let boxed_lv: Box<dyn ListViewOperation> = Box::new(lv);
                    boxed_lv.set_columns(&state.ui.theme_state.theme);
                    if let Some(font) = state.ui.theme_state.h_font {
                        boxed_lv.apply_theme(&state.ui.theme_state.theme, font);
                    }

                    pane.active_tab_mut().list_view = Some(boxed_lv);
                }

                // Initialize TabControl for Pane 1
                if let Ok(tc2) = crate::presentation::components::tab_control::TabControl::new(
                    window,
                    crate::presentation::constants::id::TAB_CONTROL_2,
                ) {
                    let mut boxed_tc: Box<dyn TabControlOperation> = Box::new(tc2);
                    if let Some(h_font) = state.ui.theme_state.h_font {
                        boxed_tc.apply_theme(&state.ui.theme_state.theme, h_font);
                    } else if let Some(ui_font) = state.ui.theme_state.ui_font {
                        boxed_tc.apply_theme(&state.ui.theme_state.theme, ui_font);
                    }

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
            let tab_index = if tab_identifier.0 > 1000 {
                // LPARAM is likely an HWND relative pointer
                let button_hwnd = HWND(tab_identifier.0 as *mut _);
                if let Some(tc) = &pane.tab_control {
                    tc.get_tab_index_from_close_button(button_hwnd)
                } else {
                    None
                }
            } else {
                Some(tab_identifier.0 as usize)
            };

            let Some(tab_idx) = tab_index else {
                return;
            };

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
