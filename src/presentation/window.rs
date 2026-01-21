use crate::application::file_service::{FileService, WM_APP_FILE_OP_COMPLETE};
use crate::application::history_manager::HistoryManager;
use crate::application::navigator::Navigator;
use crate::domain::config::{AppConfig, WindowConfig};
use crate::infrastructure::config_repository::ConfigRepository;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::presentation::address_bar::AddressBar;
// use crate::presentation::drive_bar::DriveBar;
use crate::presentation::listview::ListView;
use std::path::PathBuf;
use std::sync::Arc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    LVN_KEYDOWN, NM_CLICK, NM_DBLCLK, NM_RCLICK, NM_RETURN, NMHDR, NMITEMACTIVATE, NMLVKEYDOWN,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, ReleaseCapture, SetCapture, SetFocus, VK_BACK, VK_DELETE, VK_HOME, VK_RETURN,
    VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CBN_SELCHANGE, CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GWLP_USERDATA, GetClientRect, GetMessageW, GetWindowLongPtrW, IDC_ARROW, IDC_SIZEWE,
    LoadCursorW, MSG, PostQuitMessage, RegisterClassW, SetCursor, SetWindowLongPtrW,
    TranslateMessage, WINDOW_EX_STYLE, WM_COMMAND, WM_CREATE, WM_DESTROY, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_NOTIFY, WNDCLASSW, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
    WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::presentation::menu;
use crate::presentation::status_bar::StatusBar;
use crate::presentation::toolbar::{self, Toolbar};

const ID_LISTVIEW: i32 = 1;
const ID_ADDRESSBAR: i32 = 2;
const ID_DRIVEBAR: i32 = 3;
const ID_STATUSBAR: i32 = 4;
const ID_LISTVIEW_2: i32 = 5;
const WM_APP_KEY_EVENT: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;

struct Pane {
    navigator: Navigator,
    list_view: Option<ListView>,
    current_items: Vec<crate::domain::FileItem>,
    temp_focused_index: Option<i32>,
}

impl Pane {
    fn new(start_path: PathBuf, fs: Arc<LocalFileSystem>) -> Self {
        let navigator = Navigator::new(fs, start_path);
        Self {
            navigator,
            list_view: None,
            current_items: Vec::new(),
            temp_focused_index: None,
        }
    }
}

struct WindowState {
    panes: Vec<Pane>,
    active_pane_index: usize,
    splitter_pos: f32, // Ratio 0.0 - 1.0
    _is_dragging_splitter: bool,

    address_bar: Option<AddressBar>,
    // drive_bar field removed
    toolbar: Option<Toolbar>,
    status_bar: Option<StatusBar>,
    file_service: Option<FileService>,
    history_manager: Arc<HistoryManager>,
    config_repository: Option<ConfigRepository>,
    file_system: Arc<LocalFileSystem>,
}

impl WindowState {
    fn new(
        config: &AppConfig,
        fs: Arc<LocalFileSystem>,
        history_manager: Arc<HistoryManager>,
    ) -> Self {
        // Start at C:\ by default for now
        let start_path = std::path::PathBuf::from("C:\\");
        let pane = Pane::new(start_path, fs.clone());

        // Pre-populate some registered folders for testing
        // history_manager.add_registered("C:\\".to_string());
        // history_manager.add_registered("D:\\".to_string());

        let mut panes = vec![pane];
        if config.window.is_dual_pane {
            let start_path2 = std::path::PathBuf::from("C:\\");
            let pane2 = Pane::new(start_path2, fs.clone());
            panes.push(pane2);
        }

        Self {
            panes,
            active_pane_index: 0,
            splitter_pos: config.window.splitter_pos,
            _is_dragging_splitter: false,
            address_bar: None,
            // drive_bar: None,
            toolbar: None,
            status_bar: None,
            file_service: None,
            history_manager,
            config_repository: None,
            file_system: fs,
        }
    }

    fn refresh_active_pane(
        &mut self,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        self.refresh_pane(self.active_pane_index, target_name)
    }

    fn refresh_all_panes(&mut self) -> Result<(), windows::core::Error> {
        for i in 0..self.panes.len() {
            self.refresh_pane(i, None)?;
        }
        Ok(())
    }

    fn update_ui_state(&mut self) {
        let pane_index = self.active_pane_index;
        if let Some(pane) = self.panes.get(pane_index) {
            // Update Address Bar
            if let Some(ab) = &self.address_bar {
                let path = pane.navigator.get_current_path();
                let path_str = path.to_string_lossy();
                ab.set_path(&path_str);
                // Synch drive bar
                if let Some(tb) = &self.toolbar {
                    if let Some(db) = tb.get_drive_bar() {
                        db.select_drive_from_path(&path_str);
                    }
                }
            }

            // Update Status Bar
            if let Some(sb) = &self.status_bar {
                let count = pane.current_items.len();
                let text = format!("{} items", count);
                sb.set_text(&text);
            }
        }
    }

    fn refresh_pane(
        &mut self,
        pane_index: usize,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        if let Some(pane) = self.panes.get_mut(pane_index) {
            if let Some(lv) = &pane.list_view {
                // Determine selection strategy
                let mut pending_selection = None;

                // Priority 1: Explicit target name (e.g. after mkdir)
                if target_name.is_some() {
                    // Will look for name match later
                }
                // Priority 2: Temp focused index (e.g. after delete)
                else if let Some(idx) = pane.temp_focused_index {
                    pending_selection = Some(idx);
                }
                // Priority 3: Current selection (e.g. reload)
                else {
                    pending_selection = lv.get_selected_item_index();
                }

                // Clear existing items
                lv.delete_all_items();

                // Note: list_current() returns items from the current path
                pane.current_items = pane
                    .navigator
                    .list_current()
                    .map_err(|_| windows::core::Error::from_win32())?;

                // Update UI State if this is the active pane
                if pane_index == self.active_pane_index {
                    // We can't call self.update_ui_state() here because we borrowed self.panes mutably
                    // So we duplicates the logic or defer it?
                    // Actually, we can just update the UI state *after* this method returns in refresh_active_pane
                    // BUT, to be safe, let's just do the specific updates here if we are active.
                    // Update Address Bar (Only if active pane)
                    // Note: We need access to self.address_bar, which is disjoint from self.panes
                    // But Rust borrow checker might complain if we borrowed self.panes (field) and try to borrow self.address_bar (field)
                    // in the same context? No, splitting borrows is fine if struct fields are disjoint.
                    // However, we are inside `if let Some(pane) = self.panes.get_mut`.
                    // So we hold a mutable borrow on `self.panes`.
                    // accessing `self.address_bar` should be fine.
                }

                let mut index_to_select = 0; // Default to first item
                let mut target_index_found = None;

                for (i, item) in pane.current_items.iter().enumerate() {
                    if let Some(target) = target_name {
                        if item.name == target {
                            target_index_found = Some(i as i32);
                        }
                    }

                    let size_str = if item.file_type.is_dir() {
                        "<DIR>".to_string()
                    } else {
                        format!("{} B", item.size)
                    };

                    let type_str = match item.file_type {
                        crate::domain::FileType::Directory => "Directory",
                        crate::domain::FileType::File => "File",
                        crate::domain::FileType::Symlink => "Symlink",
                        crate::domain::FileType::Unknown => "Unknown",
                    };

                    let date_str = "----";

                    lv.add_item(i as i32, &item.name, &size_str, type_str, date_str);
                }

                // Determine final selection index
                if let Some(idx) = target_index_found {
                    index_to_select = idx;
                } else if let Some(idx) = pane.temp_focused_index {
                    // Restore index with bounds checking (handle deletion case)
                    let count = pane.current_items.len() as i32;
                    if count > 0 {
                        if idx >= count {
                            index_to_select = count - 1;
                        } else {
                            index_to_select = idx;
                        }
                    }
                    pane.temp_focused_index = None; // Consumed
                } else if let Some(idx) = pending_selection {
                    // Restore old selection if valid
                    if (idx as usize) < pane.current_items.len() {
                        index_to_select = idx;
                    }
                } else if target_name == Some("") {
                    // Explicit request to reset to 0 (Enter key on folder)
                    index_to_select = 0;
                }

                // Apply selection
                if !pane.current_items.is_empty() {
                    lv.set_selected_item(index_to_select);
                    lv.ensure_visible(index_to_select);
                }
            }
        }

        // After refreshing pane, if it's the active one, update chrome
        if pane_index == self.active_pane_index {
            self.update_ui_state();
        }

        Ok(())
    }

    fn set_dual_mode(&mut self, enable: bool, window: HWND) {
        if enable {
            if self.panes.len() < 2 {
                let current_path = self.panes[self.active_pane_index]
                    .navigator
                    .get_current_path()
                    .to_path_buf();
                let fs = self.file_system.clone();
                let mut pane = Pane::new(current_path, fs);

                // Init ListView with ID 5
                if let Ok(lv) = ListView::new(window, ID_LISTVIEW_2) {
                    lv.set_columns();
                    pane.list_view = Some(lv);
                }

                self.panes.push(pane);

                // Populate the new pane
                let old_index = self.active_pane_index;
                self.active_pane_index = 1;
                let _ = self.refresh_active_pane(None);
                self.active_pane_index = old_index;
            }
        } else {
            if self.panes.len() > 1 {
                // Destroy ListView of 2nd pane
                if let Some(lv) = &self.panes[1].list_view {
                    unsafe {
                        let _ = DestroyWindow(lv.get_handle());
                    }
                }
                self.panes.truncate(1);
                self.active_pane_index = 0;
            }
        }
    }
}

pub struct MainWindow {
    handle: HWND,
}

impl MainWindow {
    pub fn new(
        title: &str,
        config: AppConfig,
        config_repository: ConfigRepository,
        fs: Arc<LocalFileSystem>,
        history_manager: Arc<HistoryManager>,
    ) -> Result<Self, windows::core::Error> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class_name = w!("NextFilerWindow");

            let wc = WNDCLASSW {
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hInstance: instance.into(),
                lpszClassName: class_name,
                lpfnWndProc: Some(Self::wnd_proc),
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as isize),
                ..Default::default()
            };

            RegisterClassW(&wc);

            // Create initial state
            let mut state = Box::new(WindowState::new(&config, fs, history_manager));
            state.config_repository = Some(config_repository);

            // Convert Rust string to UTF-16 null-terminated vector for Windows API
            let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            let title_pcwstr = PCWSTR(title_wide.as_ptr());

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                title_pcwstr,
                WS_OVERLAPPEDWINDOW | WS_VISIBLE | WS_CLIPCHILDREN,
                config.window.x,
                config.window.y,
                config.window.width,
                config.window.height,
                None,
                None,
                instance,
                Some(Box::into_raw(state) as *mut _), // Pass state as lpParam
            );

            if handle.0 == 0 {
                return Err(windows::core::Error::from_win32());
            }

            if config.window.is_maximized {
                windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                    handle,
                    windows::Win32::UI::WindowsAndMessaging::SW_SHOWMAXIMIZED,
                );
            }

            Ok(Self { handle })
        }
    }

    pub fn run(&self) -> Result<(), windows::core::Error> {
        unsafe {
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).into() {
                // Hook Space and Home keys to suppress default ListView behavior
                // Hook keys to suppress default ListView behavior (disable incremental search)
                if message.message == windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN {
                    let vkey = message.wParam.0 as u16;

                    // Check focus
                    let list_hwnd =
                        windows::Win32::UI::WindowsAndMessaging::GetDlgItem(self.handle, 1);
                    let list_hwnd2 =
                        windows::Win32::UI::WindowsAndMessaging::GetDlgItem(self.handle, 5); // ID_LISTVIEW_2
                    let address_bar_hwnd =
                        windows::Win32::UI::WindowsAndMessaging::GetDlgItem(self.handle, 2);

                    // Use message target window to determine "focus" for the purpose of this key event
                    // For ComboBox (AddressBar), the focus is actually on its child Edit control
                    // However, we can check if the parent of the focused window is the AddressBar
                    let focus_hwnd = windows::Win32::UI::Input::KeyboardAndMouse::GetFocus();
                    let focus_parent =
                        windows::Win32::UI::WindowsAndMessaging::GetParent(focus_hwnd);

                    if vkey == 0x31 || vkey == 0x32 {
                        // Pass '1' and '2' if list view creates them
                        let is_list_focus = focus_hwnd == list_hwnd || focus_hwnd == list_hwnd2;
                        if is_list_focus {
                            windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                                self.handle,
                                WM_APP_KEY_EVENT,
                                WPARAM(vkey as usize),
                                LPARAM(0),
                            );
                            continue;
                        }
                    }

                    if vkey == windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB.0 {
                        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                            self.handle,
                            WM_APP_KEY_EVENT,
                            WPARAM(vkey as usize),
                            LPARAM(0),
                        );
                        continue;
                    }
                    let is_list_focus = message.hwnd == list_hwnd || message.hwnd == list_hwnd2;
                    let is_ab_focus = message.hwnd == address_bar_hwnd
                        || focus_hwnd == address_bar_hwnd
                        || focus_parent == address_bar_hwnd;

                    if is_list_focus {
                        use windows::Win32::UI::Input::KeyboardAndMouse::{
                            VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_F5, VK_LEFT, VK_MENU, VK_NEXT,
                            VK_PRIOR, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
                        };

                        // Navigation and System keys -> Dispatch (Allow)
                        // F5 for refresh is standard
                        if vkey == VK_UP.0 || vkey == VK_DOWN.0 || vkey == VK_LEFT.0 || vkey == VK_RIGHT.0 ||
                           vkey == VK_PRIOR.0 || vkey == VK_NEXT.0 || // PageUp, PageDown
                           vkey == VK_SHIFT.0 || vkey == VK_CONTROL.0 || vkey == VK_MENU.0 ||
                           vkey == VK_TAB.0 || vkey == VK_F5.0 || // VK_ESCAPE removed
                           vkey == VK_RETURN.0 || vkey == VK_BACK.0
                        {
                            // Do nothing, let DispatchMessage handle it
                        } else {
                            // Block everything else (disable incremental search)
                            // But handle commands
                            const WM_APP_KEY_EVENT: u32 =
                                windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;

                            if vkey == VK_SPACE.0
                                || vkey == 0x31 // 1
                                || vkey == 0x32 // 2
                                || vkey == VK_HOME.0
                                || vkey == 0x4B
                                || vkey == 0x43
                                || vkey == 0x4D
                                || vkey == VK_DELETE.0
                                || vkey == 0x44 // D
                                || vkey == 0x4C // L
                                || vkey == 0x41 // A
                                || vkey == 0x52 // R (Rename)
                                || vkey == 0xDC
                                || vkey == VK_ESCAPE.0
                            // Escape
                            // Backslash (VK_OEM_5)
                            {
                                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                                    self.handle,
                                    WM_APP_KEY_EVENT,
                                    message.wParam,
                                    message.lParam,
                                );
                            }

                            // Continue loop without DispatchMessage, effectively consuming the key
                            continue;
                        }
                    }

                    // Enter key logic for AddressBar
                    if vkey == VK_RETURN.0 && is_ab_focus {
                        const WM_APP_KEY_EVENT: u32 =
                            windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;
                        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                            self.handle,
                            WM_APP_KEY_EVENT,
                            message.wParam,
                            message.lParam,
                        );
                        continue;
                    }
                }

                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        Ok(())
    }

    unsafe fn handle_file_op_complete(state: &mut WindowState, wparam: WPARAM) -> LRESULT {
        let op_type = wparam.0;
        // op_type: 0 = Delete, 1 = Create
        // We don't use target name for now as we refresh all panes
        let _ = if op_type == 1 {
            Some("New Folder")
        } else {
            None
        };
        let _ = state.refresh_all_panes();

        let active_idx = state.active_pane_index;
        if let Some(lv) = &state.panes[active_idx].list_view {
            unsafe {
                SetFocus(lv.get_handle());
            }
        }
        LRESULT(0)
    }

    unsafe fn handle_wm_destroy(window: HWND, state_ptr: *mut WindowState) -> LRESULT {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            // Save config before exit
            if let Some(repo) = &state.config_repository {
                use windows::Win32::UI::WindowsAndMessaging::{
                    GetWindowPlacement, WINDOWPLACEMENT,
                };

                let mut wp = WINDOWPLACEMENT::default();
                wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;

                if unsafe { GetWindowPlacement(window, &mut wp).is_ok() } {
                    let rect = wp.rcNormalPosition;
                    let width = rect.right - rect.left;
                    let height = rect.bottom - rect.top;
                    let is_maximized = wp.showCmd
                        == windows::Win32::UI::WindowsAndMessaging::SW_SHOWMAXIMIZED.0 as u32;

                    let config = AppConfig {
                        window: WindowConfig {
                            x: rect.left,
                            y: rect.top,
                            width,
                            height,
                            is_maximized,
                            is_dual_pane: state.panes.len() == 2,
                            splitter_pos: state.splitter_pos,
                        },
                    };

                    let _ = repo.save(&config);
                }
            }

            // Cleanup state
            unsafe {
                let _ = Box::from_raw(state_ptr);
            }
        }
        unsafe {
            PostQuitMessage(0);
        }
        LRESULT(0)
    }

    unsafe fn handle_wm_command(
        state: &mut WindowState,
        window: HWND,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> LRESULT {
        let id = (wparam.0 as u32) & 0xFFFF;
        let code = ((wparam.0 >> 16) as u32) & 0xFFFF;

        let id_val = id as usize;
        if id_val == menu::IDM_FILE_EXIT {
            unsafe {
                PostQuitMessage(0);
            }
        } else if id_val == menu::IDM_FILE_OPEN {
            let active_idx = state.active_pane_index;
            let mut target_path = None;

            if let Some(lv) = &state.panes[active_idx].list_view {
                if let Some(index) = lv.get_focused_item_index() {
                    if let Some(item) = state.panes[active_idx].current_items.get(index as usize) {
                        if item.file_type.is_dir() {
                            target_path = Some(item.path.clone());
                        } else {
                            use windows::Win32::UI::Shell::ShellExecuteW;
                            use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;
                            use windows::core::PCWSTR;

                            let path_hstring = windows::core::HSTRING::from(
                                &item.path.to_string_lossy().to_string(),
                            );
                            let operation = windows::core::w!("open");
                            unsafe {
                                let _ = ShellExecuteW(
                                    window,
                                    operation,
                                    PCWSTR(path_hstring.as_ptr()),
                                    PCWSTR::null(),
                                    PCWSTR::null(),
                                    SW_SHOW,
                                );
                            }
                        }
                    }
                }
            }

            if let Some(path) = target_path {
                if state.panes[active_idx].navigator.set_path(path).is_ok() {
                    let _ = state.refresh_active_pane(Some(""));
                }
            }
        } else if id_val == menu::IDM_VIEW_REFRESH {
            let _ = state.refresh_active_pane(None);
        } else if id_val == menu::IDM_DIR_NEW || id_val == toolbar::ID_BTN_MKDIR as usize {
            const VK_K: usize = 0x4B;
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    window,
                    WM_APP_KEY_EVENT,
                    WPARAM(VK_K),
                    LPARAM(0),
                );
            }
        } else if id_val == menu::IDM_EDIT_COPY || id_val == toolbar::ID_BTN_COPY as usize {
            const VK_C: usize = 0x43;
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    window,
                    WM_APP_KEY_EVENT,
                    WPARAM(VK_C),
                    LPARAM(0),
                );
            }
        } else if id_val == menu::IDM_EDIT_MOVE || id_val == toolbar::ID_BTN_MOVE as usize {
            const VK_M: usize = 0x4D;
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    window,
                    WM_APP_KEY_EVENT,
                    WPARAM(VK_M),
                    LPARAM(0),
                );
            }
        } else if id_val == menu::IDM_EDIT_DELETE || id_val == toolbar::ID_BTN_DELETE as usize {
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    window,
                    WM_APP_KEY_EVENT,
                    WPARAM(VK_DELETE.0 as usize),
                    LPARAM(0),
                );
            }
        } else if id_val == menu::IDM_EDIT_RENAME || id_val == toolbar::ID_BTN_RENAME as usize {
            let active_idx = state.active_pane_index;
            if let Some(lv) = &state.panes[active_idx].list_view {
                if let Some(index) = lv.get_focused_item_index() {
                    if let Some(item) = state.panes[active_idx].current_items.get(index as usize) {
                        let current_name = item.name.clone();
                        let dialog =
                            crate::presentation::file_operation_dialog::FileOperationDialog::new(
                                window,
                                state.history_manager.clone(),
                            );
                        if let Some(new_name) = dialog.show("Rename", &current_name) {
                            if new_name != current_name {
                                if let Some(fs) = &state.file_service {
                                    fs.request_rename(item.path.clone(), new_name);
                                }
                            }
                        }
                    }
                }
            }
        } else if id_val == toolbar::ID_BTN_UP as usize {
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    window,
                    WM_APP_KEY_EVENT,
                    WPARAM(VK_BACK.0 as usize),
                    LPARAM(0),
                );
            }
        }

        if id == ID_DRIVEBAR as u32 {
            if code == CBN_SELCHANGE {
                if let Some(tb) = &state.toolbar {
                    if let Some(db) = tb.get_drive_bar() {
                        if let Some(drive_str) = db.get_selected_drive() {
                            // Navigate to selected drive
                            let path = PathBuf::from(&drive_str);
                            let active_idx = state.active_pane_index;
                            if state.panes[active_idx].navigator.set_path(path).is_ok() {
                                // Add to history
                                state.history_manager.add_history(drive_str.clone());
                                if let Some(ab) = &state.address_bar {
                                    ab.add_history(&drive_str);
                                }

                                // Pass Some("") to force reset selection to index 0
                                let _ = state.refresh_active_pane(Some(""));

                                // Set focus to ListView
                                if let Some(lv) = &state.panes[active_idx].list_view {
                                    unsafe {
                                        SetFocus(lv.get_handle());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else if id == ID_ADDRESSBAR as u32 {
            if code == CBN_SELCHANGE {
                // Handle dropdown selection change
                if let Some(ab) = &state.address_bar {
                    // We need to extract the selected item text using CB_GETLBTEXT
                    let index = unsafe {
                        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                            ab.get_handle(),
                            windows::Win32::UI::WindowsAndMessaging::CB_GETCURSEL,
                            WPARAM(0),
                            LPARAM(0),
                        )
                    }
                    .0;

                    if index >= 0 {
                        let len = unsafe {
                            windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                                ab.get_handle(),
                                windows::Win32::UI::WindowsAndMessaging::CB_GETLBTEXTLEN,
                                WPARAM(index as usize),
                                LPARAM(0),
                            )
                        }
                        .0;

                        if len > 0 {
                            let mut buffer = vec![0u16; (len + 1) as usize];
                            unsafe {
                                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                                    ab.get_handle(),
                                    windows::Win32::UI::WindowsAndMessaging::CB_GETLBTEXT,
                                    WPARAM(index as usize),
                                    LPARAM(buffer.as_mut_ptr() as isize),
                                );
                            }
                            let path_str = String::from_utf16_lossy(&buffer[..len as usize]);

                            // Navigate
                            let path = PathBuf::from(&path_str);
                            let active_idx = state.active_pane_index;
                            if state.panes[active_idx].navigator.set_path(path).is_ok() {
                                let _ = state.refresh_active_pane(None);
                                // Set focus back to ListView?
                                if let Some(lv) = &state.panes[active_idx].list_view {
                                    unsafe {
                                        SetFocus(lv.get_handle());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        LRESULT(0)
    }

    unsafe fn handle_app_key_event(
        state: &mut WindowState,
        window: HWND,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> LRESULT {
        let vkey = wparam.0 as u16;

        // VK_RETURN for AddressBar
        if vkey == VK_RETURN.0 {
            let mut path_to_navigate = None;

            if let Some(ab) = &state.address_bar {
                unsafe {
                    // Check if focus is on AddressBar or its child
                    let ab_hwnd = ab.get_handle();
                    let focus_hwnd = GetFocus();
                    let focus_parent =
                        windows::Win32::UI::WindowsAndMessaging::GetParent(focus_hwnd);

                    if ab_hwnd == focus_hwnd || focus_parent == ab_hwnd {
                        path_to_navigate = Some(ab.get_path());
                    }
                }
            }

            if let Some(path_str) = path_to_navigate {
                let path = PathBuf::from(&path_str);
                let active_idx = state.active_pane_index;
                if state.panes[active_idx].navigator.set_path(path).is_ok() {
                    if let Some(ab) = &state.address_bar {
                        ab.add_history(&path_str);
                    }
                    state.history_manager.add_history(path_str);

                    let _ = state.refresh_active_pane(None);
                    // Set focus back to ListView for UX
                    if let Some(lv) = &state.panes[active_idx].list_view {
                        unsafe {
                            SetFocus(lv.get_handle());
                        }
                    }
                }
                return LRESULT(0);
            }
        } else if vkey == VK_SPACE.0 {
            let active_idx = state.active_pane_index;
            if let Some(lv) = &state.panes[active_idx].list_view {
                if let Some(index) = lv.get_focused_item_index() {
                    lv.toggle_selection(index);

                    // Auto-advance to next item
                    let next_index = index + 1;
                    if next_index < lv.get_item_count() {
                        // Remove focus and selection (highlight) from current
                        lv.remove_selection_and_focus(index);
                        // Set focus and selection to next
                        lv.set_selected_item(next_index);
                        lv.ensure_visible(next_index);
                    }
                }
            }
        } else if vkey == VK_HOME.0 {
            let active_idx = state.active_pane_index;
            if let Some(lv) = &state.panes[active_idx].list_view {
                let count = lv.get_item_count();
                if count > 0 {
                    let any_checked = lv.has_any_checked();
                    lv.select_all(!any_checked);
                }
            }
        } else if vkey == 0x4B {
            // 'K' key
            if let Some(fs) = &state.file_service {
                let active_idx = state.active_pane_index;
                let current_path = state.panes[active_idx].navigator.get_current_path();
                fs.request_create_dir(current_path.clone());
            }
        } else if vkey == VK_DELETE.0 || vkey == 0x44 {
            let active_idx = state.active_pane_index;

            let mut paths_to_delete = Vec::new();
            let mut focused_index_to_save = None;

            if let Some(lv) = &state.panes[active_idx].list_view {
                // Save focused index before delete
                if let Some(index) = lv.get_focused_item_index() {
                    focused_index_to_save = Some(index);
                }

                let count = lv.get_item_count();
                for i in 0..count {
                    if lv.is_selected(i) {
                        if let Some(item) = state.panes[active_idx].current_items.get(i as usize) {
                            paths_to_delete.push(item.path.clone());
                        }
                    }
                }
                if paths_to_delete.is_empty() {
                    if let Some(index) = focused_index_to_save {
                        if let Some(item) =
                            state.panes[active_idx].current_items.get(index as usize)
                        {
                            paths_to_delete.push(item.path.clone());
                        }
                    }
                }
            }

            if let Some(index) = focused_index_to_save {
                state.panes[active_idx].temp_focused_index = Some(index);
            }

            if let Some(fs) = &state.file_service {
                fs.request_delete_items(paths_to_delete);
            }
        } else if vkey == 0x43 || vkey == 0x4D {
            // 'C' (Copy) or 'M' (Move)
            let active_idx = state.active_pane_index;
            if let Some(lv) = &state.panes[active_idx].list_view {
                // Gather selected paths
                let mut paths = Vec::new();
                let count = lv.get_item_count();
                for i in 0..count {
                    if lv.is_selected(i) {
                        if let Some(item) = state.panes[active_idx].current_items.get(i as usize) {
                            paths.push(item.path.clone());
                        }
                    }
                }
                if paths.is_empty() {
                    if let Some(index) = lv.get_focused_item_index() {
                        if let Some(item) =
                            state.panes[active_idx].current_items.get(index as usize)
                        {
                            paths.push(item.path.clone());
                        }
                    }
                }

                if !paths.is_empty() {
                    let pane_count = state.panes.len();
                    if pane_count > 1 {
                        // Dual Pane: Direct Copy/Move
                        let dest_idx = (active_idx + 1) % pane_count;
                        let dest_path_buf = state.panes[dest_idx]
                            .navigator
                            .get_current_path()
                            .to_path_buf();
                        if let Some(fs) = &state.file_service {
                            if vkey == 0x43 {
                                fs.request_copy_items(paths, dest_path_buf);
                            } else {
                                fs.request_move_items(paths, dest_path_buf);
                            }
                        }
                        // No history update needed for direct operation
                    } else {
                        // Single Pane: Dialog
                        let title = if vkey == 0x43 {
                            "Copy to..."
                        } else {
                            "Move to..."
                        };
                        let current_path_str = state.panes[active_idx]
                            .navigator
                            .get_current_path()
                            .to_string_lossy()
                            .to_string();

                        let dialog =
                            crate::presentation::file_operation_dialog::FileOperationDialog::new(
                                window,
                                state.history_manager.clone(),
                            );
                        if let Some(dest_str) = dialog.show(title, &current_path_str) {
                            // Add to history
                            state.history_manager.add_history(dest_str.clone());
                            if let Some(ab) = &state.address_bar {
                                ab.add_history(&dest_str);
                            }

                            let dest_path = PathBuf::from(dest_str);
                            if let Some(fs) = &state.file_service {
                                if vkey == 0x43 {
                                    fs.request_copy_items(paths, dest_path);
                                } else {
                                    fs.request_move_items(paths, dest_path);
                                }
                            }
                        }
                    }
                }
            }
        } else if vkey == 0x52 {
            // 'R': Rename
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    window,
                    WM_COMMAND,
                    WPARAM(menu::IDM_EDIT_RENAME),
                    LPARAM(0),
                );
            }
        } else if vkey == 0x4C {
            // 'L': Go to Location
            let active_idx = state.active_pane_index;
            let current_path_str = state.panes[active_idx]
                .navigator
                .get_current_path()
                .to_string_lossy()
                .to_string();
            let dialog = crate::presentation::file_operation_dialog::FileOperationDialog::new(
                window,
                state.history_manager.clone(),
            );
            if let Some(target_path) = dialog.show("Go to Location", &current_path_str) {
                // Add to history
                state.history_manager.add_history(target_path.clone());
                if let Some(ab) = &state.address_bar {
                    ab.add_history(&target_path);
                }

                let path = PathBuf::from(target_path);
                if state.panes[active_idx].navigator.set_path(path).is_ok() {
                    let _ = state.refresh_active_pane(None);
                    if let Some(lv) = &state.panes[active_idx].list_view {
                        unsafe {
                            SetFocus(lv.get_handle());
                        }
                    }
                }
            }
        } else if vkey == 0xDC {
            // Backslash: Go to Root
            let active_idx = state.active_pane_index;
            let current_path = state.panes[active_idx].navigator.get_current_path();
            // Get root (e.g., "C:\") correctly
            if let Some(root_path) = current_path.ancestors().last() {
                let root_buf = root_path.to_path_buf();
                if state.panes[active_idx].navigator.set_path(root_buf).is_ok() {
                    let _ = state.refresh_active_pane(Some(""));
                    // Set focus back to ListView
                    if let Some(lv) = &state.panes[active_idx].list_view {
                        unsafe {
                            SetFocus(lv.get_handle());
                        }
                    }
                }
            }
        } else if vkey == 0x41 {
            // 'A': Attributes
            let active_idx = state.active_pane_index;
            if let Some(lv) = &state.panes[active_idx].list_view {
                if let Some(index) = lv.get_focused_item_index() {
                    if let Some(item) = state.panes[active_idx].current_items.get(index as usize) {
                        let dialog =
                            crate::presentation::property_dialog::PropertyDialog::new(window);
                        if let Some(new_attributes) = dialog.show(&item.name, item.attributes) {
                            if new_attributes != item.attributes {
                                if let Some(fs) = &state.file_service {
                                    fs.request_change_attributes(item.path.clone(), new_attributes);
                                }
                            }
                        }
                    }
                }
            }
        } else if vkey == 0x31 {
            // '1': Single Pane
            state.set_dual_mode(false, window);
            // Force resize/layout update
            let mut rect = RECT::default();
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    window,
                    windows::Win32::UI::WindowsAndMessaging::WM_SIZE,
                    WPARAM(0),
                    LPARAM(
                        ((rect.bottom - rect.top) as isize) << 16
                            | (rect.right - rect.left) as isize,
                    ),
                );
                InvalidateRect(window, None, TRUE);
            }

            // Set focus
            if let Some(lv) = &state.panes[0].list_view {
                unsafe {
                    SetFocus(lv.get_handle());
                }
            }
        } else if vkey == 0x32 {
            // '2': Dual Pane
            state.set_dual_mode(true, window);
            // Force resize/layout update
            let mut rect = RECT::default();
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    window,
                    windows::Win32::UI::WindowsAndMessaging::WM_SIZE,
                    WPARAM(0),
                    LPARAM(
                        ((rect.bottom - rect.top) as isize) << 16
                            | (rect.right - rect.left) as isize,
                    ),
                );
                InvalidateRect(window, None, TRUE);
            }
        } else if vkey == VK_TAB.0 {
            let old_index = state.active_pane_index;
            let count = state.panes.len();
            if count > 1 {
                let new_index = (old_index + 1) % count;
                state.active_pane_index = new_index;

                state.update_ui_state();

                if let Some(lv) = &state.panes[new_index].list_view {
                    unsafe {
                        SetFocus(lv.get_handle());
                    }
                }
            }
        } else if vkey == windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE.0 {
            use windows::Win32::UI::WindowsAndMessaging::{
                IDYES, MB_ICONQUESTION, MB_YESNO, MessageBoxW,
            };
            let text = w!("終了しますか？");
            let title = w!("確認");
            unsafe {
                let result = MessageBoxW(window, text, title, MB_YESNO | MB_ICONQUESTION);
                if result == IDYES {
                    PostQuitMessage(0);
                }
            }
        }

        LRESULT(0)
    }

    unsafe fn handle_wm_notify(state: &mut WindowState, window: HWND, lparam: LPARAM) -> LRESULT {
        let nmhdr = lparam.0 as *const NMHDR;
        if !nmhdr.is_null() {
            let code = unsafe { (*nmhdr).code };
            if code == LVN_KEYDOWN {
                let key_info = lparam.0 as *const NMLVKEYDOWN;
                if !key_info.is_null() {
                    let vkey = unsafe { (*key_info).wVKey };
                    if vkey == 0x52 {
                        // 'R' key
                        // Trigger Rename
                        unsafe {
                            windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                                window,
                                WM_COMMAND,
                                WPARAM(menu::IDM_EDIT_RENAME),
                                LPARAM(0),
                            );
                        }
                    } else if vkey == VK_BACK.0 {
                        // Backspace - Go up
                        let active_idx = state.active_pane_index;
                        let current_path =
                            state.panes[active_idx].navigator.get_current_path().clone();
                        if state.panes[active_idx].navigator.go_up().is_ok() {
                            let target_name = current_path
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string());
                            let _ = state.refresh_active_pane(target_name.as_deref());
                        }
                    }
                }
            } else if code == NM_DBLCLK || code == NM_RETURN {
                // Double click or Enter
                let active_idx = state.active_pane_index;
                let mut target_path = None;

                if let Some(lv) = &state.panes[active_idx].list_view {
                    if let Some(index) = lv.get_focused_item_index() {
                        if let Some(item) =
                            state.panes[active_idx].current_items.get(index as usize)
                        {
                            if item.file_type.is_dir() {
                                target_path = Some(item.path.clone());
                            } else {
                                // Handle file execution
                                use windows::Win32::UI::Shell::ShellExecuteW;
                                use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;
                                use windows::core::PCWSTR;

                                let path_hstring = windows::core::HSTRING::from(
                                    &item.path.to_string_lossy().to_string(),
                                );
                                let operation = windows::core::w!("open");

                                unsafe {
                                    let _ = ShellExecuteW(
                                        window,
                                        operation,
                                        PCWSTR(path_hstring.as_ptr()),
                                        PCWSTR::null(),
                                        PCWSTR::null(),
                                        SW_SHOW,
                                    );
                                }
                            }
                        }
                    }
                }

                if let Some(path) = target_path {
                    if state.panes[active_idx].navigator.set_path(path).is_ok() {
                        let _ = state.refresh_active_pane(Some(""));
                    }
                }
            } else if code == NM_CLICK {
                // Handle mouse click
                let item_activate = lparam.0 as *const NMITEMACTIVATE;
                let mut suppress_default = false;
                let mut new_pane_index = None;

                if !item_activate.is_null() {
                    let id_from = unsafe { (*nmhdr).idFrom } as i32;
                    if id_from == ID_LISTVIEW {
                        new_pane_index = Some(0);
                    } else if id_from == ID_LISTVIEW_2 {
                        new_pane_index = Some(1);
                    }

                    if unsafe { (*item_activate).iItem } == -1 {
                        // Clicked on whitespace
                        if let Some(idx) = new_pane_index {
                            state.active_pane_index = idx;

                            // Deselect all
                            if let Some(lv) = &state.panes[idx].list_view {
                                lv.select_all(false);
                            }
                            // Call update_ui_state to refresh status bar
                            state.update_ui_state();
                        }
                        suppress_default = true;
                    } else {
                        if let Some(idx) = new_pane_index {
                            state.active_pane_index = idx;

                            // Check if modifiers are pressed
                            let _ctrl_pressed = unsafe {
                                windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(
                                    windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL.0
                                        as i32,
                                ) < 0
                            };
                            let _shift_pressed = unsafe {
                                windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(
                                    windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT.0 as i32,
                                ) < 0
                            };

                            // We need to visually update the list view for focus changes?
                            // Default behavior handles selection, but we want to ensure our concept of "active pane" is updated.
                            state.update_ui_state();
                        }
                    }
                }
                if suppress_default {
                    return LRESULT(1);
                }
            } else if code == NM_RCLICK {
                let item_activate = lparam.0 as *const NMITEMACTIVATE;
                if !item_activate.is_null() {
                    let item_index = unsafe { (*item_activate).iItem };

                    // Import necessary Win32 functions safely
                    use windows::Win32::UI::WindowsAndMessaging::{
                        AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, MF_SEPARATOR,
                        MF_STRING, SetForegroundWindow, TPM_LEFTALIGN, TPM_RIGHTBUTTON,
                        TPM_TOPALIGN, TrackPopupMenu,
                    };
                    use windows::core::PCWSTR;

                    if let Ok(h_menu) = unsafe { CreatePopupMenu() } {
                        if item_index != -1 {
                            // Item Menu
                            unsafe {
                                let _ = AppendMenuW(
                                    h_menu,
                                    MF_STRING,
                                    menu::IDM_FILE_OPEN,
                                    windows::core::w!("開く(&O)"),
                                );
                                let _ = AppendMenuW(h_menu, MF_SEPARATOR, 0, PCWSTR::null());
                                let _ = AppendMenuW(
                                    h_menu,
                                    MF_STRING,
                                    menu::IDM_EDIT_COPY,
                                    windows::core::w!("コピー(&C)"),
                                );
                                let _ = AppendMenuW(
                                    h_menu,
                                    MF_STRING,
                                    menu::IDM_EDIT_MOVE,
                                    windows::core::w!("移動(&M)"),
                                );
                                let _ = AppendMenuW(h_menu, MF_SEPARATOR, 0, PCWSTR::null());
                                let _ = AppendMenuW(
                                    h_menu,
                                    MF_STRING,
                                    menu::IDM_EDIT_RENAME,
                                    windows::core::w!("名前変更(&R)"),
                                );
                                let _ = AppendMenuW(
                                    h_menu,
                                    MF_STRING,
                                    menu::IDM_EDIT_DELETE,
                                    windows::core::w!("削除(&D)"),
                                );
                            }
                        } else {
                            // Background Menu
                            unsafe {
                                let _ = AppendMenuW(
                                    h_menu,
                                    MF_STRING,
                                    menu::IDM_VIEW_REFRESH,
                                    windows::core::w!("最新の情報に更新(&R)"),
                                );
                                let _ = AppendMenuW(h_menu, MF_SEPARATOR, 0, PCWSTR::null());
                                let _ = AppendMenuW(
                                    h_menu,
                                    MF_STRING,
                                    menu::IDM_DIR_NEW,
                                    windows::core::w!("新規作成(&N)"),
                                );
                                let _ = AppendMenuW(
                                    h_menu,
                                    MF_STRING,
                                    menu::IDM_EDIT_SELECT_ALL,
                                    windows::core::w!("すべて選択(&A)"),
                                );
                            }
                        }

                        let mut point = POINT::default();
                        unsafe {
                            let _ = GetCursorPos(&mut point);

                            SetForegroundWindow(window);

                            let _ = TrackPopupMenu(
                                h_menu,
                                TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON,
                                point.x,
                                point.y,
                                0,
                                window,
                                None,
                            );
                            let _ = DestroyMenu(h_menu);
                        }
                    }
                }
            }
        }
        LRESULT(0)
    }

    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_CREATE {
            let create_struct: *mut CREATESTRUCTW = lparam.0 as *mut _;
            unsafe {
                if !create_struct.is_null() {
                    let state_ptr = (*create_struct).lpCreateParams as *mut WindowState;
                    SetWindowLongPtrW(window, GWLP_USERDATA, state_ptr as isize);
                }
            }
        }

        let state_ptr = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) as *mut WindowState };
        // We will interact with state_ptr inside the match block carefully or wrap specific accesses

        match message {
            // ... (WM_APP_FILE_OP_COMPLETE, WM_COMMAND, WM_APP_KEY_EVENT, WM_SETFOCUS logic remains)
            WM_APP_FILE_OP_COMPLETE => unsafe {
                if !state_ptr.is_null() {
                    return Self::handle_file_op_complete(&mut *state_ptr, wparam);
                }
                LRESULT(0)
            },

            WM_DESTROY => unsafe { Self::handle_wm_destroy(window, state_ptr) },

            WM_COMMAND => unsafe {
                if !state_ptr.is_null() {
                    return Self::handle_wm_command(&mut *state_ptr, window, wparam, lparam);
                }
                LRESULT(0)
            },
            WM_APP_KEY_EVENT => unsafe {
                if !state_ptr.is_null() {
                    return Self::handle_app_key_event(&mut *state_ptr, window, wparam, lparam);
                }
                LRESULT(0)
            },
            windows::Win32::UI::WindowsAndMessaging::WM_SETFOCUS => {
                // Forward focus to ListView if it exists
                unsafe {
                    let active_idx = (*state_ptr).active_pane_index;
                    if let Some(lv) = &(*state_ptr).panes[active_idx].list_view {
                        windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(lv.get_handle());
                    }
                }
                LRESULT(0)
            }
            windows::Win32::UI::WindowsAndMessaging::WM_CREATE => {
                let _ = menu::create_menu(window);

                let listview = super::listview::ListView::new(window, ID_LISTVIEW);
                let address_bar = super::address_bar::AddressBar::new(window, ID_ADDRESSBAR);
                // let drive_bar = super::drive_bar::DriveBar::new(window, ID_DRIVEBAR); // Created inside Toolbar
                let toolbar = Toolbar::new(window, ID_DRIVEBAR);
                let status_bar = StatusBar::new(window, ID_STATUSBAR);
                let file_service = FileService::new(window);

                unsafe {
                    if !state_ptr.is_null() {
                        if let Ok(lv) = listview {
                            lv.set_columns();
                            (*state_ptr).panes[0].list_view = Some(lv);
                        }

                        // If dual pane, we need to create the second listview
                        if (*state_ptr).panes.len() == 2 {
                            if let Ok(lv2) = super::listview::ListView::new(window, ID_LISTVIEW_2) {
                                lv2.set_columns();
                                (*state_ptr).panes[1].list_view = Some(lv2);
                            }
                        }
                        if let Ok(ab) = address_bar {
                            // Populate history from history manager
                            let history = (*state_ptr).history_manager.get_history();
                            for h in history {
                                ab.add_history(&h);
                            }
                            let registered = (*state_ptr).history_manager.get_registered();
                            for r in registered {
                                ab.add_history(&r);
                            }
                            (*state_ptr).address_bar = Some(ab);
                        }
                        if let Ok(tb) = toolbar {
                            // Populate drives directly
                            if let Some(db) = tb.get_drive_bar() {
                                if let Ok(drives) = (*state_ptr).panes[0].navigator.list_drives() {
                                    for d in drives {
                                        db.add_drive(&d);
                                    }
                                }
                                // Initial selection based on current path (C:\)
                                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                                    db.get_handle(),
                                    windows::Win32::UI::WindowsAndMessaging::CB_SETCURSEL,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                            (*state_ptr).toolbar = Some(tb);
                        }
                        if let Ok(sb) = status_bar {
                            (*state_ptr).status_bar = Some(sb);
                        }
                        // DriveBar is now inside Toolbar
                        // if let Ok(db) = drive_bar { ... }

                        (*state_ptr).file_service = Some(file_service);

                        let _ = (*state_ptr).refresh_all_panes();

                        // Set focus to ListView by default
                        if let Some(lv_ref) = &(*state_ptr).panes[0].list_view {
                            SetFocus(lv_ref.get_handle());
                        }
                    }
                }
                LRESULT(0)
            }
            windows::Win32::UI::WindowsAndMessaging::WM_SIZE => {
                let mut rect = RECT::default();
                unsafe {
                    let _ = GetClientRect(window, &mut rect);
                }

                let width = rect.right - rect.left;
                let height = rect.bottom - rect.top;
                let top_bar_height = 25;

                unsafe {
                    if !state_ptr.is_null() {
                        // Layout:
                        // 1. Address Bar (Top)
                        // 2. Toolbar & DriveBar (Below Address Bar)
                        // 3. Status Bar (Bottom)
                        // 4. ListView (Remaining area)

                        let ab_height = top_bar_height;
                        let toolbar_height = top_bar_height;

                        // Status Bar
                        let mut sb_height = 0;
                        if let Some(sb) = &(*state_ptr).status_bar {
                            sb_height = sb.get_height();
                            sb.resize(width, sb_height, height - sb_height);
                        }

                        // 1. Address Bar
                        if let Some(ab) = &(*state_ptr).address_bar {
                            // Pass a larger height to accommodate the dropdown list
                            ab.resize(0, 0, width, ab_height * 10);
                        }

                        // 2. Toolbar + DriveBar (DriveBar left, Toolbar right) included in Toolbar
                        // Address Bar - DUPLICATE REMOVED
                        // if let Some(ab) = &(*state_ptr).address_bar {
                        //    ab.resize(0, 0, width, ab_height);
                        // }

                        // Toolbar (includes DriveBar)
                        if let Some(tb) = &(*state_ptr).toolbar {
                            tb.resize(0, ab_height, width, toolbar_height);
                        }

                        // 3. ListView (Split Views)
                        let list_y = ab_height + toolbar_height;
                        let list_height = if height > list_y + sb_height {
                            height - list_y - sb_height
                        } else {
                            0
                        };

                        let pane_count = (*state_ptr).panes.len();
                        if pane_count == 1 {
                            if let Some(lv) = &(*state_ptr).panes[0].list_view {
                                lv.resize(0, list_y, width, list_height);
                            }
                        } else if pane_count == 2 {
                            let split_x = ((*state_ptr).splitter_pos * width as f32) as i32;
                            // Padding/Gap could be managed here
                            let gap = 2;

                            // Left Pane
                            if let Some(lv) = &(*state_ptr).panes[0].list_view {
                                lv.resize(0, list_y, split_x - gap, list_height);
                            }
                            // Right Pane
                            if let Some(lv) = &(*state_ptr).panes[1].list_view {
                                lv.resize(
                                    split_x + gap,
                                    list_y,
                                    width - split_x - gap,
                                    list_height,
                                );
                            }
                        }
                    }
                }
                LRESULT(0)
            }
            WM_NOTIFY => unsafe {
                if !state_ptr.is_null() {
                    return Self::handle_wm_notify(&mut *state_ptr, window, lparam);
                }
                LRESULT(0)
            },

            WM_LBUTTONDOWN => unsafe {
                if !state_ptr.is_null() {
                    let x = (lparam.0 & 0xFFFF) as i32;
                    let _y = ((lparam.0 >> 16) & 0xFFFF) as i32;
                    let count = (*state_ptr).panes.len();

                    if count == 2 {
                        let mut rect = RECT::default();
                        let _ = GetClientRect(window, &mut rect);
                        let width = rect.right - rect.left;
                        let split_x = ((*state_ptr).splitter_pos * width as f32) as i32;

                        if (x - split_x).abs() < 5 {
                            (*state_ptr)._is_dragging_splitter = true;
                            SetCapture(window);
                        }
                    }
                }
                LRESULT(0)
            },

            WM_LBUTTONUP => unsafe {
                if !state_ptr.is_null() {
                    if (*state_ptr)._is_dragging_splitter {
                        (*state_ptr)._is_dragging_splitter = false;
                        let _ = ReleaseCapture();
                    }
                }
                LRESULT(0)
            },

            WM_MOUSEMOVE => unsafe {
                if !state_ptr.is_null() {
                    let x = (lparam.0 & 0xFFFF) as i32;
                    let count = (*state_ptr).panes.len();

                    if count == 2 {
                        let mut rect = RECT::default();
                        let _ = GetClientRect(window, &mut rect);
                        let width = rect.right - rect.left;

                        // Cursor change logic
                        let split_x = ((*state_ptr).splitter_pos * width as f32) as i32;
                        if (*state_ptr)._is_dragging_splitter || (x - split_x).abs() < 5 {
                            let cursor = LoadCursorW(None, IDC_SIZEWE).unwrap_or_default();
                            SetCursor(cursor);
                        }

                        if (*state_ptr)._is_dragging_splitter && width > 0 {
                            let mut new_pos = x as f32 / width as f32;
                            // Clamp
                            if new_pos < 0.1 {
                                new_pos = 0.1;
                            }
                            if new_pos > 0.9 {
                                new_pos = 0.9;
                            }

                            (*state_ptr).splitter_pos = new_pos;

                            // Trigger resize
                            windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                                window,
                                windows::Win32::UI::WindowsAndMessaging::WM_SIZE,
                                WPARAM(0),
                                LPARAM(
                                    ((rect.bottom - rect.top) as isize) << 16
                                        | (rect.right - rect.left) as isize,
                                ),
                            );
                            InvalidateRect(window, None, TRUE);
                        }
                    }
                }
                LRESULT(0)
            },

            _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
        }
    }
}
