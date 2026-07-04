//! フィルタモード（#642 / Omnibar #644）で Omnibar（COMBOBOX）にフォーカスがある間のキー処理。
//!
//! 文字入力は COMBOBOX の EDIT 部へ素通しさせ（`CBN_EDITCHANGE` で絞り込みを反映）、
//! `Escape`（フィルタ解除）と `Enter`（リストへフォーカス移動）だけを横取りして
//! メインウィンドウへ `WM_APP_KEY_EVENT` として転送する。これらは
//! [`KeyboardHandler`](crate::presentation::keyboard::handler::KeyboardHandler) の
//! `handle_escape_key` / `handle_return_key` が処理する。
//!
//! さらに、統一先が COMBOBOX なので `F4` / `↑` / `↓`（履歴ドロップダウンを開く/履歴を辿るキー）を
//! ここで握り潰す（消費して COMBOBOX へ渡さない）。フィルタモード中はパス履歴の表示・選択が
//! 意味を持たないため（#644）。
//!
//! 検索モード（#649 / Omnibar `Search` モード）も同じキー処理（Esc/Enter 転送＋履歴キー握り潰し）
//! を必要とするため本ハンドラを共用する。Enter/Esc の実処理はモードで分岐する
//! （`handle_return_key` / `handle_escape_key`）。

use super::{KeyHandler, KeyboardStateProvider};
use crate::presentation::windows::main_window::WM_APP_KEY_EVENT;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_F4, VK_RETURN, VK_UP};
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
        // Esc / Enter はアプリ側で処理する（解除 / リストへフォーカス）。
        if vkey == VK_ESCAPE.0 || vkey == VK_RETURN.0 {
            provider.send_message(
                self.main_hwnd,
                WM_APP_KEY_EVENT,
                message.wParam,
                message.lParam,
            );
            return true;
        }
        // F4 / ↑ / ↓ は COMBOBOX の履歴ドロップダウン起動・履歴走査キー。フィルタモードでは
        // 無意味なので消費して COMBOBOX へ渡さない（ドロップダウンを開かせない, #644）。
        if vkey == VK_F4.0 || vkey == VK_DOWN.0 || vkey == VK_UP.0 {
            return true;
        }
        // それ以外は COMBOBOX の EDIT 部へ素通し（文字入力→CBN_EDITCHANGE）。
        false
    }
}
