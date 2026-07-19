use super::{KeyHandler, KeyboardStateProvider};
use crate::presentation::components::menu::{IDM_CLOUD_MANAGE, IDM_VIEW_PREVIEW};
use crate::presentation::keyboard::constants::KEY_Q;
use crate::presentation::windows::main_window::app_message::send_key_event_via;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_F4, VK_F11, VK_INSERT, VK_NEXT, VK_PRIOR, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{MSG, WM_COMMAND};

pub struct GlobalKeyHandler {
    main_hwnd: HWND,
}

impl GlobalKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }
}

impl KeyHandler for GlobalKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // Shift+Q → クラウドストレージ接続先の管理ダイアログ
        let shift_pressed = provider.get_key_state(0x10) < 0;
        if vkey == KEY_Q && shift_pressed && !ctrl_pressed {
            provider.send_message(
                self.main_hwnd,
                WM_COMMAND,
                WPARAM(IDM_CLOUD_MANAGE),
                LPARAM(0),
            );
            return true;
        }

        // F11 → プレビュー/詳細情報ペインの表示切替（#796・Dolphin の情報パネル相当）
        if vkey == VK_F11.0 {
            provider.send_message(
                self.main_hwnd,
                WM_COMMAND,
                WPARAM(IDM_VIEW_PREVIEW),
                LPARAM(0),
            );
            return true;
        }

        // Tab キーの処理
        if vkey == VK_TAB.0 {
            send_key_event_via(provider, self.main_hwnd, vkey);
            return true;
        }

        // 1, 2, 3, 4 キーによるビュー操作 (リストビューフォーカス時のみ)
        if vkey == 0x31 || vkey == 0x32 || vkey == 0x33 || vkey == 0x34 {
            let mut active_list_views = Vec::new();
            for pane in &state.ui.pane_manager.panes {
                if let Some(lv) = &pane.active_tab().list_view {
                    active_list_views.push(lv.get_handle());
                }
            }
            if active_list_views.contains(&message.hwnd) {
                send_key_event_via(provider, self.main_hwnd, vkey);
                return true;
            }
        }

        // タブ操作ショートカット (Ctrl + Insert, Ctrl + F4, Ctrl + PageUp, Ctrl + PageDown)
        if ctrl_pressed
            && (vkey == VK_INSERT.0 || vkey == VK_F4.0 || vkey == VK_PRIOR.0 || vkey == VK_NEXT.0)
        {
            send_key_event_via(provider, self.main_hwnd, vkey);
            return true;
        }

        false
    }
}
