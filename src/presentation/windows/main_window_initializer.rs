use crate::application::file_service::FileService;
use crate::presentation::components::menu;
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

// IDs used for child windows
pub const ID_LISTVIEW: i32 = 1;
pub const ID_ADDRESSBAR: i32 = 2;
pub const ID_DRIVEBAR: i32 = 3;
pub const ID_STATUSBAR: i32 = 4;
pub const ID_LISTVIEW_2: i32 = 5;
pub const ID_TREEVIEW: i32 = 6;

pub struct MainWindowInitializer;

impl MainWindowInitializer {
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
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as isize),
            ..Default::default()
        };

        unsafe { RegisterClassW(&wc) };
        Ok(())
    }

    pub unsafe fn handle_wm_create(state: &mut WindowState, window: HWND) -> LRESULT {
        let _ = menu::create_menu(window);

        let listview =
            crate::presentation::components::listview::ListView::new(window, ID_LISTVIEW);
        let address_bar =
            crate::presentation::components::address_bar::AddressBar::new(window, ID_ADDRESSBAR);
        let toolbar = Toolbar::new(window, ID_DRIVEBAR);
        let status_bar = StatusBar::new(window, ID_STATUSBAR);
        let tree_view = TreeView::new(window, ID_TREEVIEW);
        let file_service = FileService::new(window, state.file_system.clone());

        if let Ok(lv) = listview {
            lv.set_columns();
            state.panes[0].list_view = Some(lv);
        }

        // If dual pane, we need to create the second listview
        if state.panes.len() == 2 {
            if let Ok(lv2) =
                crate::presentation::components::listview::ListView::new(window, ID_LISTVIEW_2)
            {
                lv2.set_columns();
                state.panes[1].list_view = Some(lv2);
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
            state.address_bar = Some(ab);
        }
        if let Ok(tb) = toolbar {
            // Populate drives directly
            if let Some(db) = tb.get_drive_bar() {
                if let Ok(drives) = state.panes[0].navigator.list_drives() {
                    for d in drives {
                        db.add_drive(&d);
                    }
                }
                // Initial selection based on current path (C:\)
                unsafe {
                    SendMessageW(db.get_handle(), CB_SETCURSEL, WPARAM(0), LPARAM(0));
                }
            }
            state.toolbar = Some(tb);
        }
        if let Ok(sb) = status_bar {
            state.status_bar = Some(sb);
        }

        if let Ok(tv) = tree_view {
            // Populate drives
            if let Ok(drives) = state.file_system.list_drives() {
                for drive in drives {
                    let path = std::path::Path::new(&drive);
                    let icon_index = crate::presentation::icon_helper::get_file_icon_index(path);
                    let h_item = tv.insert_item(&drive, None, 0, icon_index);
                    state.tree_item_map.insert(h_item, path.to_path_buf());
                    // Add dummy item to show expand button
                    tv.insert_item("", Some(h_item), 0, -1);
                }
            }
            state.tree_view = Some(tv);
        }

        state.file_service = Some(file_service);

        // Apply theme to all created controls
        if state.theme.should_use_dark_mode() {
            // Main Window
            unsafe {
                use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
                let use_dark_mode = 1i32;
                let _ = DwmSetWindowAttribute(
                    window,
                    DWMWINDOWATTRIBUTE(20),
                    &use_dark_mode as *const i32 as *const _,
                    std::mem::size_of::<i32>() as u32,
                );
            }

            // Child controls
            if let Some(lv) = &state.panes[0].list_view {
                state.theme.apply_dark_mode_to_window(lv.get_handle());
            }
            if state.panes.len() == 2 {
                if let Some(lv2) = &state.panes[1].list_view {
                    state.theme.apply_dark_mode_to_window(lv2.get_handle());
                }
            }
            if let Some(tv) = &state.tree_view {
                state.theme.apply_dark_mode_to_window(tv.get_handle());
            }
            if let Some(sb) = &state.status_bar {
                state.theme.apply_dark_mode_to_window(sb.get_handle());
            }
        }

        let _ = state.refresh_all_panes();

        // Set focus to ListView by default
        use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
        if let Some(lv_ref) = &state.panes[0].list_view {
            unsafe { SetFocus(lv_ref.get_handle()) };
        }

        // Post sync message to expand tree after initialization
        unsafe {
            let _ = PostMessageW(window, WM_APP_SYNC_TREE, WPARAM(0), LPARAM(0));
        }

        LRESULT(0)
    }
}
