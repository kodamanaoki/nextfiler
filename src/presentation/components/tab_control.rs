use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_TAB_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, TCIF_TEXT, TCITEMW,
    TCM_DELETEITEM, TCM_INSERTITEMW, TCM_SETCURSEL, WC_TABCONTROLW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_SETFONT, WS_BORDER,
    WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

pub struct TabControl {
    handle: HWND,
}

impl TabControl {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_TAB_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);

            let style_val = WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0;
            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                WC_TABCONTROLW,
                w!(""),
                WINDOW_STYLE(style_val),
                0,
                0,
                100,
                30,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )?;

            Ok(Self { handle })
        }
    }

    pub fn get_handle(&self) -> HWND {
        self.handle
    }

    pub fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                self.handle,
                None,
                x,
                y,
                width,
                height,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            );
        }
    }

    pub fn insert_tab(&self, index: usize, text: &str) {
        unsafe {
            let mut text_vec: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let item = TCITEMW {
                mask: TCIF_TEXT,
                pszText: windows::core::PWSTR(text_vec.as_mut_ptr()),
                ..Default::default()
            };

            SendMessageW(
                self.handle,
                TCM_INSERTITEMW,
                Some(WPARAM(index)),
                Some(LPARAM(&item as *const _ as isize)),
            );
        }
    }

    pub fn delete_tab(&self, index: usize) {
        unsafe {
            SendMessageW(self.handle, TCM_DELETEITEM, Some(WPARAM(index)), None);
        }
    }

    pub fn set_current_sel(&self, index: usize) {
        unsafe {
            SendMessageW(self.handle, TCM_SETCURSEL, Some(WPARAM(index)), None);
        }
    }

    pub fn apply_font(&self, font: HFONT) {
        unsafe {
            SendMessageW(
                self.handle,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }
}
