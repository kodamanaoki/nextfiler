use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, SWP_NOZORDER, SendMessageW, SetWindowPos, WINDOW_EX_STYLE, WM_SETTEXT,
    WS_CHILD, WS_CLIPSIBLINGS, WS_VISIBLE,
};

pub struct StatusBar {
    handle: HWND,
}

impl StatusBar {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        let handle = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("msctls_statusbar32"),
                None,
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
                0,
                0,
                0,
                0,
                parent,
                windows::Win32::UI::WindowsAndMessaging::HMENU(id as isize),
                None,
                None,
            )
        };
        
        if handle.0 == 0 {
             return Err(windows::core::Error::from_win32());
        }
        
        Ok(Self { handle })
    }
    
    pub fn resize(&self, width: i32, height: i32, y: i32) {
        unsafe {
            let _ = SetWindowPos(self.handle, HWND(0), 0, y, width, height, SWP_NOZORDER);
        }
    }
    
    pub fn set_text(&self, text: &str) {
        let text_wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            SendMessageW(
                self.handle,
                WM_SETTEXT,
                WPARAM(0),
                LPARAM(text_wide.as_ptr() as isize),
            );
        }
    }
    
    #[allow(dead_code)]
    pub fn get_handle(&self) -> HWND {
        self.handle
    }
    
    pub fn get_height(&self) -> i32 {
        // Status bar default height usually around 20-23 pixels
        // We can ask it but hardcoding a reasonable default for layout calculation is common
        23
    }
}
