//! A per-rectangle tooltip (a thin wrapper over `TOOLTIPS_CLASS`).
//!
//! It is used by assigning tools to the client rectangle of the target window
//! (`TTF_SUBCLASS`). A self-drawn control has no child windows, so the tooltip also has to be
//! registered "per rectangle" rather than "per HWND".
//!
//! `TTTOOLINFOW.lpszText` keeps holding the pointer to the display string, so [`Tooltip`] owns
//! the UTF-16 buffers and gives them their lifetime. If the caller passed a temporary, it would
//! be read after it was freed.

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

/// A tooltip tied to the rectangles of `target`.
pub struct Tooltip {
    hwnd: HWND,
    target: HWND,
    /// The display string of tool i. `lpszText` keeps pointing at it, so it is never released.
    texts: Vec<Vec<u16>>,
}

impl Tooltip {
    /// Creates a tooltip with `count` tools pre-registered on `target`.
    /// The rectangle and string of each tool are given with [`set_tool`](Self::set_tool).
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

    /// Updates the rectangle and display string of tool `index`. An out-of-range `index` is
    /// ignored.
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
