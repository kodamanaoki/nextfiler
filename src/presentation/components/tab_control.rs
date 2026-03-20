pub mod close_button;

use crate::presentation::components::specs::TabControlOperation;
use crate::presentation::components::tab_control::close_button::TabCloseButtonManager;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, HIMAGELIST, ICC_TAB_CLASSES, ILC_COLOR32, ILC_MASK, INITCOMMONCONTROLSEX,
    ImageList_Create, ImageList_Destroy, ImageList_ReplaceIcon, InitCommonControlsEx, TCIF_IMAGE,
    TCIF_TEXT, TCITEMW, TCM_DELETEITEM, TCM_GETITEMW, TCM_INSERTITEMW, TCM_SETCURSEL,
    TCM_SETIMAGELIST, TCM_SETPADDING, WC_TABCONTROLW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyIcon, DestroyWindow, HICON, HMENU, SendMessageW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_DRAWITEM, WM_SETFONT, WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

pub struct TabControl {
    handle: HWND,
    close_button_manager: TabCloseButtonManager,
    dpi: u32,
    /// タブアイコン用の動的イメージリスト。タブ追加のたびにスロットを末尾に追加する。
    image_list: HIMAGELIST,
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

            // 動的イメージリストを作成（16x16、初期容量0、8枠ずつ拡張）
            let image_list = ImageList_Create(16, 16, ILC_COLOR32 | ILC_MASK, 0, 8);
            // タブコントロールにイメージリストを紐付け
            SendMessageW(handle, TCM_SETIMAGELIST, None, Some(LPARAM(image_list.0)));

            let tc = Self {
                handle,
                close_button_manager: TabCloseButtonManager::new(),
                dpi: 96, // 暫定、後で適用される
                image_list,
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
            BN_CLICKED, CallWindowProcW, GWLP_ID, GWLP_USERDATA, GetParent, GetWindowLongPtrW,
            WM_COMMAND, WM_MBUTTONUP,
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
                    let parent = unsafe { GetParent(window).unwrap_or(HWND(std::ptr::null_mut())) };

                    if !parent.is_invalid() {
                        // WindowState へのポインタキャストを廃止し、メッセージを送るのみに留める
                        // 1. コントロールIDからペイン情報を特定
                        let ctrl_id = unsafe { GetWindowLongPtrW(window, GWLP_ID) as i32 };

                        use crate::presentation::constants::id;
                        let pane_idx = if ctrl_id == id::TAB_CONTROL_1 { 0 } else { 1 };

                        // 現時点では、SendMessageW の引数として「ボタンハンドル」をそのまま渡し、
                        // 親側で TabControl::get_tab_index_from_close_button を呼ぶように修正する。
                        unsafe {
                            SendMessageW(
                                parent,
                                WM_APP_CLOSE_TAB,
                                Some(WPARAM(pane_idx)),
                                Some(lparam), // HWND を含む LPARAM を渡す
                            );
                        }
                        return LRESULT(0);
                    }
                }
            }
            WM_DRAWITEM => {
                // 閉じるボタンの描画
                let draw_item_struct = lparam.0 as *const DRAWITEMSTRUCT;
                if !draw_item_struct.is_null() {
                    let ds = unsafe { &*draw_item_struct };

                    // 描画は静的メソッドまたはグローバルな描画関数として呼ぶ
                    // （WindowState への参照を必要としないため）
                    TabCloseButtonManager::draw_static(ds);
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
}

// 描画用の静的メソッドを manager に追加したので、それを利用するように修正
impl TabCloseButtonManager {
    pub fn draw_static(ds: &DRAWITEMSTRUCT) {
        use windows::Win32::Graphics::Gdi::*;
        let hdc = ds.hDC;
        let rect = ds.rcItem;
        unsafe {
            SetBkMode(hdc, TRANSPARENT);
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

    fn insert_tab(&self, index: usize, text: &str, icon: Option<HICON>) {
        unsafe {
            let (mask, iimage) = match icon {
                Some(hicon) if !hicon.is_invalid() => {
                    // 動的イメージリストの末尾にアイコンを追加（-1 = 末尾アペンド）
                    let slot = ImageList_ReplaceIcon(self.image_list, -1, hicon);
                    // ImageList がコピーを保持するので元の HICON を解放
                    let _ = DestroyIcon(hicon);
                    (TCIF_TEXT | TCIF_IMAGE, slot)
                }
                _ => (TCIF_TEXT, -1),
            };

            let mut text_vec: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let item = TCITEMW {
                mask,
                pszText: windows::core::PWSTR(text_vec.as_mut_ptr()),
                iImage: iimage,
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

    fn set_tab_icon(&mut self, tab_index: usize, icon: HICON) {
        // 将来のフォルダ固有アイコン表示向け拡張ポイント。
        // タブの現在の iImage スロットを取得し、そのスロットを新しいアイコンで上書きする。
        // スロットがなければ末尾に追加してタブに紐付ける。
        unsafe {
            if icon.is_invalid() {
                return;
            }
            let mut item = TCITEMW {
                mask: TCIF_IMAGE,
                iImage: -1,
                ..Default::default()
            };
            SendMessageW(
                self.handle,
                TCM_GETITEMW,
                Some(WPARAM(tab_index)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
            let slot = if item.iImage >= 0 {
                // 既存スロットを上書き
                ImageList_ReplaceIcon(self.image_list, item.iImage, icon)
            } else {
                // 新規スロットに追加してタブに紐付け
                let new_slot = ImageList_ReplaceIcon(self.image_list, -1, icon);
                item.iImage = new_slot;
                item.mask = TCIF_IMAGE;
                SendMessageW(
                    self.handle,
                    windows::Win32::UI::Controls::TCM_SETITEMW,
                    Some(WPARAM(tab_index)),
                    Some(LPARAM(&item as *const _ as isize)),
                );
                new_slot
            };
            let _ = DestroyIcon(icon);
            // スロット更新後に再描画
            if slot >= 0 {
                let _ =
                    windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.handle), None, true);
            }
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

    fn remove_close_button(&mut self, tab_index: usize) {
        self.close_button_manager.remove_button(tab_index);
    }

    fn update_close_button_positions(&self) {
        self.close_button_manager
            .update_positions(self.handle, self.dpi);
    }

    fn add_close_button(&mut self, tab_index: usize) {
        let _ = self
            .close_button_manager
            .create_button(self.handle, tab_index);
        self.update_close_button_positions();
    }

    fn get_tab_index_from_close_button(&self, button_handle: HWND) -> Option<usize> {
        self.close_button_manager.get_tab_index(button_handle)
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

impl Drop for TabControl {
    fn drop(&mut self) {
        unsafe {
            self.close_button_manager.destroy_all();
            if self.image_list.0 != 0 {
                let _ = ImageList_Destroy(Some(self.image_list));
            }
            if !self.handle.0.is_null() {
                let _ = DestroyWindow(self.handle);
            }
        }
    }
}
