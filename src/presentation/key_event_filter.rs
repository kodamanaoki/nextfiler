// キーイベントフィルター
// メッセージループ内でキーイベントをフィルタリングし、
// ListView のデフォルト挙動（インクリメンタルサーチ等）を抑制する

use crate::presentation::keyboard::constants::{
    KEY_1, KEY_2, KEY_3, KEY_A, KEY_B, KEY_BACKSLASH, KEY_C, KEY_D, KEY_E, KEY_F4, KEY_I,
    KEY_INSERT, KEY_K, KEY_L, KEY_M, KEY_N, KEY_P, KEY_PAGEDOWN, KEY_PAGEUP, KEY_R, KEY_T, KEY_U,
    KEY_X,
};
use crate::presentation::windows::main_window::WM_APP_KEY_EVENT;
use crate::presentation::windows::window_state::WindowState;
use std::ptr::null_mut;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_F4, VK_F5,
    VK_HOME, VK_INSERT, VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT,
    VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GWLP_USERDATA, GetDlgItem, GetParent, GetWindowLongPtrW, IsChild, MSG, SendMessageW, WM_KEYDOWN,
};

/// メッセージループ内でキーイベントをフィルタリングする構造体
pub struct KeyEventFilter {
    main_hwnd: HWND,
}

impl KeyEventFilter {
    /// 新しい KeyEventFilter を作成
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }

    /// WM_KEYDOWN メッセージを処理
    /// 戻り値: true = メッセージを消費 (continue)、false = 通常処理 (Dispatch)
    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 messages and performs raw pointer operations.
    pub unsafe fn process_keydown(&self, message: &MSG) -> bool {
        if message.message != WM_KEYDOWN {
            return false;
        }

        unsafe {
            let vkey = message.wParam.0 as u16;

            // フォーカス状態を確認
            let focus_hwnd = GetFocus();

            // メインウィンドウまたはその子ウィンドウ以外にフォーカスがある場合は
            // 他のダイアログやコントロールへの入力とみなし、フィルタリングをスキップする
            if focus_hwnd != self.main_hwnd && !IsChild(self.main_hwnd, focus_hwnd).as_bool() {
                return false;
            }

            // WindowState から状態とリストビューハンドルを取得
            let state_ptr = GetWindowLongPtrW(self.main_hwnd, GWLP_USERDATA) as *mut WindowState;
            let mut active_list_views = Vec::new();
            let mut is_searching = false;
            let mut show_tree_view = false;

            if !state_ptr.is_null() {
                let state = &*state_ptr;
                is_searching = state.search_state.is_searching;
                show_tree_view = state.layout_state.show_tree_view;

                for pane in &state.pane_manager.panes {
                    if let Some(lv) = &pane.active_tab().list_view {
                        active_list_views.push(lv.get_handle());
                    }
                }
            }

            // その他コントロールのハンドルを取得
            use crate::presentation::constants::id;
            let address_bar_hwnd =
                GetDlgItem(Some(self.main_hwnd), id::ADDRESS_BAR).unwrap_or(HWND(null_mut()));
            let tree_hwnd =
                GetDlgItem(Some(self.main_hwnd), id::TREE_VIEW).unwrap_or(HWND(null_mut()));

            // Ctrl キーの状態確認
            let ctrl_pressed = GetKeyState(VK_CONTROL.0 as i32) < 0;

            // フォーカス状態の親を確認
            let focus_parent = GetParent(focus_hwnd).unwrap_or_default();

            if vkey == 0x31 || vkey == 0x32 || vkey == 0x33 {
                let is_list_focus = active_list_views.contains(&focus_hwnd);
                if is_list_focus {
                    SendMessageW(
                        self.main_hwnd,
                        WM_APP_KEY_EVENT,
                        Some(WPARAM(vkey as usize)),
                        Some(LPARAM(0)),
                    );
                    return true;
                }
            }

            // Tab キーの処理 (既存の Tab 単体はペイン間移動などで使う可能性があるが、
            // 現状は WM_APP_KEY_EVENT に飛ばしている)
            if vkey == VK_TAB.0 {
                SendMessageW(
                    self.main_hwnd,
                    WM_APP_KEY_EVENT,
                    Some(WPARAM(vkey as usize)),
                    Some(LPARAM(0)),
                );
                return true;
            }

            // タブ操作ショートカット (Ctrl + Insert, Ctrl + F4, Ctrl + PageUp, Ctrl + PageDown)
            if ctrl_pressed
                && (vkey == VK_INSERT.0
                    || vkey == VK_F4.0
                    || vkey == VK_PRIOR.0
                    || vkey == VK_NEXT.0)
            {
                SendMessageW(
                    self.main_hwnd,
                    WM_APP_KEY_EVENT,
                    Some(WPARAM(vkey as usize)),
                    Some(LPARAM(0)),
                );
                return true;
            }

            let is_list_focus = active_list_views.contains(&message.hwnd);
            let is_ab_focus = message.hwnd == address_bar_hwnd
                || focus_hwnd == address_bar_hwnd
                || focus_parent == address_bar_hwnd;
            let is_tree_focus =
                (message.hwnd == tree_hwnd || focus_hwnd == tree_hwnd) && show_tree_view;

            // リストビューにフォーカスがある場合のキー処理
            if is_list_focus {
                // 2. 検索中なら全てのキーイベントをキャプチャ（コマンドキー以外）
                // -> 修正: 検索中でも全てのキーをハンドラに通す (handler.rs で制御する)
                /*
                if !state_ptr.is_null() {
                    let state = &*state_ptr;
                    if state.search_state.is_searching && !super::keyboard::is_command_key(vkey) {
                        return true; // Consumed, not dispatched
                    }
                }
                */

                // ナビゲーションキーとシステムキーは通常処理を許可
                if self.is_navigation_key(vkey) {
                    return false;
                }

                // その他のキーはカスタム処理
                let ctrl_pressed = GetKeyState(VK_CONTROL.0 as i32) < 0;
                let is_alpha = (0x41..=0x5A).contains(&vkey);

                if self.should_handle_as_command(vkey, ctrl_pressed, is_alpha, is_searching) {
                    SendMessageW(
                        self.main_hwnd,
                        WM_APP_KEY_EVENT,
                        Some(message.wParam),
                        Some(message.lParam),
                    );
                    // コマンドとしてハンドルした場合は元のメッセージを消費する
                    return true;
                }
            }

            // ツリービューにフォーカスがある場合のキー処理
            if is_tree_focus {
                // 矢印キーなどはデフォルト挙動（展開・選択）を優先
                if self.is_tree_navigation_key(vkey) {
                    return false;
                }

                let ctrl_pressed = GetKeyState(VK_CONTROL.0 as i32) < 0;
                let is_alpha = (0x41..=0x5A).contains(&vkey);

                if self.should_handle_as_command(vkey, ctrl_pressed, is_alpha, is_searching) {
                    SendMessageW(
                        self.main_hwnd,
                        WM_APP_KEY_EVENT,
                        Some(message.wParam),
                        Some(message.lParam),
                    );
                    // コマンドとして処理した場合は消費
                    return true;
                }
                // それ以外はデフォルト挙動（文字入力によるジャンプ等）を許可
                return false;
            }

            // 3. アドレスバーにフォーカスがある場合、Enter, Escape以外はシステムに任せる（入力を許可）
            if !state_ptr.is_null() {
                let state = &*state_ptr;
                if let Some(ab) = &state.ui_components.address_bar {
                    let ab_hwnd = ab.get_handle();
                    let is_ab_child = IsChild(ab_hwnd, focus_hwnd).as_bool();
                    if ab_hwnd == focus_hwnd || is_ab_child {
                        if vkey == VK_RETURN.0 || vkey == VK_ESCAPE.0 {
                            // Enter/Escape は後続の特殊処理（コマンド化またはデフォルト Dispatch）に任せるため、
                            // ここではリターンせずフォールスルーさせる
                        } else {
                            return false; // 文字入力等は Dispatch させる
                        }
                    }
                }
            }

            // アドレスバーで Enter キーの処理 (Original logic, now partially superseded by above)
            if vkey == VK_RETURN.0 {
                let is_ab_child = IsChild(address_bar_hwnd, focus_hwnd).as_bool();
                if is_ab_focus || is_ab_child {
                    SendMessageW(
                        self.main_hwnd,
                        WM_APP_KEY_EVENT,
                        Some(message.wParam),
                        Some(message.lParam),
                    );
                    return true;
                }
            }

            false
        }
    }

    /// ナビゲーションキーかどうかを判定
    fn is_navigation_key(&self, vkey: u16) -> bool {
        vkey == VK_UP.0
            || vkey == VK_DOWN.0
            || vkey == VK_LEFT.0
            || vkey == VK_RIGHT.0
            || vkey == VK_PRIOR.0
            || vkey == VK_NEXT.0
            || vkey == VK_SHIFT.0
            || vkey == VK_CONTROL.0
            || vkey == VK_MENU.0
            || vkey == VK_TAB.0
            || vkey == VK_F5.0
            || vkey == VK_RETURN.0
            || vkey == VK_BACK.0
    }

    /// ツリービューの基本操作キー
    fn is_tree_navigation_key(&self, vkey: u16) -> bool {
        vkey == VK_UP.0 || vkey == VK_DOWN.0 || vkey == VK_LEFT.0 || vkey == VK_RIGHT.0
    }

    /// コマンドとして処理すべきキーかどうかを判定
    fn should_handle_as_command(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        is_alpha: bool,
        is_searching: bool,
    ) -> bool {
        vkey == VK_SPACE.0
            || vkey == KEY_1
            || vkey == KEY_2
            || vkey == KEY_3
            || vkey == VK_HOME.0
            || vkey == KEY_K
            || vkey == KEY_C
            || vkey == KEY_M
            || vkey == KEY_N // Added KEY_N
            || vkey == KEY_E
            || vkey == KEY_I
            || vkey == KEY_P
            || vkey == KEY_U
            || vkey == KEY_T
            || vkey == KEY_B
            || vkey == VK_DELETE.0
            || vkey == KEY_D
            || vkey == KEY_L
            || vkey == KEY_A
            || vkey == KEY_R
            || vkey == KEY_X
            || vkey == KEY_INSERT
            || vkey == KEY_F4
            || vkey == KEY_PAGEUP
            || vkey == KEY_PAGEDOWN
            || vkey == KEY_BACKSLASH
            || vkey == VK_ESCAPE.0
            || (ctrl_pressed && is_alpha) // Ctrl+A-Z でインクリメンタルサーチ開始
            || (is_searching && is_alpha) // 検索モード中の A-Z
    }
}
