use crate::application::file_service::FileService;
use crate::presentation::components::menu;
use crate::presentation::components::specs::{
    AddressBarOperation, DriveBarOperation, ListViewOperation, TreeViewOperation,
};
use crate::presentation::components::status_bar::StatusBar;
use crate::presentation::components::toolbar::Toolbar;
use crate::presentation::components::treeview::TreeView;
use crate::presentation::windows::window_state::{
    WindowState, layout_controller::LayoutController, pane_controller::PaneController,
};
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows::Win32::UI::WindowsAndMessaging::{IDC_ARROW, LoadCursorW, RegisterClassW, WNDCLASSW};
use windows::core::w;

pub struct MainWindowInitializer;

impl MainWindowInitializer {
    /// # Safety
    ///
    /// This function is unsafe because it registers a window class with Win32 API and handles raw pointer operations.
    pub unsafe fn register_window_class(
        instance: HMODULE,
        wnd_proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    ) -> Result<(), windows::core::Error> {
        let class_name = w!("NextFilerWindow");
        let wc = WNDCLASSW {
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
            hInstance: instance.into(),
            lpszClassName: class_name,
            lpfnWndProc: Some(wnd_proc),
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut core::ffi::c_void),
            ..Default::default()
        };

        unsafe { RegisterClassW(&wc) };
        Ok(())
    }

    /// # Safety
    ///
    /// This function is unsafe because it calls Win32 API to initialize the window and its controls.
    pub unsafe fn initialize(
        window: HWND,
        state: &mut WindowState,
    ) -> Result<(), windows::core::Error> {
        use crate::presentation::constants::id;

        let _ = menu::create_menu(window);

        let address_bar =
            crate::presentation::components::address_bar::AddressBar::new(window, id::ADDRESS_BAR);
        let toolbar = Toolbar::new(window, id::DRIVE_BAR);
        let status_bar = StatusBar::new(window, id::STATUS_BAR);
        let tree_view = TreeView::new(window, id::TREE_VIEW);
        let file_service = FileService::new(state.services.file_operation_notifier.clone());

        if let Ok(ab) = address_bar {
            // Populate history from history manager
            let history = state.services.history_manager.get_history();
            for h in history {
                ab.add_history(&h);
            }
            let registered = state.services.registered_folder_manager.get();
            for r in registered {
                ab.add_history(&r.path);
            }
            state.ui.ui_components.address_bar = Some(ab);
        }

        // Initialize Panes (ListViews and TabControls)
        for (pane_idx, pane) in state.ui.pane_manager.panes.iter_mut().enumerate() {
            let lv_id = if pane_idx == 0 {
                id::LIST_VIEW
            } else {
                id::LIST_VIEW_2
            };
            let tc_id = if pane_idx == 0 {
                id::TAB_CONTROL_1
            } else {
                id::TAB_CONTROL_2
            };

            // Create ListView for each tab
            for (tab_idx, tab) in pane.tabs.iter_mut().enumerate() {
                if let Ok(lv) =
                    crate::presentation::components::listview::ListView::new(window, lv_id)
                {
                    let boxed_lv: Box<dyn ListViewOperation> = Box::new(lv);
                    boxed_lv.set_columns(&state.ui.theme_state.theme);
                    if let Some(h_font) = state.ui.theme_state.h_font {
                        boxed_lv.apply_theme(&state.ui.theme_state.theme, h_font);
                    }
                    // Set visibility: only active tab is visible
                    let is_active = tab_idx == pane.active_tab_index;
                    boxed_lv.set_visible(is_active);

                    tab.list_view = Some(boxed_lv);
                }
            }

            // Initialize TabControl
            if let Ok(mut tc) =
                crate::presentation::components::tab_control::TabControl::new(window, tc_id)
            {
                use crate::presentation::components::specs::TabControlOperation;
                tc.set_dpi(state.ui.theme_state.theme.dpi);
                pane.tab_control = Some(Box::new(tc));
                pane.sync_tabs();
            }
        }
        if let Ok(tb) = toolbar {
            // Populate drives directly
            if let Some(db) = tb.get_drive_bar() {
                if let Ok(drives) = state.ui.pane_manager.panes[0]
                    .active_tab()
                    .navigator
                    .list_drives()
                {
                    for d in drives {
                        db.add_drive(&d);
                    }
                }
                // Initial selection based on current path (C:\)
                db.set_cur_sel(0);
            }
            state.ui.ui_components.toolbar = Some(tb);
        }
        if let Ok(sb) = status_bar {
            sb.set_parts(&[-1]);
            state.ui.ui_components.status_bar = Some(sb);
        }

        if let Ok(tv) = tree_view {
            // "This PC" ルートを追加
            let pc_parsing_name = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
            let pc_path = std::path::PathBuf::from(pc_parsing_name);
            let display_name = state
                .services
                .shell_fs
                .get_display_name(&pc_path)
                .unwrap_or_else(|| "PC".to_string());
            // 通常、PCのアイコンは特別だが簡易的にフォルダアイコン等で代用
            let icon_index = crate::presentation::icon_helper::get_file_icon_index(&pc_path);
            let h_pc = tv.insert_item(&display_name, None, 0, icon_index);
            state.ui.tree_view_state.item_map.insert(h_pc, pc_path);
            // ダミーを追加して展開可能にする
            tv.insert_item("", Some(h_pc), 0, -1);

            // Populate drives
            if let Ok(drives) = state.services.file_system.list_drives() {
                for drive in drives {
                    let path = std::path::Path::new(&drive);
                    let icon_index = crate::presentation::icon_helper::get_file_icon_index(path);
                    let h_item = tv.insert_item(&drive, Some(h_pc), 0, icon_index);
                    state
                        .ui
                        .tree_view_state
                        .item_map
                        .insert(h_item, path.to_path_buf());
                    // Add dummy item to show expand button
                    tv.insert_item("", Some(h_item), 0, -1);
                }
            }
            state.ui.tree_view_state.view = Some(tv);
        }

        state.services.file_service = Some(file_service);
        LayoutController::apply_theme_all(state, window);

        let _ = PaneController::refresh_all_panes(state);

        // 初期選択のために同期をリクエスト
        unsafe {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
            let _ = PostMessageW(Some(window), WM_APP + 2, WPARAM(0), LPARAM(0)); // WM_APP_SYNC_TREE = WM_APP + 2
        }

        // Set focus to ListView by default
        if let Some(lv_ref) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv_ref.set_focus();
            state.ui.layout_state.last_focused_pane =
                crate::presentation::windows::window_state::FocusedPane::ListView;
            state.ui.last_focused_hwnd = Some(lv_ref.get_handle());
        }

        Ok(())
    }
}
