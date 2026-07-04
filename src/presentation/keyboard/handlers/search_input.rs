//! 検索モード（#649 / Omnibar `Search` モード）で Omnibar（COMBOBOX）にフォーカスが
//! ある間のキー処理。
//!
//! 文字入力は COMBOBOX の EDIT 部へ素通しし、`Escape`（検索モード解除）と `Enter`（検索実行）
//! だけを横取りしてメインウィンドウへ `WM_APP_KEY_EVENT` として転送する。処理は
//! [`KeyboardHandler`](crate::presentation::keyboard::handler::KeyboardHandler) の
//! `handle_escape_key` / `handle_return_key` が行う（コマンドモードと同型）。

use super::{KeyHandler, KeyboardStateProvider};
use crate::presentation::windows::main_window::WM_APP_KEY_EVENT;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::MSG;

pub struct SearchInputKeyHandler {
    main_hwnd: HWND,
}

impl SearchInputKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }
}

impl KeyHandler for SearchInputKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        _ctrl_pressed: bool,
        _state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // Esc（解除）/ Enter（検索実行）はアプリ側で処理する。
        if vkey == VK_ESCAPE.0 || vkey == VK_RETURN.0 {
            provider.send_message(
                self.main_hwnd,
                WM_APP_KEY_EVENT,
                message.wParam,
                message.lParam,
            );
            return true;
        }
        // それ以外（文字入力）は COMBOBOX へ素通しする。
        false
    }
}
