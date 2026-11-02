use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::MSG;

/// Trait that provides the keyboard state and the focus state (for tests)
pub trait KeyboardStateProvider {
    fn get_focus(&self) -> HWND;
    fn get_key_state(&self, vkey: i32) -> i16;
    fn is_child(&self, parent: HWND, child: HWND) -> bool;
    fn get_parent(&self, hwnd: HWND) -> HWND;
    fn get_window_long_ptr(&self, hwnd: HWND, index: i32) -> isize;
    fn send_message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT;
}

/// Default implementation that uses the Windows API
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

/// Whether `Shift` is held down.
///
/// `ctrl_pressed` is handed out as an argument of [`KeyHandler::handle`], but `Shift` is needed
/// only in the exact-match lane (#1575) of the keys in the pass-through set, so the side that
/// needs it looks it up here. The check is the same as `ctrl_pressed` of
/// [`KeyEventFilter`](crate::presentation::key_event_filter): "pressed if the most significant
/// bit is set".
pub fn shift_pressed(provider: &dyn KeyboardStateProvider) -> bool {
    provider.get_key_state(windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT.0 as i32) < 0
}

/// Common interface for handling key events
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
