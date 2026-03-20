pub mod close_button;

use crate::presentation::components::specs::TabControlOperation;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_BTNFACE, HBRUSH, HFONT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, HICON, HMENU,
    IDC_ARROW, LoadCursorW, RegisterClassExW, SWP_NOZORDER, SetWindowPos, WINDOW_EX_STYLE,
    WINDOW_STYLE, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_VISIBLE,
};
use windows::core::w;

pub struct TabControl {
    handle: HWND,
}

impl TabControl {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        unsafe {
            let h_instance = GetModuleHandleW(None)?;

            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: h_instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as *mut _),
                lpszClassName: w!("NextfilerTabBar"),
                ..Default::default()
            };
            RegisterClassExW(&wc); // 既登録エラーは無視

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("NextfilerTabBar"),
                w!(""),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_CLIPCHILDREN.0),
                0,
                0,
                100,
                30,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                Some(h_instance.into()),
                None,
            )?;

            Ok(Self { handle })
        }
    }

    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }
}

impl TabControlOperation for TabControl {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_focus(&self) {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.handle));
        }
    }

    fn invalidate(&self) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.handle), None, true);
        }
    }

    fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = SetWindowPos(
                self.handle,
                Some(HWND(std::ptr::null_mut())),
                x,
                y,
                width,
                height,
                SWP_NOZORDER,
            );
        }
    }

    fn insert_tab(&self, _index: usize, _text: &str, _icon: Option<HICON>) {}

    fn delete_tab(&self, _index: usize) {}

    fn set_item_text(&self, _index: usize, _text: &str) {}

    fn set_tab_icon(&mut self, _tab_index: usize, _icon: HICON) {}

    fn get_current_sel(&self) -> Option<usize> {
        None
    }

    fn set_current_sel(&self, _index: usize) {}

    fn apply_font(&self, _font: HFONT) {}

    fn apply_theme(&mut self, _theme: &crate::presentation::theme::Theme, _font: HFONT) {}

    fn set_padding(&self, _horizontal: i32, _vertical: i32) {}

    fn remove_close_button(&mut self, _tab_index: usize) {}

    fn update_close_button_positions(&self) {}

    fn add_close_button(&mut self, _tab_index: usize) {}

    fn get_tab_index_from_close_button(&self, _button_handle: HWND) -> Option<usize> {
        None
    }

    fn hit_test(&self, _pt: POINT) -> Option<usize> {
        None
    }
}

impl Drop for TabControl {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.0.is_null() {
                let _ = DestroyWindow(self.handle);
            }
        }
    }
}
