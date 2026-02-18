use crate::application::file_service::FileService;
use crate::presentation::components::menu;
use crate::presentation::components::specs::ListViewOperation;
use crate::presentation::components::status_bar::StatusBar;
use crate::presentation::components::toolbar::Toolbar;
use crate::presentation::components::treeview::TreeView;
use crate::presentation::windows::main_window::WM_APP_SYNC_TREE;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows::Win32::UI::WindowsAndMessaging::{
    CB_SETCURSEL, IDC_ARROW, LoadCursorW, PostMessageW, RegisterClassW, SendMessageW, WNDCLASSW,
};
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

        let listview =
            crate::presentation::components::listview::ListView::new(window, id::LIST_VIEW);
        let address_bar =
            crate::presentation::components::address_bar::AddressBar::new(window, id::ADDRESS_BAR);
        let toolbar = Toolbar::new(window, id::DRIVE_BAR);
        let status_bar = StatusBar::new(window, id::STATUS_BAR);
        let tree_view = TreeView::new(window, id::TREE_VIEW);
        let file_service = FileService::new(
            state.file_operation_notifier.clone(),
            state.file_system.clone(),
        );

        if let Ok(lv) = listview {
            let boxed_lv: Box<dyn ListViewOperation> = Box::new(lv);
            boxed_lv.set_columns();
            state.pane_manager.panes[0].active_tab_mut().list_view = Some(boxed_lv);
        }

        // Initialize TabControl for Pane 0
        if let Ok(tc1) =
            crate::presentation::components::tab_control::TabControl::new(window, id::TAB_CONTROL_1)
        {
            state.pane_manager.panes[0].tab_control = Some(Box::new(tc1));
            state.pane_manager.panes[0].sync_tabs();
        }

        // If dual pane, we need to create the second listview
        if state.pane_manager.panes.len() == 2 {
            if let Ok(lv2) =
                crate::presentation::components::listview::ListView::new(window, id::LIST_VIEW_2)
            {
                let boxed_lv2: Box<dyn ListViewOperation> = Box::new(lv2);
                boxed_lv2.set_columns();
                state.pane_manager.panes[1].active_tab_mut().list_view = Some(boxed_lv2);
            }

            // Initialize TabControl for Pane 1
            if let Ok(tc2) = crate::presentation::components::tab_control::TabControl::new(
                window,
                id::TAB_CONTROL_2,
            ) {
                state.pane_manager.panes[1].tab_control = Some(Box::new(tc2));
                state.pane_manager.panes[1].sync_tabs();
            }
        }
        if let Ok(ab) = address_bar {
            // Populate history from history manager
            let history = state.history_manager.get_history();
            for h in history {
                ab.add_history(&h);
            }
            let registered = state.history_manager.get_registered();
            for r in registered {
                ab.add_history(&r);
            }
            state.ui_components.address_bar = Some(ab);
        }
        if let Ok(tb) = toolbar {
            // Populate drives directly
            if let Some(db) = tb.get_drive_bar() {
                if let Ok(drives) = state.pane_manager.panes[0]
                    .active_tab()
                    .navigator
                    .list_drives()
                {
                    for d in drives {
                        db.add_drive(&d);
                    }
                }
                // Initial selection based on current path (C:\)
                unsafe {
                    SendMessageW(
                        db.get_handle(),
                        CB_SETCURSEL,
                        Some(WPARAM(0)),
                        Some(LPARAM(0)),
                    );
                }
            }
            state.ui_components.toolbar = Some(tb);
        }
        if let Ok(sb) = status_bar {
            state.ui_components.status_bar = Some(sb);
        }

        if let Ok(tv) = tree_view {
            // Populate drives
            if let Ok(drives) = state.file_system.list_drives() {
                for drive in drives {
                    let path = std::path::Path::new(&drive);
                    let icon_index = crate::presentation::icon_helper::get_file_icon_index(path);
                    let h_item = tv.insert_item(&drive, None, 0, icon_index);
                    state
                        .tree_view_state
                        .item_map
                        .insert(h_item, path.to_path_buf());
                    // Add dummy item to show expand button
                    tv.insert_item("", Some(h_item), 0, -1);
                }
            }
            state.tree_view_state.view = Some(tv);
        }

        state.file_service = Some(file_service);
        state.apply_theme_all(window);

        let _ = state.refresh_all_panes();

        // Set focus to ListView by default
        use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
        if let Some(lv_ref) = &state.pane_manager.panes[0].active_tab().list_view {
            let _ = unsafe { SetFocus(Some(lv_ref.get_handle())) };
        }

        // Post sync message to expand tree after initialization
        unsafe {
            let _ = PostMessageW(Some(window), WM_APP_SYNC_TREE, WPARAM(0), LPARAM(0));
        }

        Ok(())
    }
}
