use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, TCM_GETITEMRECT};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_FLAT, BS_OWNERDRAW, CreateWindowExW, DestroyWindow, SWP_NOACTIVATE, SendMessageW,
    SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

pub struct TabCloseButtonManager {
    close_buttons: Vec<HWND>,
}

impl TabCloseButtonManager {
    pub fn new() -> Self {
        Self {
            close_buttons: Vec::new(),
        }
    }

    pub fn create_button(
        &mut self,
        parent_hwnd: HWND,
        tab_index: usize,
    ) -> Result<(), windows::core::Error> {
        unsafe {
            let h_instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap();
            let button_handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                w!(""),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | (BS_OWNERDRAW as u32) | (BS_FLAT as u32)),
                0,
                0,
                16,
                16,
                Some(parent_hwnd),
                None, // Menu handle
                Some(h_instance.into()),
                None,
            )?;

            if tab_index < self.close_buttons.len() {
                self.close_buttons.insert(tab_index, button_handle);
            } else {
                self.close_buttons.push(button_handle);
            }
            Ok(())
        }
    }

    pub fn remove_button(&mut self, tab_index: usize) {
        if tab_index < self.close_buttons.len() {
            let button_hwnd = self.close_buttons.remove(tab_index);
            unsafe {
                let _ = DestroyWindow(button_hwnd);
            }
        }
    }

    pub fn update_positions(&self, parent_hwnd: HWND, dpi: u32) {
        unsafe {
            use crate::presentation::constants::layout;

            let tab_count = SendMessageW(
                parent_hwnd,
                windows::Win32::UI::Controls::TCM_GETITEMCOUNT,
                None,
                None,
            )
            .0 as usize;

            for (i, &button_hwnd) in self.close_buttons.iter().enumerate() {
                if i >= tab_count {
                    break;
                }

                let mut rect = RECT::default();
                let result = SendMessageW(
                    parent_hwnd,
                    TCM_GETITEMRECT,
                    Some(WPARAM(i)),
                    Some(LPARAM(&mut rect as *mut _ as isize)),
                );

                if result.0 != 0 {
                    // DPI に基づいてボタンサイズとマージンを計算
                    let button_size = (layout::TAB_CLOSE_BUTTON_SIZE * dpi as i32) / 96;
                    let margin = (layout::TAB_CLOSE_BUTTON_MARGIN * dpi as i32) / 96;

                    // ボタン位置を計算（タブの右端から少し内側）
                    let button_x = rect.right - button_size - margin;
                    let button_y = rect.top + (rect.bottom - rect.top - button_size) / 2;

                    // 閉じるボタンを最前面に配置し、表示を強制
                    let _ = SetWindowPos(
                        button_hwnd,
                        Some(windows::Win32::UI::WindowsAndMessaging::HWND_TOP),
                        button_x,
                        button_y,
                        button_size,
                        button_size,
                        SWP_NOACTIVATE | windows::Win32::UI::WindowsAndMessaging::SWP_SHOWWINDOW,
                    );
                }
            }
        }
    }

    pub fn draw(&self, ds: &DRAWITEMSTRUCT) {
        use windows::Win32::Graphics::Gdi::*;

        let hdc = ds.hDC;
        let rect = ds.rcItem;

        unsafe {
            // 背景を透明に
            SetBkMode(hdc, TRANSPARENT);

            // ×印を描画（線2本）
            let pen = CreatePen(PS_SOLID, 2, windows::Win32::Foundation::COLORREF(0x000000));
            let old_pen = SelectObject(hdc, pen.into());

            let margin = 4;
            let _ = MoveToEx(hdc, rect.left + margin, rect.top + margin, None);
            let _ = LineTo(hdc, rect.right - margin, rect.bottom - margin);
            let _ = MoveToEx(hdc, rect.left + margin, rect.bottom - margin, None);
            let _ = LineTo(hdc, rect.right - margin, rect.top + margin);

            let _ = SelectObject(hdc, old_pen);
            let _ = DeleteObject(pen.into());
        }
    }

    pub fn get_tab_index(&self, button_handle: HWND) -> Option<usize> {
        self.close_buttons.iter().position(|&h| h == button_handle)
    }

    pub fn destroy_all(&mut self) {
        unsafe {
            for &button_hwnd in &self.close_buttons {
                let _ = DestroyWindow(button_hwnd);
            }
            self.close_buttons.clear();
        }
    }
}

impl Default for TabCloseButtonManager {
    fn default() -> Self {
        Self::new()
    }
}
