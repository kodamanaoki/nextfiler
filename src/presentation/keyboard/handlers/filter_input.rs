//! 即時フィルタ入力欄（#642）にフォーカスがある間のキー処理。
//!
//! 入力欄は単一行 EDIT なので、文字入力は EDIT に素通しさせ（`EN_CHANGE` で絞り込みを反映）、
//! `Escape`（フィルタ解除）と `Enter`（リストへフォーカス移動）だけを横取りして
//! メインウィンドウへ `WM_APP_KEY_EVENT` として転送する。これらは
//! [`KeyboardHandler`](crate::presentation::keyboard::handler::KeyboardHandler) の
//! `handle_escape_key` / `handle_return_key` が処理する。

use super::{KeyHandler, KeyboardStateProvider};
use crate::presentation::windows::main_window::WM_APP_KEY_EVENT;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::MSG;

pub struct FilterInputKeyHandler {
    main_hwnd: HWND,
}

impl FilterInputKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }
}

impl KeyHandler for FilterInputKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        _ctrl_pressed: bool,
        _state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // Esc / Enter はアプリ側で処理する（解除 / リストへフォーカス）。それ以外は EDIT へ素通し。
        if vkey == VK_ESCAPE.0 || vkey == VK_RETURN.0 {
            provider.send_message(
                self.main_hwnd,
                WM_APP_KEY_EVENT,
                message.wParam,
                message.lParam,
            );
            return true;
        }
        false
    }
}
