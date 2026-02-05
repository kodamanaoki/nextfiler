pub mod constants;
pub mod file_ops;
pub mod navigation;
pub mod search;
pub mod view_mode;

use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL};

pub struct KeyboardHandler;

impl KeyboardHandler {
    pub unsafe fn handle_app_key_event(
        state: &mut WindowState,
        window: HWND,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> LRESULT {
        let vkey = wparam.0 as u16;
        let ctrl_pressed = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };

        // 1. 検索処理 (A-Z)
        if let Some(res) = Self::handle_search(state, vkey, ctrl_pressed) {
            return res;
        }

        // 検索中ならコマンドキー押下で検索終了
        if state.is_searching && is_command_key(vkey) {
            state.end_search();
            state.update_ui_state();
        }

        // 2. ナビゲーション・選択 (Return, Space, Home, Tab, Esc, L, \)
        if let Some(res) = Self::handle_navigation(state, window, vkey) {
            return res;
        }

        // 3. ファイル操作 (K, N, E, I, B, X, P, U, T, D, Del, C, M, R, A)
        if let Some(res) = Self::handle_file_ops(state, window, vkey) {
            return res;
        }

        // 4. 表示モード (1, 2, 3)
        if let Some(res) = Self::handle_view_mode(state, window, vkey) {
            return res;
        }

        LRESULT(0)
    }
}

pub fn is_command_key(vkey: u16) -> bool {
    use constants::*;
    matches!(
        vkey,
        KEY_K
            | KEY_N
            | KEY_C
            | KEY_M
            | KEY_D
            | KEY_R
            | KEY_A
            | KEY_L
            | KEY_1
            | KEY_2
            | KEY_3
            | KEY_E
            | KEY_I
            | KEY_B
            | KEY_T
            | KEY_X
            | KEY_P
            | KEY_U
    )
}
