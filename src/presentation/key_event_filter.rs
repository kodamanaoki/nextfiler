// キーイベントフィルター
// メッセージループ内でキーイベントをフィルタリングし、
// ListView のデフォルト挙動（インクリメンタルサーチ等）を抑制する

use crate::presentation::keyboard::binding;
use crate::presentation::keyboard::handlers::{
    DefaultKeyboardStateProvider, KeyHandler, KeyboardStateProvider,
    address_bar::AddressBarKeyHandler, command_input::CommandInputKeyHandler,
    filter_input::FilterInputKeyHandler, global::GlobalKeyHandler, list_view::ListViewKeyHandler,
    tree_view::TreeViewKeyHandler,
};
use crate::presentation::windows::main_window::app_message::send_key_event_via;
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

        // Alt 併用キー（WM_SYSKEYDOWN）: Omnibar のドロップダウン起動キーの抑止と、束縛テーブルの
        // Alt 束縛（履歴移動 Alt+←/→、#1037）だけを消費する。それ以外（Alt メニュー・Alt+F4 の
        // 通常ウィンドウ処理など）は既定へ委ねる。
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

            // Alt 束縛のあるキーは、リスト / ツリーにフォーカスがあるときだけ横取りして
            // メインウィンドウへ転送する（per-control ハンドラと同じ経路。scope 別の解決は
            // 転送先の dispatch が chord の alt 込みで行う）。テキスト入力中の Omnibar 等では
            // 横取りしない。
            if binding::intercept_alt_in_view(vkey)
                && matches!(
                    unsafe { self.determine_active_control(state, focus_hwnd, message) },
                    ActiveControl::ListView | ActiveControl::TreeView
                )
            {
                // 先に既定処理へ 1 度通す。user32 は「Alt 押下後に他キーの WM_SYSKEYDOWN が
                // DefWindowProc を通ったか」でメニューバー活性化の要否を決めるため、黙って
                // 飲み込むと Alt を離した瞬間にメニューバーが開いてしまう。Alt+← / Alt+→ に
                // 対する DefWindowProc の処理はこのフラグ更新だけで、副作用は無い。
                // TranslateMessage は通さないので WM_SYSCHAR（未対応ニーモニックの警告音）も
                // 生じない。ナビゲーションで送信元ウィンドウが変化し得るので、転送より先に呼ぶ。
                self.provider.def_window_proc(
                    message.hwnd,
                    message.message,
                    message.wParam,
                    message.lParam,
                );
                send_key_event_via(self.provider.as_ref(), self.main_hwnd, vkey);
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
    // #895: プロバイダのモックと WindowState 生成は、キーボード層の共有ヘルパを使う
    // （かつては同型のものを本ファイルの中で私有していた）。
    use crate::presentation::keyboard::handlers::test_support::{
        RecordingProvider, Sent, key_msg, test_hwnd,
    };
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockListView;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_DOWN, VK_F, VK_TAB};
    use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, MSG, WM_SYSKEYDOWN};

    #[test]
    fn test_navigation_keys_pass_through() {
        let main_hwnd = test_hwnd(1);
        let list_view_hwnd = test_hwnd(2);

        let provider = RecordingProvider::new();
        provider.set_focus(list_view_hwnd);
        provider.set_parent(list_view_hwnd, main_hwnd);

        // WindowState をセット
        let state = Box::new(create_test_state());
        provider.set_window_long_ptr(main_hwnd, GWLP_USERDATA.0, &*state as *const _ as isize);

        let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));

        let result = unsafe { filter.process_keydown(&key_msg(list_view_hwnd, VK_DOWN.0)) };
        assert!(!result);
    }

    #[test]
    fn test_global_shortcuts() {
        let main_hwnd = test_hwnd(1);
        let provider = RecordingProvider::new();
        provider.set_focus(main_hwnd);

        let state = Box::new(create_test_state());
        provider.set_window_long_ptr(main_hwnd, GWLP_USERDATA.0, &*state as *const _ as isize);

        let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));

        let result = unsafe { filter.process_keydown(&key_msg(main_hwnd, VK_TAB.0)) };
        assert!(result); // Tab should be consumed by GlobalKeyHandler

        // #685: KEY_EVENT は WM_APP_DISPATCH で送られ、vkey は LPARAM の Box<AppMessage> に載る。
        assert_eq!(provider.take_sent(), vec![Sent::KeyEvent(VK_TAB.0)]);
    }

    #[test]
    fn test_list_view_shortcut() {
        let main_hwnd = test_hwnd(1);
        let lv_hwnd = test_hwnd(2);
        let provider = RecordingProvider::new();
        provider.set_focus(lv_hwnd);
        provider.set_parent(lv_hwnd, main_hwnd);

        let mut state = create_test_state();
        // リストビューのハンドルを設定して、判定ロジックが通るようにする
        let mut mock_lv = MockListView::new();
        mock_lv.handle = lv_hwnd;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock_lv));

        let state_box = Box::new(state);
        provider.set_window_long_ptr(main_hwnd, GWLP_USERDATA.0, &*state_box as *const _ as isize);

        let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));

        // Ctrl + F (Search) in ListView
        provider.set_key_state(VK_CONTROL.0 as i32, -1);

        let result = unsafe { filter.process_keydown(&key_msg(lv_hwnd, VK_F.0)) };
        assert!(result); // Ctrl+F should be consumed

        assert_eq!(provider.take_sent(), vec![Sent::KeyEvent(VK_F.0)]);
    }

    /// `WM_SYSKEYDOWN` の `MSG`（Alt 併用キー）。
    fn syskey_msg(hwnd: HWND, vkey: u16) -> MSG {
        MSG {
            message: WM_SYSKEYDOWN,
            ..key_msg(hwnd, vkey)
        }
    }

    /// リストにフォーカスがある状態で `MSG` を通し、`(消費したか, 送信記録, 既定処理へ委譲した
    /// メッセージ)` を返す（#1037）。
    fn press_in_list(msg_of: fn(HWND, u16) -> MSG, vkey: u16) -> (bool, Vec<Sent>, Vec<u32>) {
        let main_hwnd = test_hwnd(1);
        let lv_hwnd = test_hwnd(2);
        let provider = RecordingProvider::new();
        provider.set_focus(lv_hwnd);
        provider.set_parent(lv_hwnd, main_hwnd);

        let mut state = create_test_state();
        let mut mock_lv = MockListView::new();
        mock_lv.handle = lv_hwnd;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock_lv));

        let state_box = Box::new(state);
        provider.set_window_long_ptr(main_hwnd, GWLP_USERDATA.0, &*state_box as *const _ as isize);

        let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));
        let consumed = unsafe { filter.process_keydown(&msg_of(lv_hwnd, vkey)) };
        (
            consumed,
            provider.take_sent(),
            provider.take_def_window_procs(),
        )
    }

    /// 履歴移動（#1037）: `Alt+←` / `Alt+→` はリストフォーカス時に横取りして転送する。
    /// 併せて `DefWindowProc` へ 1 度通す（飲み込むだけだと Alt 解放でメニューバーが開く）。
    #[test]
    fn alt_arrows_are_forwarded_from_the_list_view() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT};
        for vkey in [VK_LEFT.0, VK_RIGHT.0] {
            let (consumed, sent, def_procs) = press_in_list(syskey_msg, vkey);
            assert!(consumed, "Alt+{vkey:#x} は消費されるべき");
            assert_eq!(sent, vec![Sent::KeyEvent(vkey)]);
            assert_eq!(def_procs, vec![WM_SYSKEYDOWN]);
        }
    }

    /// `Alt` 無しの `←` / `→` は従来どおりリストの既定（列移動）へ素通しする（#1037）。
    #[test]
    fn plain_arrows_still_pass_through() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT};
        for vkey in [VK_LEFT.0, VK_RIGHT.0] {
            let (consumed, sent, def_procs) = press_in_list(key_msg, vkey);
            assert!(!consumed, "修飾なしの {vkey:#x} は素通しすべき");
            assert!(sent.is_empty());
            assert!(def_procs.is_empty());
        }
    }

    /// Alt 束縛の無いキーの `WM_SYSKEYDOWN`（メニューバーのニーモニック等）は横取りしない。
    #[test]
    fn other_alt_keys_are_left_to_the_default_menu_handling() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F4, VK_MENU};
        for vkey in [VK_F.0, VK_F4.0, VK_MENU.0] {
            let (consumed, sent, def_procs) = press_in_list(syskey_msg, vkey);
            assert!(!consumed, "Alt+{vkey:#x} は既定処理へ委ねるべき");
            assert!(sent.is_empty());
            assert!(def_procs.is_empty());
        }
    }
}
