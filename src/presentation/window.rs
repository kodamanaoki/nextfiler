use windows::core::{PCWSTR, w};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM, RECT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, LoadCursorW, PostQuitMessage,
    RegisterClassW, TranslateMessage, CW_USEDEFAULT, IDC_ARROW, MSG, WINDOW_EX_STYLE,
    WM_DESTROY, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE, WM_CREATE, WM_NOTIFY,
    GetClientRect, GetWindowLongPtrW, SetWindowLongPtrW, GWLP_USERDATA, CREATESTRUCTW,
};
use windows::Win32::UI::Controls::{
    NMHDR, LVN_KEYDOWN, NMLVKEYDOWN,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_RETURN, VK_BACK, SetFocus,
};
use std::sync::Arc;
use std::path::PathBuf;
use crate::application::navigator::Navigator;
use crate::infrastructure::localfilesystem::LocalFileSystem;
use crate::presentation::listview::ListView;

struct WindowState {
    navigator: Navigator,
    list_view: Option<ListView>,
    current_items: Vec<crate::domain::FileItem>,
}

impl WindowState {
    fn new() -> Self {
        let fs = Arc::new(LocalFileSystem);
        // Start at C:\ by default for now
        let start_path = PathBuf::from("C:\\");
        let navigator = Navigator::new(fs, start_path);
        
        Self {
            navigator,
            list_view: None,
            current_items: Vec::new(),
        }
    }

    fn refresh_list(&mut self, target_name: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(lv) = &self.list_view {
            // Clear existing items
            lv.delete_all_items();
            
            // Note: list_current() returns items from the current path
            self.current_items = self.navigator.list_current()?;
            
            let mut index_to_select = 0; // Default to first item

             for (i, item) in self.current_items.iter().enumerate() {
                if let Some(target) = target_name {
                    if item.name == target {
                        index_to_select = i as i32;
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
                
                // Simple date formatting if available, else empty
                let date_str = "----"; 

                lv.add_item(i as i32, &item.name, &size_str, type_str, date_str);
            }
            
            // Set selection
            if !self.current_items.is_empty() {
                lv.set_selected_item(index_to_select);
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

        match message {
            windows::Win32::UI::WindowsAndMessaging::WM_CREATE => {
                let listview = super::listview::ListView::new(window, ID_LISTVIEW);
                if let Ok(lv) = listview {
                    lv.set_columns();
                    unsafe {
                        if !state_ptr.is_null() && !(*state_ptr).list_view.is_some() {
                             (*state_ptr).list_view = Some(lv);
                             let _ = (*state_ptr).refresh_list(None);
                             // Set focus to ListView
                             if let Some(lv_ref) = &(*state_ptr).list_view {
                                 SetFocus(lv_ref.get_handle());
                             }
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
                
                unsafe {
                    if !state_ptr.is_null() {
                        if let Some(lv) = &(*state_ptr).list_view {
                            lv.resize(width, height);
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
                            if (*key_info).wVKey == VK_RETURN.0 {
                                // Enter key - Navigation or Execution
                                if let Some(lv) = &(*state_ptr).list_view {
                                    if let Some(index) = lv.get_selected_item_index() {
                                        if let Some(item) = (*state_ptr).current_items.get(index as usize) {
                                            if item.file_type.is_dir() {
                                                if (*state_ptr).navigator.set_path(item.path.clone()).is_ok() {
                                                    let _ = (*state_ptr).refresh_list(None);
                                                }
                                            } else {
                                                // Handle file execution (placeholder for now)
                                                println!("Execute: {:?}", item.path);
                                            }
                                        }
                                    }
                                }
                            } else if (*key_info).wVKey == VK_BACK.0 {
                                // Backspace - Go up
                                let current_path = (*state_ptr).navigator.get_current_path().clone();
                                if (*state_ptr).navigator.go_up().is_ok() {
                                    let target_name = current_path.file_name().map(|n| n.to_string_lossy().to_string());
                                    let _ = (*state_ptr).refresh_list(target_name.as_deref());
                                }
                            }
                        }
                    }
                }
                LRESULT(0)
            }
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
