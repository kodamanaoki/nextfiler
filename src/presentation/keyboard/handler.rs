//! キーボードイベントハンドラー
//!
//! アプリケーション全体のキーボードイベントを処理する

use super::constants;
use crate::presentation::components::specs::TreeViewOperation;
use crate::presentation::windows::window_state::{PaneController, SearchController, WindowState};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_SHIFT};

/// キーボードイベントハンドラー構造体
pub struct KeyboardHandler;

impl KeyboardHandler {
    /// アプリケーションキーイベントを処理する
    /// # Safety
    ///
    /// This function is unsafe because it calls Win32 API to handle key events.
    pub unsafe fn handle_app_key_event(
        state: &mut WindowState,
        window: HWND,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> LRESULT {
        let vkey = wparam.0 as u16;
        let ctrl_pressed = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        let shift_pressed = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
        // フォーカス確認
        use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
        let focus_hwnd = unsafe { GetFocus() };
        let is_tree_focus = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .map(|tv| focus_hwnd == tv.get_handle())
            .unwrap_or(false);

        if let Some(res) = Self::handle_search(state, window, vkey, ctrl_pressed, shift_pressed) {
            return res;
        } else {
            // 検索キー以外が入力された場合、検索中であればキャンセルする
            if state.ui.search_state.is_searching {
                SearchController::end_search(state, window);
                PaneController::update_ui_state(state);
            }
        }

        // Tab Operations (Ctrl+T, Ctrl+W)
        if let Some(res) = unsafe { super::tab_ops::handle(state, window, vkey, ctrl_pressed) } {
            return res;
        }

        // 検索中ならコマンドキー押下で検索終了
        if state.ui.search_state.is_searching && is_command_key(vkey) {
            SearchController::end_search(state, window);
            PaneController::update_ui_state(state);
        }

        // 2. 表示モード (1, 2, 3) - ツリーフォーカス時も有効にするためここで処理
        if let Some(res) = Self::handle_view_mode(state, window, vkey) {
            return res;
        }

        // 3. ナビゲーション・選択 (Return, Space, Home, Tab, Esc, L, \)
        if is_tree_focus {
            // ツリービューフォーカス時は一部のナビゲーション（Space, Home）をブロック
            if vkey == windows::Win32::UI::Input::KeyboardAndMouse::VK_SPACE.0
                || vkey == windows::Win32::UI::Input::KeyboardAndMouse::VK_HOME.0
            {
                return LRESULT(0);
            }
        }
        if let Some(res) = Self::handle_navigation(state, window, vkey, shift_pressed) {
            return res;
        }

        // 4. ファイル操作 (K, N, E, I, B, X, P, U, T, D, Del, C, M, R, A)
        if is_tree_focus {
            if let Some(res) = Self::handle_tree_ops(state, window, vkey) {
                return res;
            }
            // ツリービューで未処理のコマンドキー（E, B, P, U等）はリストビューに流さない
            if is_command_key(vkey) {
                // ただし、K, N, X はアクティブペイン（リストビュー）への操作として許容する計画だったが
                // ユーザーの「リストビューの選択ファイルが対象になるのを修正」という要望に基づき、
                // 明確にペインを意識しない操作以外はブロックするのが安全。
                // K, N, X はフォルダ非依存（現在のパス依存）なので通す。
                if vkey != constants::KEY_K
                    && vkey != constants::KEY_N
                    && vkey != constants::KEY_X
                    && vkey != constants::KEY_B
                {
                    return LRESULT(0);
                }
            }
        }

        if let Some(res) = Self::handle_file_ops(state, window, vkey) {
            return res;
        }

        LRESULT(0)
    }
}

/// 指定されたキーコードがコマンドキーかどうかを判定する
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
            | KEY_4
            | KEY_E
            | KEY_I
            | KEY_B
            | KEY_T
            | KEY_X
            | KEY_P
            | KEY_U
            | KEY_Q
    )
}
