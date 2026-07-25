// キーイベントフィルター
// メッセージループ内でキーイベントをフィルタリングし、
// ListView のデフォルト挙動（インクリメンタルサーチ等）を抑制する

use crate::presentation::keyboard::handlers::{
    DefaultKeyboardStateProvider, KeyHandler, KeyboardStateProvider,
    address_bar::AddressBarKeyHandler, command_input::CommandInputKeyHandler,
    filter_input::FilterInputKeyHandler, global::GlobalKeyHandler, list_view::ListViewKeyHandler,
    tree_view::TreeViewKeyHandler,
};
use crate::presentation::windows::window_state::WindowState;
use std::ptr::null_mut;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_DOWN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    GWLP_USERDATA, GetDlgItem, MSG, WM_KEYDOWN, WM_SYSKEYDOWN,
};

/// フォーカスが当たっているコントロールの種別
enum ActiveControl {
    ListView,
    TreeView,
    AddressBar,
    FilterInput,
    CommandInput,
    Unknown,
}

/// メッセージループ内でキーイベントをフィルタリングする構造体
pub struct KeyEventFilter {
    main_hwnd: HWND,
    provider: Box<dyn KeyboardStateProvider>,
    global_handler: GlobalKeyHandler,
    list_view_handler: ListViewKeyHandler,
    tree_view_handler: TreeViewKeyHandler,
    address_bar_handler: AddressBarKeyHandler,
    filter_input_handler: FilterInputKeyHandler,
    command_input_handler: CommandInputKeyHandler,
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
            filter_input_handler: FilterInputKeyHandler::new(main_hwnd),
            command_input_handler: CommandInputKeyHandler::new(main_hwnd),
        }
    }

    /// テスト用にプロバイダを指定して作成
    pub fn new_with_provider(main_hwnd: HWND, provider: Box<dyn KeyboardStateProvider>) -> Self {
        Self {
            main_hwnd,
            provider,
            global_handler: GlobalKeyHandler::new(main_hwnd),
            list_view_handler: ListViewKeyHandler::new(main_hwnd),
            tree_view_handler: TreeViewKeyHandler::new(main_hwnd),
            address_bar_handler: AddressBarKeyHandler::new(main_hwnd),
            filter_input_handler: FilterInputKeyHandler::new(main_hwnd),
            command_input_handler: CommandInputKeyHandler::new(main_hwnd),
        }
    }

    /// フォーカス状態からアクティブなコントロール種別を判定する
    ///
    /// # Safety
    ///
    /// This function is unsafe because it calls Win32 APIs (GetDlgItem).
    unsafe fn determine_active_control(
        &self,
        state: &WindowState,
        focus_hwnd: HWND,
        message: &MSG,
    ) -> ActiveControl {
        use crate::presentation::constants::id;
        let address_bar_hwnd = unsafe {
            GetDlgItem(Some(self.main_hwnd), id::ADDRESS_BAR).unwrap_or(HWND(null_mut()))
        };
        let tree_hwnd =
            unsafe { GetDlgItem(Some(self.main_hwnd), id::TREE_VIEW).unwrap_or(HWND(null_mut())) };
        let focus_parent = self.provider.get_parent(focus_hwnd);

        // ListView 判定: アクティブペインのリストビューが対象メッセージの送信元か確認
        let is_list_view = state
            .ui
            .pane_manager
            .panes
            .iter()
            .filter_map(|pane| pane.active_tab().list_view.as_ref())
            .any(|lv| lv.get_handle() == message.hwnd);
        if is_list_view {
            return ActiveControl::ListView;
        }

        // TreeView 判定
        if (message.hwnd == tree_hwnd || focus_hwnd == tree_hwnd)
            && state.ui.layout_state.show_tree_view
        {
            return ActiveControl::TreeView;
        }

        // Omnibar（アドレスバー行の単一 COMBOBOX, #644）判定。フォーカスが Omnibar にあるとき、
        // モードでハンドラを振り分ける: フィルタモードは FilterInput（Esc/Enter を横取り）、
        // それ以外はパス編集の AddressBar。
        if let Some(ab) = &state.ui.ui_components.address_bar {
            let ab_hwnd = ab.get_handle();
            if focus_hwnd == ab_hwnd
                || message.hwnd == ab_hwnd
                || focus_hwnd == address_bar_hwnd
                || focus_parent == address_bar_hwnd
                || self.provider.is_child(ab_hwnd, focus_hwnd)
                || self.provider.is_child(address_bar_hwnd, focus_hwnd)
            {
                use crate::presentation::components::omnibar::OmnibarMode;
                match state.ui.ui_components.omnibar_mode {
                    // 検索モード（#649）のキー処理はフィルタと同一（Esc/Enter を横取りして
                    // アプリ側処理へ、F4/↑/↓ は履歴走査を防ぐため握り潰し）なので共用する。
                    // マークモード（#860）も同様（Enter で確定・Esc で解除）。
                    OmnibarMode::Filter | OmnibarMode::Search | OmnibarMode::Mark => {
                        return ActiveControl::FilterInput;
                    }
                    OmnibarMode::Command => return ActiveControl::CommandInput,
                    // パンくずモードでは COMBOBOX が隠れておりフォーカスも持たないが、
                    // 万一フォーカスが残っていた場合もパス編集として扱って害はない（#676）。
                    OmnibarMode::Edit | OmnibarMode::Breadcrumb => {
                        return ActiveControl::AddressBar;
                    }
                }
            }
        }

        ActiveControl::Unknown
    }

    /// WM_KEYDOWN メッセージを処理
    /// 戻り値: true = メッセージを消費 (continue)、false = 通常処理 (Dispatch)
    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 messages and performs raw pointer operations.
    pub unsafe fn process_keydown(&self, message: &MSG) -> bool {
        // Alt 併用キーは WM_SYSKEYDOWN で届く。通常のキー処理は WM_KEYDOWN のみを扱うが、
        // フィルタモードの Omnibar 上での履歴ドロップダウン起動キー（Alt+↓ / Alt+↑）だけは
        // ここで消費し、COMBOBOX にドロップダウンを開かせない（#644）。Alt+F4 は Windows 標準の
        // ウィンドウを閉じるショートカットなので抑止しない（既定処理へ委ねる）。
        let is_syskey = message.message == WM_SYSKEYDOWN;
        if message.message != WM_KEYDOWN && !is_syskey {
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

        // Alt 併用キー（WM_SYSKEYDOWN）: フィルタモードの Omnibar 上でのドロップダウン起動キーだけ
        // 消費する。それ以外（Alt メニュー・Alt+F4 の通常ウィンドウ処理など）は既定へ委ねる。
        if is_syskey {
            // Alt+↓ / Alt+↑ のみ抑止。Alt+F4（ウィンドウを閉じる標準ショートカット）は含めない。
            let is_dropdown_key = vkey == VK_DOWN.0 || vkey == VK_UP.0;
            if is_dropdown_key
                && matches!(
                    unsafe { self.determine_active_control(state, focus_hwnd, message) },
                    ActiveControl::FilterInput
                )
            {
                return true;
            }
            return false;
        }

        // Ctrl キーの状態確認
        let ctrl_pressed = self.provider.get_key_state(VK_CONTROL.0 as i32) < 0;

        // 1. グローバルショートカットを優先処理
        if self
            .global_handler
            .handle(vkey, ctrl_pressed, state, message, self.provider.as_ref())
        {
            return true;
        }

        // 2. アクティブコントロールを判定して個別ハンドラに委譲
        match unsafe { self.determine_active_control(state, focus_hwnd, message) } {
            ActiveControl::ListView => self.list_view_handler.handle(
                vkey,
                ctrl_pressed,
                state,
                message,
                self.provider.as_ref(),
            ),
            ActiveControl::TreeView => self.tree_view_handler.handle(
                vkey,
                ctrl_pressed,
                state,
                message,
                self.provider.as_ref(),
            ),
            ActiveControl::AddressBar => self.address_bar_handler.handle(
                vkey,
                ctrl_pressed,
                state,
                message,
                self.provider.as_ref(),
            ),
            ActiveControl::FilterInput => self.filter_input_handler.handle(
                vkey,
                ctrl_pressed,
                state,
                message,
                self.provider.as_ref(),
            ),
            ActiveControl::CommandInput => self.command_input_handler.handle(
                vkey,
                ctrl_pressed,
                state,
                message,
                self.provider.as_ref(),
            ),
            ActiveControl::Unknown => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::archive_provider::ArchiveFileSystemFactory;
    use crate::presentation::keyboard::handlers::KeyboardStateProvider;
    use crate::presentation::windows::main_window::app_message::{AppMessage, WM_APP_DISPATCH};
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

    // HWND を含むため自動では Send/Sync にならないが、テスト用のモックであり
    // 実際にスレッド間共有を行うわけではないため unsafe impl で回避する。
    unsafe impl Send for MockKeyboardStateProvider {}
    unsafe impl Sync for MockKeyboardStateProvider {}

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
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::pane::Pane;
        use crate::presentation::theme::Theme;
        use crate::presentation::windows::window_state::layout_state::LayoutState;
        use crate::presentation::windows::window_state::pane_manager::PaneManager;
        use crate::presentation::windows::window_state::search_state::SearchState;
        use crate::presentation::windows::window_state::theme_state::ThemeState;
        use crate::presentation::windows::window_state::tree_view_state::TreeViewState;
        use crate::presentation::windows::window_state::ui_components::UIComponents;
        use crate::presentation::windows::window_state::{UIState, WindowServices};
        use std::path::PathBuf;

        let history_manager = Arc::new(HistoryManager::new());
        let local_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        let notifier = Arc::new(crate::tests::mocks::CapturingFileOperationNotifier::new());
        let dialog_service = Arc::new(crate::tests::mocks::MockDialogService::new());
        let archive_factory = Box::new(crate::tests::mocks::MockFactory {});
        let config_store = Arc::new(
            crate::infrastructure::config_repository::ConfigRepository::new("test_config.toml"),
        );

        let cloud_fs = Arc::new(crate::application::navigator::CloudFileSystems::new());
        let sftp_connections = crate::infrastructure::sftp_filesystem::SftpConnections::for_test();
        let ftp_connections = crate::infrastructure::ftp_filesystem::FtpConnections::for_test();
        let webdav_connections =
            crate::infrastructure::webdav_filesystem::WebDavConnections::for_test();
        let pane = Pane::new(
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            local_fs.clone(),
            local_fs.clone(),
            cloud_fs.clone(),
            Arc::new(crate::application::auth_services::AuthServices::new()),
            sftp_connections.clone(),
            ftp_connections.clone(),
            webdav_connections.clone(),
            archive_factory.clone_box(),
            Vec::new(),
        );
        let pane_manager = PaneManager::new(pane);

        WindowState {
            ui: UIState {
                pane_manager,
                tree_view_state: TreeViewState::default(),
                layout_state: LayoutState::default(),
                ui_components: UIComponents::default(),
                theme_state: ThemeState::new(Theme::new(&None)),
                search_state: SearchState::default(),
                disk_space: None,
                processing_tasks_count: 0,
                progress_dialog: None,
                progress_dialog_job: None,
                progress_dialog_shown: false,
                current_op_label: None,
                pending_op_labels: Default::default(),
                pending_apply_view_props: Default::default(),
                pending_paste_move: Default::default(),
                pending_paste_temp: Default::default(),
                last_focused_hwnd: None,
                toast_manager: None,
                roles_updater: crate::application::roles_updater::ViewportRolesUpdater::new(),
                panels: Vec::new(),
                dir_watchers: Vec::new(),
                tree_watch: Default::default(),
                undo: Default::default(),
                active_shell_menu: None,
                clipboard: Default::default(),
            },
            services: WindowServices {
                job_manager: None,
                auth_services: Arc::new(crate::application::auth_services::AuthServices::new()),
                history_manager,
                registered_folder_manager: Arc::new(
                    crate::application::registered_folder_manager::RegisteredFolderManager::new(),
                ),
                config_repository: Some(config_store),
                file_system: local_fs.clone(),
                shell_fs: local_fs.clone(),
                cloud_fs,
                sftp_connections,
                ftp_connections,
                webdav_connections,
                file_operation_notifier: notifier,
                list_directory_notifier: std::sync::Arc::new(
                    crate::application::job_manager::NoopListDirectoryNotifier,
                ),
                tree_expansion_notifier: std::sync::Arc::new(
                    crate::application::job_manager::NoopTreeExpansionNotifier,
                ),
                role_resolved_notifier: std::sync::Arc::new(
                    crate::application::job_manager::NoopRoleResolvedNotifier,
                ),
                sort_done_notifier: std::sync::Arc::new(
                    crate::application::job_manager::NoopSortDoneNotifier,
                ),
                preview_ready_notifier: std::sync::Arc::new(
                    crate::application::job_manager::NoopPreviewReadyNotifier,
                ),
                role_resolver: std::sync::Arc::new(
                    crate::infrastructure::system_icon::DefaultRoleResolver,
                ),
                thumbnail_resolver: std::sync::Arc::new(
                    crate::infrastructure::thumbnail::ThumbnailResolver::new(),
                ),
                preview_resolver: std::sync::Arc::new(
                    crate::infrastructure::preview_resolver::NativePreviewResolver::new(),
                ),
                archive_factory,
                archive_providers: Vec::new(),
                dialog_service,
                view_factory: Arc::new(
                    crate::presentation::components::view_factory::WindowsViewFactory,
                ),
            },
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

        #[allow(clippy::arc_with_non_send_sync)]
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
        // #685: KEY_EVENT は WM_APP_DISPATCH で送られ、vkey は LPARAM の Box<AppMessage> に載る。
        // 回収して検査する（テスト内で box を解放し、mock 側のリークも防ぐ）。
        assert_eq!(sent[0].1, WM_APP_DISPATCH);
        let msg = unsafe { *Box::from_raw(sent[0].3.0 as *mut AppMessage) };
        assert!(matches!(msg, AppMessage::KeyEvent { vkey } if vkey == VK_TAB.0));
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
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock_lv));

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
        // #685: KEY_EVENT は WM_APP_DISPATCH で送られ、vkey は LPARAM の Box<AppMessage> に載る。
        let found = sent.iter().any(|m| {
            m.1 == WM_APP_DISPATCH && {
                let msg = unsafe { *Box::from_raw(m.3.0 as *mut AppMessage) };
                matches!(msg, AppMessage::KeyEvent { vkey } if vkey == VK_F.0)
            }
        });
        assert!(found);
    }
}
