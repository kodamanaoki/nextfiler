//! キーボードイベントハンドラー
//!
//! アプリケーション全体のキーボードイベントを処理する

use super::constants;
use crate::presentation::windows::window_state::StatusUiController;
use crate::presentation::windows::window_state::{SearchController, WindowState};
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_SHIFT};

/// キーイベント処理に必要なコンテキスト情報をまとめた構造体
pub struct KeyEventContext {
    pub vkey: u16,
    pub ctrl_pressed: bool,
    pub shift_pressed: bool,
    pub is_tree_focused: bool,
}

impl KeyEventContext {
    fn new(state: &WindowState, vkey: u16) -> Self {
        let ctrl_pressed = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        let shift_pressed = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
        use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
        let focus_hwnd = unsafe { GetFocus() };
        let is_tree_focused = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .map(|tv| focus_hwnd == tv.get_handle())
            .unwrap_or(false);
        Self {
            vkey,
            ctrl_pressed,
            shift_pressed,
            is_tree_focused,
        }
    }
}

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
        vkey: u16,
    ) -> LRESULT {
        let ctx = KeyEventContext::new(state, vkey);
        Self::dispatch(state, window, &ctx)
    }

    fn dispatch(state: &mut WindowState, window: HWND, ctx: &KeyEventContext) -> LRESULT {
        // 0. 即時フィルタ起動（'/'）。list/tree フォーカス時のみここへ届く（#642 / Omnibar #644）。
        //    検索より前に処理し、'/' を検索入力へ流さない。
        if ctx.vkey == constants::KEY_SLASH && !ctx.ctrl_pressed {
            use crate::presentation::windows::window_state::OmnibarController;
            if state.ui.search_state.is_searching {
                SearchController::end_search(state, window);
            }
            OmnibarController::activate(state, window);
            return LRESULT(0);
        }

        // 0b. コマンドパレット起動（':'）。list/tree フォーカス時のみここへ届く（#42 / Omnibar #644）。
        if ctx.vkey == constants::KEY_COLON && !ctx.ctrl_pressed {
            use crate::presentation::windows::window_state::OmnibarController;
            if state.ui.search_state.is_searching {
                SearchController::end_search(state, window);
            }
            OmnibarController::activate_command(state, window);
            return LRESULT(0);
        }

        // 1. 検索ハンドラー: マッチしなければ検索をキャンセル
        if let Some(res) =
            Self::handle_search(state, window, ctx.vkey, ctx.ctrl_pressed, ctx.shift_pressed)
        {
            return res;
        } else if state.ui.search_state.is_searching {
            SearchController::end_search(state, window);
            StatusUiController::update_ui_state(state);
        }

        // 1b. 検索モード起動（'S'）。list/tree フォーカス時のみここへ届く（#649 / Omnibar #644）。
        //     S は英字なのでインクリメンタルサーチ（Ctrl+英字/検索中の文字追加）より後に判定し、
        //     検索中の 's' 入力（照合語追加）を壊さない。'/'・':' と同様に Shift は見ない
        //     （key_mapping が修飾なしで横取りするため、Shift 限定にすると Shift+S が死にキーになる）。
        if ctx.vkey == constants::KEY_S && !ctx.ctrl_pressed {
            use crate::presentation::windows::window_state::OmnibarController;
            OmnibarController::activate_search(state, window);
            return LRESULT(0);
        }

        // 2. タブ操作 (Ctrl+Insert, Ctrl+F4, Ctrl+PageUp/Down)
        if let Some(res) =
            unsafe { super::tab_ops::handle(state, window, ctx.vkey, ctx.ctrl_pressed) }
        {
            return res;
        }

        // 検索中にコマンドキーが押されたら検索終了
        if state.ui.search_state.is_searching && is_command_key(ctx.vkey) {
            SearchController::end_search(state, window);
            StatusUiController::update_ui_state(state);
        }

        // 3. 表示モード (1, 2, 3, 4)
        if let Some(res) = Self::handle_view_mode(state, window, ctx.vkey) {
            return res;
        }

        // ツリーフォーカス時は Space/Home をブロック
        if ctx.is_tree_focused {
            use windows::Win32::UI::Input::KeyboardAndMouse::{VK_HOME, VK_SPACE};
            if ctx.vkey == VK_SPACE.0 || ctx.vkey == VK_HOME.0 {
                return LRESULT(0);
            }
        }

        // 4. ナビゲーション (Return, Space, Home, Tab, Esc, L, \)
        if let Some(res) =
            Self::handle_navigation(state, window, ctx.vkey, ctx.shift_pressed, ctx.ctrl_pressed)
        {
            return res;
        }

        // 5. ツリーフォーカス時のファイル操作ルーティング
        if ctx.is_tree_focused {
            if let Some(res) = Self::handle_tree_ops(state, window, ctx.vkey) {
                return res;
            }
            // ツリービューで未処理のコマンドキー（K, N, X, B, Q 以外）はリストビューに流さない
            if is_command_key(ctx.vkey)
                && ctx.vkey != constants::KEY_K
                && ctx.vkey != constants::KEY_N
                && ctx.vkey != constants::KEY_X
                && ctx.vkey != constants::KEY_B
                && ctx.vkey != constants::KEY_Q
            {
                return LRESULT(0);
            }
        }

        // 6. Shift + ファイル操作 (Shift+C, Shift+M)
        if ctx.shift_pressed
            && let Some(res) = Self::handle_shift_file_ops(state, window, ctx.vkey)
        {
            return res;
        }

        // 7. ファイル操作 (K, N, E, I, B, X, P, U, T, D, Del, C, M, R, A, Q)
        if let Some(res) = Self::handle_file_ops(state, window, ctx.vkey) {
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
