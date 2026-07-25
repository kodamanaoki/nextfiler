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
use crate::presentation::windows::main_window::app_message::send_key_event_via;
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
            send_key_event_via(provider, self.main_hwnd, message.wParam.0 as u16);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::keyboard::constants::{KEY_A, KEY_K, KEY_SLASH};
    use crate::presentation::keyboard::handlers::test_support::{
        Outcome, RecordingProvider, key_msg, outcome_of, test_hwnd,
    };
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_LEFT, VK_TAB};

    fn press(vkey: u16, ctrl: bool) -> Outcome {
        let main_hwnd = test_hwnd(1);
        let omnibar_hwnd = test_hwnd(4);
        let state = create_test_state();
        let provider = RecordingProvider::new();
        let handler = FilterInputKeyHandler::new(main_hwnd);
        let msg = key_msg(omnibar_hwnd, vkey);
        let consumed = handler.handle(vkey, ctrl, &state, &msg, &provider);
        outcome_of(consumed, provider.take_sent())
    }

    /// フィルタ / 検索 / マークモードの Omnibar 上での振り分け表（#895）。
    #[test]
    fn filter_input_key_routing_table() {
        // (vkey, ctrl, 期待, 説明)
        let cases: &[(u16, bool, Outcome, &str)] = &[
            (
                VK_ESCAPE.0,
                false,
                Outcome::Forward(VK_ESCAPE.0),
                "Esc = フィルタ解除（アプリ側で処理）",
            ),
            (
                VK_RETURN.0,
                false,
                Outcome::Forward(VK_RETURN.0),
                "Enter = 確定（アプリ側で処理）",
            ),
            (
                VK_F4.0,
                false,
                Outcome::Swallow,
                "F4 は履歴ドロップダウンを開かせないため握り潰す",
            ),
            (
                VK_DOWN.0,
                false,
                Outcome::Swallow,
                "↓ は履歴走査を防ぐため握り潰す",
            ),
            (
                VK_UP.0,
                false,
                Outcome::Swallow,
                "↑ も同様",
            ),
            (
                KEY_A,
                false,
                Outcome::PassThrough,
                "文字は EDIT 部へ素通し（CBN_EDITCHANGE で絞り込む）",
            ),
            (
                KEY_K,
                false,
                Outcome::PassThrough,
                "コマンドキーもフィルタ中はただの文字",
            ),
            (
                KEY_SLASH,
                false,
                Outcome::PassThrough,
                "起動キーの / もフィルタ中は文字として入る",
            ),
            (
                VK_BACK.0,
                false,
                Outcome::PassThrough,
                "Backspace は EDIT の文字削除へ",
            ),
            (
                VK_LEFT.0,
                false,
                Outcome::PassThrough,
                "← はキャレット移動（↑↓ と違い握り潰さない）",
            ),
            (
                VK_TAB.0,
                false,
                Outcome::PassThrough,
                "Tab は手前の GlobalKeyHandler が先に拾う",
            ),
            (
                KEY_A,
                true,
                Outcome::PassThrough,
                "Ctrl 併用も EDIT へ素通し（本ハンドラは ctrl を見ない）",
            ),
        ];

        for (vkey, ctrl, expected, why) in cases {
            let got = press(*vkey, *ctrl);
            assert_eq!(got, *expected, "vkey={vkey:#x} ctrl={ctrl}: {why}");
        }
    }
}
