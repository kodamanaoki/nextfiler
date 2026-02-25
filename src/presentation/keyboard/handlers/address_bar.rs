use super::{KeyHandler, KeyboardStateProvider};
use crate::presentation::windows::main_window::WM_APP_KEY_EVENT;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_ESCAPE, VK_RETURN, VK_TAB};
use windows::Win32::UI::WindowsAndMessaging::MSG;

pub struct AddressBarKeyHandler {
    main_hwnd: HWND,
}

impl AddressBarKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }
}

impl KeyHandler for AddressBarKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        _state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // 特殊処理が必要なキー: Enter, Escape, Tab, Ctrl+Backspace
        let is_special = vkey == VK_RETURN.0
            || vkey == VK_ESCAPE.0
            || vkey == VK_TAB.0
            || (ctrl_pressed && vkey == VK_BACK.0);

        if is_special {
            provider.send_message(
                self.main_hwnd,
                WM_APP_KEY_EVENT,
                message.wParam,
                message.lParam,
            );
            return true;
        }

        // それ以外はエディットコントロールの標準挙動
        false
    }
}
