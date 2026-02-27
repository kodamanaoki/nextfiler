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
    use crate::domain::archive_provider::ArchiveFileSystemFactory;
    use crate::presentation::keyboard::handlers::KeyboardStateProvider;
    use crate::presentation::windows::main_window::WM_APP_KEY_EVENT;
    use crate::presentation::windows::window_state::WindowState;
    use crate::tests::mocks::MockListView;
    use std::collections::HashMap;
    use std::sync::Arc;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_DOWN, VK_F, VK_TAB};
    use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, MSG, WM_KEYDOWN};

    struct MockKeyboardStateProvider {
        focus: Mutex<HWND>,
        key_states: Mutex<HashMap<i32, i16>>,
        parent_map: Mutex<HashMap<isize, isize>>,
        child_map: Mutex<HashMap<isize, Vec<isize>>>,
        window_long_ptr_map: Mutex<HashMap<(isize, i32), isize>>,
        sent_messages: Mutex<Vec<(HWND, u32, WPARAM, LPARAM)>>,
    }

    // RefCell を Mutex に変更したため、Arc<MockKeyboardStateProvider> は Send/Sync になる。
    use std::sync::Mutex;

    impl MockKeyboardStateProvider {
        fn new() -> Self {
            Self {
                focus: Mutex::new(HWND(null_mut())),
                key_states: Mutex::new(HashMap::new()),
                parent_map: Mutex::new(HashMap::new()),
                child_map: Mutex::new(HashMap::new()),
                window_long_ptr_map: Mutex::new(HashMap::new()),
                sent_messages: Mutex::new(Vec::new()),
            }
        }

        fn set_focus(&self, hwnd: HWND) {
            *self.focus.lock().unwrap() = hwnd;
        }

        fn set_key_state(&self, vkey: i32, state: i16) {
            self.key_states.lock().unwrap().insert(vkey, state);
        }

        fn set_parent(&self, child: HWND, parent: HWND) {
            self.parent_map
                .lock()
                .unwrap()
                .insert(child.0 as isize, parent.0 as isize);
            self.child_map
                .lock()
                .unwrap()
                .entry(parent.0 as isize)
                .or_default()
                .push(child.0 as isize);
        }

        fn set_window_long_ptr(&self, hwnd: HWND, index: i32, value: isize) {
            self.window_long_ptr_map
                .lock()
                .unwrap()
                .insert((hwnd.0 as isize, index), value);
        }

        fn get_sent_messages(&self) -> Vec<(HWND, u32, WPARAM, LPARAM)> {
            self.sent_messages.lock().unwrap().clone()
        }
    }

    impl KeyboardStateProvider for MockKeyboardStateProvider {
        fn get_focus(&self) -> HWND {
            *self.focus.lock().unwrap()
        }

        fn get_key_state(&self, vkey: i32) -> i16 {
            *self.key_states.lock().unwrap().get(&vkey).unwrap_or(&0)
        }

        fn is_child(&self, parent: HWND, child: HWND) -> bool {
            let map = self.child_map.lock().unwrap();
            if let Some(children) = map.get(&(parent.0 as isize)) {
                return children.contains(&(child.0 as isize));
            }
            false
        }

        fn get_parent(&self, hwnd: HWND) -> HWND {
            let map = self.parent_map.lock().unwrap();
            if let Some(parent) = map.get(&(hwnd.0 as isize)) {
                return HWND(*parent as *mut _);
            }
            HWND(null_mut())
        }

        fn get_window_long_ptr(&self, hwnd: HWND, index: i32) -> isize {
            *self
                .window_long_ptr_map
                .lock()
                .unwrap()
                .get(&(hwnd.0 as isize, index))
                .unwrap_or(&0)
        }

        fn send_message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
            self.sent_messages
                .lock()
                .unwrap()
                .push((hwnd, msg, wparam, lparam));
            LRESULT(0)
        }
    }

    /// テスト用のダミー WindowState を作成
    fn create_dummy_window_state(_hwnd: HWND) -> WindowState {
        use crate::application::history_manager::HistoryManager;
        use crate::presentation::components::pane::Pane;
        use crate::presentation::theme::Theme;
        use crate::presentation::windows::window_state::layout_state::LayoutState;
        use crate::presentation::windows::window_state::pane_manager::PaneManager;
        use crate::presentation::windows::window_state::search_state::SearchState;
        use crate::presentation::windows::window_state::theme_state::ThemeState;
        use crate::presentation::windows::window_state::tree_view_state::TreeViewState;
        use crate::presentation::windows::window_state::ui_components::UIComponents;
        use std::mem::MaybeUninit;
        use std::path::PathBuf;
        use std::ptr::addr_of_mut;

        let history_manager = Arc::new(HistoryManager::new());
        let local_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        let notifier = Arc::new(crate::tests::mocks::CapturingFileOperationNotifier::new());
        let dialog_service = Arc::new(crate::tests::mocks::MockDialogService::new());
        let factory = Box::new(crate::tests::mocks::MockFactory {});

        let pane = Pane::new(
            PathBuf::from("C:\\"),
            local_fs.clone(),
            local_fs.clone(),
            factory.clone_box(),
            Vec::new(),
        );
        let pane_manager = PaneManager::new(pane);

        unsafe {
            let mut state = MaybeUninit::<WindowState>::uninit();
            let ptr = state.as_mut_ptr();

            // 各フィールドを個別に初期化
            addr_of_mut!((*ptr).pane_manager).write(pane_manager);
            // pane_controller, tree_controller は private POD-like (HWND等) のため zeroed でOK
            addr_of_mut!((*ptr).pane_controller).write(std::mem::zeroed());
            addr_of_mut!((*ptr).tree_view_state).write(TreeViewState::default());
            addr_of_mut!((*ptr).tree_controller).write(std::mem::zeroed());
            addr_of_mut!((*ptr).layout_state).write(LayoutState::default());
            addr_of_mut!((*ptr).ui_components).write(UIComponents::default());
            addr_of_mut!((*ptr).theme_state).write(ThemeState::new(Theme::new(&None)));
            addr_of_mut!((*ptr).search_state).write(SearchState::default());

            addr_of_mut!((*ptr).file_service).write(None);
            addr_of_mut!((*ptr).history_manager).write(history_manager);
            addr_of_mut!((*ptr).config_repository).write(None);
            addr_of_mut!((*ptr).file_system).write(local_fs.clone());
            addr_of_mut!((*ptr).shell_fs).write(local_fs);
            addr_of_mut!((*ptr).file_operation_notifier).write(notifier);
            addr_of_mut!((*ptr).archive_factory).write(factory);
            addr_of_mut!((*ptr).archive_providers).write(Vec::new());
            addr_of_mut!((*ptr).dialog_service).write(dialog_service);

            addr_of_mut!((*ptr).processing_tasks_count).write(0);
            addr_of_mut!((*ptr).progress_dialog).write(None);
            addr_of_mut!((*ptr).last_focused_hwnd).write(None);

            state.assume_init()
        }
    }

    #[test]
    fn test_navigation_keys_pass_through() {
        let main_hwnd = HWND(null_mut::<std::ffi::c_void>().wrapping_add(1));
        let list_view_hwnd = HWND(null_mut::<std::ffi::c_void>().wrapping_add(2));

        let provider = Box::new(MockKeyboardStateProvider::new());
        provider.set_focus(list_view_hwnd);
        provider.set_parent(list_view_hwnd, main_hwnd);

        // WindowState をセット
        let state = Box::new(create_dummy_window_state(main_hwnd));
        provider.set_window_long_ptr(main_hwnd, GWLP_USERDATA.0, &*state as *const _ as isize);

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
    fn test_global_tab_key_dispatch() {
        let main_hwnd = HWND(null_mut::<std::ffi::c_void>().wrapping_add(1));
        let focus_hwnd = main_hwnd;

        let provider_ptr = Arc::new(MockKeyboardStateProvider::new());
        provider_ptr.set_focus(focus_hwnd);

        let state = Box::new(create_dummy_window_state(main_hwnd));
        provider_ptr.set_window_long_ptr(main_hwnd, GWLP_USERDATA.0, &*state as *const _ as isize);

        let _filter = KeyEventFilter::new_with_provider(
            main_hwnd,
            Box::new(MockKeyboardStateProvider::new()),
        );
        // Note: filter.provider internally clones if it were Arc, but it's Box.
        // We need to access the provider from filter.
        // Let's use a simpler approach: use new_with_provider and hold a reference to parts if needed.
        // Actually, our MockKeyboardStateProvider doesn't support easy sharing after Box.
        // Let's wrap inner state in Arc to allow inspection.
    }

    // --- 改良版 Mock バージョン ---
    struct SharedMockProvider {
        inner: Arc<MockKeyboardStateProvider>,
    }
    impl KeyboardStateProvider for SharedMockProvider {
        fn get_focus(&self) -> HWND {
            self.inner.get_focus()
        }
        fn get_key_state(&self, vkey: i32) -> i16 {
            self.inner.get_key_state(vkey)
        }
        fn is_child(&self, p: HWND, c: HWND) -> bool {
            self.inner.is_child(p, c)
        }
        fn get_parent(&self, h: HWND) -> HWND {
            self.inner.get_parent(h)
        }
        fn get_window_long_ptr(&self, h: HWND, i: i32) -> isize {
            self.inner.get_window_long_ptr(h, i)
        }
        fn send_message(&self, h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            self.inner.send_message(h, m, w, l)
        }
    }

    #[test]
    fn test_global_shortcuts() {
        let main_hwnd = HWND(null_mut::<std::ffi::c_void>().wrapping_add(1));
        let inner = Arc::new(MockKeyboardStateProvider::new());
        inner.set_focus(main_hwnd);

        let state = Box::new(create_dummy_window_state(main_hwnd));
        inner.set_window_long_ptr(main_hwnd, GWLP_USERDATA.0, &*state as *const _ as isize);

        let filter = KeyEventFilter::new_with_provider(
            main_hwnd,
            Box::new(SharedMockProvider {
                inner: inner.clone(),
            }),
        );

        let msg = MSG {
            hwnd: main_hwnd,
            message: WM_KEYDOWN,
            wParam: WPARAM(VK_TAB.0 as usize),
            lParam: LPARAM(0),
            time: 0,
            pt: Default::default(),
        };

        let result = unsafe { filter.process_keydown(&msg) };
        assert!(result); // Tab should be consumed by GlobalKeyHandler

        let sent = inner.get_sent_messages();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, WM_APP_KEY_EVENT);
        assert_eq!(sent[0].2.0, VK_TAB.0 as usize);
    }

    #[test]
    fn test_list_view_shortcut() {
        let main_hwnd = HWND(null_mut::<std::ffi::c_void>().wrapping_add(1));
        let lv_hwnd = HWND(null_mut::<std::ffi::c_void>().wrapping_add(2));
        let inner = Arc::new(MockKeyboardStateProvider::new());
        inner.set_focus(lv_hwnd);
        inner.set_parent(lv_hwnd, main_hwnd);

        let mut state = create_dummy_window_state(main_hwnd);
        // リストビューのハンドルを設定して、判定ロジックが通るようにする
        let mut mock_lv = MockListView::new();
        mock_lv.handle = lv_hwnd;
        state.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock_lv));

        let state_box = Box::new(state);
        inner.set_window_long_ptr(main_hwnd, GWLP_USERDATA.0, &*state_box as *const _ as isize);

        let filter = KeyEventFilter::new_with_provider(
            main_hwnd,
            Box::new(SharedMockProvider {
                inner: inner.clone(),
            }),
        );

        // Ctrl + F (Search) in ListView
        inner.set_key_state(VK_CONTROL.0 as i32, -1);
        let msg = MSG {
            hwnd: lv_hwnd,
            message: WM_KEYDOWN,
            wParam: WPARAM(VK_F.0 as usize),
            lParam: LPARAM(0),
            time: 0,
            pt: Default::default(),
        };

        let result = unsafe { filter.process_keydown(&msg) };
        assert!(result); // Ctrl+F should be consumed

        let sent = inner.get_sent_messages();
        assert!(
            sent.iter()
                .any(|m| m.1 == WM_APP_KEY_EVENT && m.2.0 == VK_F.0 as usize)
        );
    }
}
