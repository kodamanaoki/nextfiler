use crate::presentation::components::specs::TabControlOperation;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, ICC_TAB_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, TCIF_TEXT,
    TCITEMW, TCM_DELETEITEM, TCM_GETITEMRECT, TCM_INSERTITEMW, TCM_SETCURSEL, TCM_SETPADDING,
    WC_TABCONTROLW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HMENU, SWP_NOACTIVATE, SendMessageW, SetWindowPos,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_DRAWITEM, WM_SETFONT, WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

pub struct TabControl {
    handle: HWND,
    close_buttons: Vec<HWND>,
    dpi: u32,
}

impl TabControl {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_TAB_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);

            // TCS_OWNERDRAWFIXEDを削除し、標準描画に戻す
            use windows::Win32::UI::WindowsAndMessaging::WS_CLIPCHILDREN;
            let style_val = WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | WS_CLIPCHILDREN.0;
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

            // Subclassing to catch WM_MBUTTONUP, WM_COMMAND, and forward to parent
            use windows::Win32::UI::WindowsAndMessaging::{GWLP_WNDPROC, SetWindowLongPtrW};
            let old_proc = SetWindowLongPtrW(
                handle,
                GWLP_WNDPROC,
                (Self::tab_subclass_proc as *const () as usize) as isize,
            );
            // Store old proc in USERDATA (simplest way for this pattern)
            use windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA;
            SetWindowLongPtrW(handle, GWLP_USERDATA, old_proc);

            let tc = Self {
                handle,
                close_buttons: Vec::new(),
                dpi: 96, // 暫定、後で適用される
            };

            // パディングを設定して、閉じるボタン用のスペースを確保（バグ4修正）
            // 水平方向に 20px 程度（ボタン 16px + マージン）を確保
            tc.set_padding(20, 3);

            Ok(tc)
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
            BN_CLICKED, CallWindowProcW, GWLP_USERDATA, GetParent, GetWindowLongPtrW, WM_COMMAND,
            WM_MBUTTONUP,
        };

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
            WM_COMMAND => {
                // 閉じるボタンのクリックを検出
                let notification_code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                if notification_code == BN_CLICKED {
                    let button_hwnd = HWND(lparam.0 as *mut _);
                    let parent = unsafe { GetParent(window).unwrap_or(HWND(std::ptr::null_mut())) };

                    if !parent.is_invalid() {
                        // WindowStateからTabControlを特定し、ボタンインデックスを取得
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

                            use crate::presentation::constants::id;
                            let pane_idx = if ctrl_id == id::TAB_CONTROL_1 { 0 } else { 1 };

                            if pane_idx < state.ui.pane_manager.panes.len()
                                && let Some(tc) = &state.ui.pane_manager.panes[pane_idx].tab_control
                            {
                                // ボタンハンドルからタブインデックスを検索
                                if let Some(tab_idx) =
                                    tc.get_tab_index_from_close_button(button_hwnd)
                                {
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
            WM_DRAWITEM => {
                // 閉じるボタンの描画
                let draw_item_struct = lparam.0 as *const DRAWITEMSTRUCT;
                if !draw_item_struct.is_null() {
                    let ds = unsafe { &*draw_item_struct };
                    unsafe {
                        Self::draw_close_button(ds);
                    }
                    return LRESULT(1);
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

    unsafe fn draw_close_button(ds: &DRAWITEMSTRUCT) {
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

    pub fn get_handle(&self) -> HWND {
        self.handle
    }
}

impl super::specs::TabControlOperation for TabControl {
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
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                self.handle,
                Some(windows::Win32::Foundation::HWND(std::ptr::null_mut())),
                x,
                y,
                width,
                height,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            );
            // リサイズ後にボタン位置を更新
            self.update_close_button_positions();
        }
    }

    fn insert_tab(&self, index: usize, text: &str) {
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

    fn delete_tab(&self, index: usize) {
        unsafe {
            SendMessageW(self.handle, TCM_DELETEITEM, Some(WPARAM(index)), None);
        }
    }

    fn set_item_text(&self, index: usize, text: &str) {
        unsafe {
            let mut text_vec: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let item = TCITEMW {
                mask: TCIF_TEXT,
                pszText: windows::core::PWSTR(text_vec.as_mut_ptr()),
                ..Default::default()
            };

            SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::TCM_SETITEMW,
                Some(WPARAM(index)),
                Some(LPARAM(&item as *const _ as isize)),
            );
        }
    }

    fn get_current_sel(&self) -> Option<usize> {
        unsafe {
            let idx = SendMessageW(
                self.handle,
                windows::Win32::UI::Controls::TCM_GETCURSEL,
                None,
                None,
            )
            .0;
            if idx >= 0 { Some(idx as usize) } else { None }
        }
    }

    fn set_current_sel(&self, index: usize) {
        unsafe {
            SendMessageW(self.handle, TCM_SETCURSEL, Some(WPARAM(index)), None);
            // 選択変更後にボタン位置を更新（アクティブタブの矩形が変わるため）
            self.update_close_button_positions();
        }
    }

    fn apply_font(&self, font: HFONT) {
        unsafe {
            SendMessageW(
                self.handle,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }

    fn apply_theme(&mut self, theme: &crate::presentation::theme::Theme, font: HFONT) {
        self.dpi = theme.dpi;
        unsafe {
            // 1. フォントを適用
            SendMessageW(
                self.handle,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );

            // 2. パディングを再設定 (WM_SETFONT でリセットされるため重要)
            // 標準 96dpi で 20px のパディングをスケーリングする
            let horizontal_padding = theme.scale(20);
            let vertical_padding = theme.scale(3);
            self.set_padding(horizontal_padding, vertical_padding);

            // 3. ボタン位置を更新
            self.update_close_button_positions();
        }
    }

    fn set_padding(&self, horizontal: i32, vertical: i32) {
        unsafe {
            SendMessageW(
                self.handle,
                TCM_SETPADDING,
                None,
                Some(LPARAM(((vertical << 16) | (horizontal & 0xFFFF)) as isize)),
            );
        }
    }

    /// 閉じるボタンを破棄
    fn remove_close_button(&mut self, tab_index: usize) {
        if tab_index < self.close_buttons.len() {
            let button_hwnd = self.close_buttons.remove(tab_index);
            unsafe {
                let _ = DestroyWindow(button_hwnd);
            }
        }
    }

    /// 全閉じるボタンの位置を更新
    fn update_close_button_positions(&self) {
        unsafe {
            use crate::presentation::constants::layout;

            let tab_count = SendMessageW(
                self.handle,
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
                    self.handle,
                    TCM_GETITEMRECT,
                    Some(WPARAM(i)),
                    Some(LPARAM(&mut rect as *mut _ as isize)),
                );

                if result.0 != 0 {
                    // DPI に基づいてボタンサイズとマージンを計算
                    let button_size = (layout::TAB_CLOSE_BUTTON_SIZE * self.dpi as i32) / 96;
                    let margin = (layout::TAB_CLOSE_BUTTON_MARGIN * self.dpi as i32) / 96;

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

    /// タブ追加時に閉じるボタンも追加
    fn add_close_button(&mut self, tab_index: usize) {
        self.create_close_button(tab_index);
        self.update_close_button_positions();
    }

    fn get_tab_index_from_close_button(&self, button_handle: HWND) -> Option<usize> {
        self.close_buttons.iter().position(|&h| h == button_handle)
    }

    fn hit_test(&self, pt: POINT) -> Option<usize> {
        unsafe {
            use windows::Win32::UI::Controls::{TCHITTESTINFO, TCHT_ONITEM, TCM_HITTEST};
            let mut hit_test = TCHITTESTINFO {
                pt,
                flags: TCHT_ONITEM,
            };
            let res = SendMessageW(
                self.handle,
                TCM_HITTEST,
                None,
                Some(LPARAM(&mut hit_test as *mut _ as isize)),
            );
            if res.0 >= 0 {
                Some(res.0 as usize)
            } else {
                None
            }
        }
    }
}

impl TabControl {
    fn create_close_button(&mut self, tab_index: usize) {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                BS_FLAT, BS_OWNERDRAW, CreateWindowExW, WS_CHILD, WS_VISIBLE,
            };

            let h_instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap();
            let button_handle = CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                w!(""),
                windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                    WS_CHILD.0 | WS_VISIBLE.0 | (BS_OWNERDRAW as u32) | (BS_FLAT as u32),
                ),
                0,
                0,
                16,
                16,
                Some(self.handle),
                None, // Menu handle
                Some(h_instance.into()),
                None,
            );

            if let Ok(hwnd) = button_handle {
                if tab_index < self.close_buttons.len() {
                    self.close_buttons.insert(tab_index, hwnd);
                } else {
                    self.close_buttons.push(hwnd);
                }
            }
        }
    }
}

impl Drop for TabControl {
    fn drop(&mut self) {
        unsafe {
            // 閉じるボタンを破棄
            for &button_hwnd in &self.close_buttons {
                let _ = DestroyWindow(button_hwnd);
            }
            // 自身を破棄
            if !self.handle.0.is_null() {
                let _ = DestroyWindow(self.handle);
            }
        }
    }
}
