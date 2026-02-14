use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, ICC_TAB_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, TCHITTESTINFO,
    TCHT_ONITEM, TCIF_TEXT, TCITEMW, TCM_DELETEITEM, TCM_HITTEST, TCM_INSERTITEMW, TCM_SETCURSEL,
    TCS_OWNERDRAWFIXED, WC_TABCONTROLW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_GETFONT, WM_SETFONT,
    WS_BORDER, WS_CHILD, WS_VISIBLE,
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

            let style_val = WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | TCS_OWNERDRAWFIXED;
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
        use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
        use windows::Win32::UI::WindowsAndMessaging::{
            CallWindowProcW, GWLP_USERDATA, GetParent, GetWindowLongPtrW, WM_MBUTTONUP,
        };

        use crate::presentation::constants::id;
        use crate::presentation::windows::main_window::WM_APP_CLOSE_TAB;

        match message {
            WM_MBUTTONUP => {
                let parent = unsafe { GetParent(window).unwrap_or(HWND(std::ptr::null_mut())) };
                if !parent.is_invalid() {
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
                        SendMessageW(parent, WM_MBUTTONUP, Some(wparam), Some(new_lparam));
                    }
                }
            }
            windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONUP => {
                let parent = unsafe { GetParent(window).unwrap_or(HWND(std::ptr::null_mut())) };
                if !parent.is_invalid() {
                    let pt = POINT {
                        x: (lparam.0 & 0xFFFF) as i32,
                        y: ((lparam.0 >> 16) & 0xFFFF) as i32,
                    };

                    let mut hit_test = TCHITTESTINFO {
                        pt,
                        flags: TCHT_ONITEM,
                    };

                    let res = unsafe {
                        SendMessageW(
                            window,
                            TCM_HITTEST,
                            None,
                            Some(LPARAM(&mut hit_test as *mut _ as isize)),
                        )
                    };
                    if res.0 >= 0 {
                        let tab_idx = res.0 as usize;
                        let state_ptr = unsafe {
                            GetWindowLongPtrW(
                                parent,
                                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                            )
                                as *mut crate::presentation::windows::window_state::WindowState
                        };
                        if !state_ptr.is_null() {
                            let state = unsafe { &mut *state_ptr };
                            let ctrl_id = unsafe {
                                windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                                    window,
                                    windows::Win32::UI::WindowsAndMessaging::GWLP_ID,
                                ) as i32
                            };
                            let pane_idx = if ctrl_id == id::TAB_CONTROL_1 { 0 } else { 1 };

                            if pane_idx < state.panes.len()
                                && tab_idx < state.panes[pane_idx].tabs.len()
                            {
                                let rect = state.panes[pane_idx].tabs[tab_idx].close_btn_rect;
                                if unsafe {
                                    windows::Win32::Graphics::Gdi::PtInRect(&rect, pt).as_bool()
                                } {
                                    // Close button clicked
                                    unsafe {
                                        SendMessageW(
                                            parent,
                                            WM_APP_CLOSE_TAB,
                                            Some(WPARAM(pane_idx)),
                                            Some(LPARAM(tab_idx as isize)),
                                        );
                                    }
                                    return LRESULT(0);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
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

    pub unsafe fn draw_item(&self, draw_item_struct: &DRAWITEMSTRUCT, text: &str, is_active: bool) {
        use windows::Win32::Graphics::Gdi::*;

        let hdc = draw_item_struct.hDC;
        let rect = draw_item_struct.rcItem;

        // Colors
        let bg_color = if is_active {
            COLORREF(0xFFFFFF) // White
        } else {
            COLORREF(0xE1E1E1) // Gray
        };
        let text_color = COLORREF(0x000000); // Black

        unsafe {
            use windows::Win32::Graphics::Gdi::HGDIOBJ;
            let brush = CreateSolidBrush(bg_color);
            FillRect(hdc, &rect, brush);
            let _ = DeleteObject(brush.into());

            // Select font
            let font = SendMessageW(self.handle, WM_GETFONT, None, None);
            let old_font = if font.0 != 0 {
                let h_font = HGDIOBJ(font.0 as *mut _);
                SelectObject(hdc, h_font)
            } else {
                HGDIOBJ(std::ptr::null_mut())
            };

            SetTextColor(hdc, text_color);
            SetBkMode(hdc, TRANSPARENT);

            // Text margin
            let mut text_rect = rect;
            text_rect.left += 5;
            text_rect.right -= 20; // Room for X

            let mut text_vec: Vec<u16> = text.encode_utf16().collect();
            let _ = DrawTextW(
                hdc,
                &mut text_vec,
                &mut text_rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );

            // Restore font
            if !old_font.0.is_null() {
                SelectObject(hdc, old_font);
            }

            // Draw X Button
            let close_size = 12;
            let close_rect = RECT {
                left: rect.right - 18,
                top: rect.top + (rect.bottom - rect.top - close_size) / 2,
                right: rect.right - 18 + close_size,
                bottom: rect.top + (rect.bottom - rect.top - close_size) / 2 + close_size,
            };

            // Save rect for hit test (we update it in WindowState during rendering)
            // But we need to know WHICH tab this is. The DRAWITEMSTRUCT has itemID.

            // Draw X
            let pen = CreatePen(PS_SOLID, 1, text_color);
            let old_pen = SelectObject(hdc, pen.into());

            let margin = 3;
            let _ = MoveToEx(hdc, close_rect.left + margin, close_rect.top + margin, None);
            let _ = LineTo(hdc, close_rect.right - margin, close_rect.bottom - margin);
            let _ = MoveToEx(
                hdc,
                close_rect.left + margin,
                close_rect.bottom - margin,
                None,
            );
            let _ = LineTo(hdc, close_rect.right - margin, close_rect.top + margin);

            let _ = SelectObject(hdc, old_pen);
            let _ = DeleteObject(pen.into());
        }
    }
}
