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
    /// `DefWindowProcW`。横取りして消費するキーでも、ウィンドウ既定の内部状態だけは
    /// 更新させたいときに使う（`WM_SYSKEYDOWN` のメニュー活性化フラグ、#1037）。
    fn def_window_proc(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT;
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

    fn def_window_proc(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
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
#[cfg(test)]
pub(crate) mod test_support;
pub mod tree_view;
