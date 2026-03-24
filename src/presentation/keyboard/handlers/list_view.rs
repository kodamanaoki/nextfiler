use super::{KeyHandler, KeyboardStateProvider};
use crate::presentation::windows::main_window::WM_APP_KEY_EVENT;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::MSG;

pub struct ListViewKeyHandler {
    main_hwnd: HWND,
}

impl ListViewKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }

    fn is_navigation_key(&self, vkey: u16) -> bool {
        crate::presentation::keyboard::key_mapping::is_navigation_key(vkey)
    }

    fn should_handle_as_command(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        is_alpha: bool,
        is_searching: bool,
    ) -> bool {
        crate::presentation::keyboard::key_mapping::should_handle_in_list_view(
            vkey,
            ctrl_pressed,
            is_alpha,
            is_searching,
        )
    }
}

impl KeyHandler for ListViewKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // ナビゲーションキーは通常処理を許可
        if self.is_navigation_key(vkey) {
            return false;
        }

        let is_alpha = (0x41..=0x5A).contains(&vkey);
        if self.should_handle_as_command(
            vkey,
            ctrl_pressed,
            is_alpha,
            state.ui.search_state.is_searching,
        ) {
            provider.send_message(
                self.main_hwnd,
                WM_APP_KEY_EVENT,
                message.wParam,
                message.lParam,
            );
            return true;
        }

        // A-Z キーは WM_CHAR を生成させないために消費する
        // （ListView の組み込みタイプアヘッドを抑制する）
        if is_alpha {
            return true;
        }

        false
    }
}
