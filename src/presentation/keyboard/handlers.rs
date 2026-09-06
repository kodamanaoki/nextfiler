use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::MSG;

/// キーボード状態やフォーカス状態を提供するトレイト (テスト用)
pub trait KeyboardStateProvider {
    fn get_focus(&self) -> HWND;
    fn get_key_state(&self, vkey: i32) -> i16;
    fn is_child(&self, parent: HWND, child: HWND) -> bool;
    fn get_parent(&self, hwnd: HWND) -> HWND;
    fn get_window_long_ptr(&self, hwnd: HWND, index: i32) -> isize;
    fn send_message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT;
}

/// Windows API を使用するデフォルトの実装
pub struct DefaultKeyboardStateProvider;

impl KeyboardStateProvider for DefaultKeyboardStateProvider {
    fn get_focus(&self) -> HWND {
        unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() }
    }

    fn get_key_state(&self, vkey: i32) -> i16 {
        unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(vkey) }
    }

    fn is_child(&self, parent: HWND, child: HWND) -> bool {
        unsafe { windows::Win32::UI::WindowsAndMessaging::IsChild(parent, child).as_bool() }
    }

    fn get_parent(&self, hwnd: HWND) -> HWND {
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetParent(hwnd).unwrap_or_default() }
    }

    fn get_window_long_ptr(&self, hwnd: HWND, index: i32) -> isize {
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::WINDOW_LONG_PTR_INDEX(index),
            )
        }
    }

    fn send_message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                hwnd,
                msg,
                Some(wparam),
                Some(lparam),
            )
        }
    }
}

/// `Shift` を押下中か。
///
/// `ctrl_pressed` は [`KeyHandler::handle`] の引数で配られるが、`Shift` は素通し集合のキーの
/// 完全一致レーン（#1575）でしか要らないため、必要な側がここで引く。判定は
/// [`KeyEventFilter`](crate::presentation::key_event_filter) の `ctrl_pressed` と同じ
/// 「最上位ビットが立っていれば押下」。
pub fn shift_pressed(provider: &dyn KeyboardStateProvider) -> bool {
    provider.get_key_state(windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT.0 as i32) < 0
}

/// キーイベントを処理するための共通インターフェース
pub trait KeyHandler {
    fn handle(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool;
}

pub mod address_bar;
pub mod command_input;
pub mod filter_input;
pub mod global;
pub mod list_view;
pub mod preview;
#[cfg(test)]
pub(crate) mod test_support;
pub mod tree_view;
