//! コマンドパレット（#42 / Omnibar `Command` モード）で Omnibar（COMBOBOX）にフォーカスが
//! ある間のキー処理。
//!
//! 文字入力は COMBOBOX の EDIT 部へ素通しし（`CBN_EDITCHANGE` で候補を絞り込む）、`Escape`
//! （パレット解除）と `Enter`（選択コマンド実行）だけを横取りしてメインウィンドウへ
//! `WM_APP_KEY_EVENT` として転送する。処理は
//! [`KeyboardHandler`](crate::presentation::keyboard::handler::KeyboardHandler) の
//! `handle_escape_key` / `handle_return_key` が行う。
//!
//! フィルタモードと違い `↑` / `↓` は**握り潰さず素通し**する。候補ドロップダウンを開いた状態で
//! 上下キーにより候補を選択できるようにするため（選択変更は `CBN_SELCHANGE`。EDIT の
//! テキスト入力ではないので候補の再絞り込みは起きない）。

use super::{KeyHandler, KeyboardStateProvider};
use crate::presentation::windows::main_window::app_message::send_key_event_via;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::MSG;

pub struct CommandInputKeyHandler {
    main_hwnd: HWND,
}

impl CommandInputKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }
}

impl KeyHandler for CommandInputKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        _ctrl_pressed: bool,
        _state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // Esc（解除）/ Enter（実行）はアプリ側で処理する。
        if vkey == VK_ESCAPE.0 || vkey == VK_RETURN.0 {
            send_key_event_via(provider, self.main_hwnd, message.wParam.0 as u16);
            return true;
        }
        // それ以外（文字入力・↑ / ↓ による候補選択）は COMBOBOX へ素通しする。
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::keyboard::constants::{KEY_A, KEY_COLON};
    use crate::presentation::keyboard::handlers::test_support::{
        Outcome, RecordingProvider, key_msg, outcome_of, test_hwnd,
    };
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_DOWN, VK_F4, VK_UP};

    fn press(vkey: u16, ctrl: bool) -> Outcome {
        let main_hwnd = test_hwnd(1);
        let omnibar_hwnd = test_hwnd(4);
        let state = create_test_state();
        let provider = RecordingProvider::new();
        let handler = CommandInputKeyHandler::new(main_hwnd);
        let msg = key_msg(omnibar_hwnd, vkey);
        let consumed = handler.handle(vkey, ctrl, &state, &msg, &provider);
        outcome_of(consumed, provider.take_sent())
    }

    /// コマンドパレットモードの Omnibar 上での振り分け表（#895）。
    /// フィルタモードと違い `↑` / `↓` / `F4` を握り潰さないことが要点。
    #[test]
    fn command_input_key_routing_table() {
        // (vkey, ctrl, 期待, 説明)
        let cases: &[(u16, bool, Outcome, &str)] = &[
            (
                VK_ESCAPE.0,
                false,
                Outcome::Forward(VK_ESCAPE.0),
                "Esc = パレット解除（アプリ側で処理）",
            ),
            (
                VK_RETURN.0,
                false,
                Outcome::Forward(VK_RETURN.0),
                "Enter = 選択コマンドの実行（アプリ側で処理）",
            ),
            (
                VK_UP.0,
                false,
                Outcome::PassThrough,
                "↑ は候補選択のため素通し（フィルタモードは握り潰す）",
            ),
            (
                VK_DOWN.0,
                false,
                Outcome::PassThrough,
                "↓ も同様",
            ),
            (
                VK_F4.0,
                false,
                Outcome::PassThrough,
                "F4 も握り潰さない（フィルタモードとの差）",
            ),
            (
                KEY_A,
                false,
                Outcome::PassThrough,
                "文字は EDIT 部へ素通し（候補の絞り込み）",
            ),
            (
                KEY_COLON,
                false,
                Outcome::PassThrough,
                "起動キーの : もパレット中は文字として入る",
            ),
            (
                VK_BACK.0,
                false,
                Outcome::PassThrough,
                "Backspace は EDIT の文字削除へ",
            ),
            (
                KEY_A,
                true,
                Outcome::PassThrough,
                "Ctrl 併用も素通し（本ハンドラは ctrl を見ない）",
            ),
        ];

        for (vkey, ctrl, expected, why) in cases {
            let got = press(*vkey, *ctrl);
            assert_eq!(got, *expected, "vkey={vkey:#x} ctrl={ctrl}: {why}");
        }
    }
}
