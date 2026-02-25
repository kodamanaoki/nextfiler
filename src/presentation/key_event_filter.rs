// キーイベントフィルター
// メッセージループ内でキーイベントをフィルタリングし、
// ListView のデフォルト挙動（インクリメンタルサーチ等）を抑制する

use crate::presentation::components::specs::AddressBarOperation;
use crate::presentation::keyboard::handlers::{
    DefaultKeyboardStateProvider, KeyHandler, KeyboardStateProvider,
    address_bar::AddressBarKeyHandler, global::GlobalKeyHandler, list_view::ListViewKeyHandler,
    tree_view::TreeViewKeyHandler,
};
use crate::presentation::windows::window_state::WindowState;
use std::ptr::null_mut;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL;
use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetDlgItem, MSG, WM_KEYDOWN};

/// メッセージループ内でキーイベントをフィルタリングする構造体
pub struct KeyEventFilter {
    main_hwnd: HWND,
    provider: Box<dyn KeyboardStateProvider>,
    global_handler: GlobalKeyHandler,
    list_view_handler: ListViewKeyHandler,
    tree_view_handler: TreeViewKeyHandler,
    address_bar_handler: AddressBarKeyHandler,
}

impl KeyEventFilter {
    /// 新しい KeyEventFilter を作成
    pub fn new(main_hwnd: HWND) -> Self {
        Self {
            main_hwnd,
            provider: Box::new(DefaultKeyboardStateProvider),
            global_handler: GlobalKeyHandler::new(main_hwnd),
            list_view_handler: ListViewKeyHandler::new(main_hwnd),
            tree_view_handler: TreeViewKeyHandler::new(main_hwnd),
            address_bar_handler: AddressBarKeyHandler::new(main_hwnd),
        }
    }

    /// テスト用にプロバイダを指定して作成
    #[allow(dead_code)]
    pub fn new_with_provider(main_hwnd: HWND, provider: Box<dyn KeyboardStateProvider>) -> Self {
        Self {
            main_hwnd,
            provider,
            global_handler: GlobalKeyHandler::new(main_hwnd),
            list_view_handler: ListViewKeyHandler::new(main_hwnd),
            tree_view_handler: TreeViewKeyHandler::new(main_hwnd),
            address_bar_handler: AddressBarKeyHandler::new(main_hwnd),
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

        let vkey = message.wParam.0 as u16;

        // フォーカス状態を確認
        let focus_hwnd = self.provider.get_focus();

        // メインウィンドウまたはその子ウィンドウ以外にフォーカスがある場合は
        // 他のダイアログやコントロールへの入力とみなし、フィルタリングをスキップする
        if focus_hwnd != self.main_hwnd && !self.provider.is_child(self.main_hwnd, focus_hwnd) {
            return false;
        }

        // WindowState から状態を取得
        let state_ptr = self
            .provider
            .get_window_long_ptr(self.main_hwnd, GWLP_USERDATA.0)
            as *mut WindowState;

        if state_ptr.is_null() {
            return false;
        }
        let state = unsafe { &*state_ptr };

        // Ctrl キーの状態確認
        let ctrl_pressed = self.provider.get_key_state(VK_CONTROL.0 as i32) < 0;

        // 1. 基本的なグローバルショートカットの処理
        if self
            .global_handler
            .handle(vkey, ctrl_pressed, state, message, self.provider.as_ref())
        {
            return true;
        }

        // 2. コントロールごとの個別処理
        use crate::presentation::constants::id;
        let address_bar_hwnd = unsafe {
            GetDlgItem(Some(self.main_hwnd), id::ADDRESS_BAR).unwrap_or(HWND(null_mut()))
        };
        let tree_hwnd =
            unsafe { GetDlgItem(Some(self.main_hwnd), id::TREE_VIEW).unwrap_or(HWND(null_mut())) };
        let focus_parent = self.provider.get_parent(focus_hwnd);

        // リストビュー判定
        let mut active_list_views = Vec::new();
        for pane in &state.pane_manager.panes {
            if let Some(lv) = &pane.active_tab().list_view {
                active_list_views.push(lv.get_handle());
            }
        }

        if active_list_views.contains(&message.hwnd) {
            return self.list_view_handler.handle(
                vkey,
                ctrl_pressed,
                state,
                message,
                self.provider.as_ref(),
            );
        }

        // ツリービュー判定
        if (message.hwnd == tree_hwnd || focus_hwnd == tree_hwnd)
            && state.layout_state.show_tree_view
        {
            return self.tree_view_handler.handle(
                vkey,
                ctrl_pressed,
                state,
                message,
                self.provider.as_ref(),
            );
        }

        // アドレスバー判定
        if let Some(ab) = &state.ui_components.address_bar {
            let ab_hwnd = ab.get_handle();
            if focus_hwnd == ab_hwnd
                || message.hwnd == ab_hwnd
                || focus_hwnd == address_bar_hwnd
                || focus_parent == address_bar_hwnd
                || self.provider.is_child(ab_hwnd, focus_hwnd)
                || self.provider.is_child(address_bar_hwnd, focus_hwnd)
            {
                return self.address_bar_handler.handle(
                    vkey,
                    ctrl_pressed,
                    state,
                    message,
                    self.provider.as_ref(),
                );
            }
        }

        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::keyboard::handlers::KeyboardStateProvider;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_DOWN;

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
}
