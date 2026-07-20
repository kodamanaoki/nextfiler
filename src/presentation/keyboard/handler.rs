//! キーボードイベントハンドラー
//!
//! アプリケーション全体のキーボードイベントを処理する

use super::binding;
use super::constants;
use crate::presentation::windows::window_state::StatusUiController;
use crate::presentation::windows::window_state::{SearchController, WindowState};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_COMMAND};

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

        // 1. 検索ハンドラー: マッチしなければ検索をキャンセル。非英字のコマンドキーで検索中の
        //    場合もここで検索終了する（旧・タブ後の is_command_key 終了処理を包含）。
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

        // 2. Enter / Backspace / Tab / Esc。Omnibar 各モード連携・終了確認・D&D 中止といった
        //    フォーカス文脈カスケードのため、固定 chord→command の束縛テーブルには載せず特殊段で扱う。
        if let Some(res) =
            Self::handle_navigation(state, window, ctx.vkey, ctx.ctrl_pressed)
        {
            return res;
        }

        // 3. chord → Command ID → WM_COMMAND（#878 束縛テーブル）。
        //    3 層（横取り判定 / 順序依存パイプライン / 用途別 match）を置き換える単一の引き当て。
        //    フォーカスで scope を決め、Command ID を引いて WM_COMMAND 経路へ合流させる。
        //    未束縛（ツリーでの E/P/U 等）は下の LRESULT(0) で消費のみ＝現状の「握り潰し」と等価。
        let scope = if ctx.is_tree_focused {
            binding::Scope::Tree
        } else {
            binding::Scope::List
        };
        let chord = binding::Chord {
            key: ctx.vkey,
            ctrl: ctx.ctrl_pressed,
            shift: ctx.shift_pressed,
        };
        if let Some(id) = binding::command_for(chord, scope) {
            unsafe {
                let _ = SendMessageW(window, WM_COMMAND, Some(WPARAM(id)), Some(LPARAM(0)));
            }
            return LRESULT(0);
        }

        LRESULT(0)
    }
}
