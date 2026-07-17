//! 矩形単位のツールチップ（`TOOLTIPS_CLASS` の薄いラッパー）。
//!
//! 対象ウィンドウのクライアント矩形へツールを割り当てる形（`TTF_SUBCLASS`）で使う。
//! 自前描画のコントロールは子ウィンドウを持たないため、ツールチップも「HWND ごと」ではなく
//! 「矩形ごと」に登録する必要がある。
//!
//! 表示文字列は `TTTOOLINFOW.lpszText` がポインタを保持し続けるため、[`Tooltip`] 側で
//! UTF-16 バッファに寿命を持たせる。呼び出し側の一時変数を渡すと解放後に読まれる。

use std::mem;

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::Controls::{
    TOOLTIPS_CLASSW, TTF_SUBCLASS, TTM_ADDTOOLW, TTM_SETTOOLINFOW, TTS_ALWAYSTIP, TTS_NOPREFIX,
    TTTOOLINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DestroyWindow, SendMessageW, WINDOW_STYLE, WS_EX_TOPMOST,
    WS_POPUP,
};

/// `target` の矩形群に紐づくツールチップ。
pub struct Tooltip {
    hwnd: HWND,
    target: HWND,
    /// ツール i の表示文字列。`lpszText` が指し続けるため手放さない。
    texts: Vec<Vec<u16>>,
}

impl Tooltip {
    /// `count` 個のツールを `target` へ事前登録したツールチップを作る。
    /// 各ツールの矩形と文字列は [`set_tool`](Self::set_tool) で与える。
    pub fn new(parent: HWND, target: HWND, count: usize) -> Option<Self> {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST,
                TOOLTIPS_CLASSW,
                None,
                WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                Some(parent),
                None,
                None,
                None,
            )
            .ok()?
        };

        let texts = vec![vec![0u16]; count];
        for (i, text) in texts.iter().enumerate() {
            let ti = TTTOOLINFOW {
                cbSize: mem::size_of::<TTTOOLINFOW>() as u32,
                uFlags: TTF_SUBCLASS,
                hwnd: target,
                uId: i,
                lpszText: windows::core::PWSTR(text.as_ptr() as *mut u16),
                ..Default::default()
            };
            unsafe {
                SendMessageW(
                    hwnd,
                    TTM_ADDTOOLW,
                    Some(WPARAM(0)),
                    Some(LPARAM(&ti as *const _ as isize)),
                );
            }
        }

        Some(Self {
            hwnd,
            target,
            texts,
        })
    }

    /// ツール `index` の矩形と表示文字列を更新する。範囲外の `index` は無視する。
    pub fn set_tool(&mut self, index: usize, rect: RECT, text: &str) {
        let Some(slot) = self.texts.get_mut(index) else {
            return;
        };
        *slot = text.encode_utf16().chain(std::iter::once(0u16)).collect();

        let ti = TTTOOLINFOW {
            cbSize: mem::size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_SUBCLASS,
            hwnd: self.target,
            uId: index,
            rect,
            lpszText: windows::core::PWSTR(slot.as_ptr() as *mut u16),
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                self.hwnd,
                TTM_SETTOOLINFOW,
                Some(WPARAM(0)),
                Some(LPARAM(&ti as *const _ as isize)),
            );
        }
    }
}

impl Drop for Tooltip {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}
