//! 即時フィルタ（#642）の入力欄。
//!
//! アドレスバー行に重ねて表示する単一行 EDIT コントロール。`/` でフィルタモードへ入ると
//! 表示され、`Escape` で解除されると隠れる。Omnibar シェル（#644）の「フィルタモード」の
//! 先行実装で、入力状態はこのコントロール（とフィルタ調停層）で一元管理する（既存
//! アドレスバー COMBOBOX とは独立。#531 の入力上書きを避ける）。

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GetWindowTextLengthW, GetWindowTextW, HMENU, SendMessageW, SetWindowTextW,
    SHOW_WINDOW_CMD, SW_HIDE, SW_SHOW, SWP_NOZORDER, SetWindowPos, ShowWindow, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_SETFONT, WS_BORDER, WS_CHILD,
};
use windows::core::{PCWSTR, w};

/// 単一行 EDIT による即時フィルタ入力欄。
pub struct FilterInput {
    handle: HWND,
}

impl FilterInput {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        // ES_AUTOHSCROLL: 幅を超える入力でも水平スクロールし切り詰めない（入力切詰めの轍を回避）。
        const ES_LEFT: u32 = 0x0000;
        const ES_AUTOHSCROLL: u32 = 0x0080;
        let style_val = WS_CHILD.0 | WS_BORDER.0 | ES_LEFT | ES_AUTOHSCROLL;
        unsafe {
            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("EDIT"),
                w!(""),
                WINDOW_STYLE(style_val),
                0,
                0,
                0,
                0,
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

    /// 入力テキストを設定する。
    pub fn set_text(&self, text: &str) {
        unsafe {
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = SetWindowTextW(self.handle, PCWSTR(wide.as_ptr()));
        }
    }

    /// 現在の入力テキストを取得する。
    pub fn get_text(&self) -> String {
        unsafe {
            let len = GetWindowTextLengthW(self.handle);
            if len == 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let read = GetWindowTextW(self.handle, &mut buf);
            String::from_utf16_lossy(&buf[..read as usize])
        }
    }

    /// 親レイアウトに合わせて位置・サイズを変更する。
    pub fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = SetWindowPos(
                self.handle,
                None,
                x,
                y,
                width,
                height,
                SWP_NOZORDER,
            );
        }
    }

    /// 表示/非表示を切り替える。
    pub fn set_visible(&self, visible: bool) {
        let cmd: SHOW_WINDOW_CMD = if visible { SW_SHOW } else { SW_HIDE };
        unsafe {
            let _ = ShowWindow(self.handle, cmd);
        }
    }

    /// 表示中か。フィルタモードが有効かの判定に使う。
    pub fn is_visible(&self) -> bool {
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(self.handle).as_bool()
        }
    }

    /// 入力欄へフォーカスを移す。
    pub fn set_focus(&self) {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.handle));
        }
    }

    /// 全選択する（再アクティブ化時に既存テキストを置き換えやすくする）。
    pub fn select_all(&self) {
        unsafe {
            // EM_SETSEL(0, -1)
            const EM_SETSEL: u32 = 0x00B1;
            SendMessageW(
                self.handle,
                EM_SETSEL,
                Some(WPARAM(0)),
                Some(LPARAM(-1)),
            );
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
