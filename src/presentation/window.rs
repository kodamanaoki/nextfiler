use crate::application::file_service::{FileService, WM_APP_FILE_OP_COMPLETE};
use crate::application::history_manager::HistoryManager;
use crate::application::navigator::Navigator;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::presentation::address_bar::AddressBar;
// use crate::presentation::drive_bar::DriveBar;
use crate::presentation::listview::ListView;
use std::path::PathBuf;
use std::sync::Arc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{LVN_KEYDOWN, NM_DBLCLK, NM_RETURN, NMHDR, NMLVKEYDOWN};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, SetFocus, VK_BACK, VK_DELETE, VK_HOME, VK_RETURN, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CBN_SELCHANGE, CREATESTRUCTW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW,
    GWLP_USERDATA, GetClientRect, GetMessageW, GetWindowLongPtrW, IDC_ARROW, LoadCursorW, MSG,
    PostQuitMessage, RegisterClassW, SetWindowLongPtrW, TranslateMessage, WINDOW_EX_STYLE,
    WM_COMMAND, WM_CREATE, WM_DESTROY, WM_NOTIFY, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::presentation::menu;
use crate::presentation::status_bar::StatusBar;
use crate::presentation::toolbar::{self, Toolbar};

struct WindowState {
    navigator: Navigator,
    list_view: Option<ListView>,
    address_bar: Option<AddressBar>,
    // drive_bar field removed
    toolbar: Option<Toolbar>,
    status_bar: Option<StatusBar>,
    file_service: Option<FileService>,
    history_manager: Arc<HistoryManager>,
    current_items: Vec<crate::domain::FileItem>,
    temp_focused_index: Option<i32>,
}

impl WindowState {
    fn new() -> Self {
        let fs = Arc::new(LocalFileSystem);
        // Start at C:\ by default for now
        let start_path = PathBuf::from("C:\\");
        let navigator = Navigator::new(fs, start_path);
        let history_manager = Arc::new(HistoryManager::new());

        // Pre-populate some registered folders for testing
        // Pre-populate some registered folders for testing
        // history_manager.add_registered("C:\\".to_string());
        // history_manager.add_registered("D:\\".to_string());

        Self {
            navigator,
            list_view: None,
            address_bar: None,
            // drive_bar: None,
            toolbar: None,
            status_bar: None,
            file_service: None,
            history_manager,
            current_items: Vec::new(),
            temp_focused_index: None,
        }
    }

    fn refresh_list(
        &mut self,
        target_name: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(lv) = &self.list_view {
            // Determine selection strategy
            let mut pending_selection = None;

            // Priority 1: Explicit target name (e.g. after mkdir)
            if target_name.is_some() {
                // Will look for name match later
            }
            // Priority 2: Temp focused index (e.g. after delete)
            else if let Some(idx) = self.temp_focused_index {
                pending_selection = Some(idx);
            }
            // Priority 3: Current selection (e.g. reload)
            else {
                pending_selection = lv.get_selected_item_index();
            }

            // Clear existing items
            lv.delete_all_items();

            // Note: list_current() returns items from the current path
            self.current_items = self.navigator.list_current()?;

            // Update Address Bar
            if let Some(ab) = &self.address_bar {
                let path = self.navigator.get_current_path();
                let path_str = path.to_string_lossy();
                ab.set_path(&path_str);
                // Synch drive bar
                if let Some(tb) = &self.toolbar {
                    if let Some(db) = tb.get_drive_bar() {
                        db.select_drive_from_path(&path_str);
                    }
                }
            }

            let mut index_to_select = 0; // Default to first item
            let mut target_index_found = None;

            for (i, item) in self.current_items.iter().enumerate() {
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
            } else if let Some(idx) = self.temp_focused_index {
                // Restore index with bounds checking (handle deletion case)
                let count = self.current_items.len() as i32;
                if count > 0 {
                    if idx >= count {
                        index_to_select = count - 1;
                    } else {
                        index_to_select = idx;
                    }
                }
                self.temp_focused_index = None; // Consumed
            } else if let Some(idx) = pending_selection {
                // Restore old selection if valid
                if (idx as usize) < self.current_items.len() {
                    index_to_select = idx;
                }
            } else if target_name == Some("") {
                // Explicit request to reset to 0 (Enter key on folder)
                index_to_select = 0;
            }

            // Apply selection
            if !self.current_items.is_empty() {
                lv.set_selected_item(index_to_select);
                lv.ensure_visible(index_to_select);
            }

            // Update Status Bar
            if let Some(sb) = &self.status_bar {
                let count = self.current_items.len();
                let text = format!("{} items", count);
                sb.set_text(&text);
            }
        }
        Ok(())
    }
}

pub struct MainWindow {
    handle: HWND,
}

impl MainWindow {
    pub fn new(title: &str) -> Result<Self, windows::core::Error> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class_name = w!("NextFilerWindow");

            let wc = WNDCLASSW {
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hInstance: instance.into(),
                lpszClassName: class_name,
                lpfnWndProc: Some(Self::wnd_proc),
                ..Default::default()
            };

            RegisterClassW(&wc);

            // Create initial state
            let state = Box::new(WindowState::new());

            // Convert Rust string to UTF-16 null-terminated vector for Windows API
            let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            let title_pcwstr = PCWSTR(title_wide.as_ptr());

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                title_pcwstr,
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                None,
                None,
                instance,
                Some(Box::into_raw(state) as *mut _), // Pass state as lpParam
            );

            if handle.0 == 0 {
                return Err(windows::core::Error::from_win32());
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
                    let address_bar_hwnd =
                        windows::Win32::UI::WindowsAndMessaging::GetDlgItem(self.handle, 2);

                    // Use message target window to determine "focus" for the purpose of this key event
                    // For ComboBox (AddressBar), the focus is actually on its child Edit control
                    // However, we can check if the parent of the focused window is the AddressBar
                    let focus_hwnd = windows::Win32::UI::Input::KeyboardAndMouse::GetFocus();
                    let focus_parent = windows::Win32::UI::WindowsAndMessaging::GetParent(focus_hwnd);
                    
                    let is_list_focus = message.hwnd == list_hwnd;
                    let is_ab_focus = message.hwnd == address_bar_hwnd || focus_hwnd == address_bar_hwnd || focus_parent == address_bar_hwnd;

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
                           vkey == VK_TAB.0 || vkey == VK_ESCAPE.0 || vkey == VK_F5.0 ||
                           vkey == VK_RETURN.0 || vkey == VK_BACK.0
                        {
                            // Do nothing, let DispatchMessage handle it
                        } else {
                            // Block everything else (disable incremental search)
                            // But handle commands
                            const WM_APP_KEY_EVENT: u32 =
                                windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;

                            if vkey == VK_SPACE.0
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

        const ID_LISTVIEW: i32 = 1;
        const ID_ADDRESSBAR: i32 = 2;
        const ID_DRIVEBAR: i32 = 3;
        const ID_STATUSBAR: i32 = 4;

        const WM_APP_KEY_EVENT: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;

        match message {
            // ... (WM_APP_FILE_OP_COMPLETE, WM_COMMAND, WM_APP_KEY_EVENT, WM_SETFOCUS logic remains)
            WM_APP_FILE_OP_COMPLETE => unsafe {
                if !state_ptr.is_null() {
                    let op_type = wparam.0;
                    // op_type: 0 = Delete, 1 = Create
                    let target = if op_type == 1 {
                        Some("New Folder")
                    } else {
                        None
                    };
                    let _ = (*state_ptr).refresh_list(target);

                    if let Some(lv) = &(*state_ptr).list_view {
                        SetFocus(lv.get_handle());
                    }
                }
                LRESULT(0)
            },

            WM_COMMAND => unsafe {
                let id = (wparam.0 as u32) & 0xFFFF;
                let code = ((wparam.0 >> 16) as u32) & 0xFFFF;

                if !state_ptr.is_null() {
                    let id_val = id as usize;
                    if id_val == menu::IDM_FILE_EXIT {
                        PostQuitMessage(0);
                    } else if id_val == menu::IDM_VIEW_REFRESH {
                        let _ = (*state_ptr).refresh_list(None);
                    } else if id_val == menu::IDM_DIR_NEW
                        || id_val == toolbar::ID_BTN_MKDIR as usize
                    {
                        const VK_K: usize = 0x4B;
                        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                            window,
                            WM_APP_KEY_EVENT,
                            WPARAM(VK_K),
                            LPARAM(0),
                        );
                    } else if id_val == menu::IDM_EDIT_COPY
                        || id_val == toolbar::ID_BTN_COPY as usize
                    {
                        const VK_C: usize = 0x43;
                        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                            window,
                            WM_APP_KEY_EVENT,
                            WPARAM(VK_C),
                            LPARAM(0),
                        );
                    } else if id_val == menu::IDM_EDIT_MOVE
                        || id_val == toolbar::ID_BTN_MOVE as usize
                    {
                        const VK_M: usize = 0x4D;
                        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                            window,
                            WM_APP_KEY_EVENT,
                            WPARAM(VK_M),
                            LPARAM(0),
                        );
                    } else if id_val == menu::IDM_EDIT_DELETE
                        || id_val == toolbar::ID_BTN_DELETE as usize
                    {
                        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                            window,
                            WM_APP_KEY_EVENT,
                            WPARAM(VK_DELETE.0 as usize),
                            LPARAM(0),
                        );
                    } else if id_val == menu::IDM_EDIT_RENAME
                        || id_val == toolbar::ID_BTN_RENAME as usize
                    {
                        if let Some(lv) = &(*state_ptr).list_view {
                            if let Some(index) = lv.get_focused_item_index() {
                                if let Some(item) = (*state_ptr).current_items.get(index as usize) {
                                    let current_name = item.name.clone();
                                    let dialog = crate::presentation::file_operation_dialog::FileOperationDialog::new(window, (*state_ptr).history_manager.clone());
                                    if let Some(new_name) = dialog.show("Rename", &current_name) {
                                        if new_name != current_name {
                                            if let Some(fs) = &(*state_ptr).file_service {
                                                fs.request_rename(item.path.clone(), new_name);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else if id_val == toolbar::ID_BTN_UP as usize {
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
                        if !state_ptr.is_null() {
                            if let Some(tb) = &(*state_ptr).toolbar {
                                if let Some(db) = tb.get_drive_bar() {
                                    if let Some(drive_str) = db.get_selected_drive() {
                                        // Navigate to selected drive
                                        let path = PathBuf::from(&drive_str);
                                        if (*state_ptr).navigator.set_path(path).is_ok() {
                                            // Add to history
                                            (*state_ptr).history_manager.add_history(drive_str.clone());
                                            if let Some(ab) = &(*state_ptr).address_bar {
                                                ab.add_history(&drive_str);
                                            }

                                            // Pass Some("") to force reset selection to index 0
                                            let _ = (*state_ptr).refresh_list(Some(""));
                                            
                                            // Set focus to ListView
                                            if let Some(lv) = &(*state_ptr).list_view {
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
                         if !state_ptr.is_null() {
                             // Handle dropdown selection change
                             // We need to get the text of the selected item
                             // Or simpler: just get the text from the edit box/combobox current value
                             // But CBN_SELCHANGE happens *before* the edit text is updated? 
                             // Usually GetWindowText on ComboBox retrieves the current selection text after it's updated.
                             // Let's assume standard behavior.
                             if let Some(ab) = &(*state_ptr).address_bar {
                                 // We need to extract the selected item text using CB_GETLBTEXT
                                 let index = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                                     ab.get_handle(),
                                     windows::Win32::UI::WindowsAndMessaging::CB_GETCURSEL,
                                     WPARAM(0),
                                     LPARAM(0)
                                 ).0;
                                 
                                 if index >= 0 {
                                      let len = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                                          ab.get_handle(), 
                                          windows::Win32::UI::WindowsAndMessaging::CB_GETLBTEXTLEN, 
                                          WPARAM(index as usize), 
                                          LPARAM(0)
                                      ).0;
                                      
                                      if len > 0 {
                                          let mut buffer = vec![0u16; (len + 1) as usize];
                                          windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                                              ab.get_handle(),
                                              windows::Win32::UI::WindowsAndMessaging::CB_GETLBTEXT,
                                              WPARAM(index as usize),
                                              LPARAM(buffer.as_mut_ptr() as isize)
                                          );
                                          let path_str = String::from_utf16_lossy(&buffer[..len as usize]);
                                          
                                          // Navigate
                                          let path = PathBuf::from(&path_str);
                                          if (*state_ptr).navigator.set_path(path).is_ok() {
                                               let _ = (*state_ptr).refresh_list(None);
                                                // Set focus back to ListView?
                                                if let Some(lv) = &(*state_ptr).list_view {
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
            },
            WM_APP_KEY_EVENT => unsafe {
                let vkey = wparam.0 as u16;

                // VK_RETURN for AddressBar
                if vkey == VK_RETURN.0 {
                    if let Some(ab) = &(*state_ptr).address_bar {
                        // Check if focus is on AddressBar or its child
                        let ab_hwnd = ab.get_handle();
                        let focus_hwnd = GetFocus();
                        let focus_parent = windows::Win32::UI::WindowsAndMessaging::GetParent(focus_hwnd);
                        
                        if ab_hwnd == focus_hwnd || focus_parent == ab_hwnd {
                            // Handle navigation
                            let path_str = ab.get_path();
                            let path = PathBuf::from(&path_str);
                            if (*state_ptr).navigator.set_path(path).is_ok() {
                                ab.add_history(&path_str); // Add to history
                                (*state_ptr).history_manager.add_history(path_str);
                                
                                let _ = (*state_ptr).refresh_list(None);
                                // Set focus back to ListView for UX
                                if let Some(lv) = &(*state_ptr).list_view {
                                    SetFocus(lv.get_handle());
                                }
                            }
                            return LRESULT(0);
                        }
                    }
                } else if vkey == VK_SPACE.0 {
                    if let Some(lv) = &(*state_ptr).list_view {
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
                    if let Some(lv) = &(*state_ptr).list_view {
                        let count = lv.get_item_count();
                        if count > 0 {
                            let any_checked = lv.has_any_checked();
                            lv.select_all(!any_checked);
                        }
                    }
                } else if vkey == 0x4B {
                    // 'K' key
                    if let Some(fs) = &(*state_ptr).file_service {
                        let current_path = (*state_ptr).navigator.get_current_path();
                        fs.request_create_dir(current_path.clone());
                    }
                } else if vkey == VK_DELETE.0 || vkey == 0x44 {
                    if let Some(lv) = &(*state_ptr).list_view {
                        // Save focused index before delete
                        if let Some(index) = lv.get_focused_item_index() {
                            (*state_ptr).temp_focused_index = Some(index);
                        }

                        let mut paths_to_delete = Vec::new();
                        let count = lv.get_item_count();
                        for i in 0..count {
                            if lv.is_selected(i) {
                                if let Some(item) = (*state_ptr).current_items.get(i as usize) {
                                    paths_to_delete.push(item.path.clone());
                                }
                            }
                        }
                        if paths_to_delete.is_empty() {
                            if let Some(index) = lv.get_focused_item_index() {
                                if let Some(item) = (*state_ptr).current_items.get(index as usize) {
                                    paths_to_delete.push(item.path.clone());
                                }
                            }
                        }

                        if let Some(fs) = &(*state_ptr).file_service {
                            for path in paths_to_delete {
                                fs.request_delete(path);
                            }
                        }
                    }
                } else if vkey == 0x43 || vkey == 0x4D {
                    // 'C' (Copy) or 'M' (Move)
                    if let Some(lv) = &(*state_ptr).list_view {
                        // Gather selected paths
                        let mut paths = Vec::new();
                        let count = lv.get_item_count();
                        for i in 0..count {
                            if lv.is_selected(i) {
                                if let Some(item) = (*state_ptr).current_items.get(i as usize) {
                                    paths.push(item.path.clone());
                                }
                            }
                        }
                        if paths.is_empty() {
                            if let Some(index) = lv.get_focused_item_index() {
                                if let Some(item) = (*state_ptr).current_items.get(index as usize) {
                                    paths.push(item.path.clone());
                                }
                            }
                        }

                        if !paths.is_empty() {
                            let title = if vkey == 0x43 {
                                "Copy to..."
                            } else {
                                "Move to..."
                            };
                            // Default path is current path
                            let current_path_str = (*state_ptr)
                                .navigator
                                .get_current_path()
                                .to_string_lossy()
                                .to_string();

                            let dialog = crate::presentation::file_operation_dialog::FileOperationDialog::new(window, (*state_ptr).history_manager.clone());
                            if let Some(dest_str) = dialog.show(title, &current_path_str) {
                                // Add to history
                                (*state_ptr).history_manager.add_history(dest_str.clone());
                                if let Some(ab) = &(*state_ptr).address_bar {
                                    ab.add_history(&dest_str);
                                }

                                let dest_path = PathBuf::from(dest_str);
                                if let Some(fs) = &(*state_ptr).file_service {
                                    for src in paths {
                                        if vkey == 0x43 {
                                            fs.request_copy(src, dest_path.clone());
                                        } else {
                                            fs.request_move(src, dest_path.clone());
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else if vkey == 0x52 {
                    // 'R': Rename
                    windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                        window,
                        WM_COMMAND,
                        WPARAM(menu::IDM_EDIT_RENAME),
                        LPARAM(0),
                    );
                } else if vkey == 0x4C {
                    // 'L': Go to Location
                    let current_path_str = (*state_ptr)
                        .navigator
                        .get_current_path()
                        .to_string_lossy()
                        .to_string();
                    let dialog =
                        crate::presentation::file_operation_dialog::FileOperationDialog::new(
                            window,
                            (*state_ptr).history_manager.clone(),
                        );
                    if let Some(target_path) = dialog.show("Go to Location", &current_path_str) {
                        // Add to history
                        (*state_ptr)
                            .history_manager
                            .add_history(target_path.clone());
                        if let Some(ab) = &(*state_ptr).address_bar {
                            ab.add_history(&target_path);
                        }

                        let path = PathBuf::from(target_path);
                        if (*state_ptr).navigator.set_path(path).is_ok() {
                            let _ = (*state_ptr).refresh_list(None);
                            if let Some(lv) = &(*state_ptr).list_view {
                                SetFocus(lv.get_handle());
                            }
                        }
                    }
                } else if vkey == 0xDC {
                    // Backslash: Go to Root
                    // Backslash: Go to Root
                    let current_path = (*state_ptr).navigator.get_current_path();
                    // Get root (e.g., "C:\") correctly
                    if let Some(root_path) = current_path.ancestors().last() {
                        let root_buf = root_path.to_path_buf();
                        if (*state_ptr).navigator.set_path(root_buf).is_ok() {
                            let _ = (*state_ptr).refresh_list(Some(""));
                            // Set focus back to ListView
                            if let Some(lv) = &(*state_ptr).list_view {
                                SetFocus(lv.get_handle());
                            }
                        }
                    }
                } else if vkey == 0x41 {
                    // 'A': Attributes
                    if let Some(lv) = &(*state_ptr).list_view {
                        if let Some(index) = lv.get_focused_item_index() {
                            if let Some(item) = (*state_ptr).current_items.get(index as usize) {
                                let dialog =
                                    crate::presentation::property_dialog::PropertyDialog::new(
                                        window,
                                    );
                                if let Some(new_attributes) =
                                    dialog.show(&item.name, item.attributes)
                                {
                                    if new_attributes != item.attributes {
                                        if let Some(fs) = &(*state_ptr).file_service {
                                            fs.request_change_attributes(
                                                item.path.clone(),
                                                new_attributes,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                LRESULT(0)
            },
            windows::Win32::UI::WindowsAndMessaging::WM_SETFOCUS => {
                // Forward focus to ListView if it exists
                unsafe {
                    if let Some(lv) = &(*state_ptr).list_view {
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
                            (*state_ptr).list_view = Some(lv);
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
                                if let Ok(drives) = (*state_ptr).navigator.list_drives() {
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

                        let _ = (*state_ptr).refresh_list(None);

                        // Set focus to ListView by default
                        if let Some(lv_ref) = &(*state_ptr).list_view {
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

                        // 3. ListView
                        if let Some(lv) = &(*state_ptr).list_view {
                            let list_y = ab_height + toolbar_height;
                            let list_height = if height > list_y + sb_height {
                                height - list_y - sb_height
                            } else {
                                0
                            };
                            lv.resize(0, list_y, width, list_height);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_NOTIFY => unsafe {
                let nmhdr = lparam.0 as *const NMHDR;
                if !nmhdr.is_null() && !state_ptr.is_null() {
                    if (*nmhdr).code == LVN_KEYDOWN {
                        let key_info = lparam.0 as *const NMLVKEYDOWN;
                        if !key_info.is_null() {
                            if (*key_info).wVKey == 0x52 {
                                // 'R' key
                                // Trigger Rename
                                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                                    window,
                                    WM_COMMAND,
                                    WPARAM(menu::IDM_EDIT_RENAME),
                                    LPARAM(0),
                                );
                            } else if (*key_info).wVKey == VK_BACK.0 {
                                // Backspace - Go up
                                let current_path =
                                    (*state_ptr).navigator.get_current_path().clone();
                                if (*state_ptr).navigator.go_up().is_ok() {
                                    let target_name = current_path
                                        .file_name()
                                        .map(|n| n.to_string_lossy().to_string());
                                    let _ = (*state_ptr).refresh_list(target_name.as_deref());
                                }
                            }
                        }
                    } else if (*nmhdr).code == NM_DBLCLK || (*nmhdr).code == NM_RETURN {
                        // Double click or Enter
                        if let Some(lv) = &(*state_ptr).list_view {
                            if let Some(index) = lv.get_focused_item_index() {
                                if let Some(item) = (*state_ptr).current_items.get(index as usize) {
                                    if item.file_type.is_dir() {
                                        if (*state_ptr)
                                            .navigator
                                            .set_path(item.path.clone())
                                            .is_ok()
                                        {
                                            let _ = (*state_ptr).refresh_list(Some(""));
                                        }
                                    } else {
                                        // Handle file execution
                                        use windows::Win32::UI::Shell::ShellExecuteW;
                                        use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;
                                        use windows::core::PCWSTR;

                                        let path_hstring = windows::core::HSTRING::from(
                                            &item.path.to_string_lossy().to_string(),
                                        );
                                        let operation = windows::core::w!("open");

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
                }
                LRESULT(0)
            },
            WM_DESTROY => {
                unsafe {
                    let _ = Box::from_raw(state_ptr); // Drop state
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
        }
    }
}
