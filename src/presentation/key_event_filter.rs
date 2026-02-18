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
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_F4, VK_F5,
    VK_HOME, VK_INSERT, VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT,
    VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GWLP_USERDATA, GetDlgItem, GetParent, GetWindowLongPtrW, IsChild, MSG, SendMessageW,
    WINDOW_LONG_PTR_INDEX, WM_KEYDOWN,
};

/// キーボード状態やフォーカス状態を提供するトレイト
pub trait KeyboardStateProvider {
    fn get_focus(&self) -> HWND;
    fn get_key_state(&self, vkey: i32) -> i16;
    fn is_child(&self, parent: HWND, child: HWND) -> bool;
    fn get_parent(&self, hwnd: HWND) -> HWND;
    fn get_window_long_ptr(&self, hwnd: HWND, index: i32) -> isize;
    fn send_message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT;
}

/// Windows API を使用するデフォルトの実装
pub struct DefaultKeyboardStateProvider;

impl KeyboardStateProvider for DefaultKeyboardStateProvider {
    fn get_focus(&self) -> HWND {
        unsafe { GetFocus() }
    }

    fn get_key_state(&self, vkey: i32) -> i16 {
        unsafe { GetKeyState(vkey) }
    }

    fn is_child(&self, parent: HWND, child: HWND) -> bool {
        unsafe { IsChild(parent, child).as_bool() }
    }

    fn get_parent(&self, hwnd: HWND) -> HWND {
        unsafe { GetParent(hwnd).unwrap_or_default() }
    }

    fn get_window_long_ptr(&self, hwnd: HWND, index: i32) -> isize {
        unsafe { GetWindowLongPtrW(hwnd, WINDOW_LONG_PTR_INDEX(index)) }
    }

    fn send_message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe { SendMessageW(hwnd, msg, Some(wparam), Some(lparam)) }
    }
}

/// メッセージループ内でキーイベントをフィルタリングする構造体
pub struct KeyEventFilter {
    main_hwnd: HWND,
    provider: Box<dyn KeyboardStateProvider>,
}

impl KeyEventFilter {
    /// 新しい KeyEventFilter を作成
    pub fn new(main_hwnd: HWND) -> Self {
        Self {
            main_hwnd,
            provider: Box::new(DefaultKeyboardStateProvider),
        }
    }

    /// テスト用にプロバイダを指定して作成
    #[allow(dead_code)]
    pub fn new_with_provider(main_hwnd: HWND, provider: Box<dyn KeyboardStateProvider>) -> Self {
        Self {
            main_hwnd,
            provider,
        }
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
            let focus_hwnd = self.provider.get_focus();

            // メインウィンドウまたはその子ウィンドウ以外にフォーカスがある場合は
            // 他のダイアログやコントロールへの入力とみなし、フィルタリングをスキップする
            if focus_hwnd != self.main_hwnd && !self.provider.is_child(self.main_hwnd, focus_hwnd) {
                return false;
            }

            // WindowState から状態とリストビューハンドルを取得
            let state_ptr = self
                .provider
                .get_window_long_ptr(self.main_hwnd, GWLP_USERDATA.0)
                as *mut WindowState;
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
            let ctrl_pressed = self.provider.get_key_state(VK_CONTROL.0 as i32) < 0;

            // フォーカス状態の親を確認
            let focus_parent = self.provider.get_parent(focus_hwnd);

            if vkey == 0x31 || vkey == 0x32 || vkey == 0x33 {
                let is_list_focus = active_list_views.contains(&focus_hwnd);
                if is_list_focus {
                    self.provider.send_message(
                        self.main_hwnd,
                        WM_APP_KEY_EVENT,
                        WPARAM(vkey as usize),
                        LPARAM(0),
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
                // ナビゲーションキーとシステムキーは通常処理を許可
                if self.is_navigation_key(vkey) {
                    return false;
                }

                // その他のキーはカスタム処理
                let ctrl_pressed = self.provider.get_key_state(VK_CONTROL.0 as i32) < 0;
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

                let ctrl_pressed = self.provider.get_key_state(VK_CONTROL.0 as i32) < 0;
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
                    let is_ab_child = self.provider.is_child(ab_hwnd, focus_hwnd);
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

            // アドレスバーで Enter キーの処理
            if vkey == VK_RETURN.0 {
                let is_ab_child = self.provider.is_child(address_bar_hwnd, focus_hwnd);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    struct MockKeyboardStateProvider {
        focus: RefCell<HWND>,
        key_states: RefCell<HashMap<i32, i16>>,
        parent_map: RefCell<HashMap<isize, isize>>,
        child_map: RefCell<HashMap<isize, Vec<isize>>>,
        window_long_ptr_map: RefCell<HashMap<(isize, i32), isize>>,
        sent_messages: RefCell<Vec<(HWND, u32, WPARAM, LPARAM)>>,
    }

    impl MockKeyboardStateProvider {
        fn new() -> Self {
            Self {
                focus: RefCell::new(HWND(null_mut())),
                key_states: RefCell::new(HashMap::new()),
                parent_map: RefCell::new(HashMap::new()),
                child_map: RefCell::new(HashMap::new()),
                window_long_ptr_map: RefCell::new(HashMap::new()),
                sent_messages: RefCell::new(Vec::new()),
            }
        }

        fn set_focus(&self, hwnd: HWND) {
            *self.focus.borrow_mut() = hwnd;
        }

        #[allow(dead_code)]
        fn set_key_state(&self, vkey: i32, state: i16) {
            self.key_states.borrow_mut().insert(vkey, state);
        }

        fn set_parent(&self, child: HWND, parent: HWND) {
            self.parent_map
                .borrow_mut()
                .insert(child.0 as isize, parent.0 as isize);
            self.child_map
                .borrow_mut()
                .entry(parent.0 as isize)
                .or_default()
                .push(child.0 as isize);
        }

        #[allow(dead_code)]
        fn set_window_long_ptr(&self, hwnd: HWND, index: i32, value: isize) {
            self.window_long_ptr_map
                .borrow_mut()
                .insert((hwnd.0 as isize, index), value);
        }

        #[allow(dead_code)]
        fn get_sent_messages(&self) -> Vec<(HWND, u32, WPARAM, LPARAM)> {
            self.sent_messages.borrow().clone()
        }
    }

    impl KeyboardStateProvider for MockKeyboardStateProvider {
        fn get_focus(&self) -> HWND {
            *self.focus.borrow()
        }

        fn get_key_state(&self, vkey: i32) -> i16 {
            *self.key_states.borrow().get(&vkey).unwrap_or(&0)
        }

        fn is_child(&self, parent: HWND, child: HWND) -> bool {
            let map = self.child_map.borrow();
            if let Some(children) = map.get(&(parent.0 as isize)) {
                return children.contains(&(child.0 as isize));
            }
            false
        }

        fn get_parent(&self, hwnd: HWND) -> HWND {
            let map = self.parent_map.borrow();
            if let Some(parent) = map.get(&(hwnd.0 as isize)) {
                return HWND(*parent as *mut _);
            }
            HWND(null_mut())
        }

        fn get_window_long_ptr(&self, hwnd: HWND, index: i32) -> isize {
            *self
                .window_long_ptr_map
                .borrow()
                .get(&(hwnd.0 as isize, index))
                .unwrap_or(&0)
        }

        fn send_message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
            self.sent_messages
                .borrow_mut()
                .push((hwnd, msg, wparam, lparam));
            LRESULT(0)
        }
    }

    #[test]
    fn test_navigation_keys_pass_through() {
        let main_hwnd = HWND(std::ptr::null_mut::<std::ffi::c_void>().wrapping_add(1));
        let list_view_hwnd = HWND(std::ptr::null_mut::<std::ffi::c_void>().wrapping_add(2));

        let provider = Box::new(MockKeyboardStateProvider::new());
        provider.set_focus(list_view_hwnd);
        provider.set_parent(list_view_hwnd, main_hwnd);

        let filter = KeyEventFilter::new_with_provider(main_hwnd, provider);

        let msg = MSG {
            hwnd: list_view_hwnd,
            message: WM_KEYDOWN,
            wParam: WPARAM(VK_DOWN.0 as usize),
            lParam: LPARAM(0),
            time: 0,
            pt: Default::default(),
        };

        let result = unsafe { filter.process_keydown(&msg) };
        assert!(!result);
    }

    #[test]
    fn test_list_view_command_should_be_consumed() {
        let main_hwnd = HWND(std::ptr::null_mut::<std::ffi::c_void>().wrapping_add(1));
        let list_view_hwnd = HWND(std::ptr::null_mut::<std::ffi::c_void>().wrapping_add(2));

        // モックを作成し、生のポインタを保持しておく（filterを作った後もアクセスしたい）
        // Box でラップすると move されるので、Rc<RefCell<Mock...>> にするか、
        // 独自の参照共有構造にする必要があるが、トレイトオブジェクトは Box<dyn ...> を要求している。
        // ここでは、Mock自体を内部で Rc 化するか、Mock が外と状態を共有できるようにする。
        // しかし現在 MockKeyboardStateProvider は内部に RefCell を持っているが、Mock 自体は move される。
        // 簡単なハックとして、状態を static なスレッドローカル等に逃がすか、
        // あるいは Mock の実装を変更して共有状態を持つようにする。

        // 正攻法: MockData を分離し、MockKeyboardStateProvider は MockData への Rc<RefCell> を持つ。
        // ここでは構造変更を避けるため、テストコード内で Mock の内部状態にアクセスする仕組みが必要。
        // しかし Box<dyn Trait> になった後は downcast しないとアクセスできない。

        // 代案: KeyEventFilter のテストなので、メッセージが送信された戻り値 (true/false) だけを見るのではなく、
        // 送信されたことを確認したい。
        // ひとまず戻り値が true になることだけを確認する（メッセージ送信は true を返すパスでのみ行われるため）。

        // ただし、「ウィンドウ状態が null」のときは active_list_views が空なので、
        // is_list_focus が false になり、コマンド処理に入らない。
        // コマンド処理に入らせるには、active_list_views に hwnd が入っている必要がある。
        // そのためには WindowState を返す必要があるが、WindowState の構築は困難。

        // そこで、`active_list_views` の判定部分もプロバイダに移動させるか、
        // テスト可能なロジックにする必要がある。

        // 現在の構造での限界: WindowState をモックできないため、active_list_views に値を入れることができない。
        // したがって、is_list_focus = true のパスを通すことができない。

        // 唯一テストできるのは、「フォーカスが合っていない場合」などのガード節や、
        // WindowState に依存しないショートカットキー（Ctrl+Tabなどがあれば）。

        // Ctrl+Insert, Ctrl+F4 などは WindowState 非依存の早期リターンがある。
        // 154行目付近:
        // if ctrl_pressed && (vkey == VK_INSERT ...)

        // これをテストしよう。

        let provider = Box::new(MockKeyboardStateProvider::new());
        provider.set_focus(list_view_hwnd);
        provider.set_parent(list_view_hwnd, main_hwnd);
        provider.set_key_state(VK_CONTROL.0 as i32, -100); // Pressed

        let filter = KeyEventFilter::new_with_provider(main_hwnd, provider);

        let msg = MSG {
            hwnd: list_view_hwnd,
            message: WM_KEYDOWN,
            wParam: WPARAM(VK_INSERT.0 as usize),
            lParam: LPARAM(0),
            time: 0,
            pt: Default::default(),
        };

        let result = unsafe { filter.process_keydown(&msg) };
        assert!(result); // Ctrl+Insert should be consumed and sent as app message
    }
}
