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

            // Subclassing to catch WM_MBUTTONUP and forward to parent
            use windows::Win32::UI::WindowsAndMessaging::{GWLP_WNDPROC, SetWindowLongPtrW};
            let old_proc = SetWindowLongPtrW(
                handle,
                GWLP_WNDPROC,
                (Self::tab_subclass_proc as *const () as usize) as isize,
            );
            // Store old proc in USERDATA (simplest way for this pattern)
            use windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA;
            SetWindowLongPtrW(handle, GWLP_USERDATA, old_proc);

            Ok(Self { handle })
        }
    }

    unsafe extern "system" fn tab_subclass_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
        use windows::Win32::UI::WindowsAndMessaging::{
            CallWindowProcW, GWLP_USERDATA, GetParent, GetWindowLongPtrW, WM_MBUTTONUP,
        };

        if message == WM_MBUTTONUP {
            let parent = unsafe { GetParent(window).unwrap_or(HWND(std::ptr::null_mut())) };
            if !parent.is_invalid() {
                // Convert coordinates from TabControl to MainWindow
                let mut pt = POINT {
                    x: (lparam.0 & 0xFFFF) as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i32,
                };
                unsafe {
                    let _ = ClientToScreen(window, &mut pt);
                    let _ = ScreenToClient(parent, &mut pt);
                }

                let new_lparam = LPARAM(((pt.y << 16) | (pt.x & 0xFFFF)) as isize);
                unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                        parent,
                        WM_MBUTTONUP,
                        Some(wparam),
                        Some(new_lparam),
                    );
                }
            }
        }

        let old_proc = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) };
        if old_proc != 0 {
            unsafe {
                CallWindowProcW(
                    Some(std::mem::transmute::<
                        isize,
                        unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
                    >(old_proc)),
                    window,
                    message,
                    wparam,
                    lparam,
                )
            }
        } else {
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                    window, message, wparam, lparam,
                )
            }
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
