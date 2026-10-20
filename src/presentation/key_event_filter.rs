// キーイベントフィルター
// メッセージループ内でキーイベントをフィルター処理し、
// ListView のデフォルト挙動（インクリメンタルサーチ等）を抑制する

use crate::presentation::components::preview_host::PreviewFocus;
use crate::presentation::keyboard::binding;
use crate::presentation::keyboard::handlers::{
    DefaultKeyboardStateProvider, KeyHandler, KeyboardStateProvider,
    address_bar::AddressBarKeyHandler,
    command_input::CommandInputKeyHandler,
    filter_input::FilterInputKeyHandler,
    global::GlobalKeyHandler,
    list_view::ListViewKeyHandler,
    preview::{PreviewBodyState, PreviewKeyHandler},
    tree_view::TreeViewKeyHandler,
};
use crate::presentation::keyboard::key_mapping;
use crate::presentation::windows::main_window::app_message::send_key_event_via;
use crate::presentation::windows::window_state::{KeyPrefixController, WindowState};
use std::ptr::null_mut;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_DOWN, VK_MENU, VK_SHIFT, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    GWLP_USERDATA, GetDlgItem, KF_ALTDOWN, MSG, WM_COMMAND, WM_KEYDOWN, WM_SYSKEYDOWN,
};

/// `WM_SYSKEYDOWN`（素通し集合の外・vkey 単位の Alt レーン）での横取り判定（#1037 / #1380）。
///
/// 従来の [`binding::intercept_alt_in_view`] に加え、インクリメンタルサーチの起動修飾が `Alt`
/// を含む設定（`isearch_direction` が内包する A〜Z 限定・修飾完全一致の判定）でも横取りする。
/// 実効起動修飾 `keys` を引数に取る純関数版で、[`binding::isearch_keys`] はテストから
/// 差し替えられないため分離してある。
fn intercept_alt_isearch_with(
    vkey: u16,
    ctrl: bool,
    shift: bool,
    alt_down: bool,
    keys: binding::IncrementalSearchKeys,
    scope: binding::Scope,
) -> bool {
    alt_down
        && (binding::intercept_alt_in_view(vkey, scope)
            || keys
                .direction(binding::Chord {
                    key: vkey,
                    ctrl,
                    shift,
                    alt: true,
                })
                .is_some())
}

/// 二段ストロークの 2 打目待ち（#1351）のあいだに届いた打鍵をどうするか。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PendingKeyAction {
    /// 修飾キーそのもの（`Ctrl+K` の `Ctrl` の押し下げ等）。待ちを保ったまま通常処理へ。
    Keep,
    /// 1 打目の長押し（キーリピート）。待ちを保ち、**後段へも流さずに捨てる**。流すと、
    /// プレフィックスは横取りレーンに載っているので同じキーが dispatch へ届き、2 打目として
    /// 待ちを解いてしまう（`"X X"` があれば長押しだけで実行される）。
    Swallow,
    /// 一覧 / ツリーへの打鍵。無条件に dispatch へ送り、そこで 2 打目として解決する。
    Forward,
    /// 一覧 / ツリーの外への打鍵。待ちを解いてから通常処理へ（アドレスバーへ打った文字が
    /// 2 打目にならないように）。
    Cancel,
}

/// 2 打目として数えないキー（#1351）。単独では何も起きない修飾キー・ロックキーと、IME の
/// 切り替え / 変換にかかわるキー（`VK_PROCESSKEY` は IME が変換中の打鍵を置き換えたもの）。
/// `Ctrl+K` を 2 打目にしたとき先に届く `Ctrl` の押し下げや、待っている間の 半角/全角 で
/// 待ちが解けてしまわないようにする。
fn is_modifier_only_key(vkey: u16) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_CAPITAL, VK_CONVERT, VK_IME_OFF, VK_IME_ON, VK_KANA, VK_LCONTROL, VK_LMENU, VK_LSHIFT,
        VK_LWIN, VK_NONCONVERT, VK_NUMLOCK, VK_OEM_ATTN, VK_OEM_AUTO, VK_OEM_COPY, VK_OEM_ENLW,
        VK_OEM_FINISH, VK_PROCESSKEY, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SCROLL,
    };
    [
        VK_SHIFT,
        VK_CONTROL,
        VK_MENU,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
        VK_CAPITAL,
        VK_NUMLOCK,
        VK_SCROLL,
        VK_PROCESSKEY,
        // IME: かな / 漢字（同値）・変換・無変換・IME オン / オフ。
        VK_KANA,
        VK_CONVERT,
        VK_NONCONVERT,
        VK_IME_ON,
        VK_IME_OFF,
        // JIS 配列の 英数（CapsLock）・カタカナ・ひらがな・半角/全角（2 値）。
        VK_OEM_ATTN,
        VK_OEM_FINISH,
        VK_OEM_COPY,
        VK_OEM_AUTO,
        VK_OEM_ENLW,
    ]
    .iter()
    .any(|k| k.0 == vkey)
}

/// 待ち中の打鍵の扱いを決める純関数（#1351）。`in_view` は打鍵先が一覧かツリーか、
/// `alt_down` は `Alt` 押下（`lParam` の `KF_ALTDOWN`）、`repeat` はキーリピート（`lParam` の
/// bit 30＝直前も押されていた）。
///
/// - **リピートは待ちを保って捨てる。** 待っている間に届くリピートは 1 打目を押しっぱなしにしたもの
///   （2 打目の押し下げは最初の 1 回で待ちを解くので、その後のリピートは待ちの外で届く）。
///   2 打目として数えると、長押しで「`X X` には何も割り当てられていません」になる。
/// - **`Alt+F4` / `Alt+Space` は待ちを解いて OS へ通す。** どちらも予約キー（ウィンドウを閉じる /
///   システムメニュー）で、束縛表が奪わないことを約束しているキー。2 打目として飲み込むと
///   待っている間だけウィンドウを閉じられなくなる。
fn pending_key_action(in_view: bool, vkey: u16, alt_down: bool, repeat: bool) -> PendingKeyAction {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F4, VK_SPACE};
    if is_modifier_only_key(vkey) {
        PendingKeyAction::Keep
    } else if repeat {
        PendingKeyAction::Swallow
    } else if alt_down && (vkey == VK_F4.0 || vkey == VK_SPACE.0) {
        PendingKeyAction::Cancel
    } else if in_view {
        PendingKeyAction::Forward
    } else {
        PendingKeyAction::Cancel
    }
}

/// フォーカスが当たっているコントロールの種別
enum ActiveControl {
    ListView,
    TreeView,
    AddressBar,
    FilterInput,
    CommandInput,
    /// プレビューペインの本文（ホスト自身か本文の EDIT）。#1362
    Preview,
    /// プレビューペインの検索バーの入力欄。#1362
    PreviewFind,
    Unknown,
}

/// メッセージループ内でキーイベントをフィルター処理する構造体
pub struct KeyEventFilter {
    main_hwnd: HWND,
    provider: Box<dyn KeyboardStateProvider>,
    global_handler: GlobalKeyHandler,
    list_view_handler: ListViewKeyHandler,
    tree_view_handler: TreeViewKeyHandler,
    address_bar_handler: AddressBarKeyHandler,
    filter_input_handler: FilterInputKeyHandler,
    command_input_handler: CommandInputKeyHandler,
    preview_handler: PreviewKeyHandler,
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
            preview_handler: PreviewKeyHandler::new(main_hwnd),
        }
    }

    /// テスト用にプロバイダーを指定して作成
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
            preview_handler: PreviewKeyHandler::new(main_hwnd),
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

        // プレビューペイン（#1362）。本文と検索の入力欄を別レーンに分ける——畳むと検索語に
        // `/` や英字を打てなくなる。当たり判定はホスト自身が持つ（`focus_kind`）。
        if let Some(host) = state.ui.ui_components.preview_host.as_ref() {
            match host.focus_kind(focus_hwnd) {
                Some(PreviewFocus::Body) => return ActiveControl::Preview,
                Some(PreviewFocus::Find) => return ActiveControl::PreviewFind,
                None => {}
            }
        }

        // Omnibar（アドレスバー行の単一 COMBOBOX, #644）判定。フォーカスが Omnibar にあるとき、
        // モードでハンドラーを振り分ける: フィルターモードは FilterInput（Esc/Enter を横取り）、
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
                    // 検索モード（#649）のキー処理はフィルターと同一（Esc/Enter を横取りして
                    // アプリ側処理へ、F4/↑/↓ は履歴走査を防ぐため握り潰し）なので共用する。
                    // マークモード（#860）も同様（Enter で確定・Esc で解除）。
                    // ツリー絞り込み（#1447）も同じ（Enter でツリーへフォーカス・Esc で解除）。
                    OmnibarMode::Filter
                    | OmnibarMode::TreeFilter
                    | OmnibarMode::Search
                    | OmnibarMode::Mark => {
                        return ActiveControl::FilterInput;
                    }
                    // タブ一覧（#1392）・場所へ移動（#1425）も同じ器・同じ打鍵
                    // （↑/↓ で候補選択、Enter/Esc だけ横取り）。
                    OmnibarMode::Command | OmnibarMode::Tabs | OmnibarMode::Go => {
                        return ActiveControl::CommandInput;
                    }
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

    /// フォーカス非依存コマンド（#906）を引けたら main へ送って `true`。
    ///
    /// [`GlobalKeyHandler`] が同じことをしているが、そちらは**専用ハンドラーで打ち切る経路
    /// （インラインリネーム / プレビューの検索バー）より後**にある。打ち切る側が「それでも
    /// 通したい」と判断したときのために、ここへ切り出してある。
    ///
    /// 許可リストは [`binding::focus_independent_command_for`] がファンクションキーに絞るので、
    /// 入力欄で呼んでも語の打鍵は奪わない。
    ///
    /// [`GlobalKeyHandler`]: crate::presentation::keyboard::handlers::global::GlobalKeyHandler
    fn take_focus_independent(&self, state: &WindowState, vkey: u16) -> bool {
        let chord = binding::Chord {
            key: vkey,
            ctrl: self.provider.get_key_state(VK_CONTROL.0 as i32) < 0,
            shift: self.provider.get_key_state(VK_SHIFT.0 as i32) < 0,
            alt: self.provider.get_key_state(VK_MENU.0 as i32) < 0,
        };
        // 戻る先のペインの割当で引く（#1351。`GlobalKeyHandler` と同じ）。
        let scope = state.ui.layout_state.last_focused_pane.binding_scope();
        match binding::focus_independent_command_for(chord, scope) {
            Some(id) => {
                self.provider
                    .send_message(self.main_hwnd, WM_COMMAND, WPARAM(id), LPARAM(0));
                true
            }
            None => false,
        }
    }

    /// フォーカスがインラインリネーム（#899 リスト / #1050 ツリー）の EDIT にあるか。
    ///
    /// EDIT はビューの子として重ねられており、リストビュー・ツリービューが子ウィンドウを持つのは
    /// この編集中だけ。したがって「フォーカスの親がいずれかのビュー」＝編集中と判定できる。
    fn is_inline_rename_edit(&self, state: &WindowState, focus_hwnd: HWND) -> bool {
        let parent = self.provider.get_parent(focus_hwnd);
        if parent.is_invalid() {
            return false;
        }
        if state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .is_some_and(|tv| tv.get_handle() == parent)
        {
            return true;
        }
        state
            .ui
            .pane_manager
            .panes
            .iter()
            .filter_map(|pane| pane.active_tab().list_view.as_ref())
            .any(|lv| lv.get_handle() == parent)
    }

    /// `focus` がこの主窓のフローティングプレビュー（#1443）の中か。
    fn in_floating_preview(
        provider: &dyn KeyboardStateProvider,
        state: &WindowState,
        focus: HWND,
    ) -> bool {
        state
            .ui
            .ui_components
            .preview_window
            .as_ref()
            .is_some_and(|w| focus == w.hwnd() || provider.is_child(w.hwnd(), focus))
    }

    /// WM_KEYDOWN メッセージを処理
    /// 戻り値: true = メッセージを消費 (continue)、false = 通常処理 (Dispatch)
    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 messages and performs raw pointer operations.
    pub unsafe fn process_keydown(&self, message: &MSG) -> bool {
        // Alt 併用キーは WM_SYSKEYDOWN で届く。通常のキー処理は WM_KEYDOWN のみを扱うが、
        // フィルターモードの Omnibar 上での履歴ドロップダウン起動キー（Alt+↓ / Alt+↑）だけは
        // ここで消費し、COMBOBOX にドロップダウンを開かせない（#644）。Alt+F4 は Windows 標準の
        // ウィンドウを閉じるショートカットなので抑止しない（既定処理へ委ねる）。
        let is_syskey = message.message == WM_SYSKEYDOWN;
        if message.message != WM_KEYDOWN && !is_syskey {
            return false;
        }

        let vkey = message.wParam.0 as u16;

        // フォーカス状態を確認
        let focus_hwnd = self.provider.get_focus();

        // WindowState から状態を取得
        let state_ptr = self
            .provider
            .get_window_long_ptr(self.main_hwnd, GWLP_USERDATA.0)
            as *mut WindowState;

        if state_ptr.is_null() {
            return false;
        }
        let state = unsafe { &*state_ptr };

        // メインウィンドウまたはその子ウィンドウ以外にフォーカスがある場合は
        // 他のダイアログやコントロールへの入力とみなし、フィルター処理をスキップする。
        // フローティングプレビュー（#1443）の中は例外——別窓は主窓の子ではないが、中のホストは
        // この主窓のプレビューそのもの。
        if focus_hwnd != self.main_hwnd
            && !self.provider.is_child(self.main_hwnd, focus_hwnd)
            && !Self::in_floating_preview(self.provider.as_ref(), state, focus_hwnd)
        {
            return false;
        }

        // 二段ストロークの 2 打目（#1351）。**グローバル段・素通し集合・横取りレーン・
        // `WM_SYSKEYDOWN` 分岐のどれよりも手前**で拾う——2 打目は束縛表の単打とは無関係に何でも
        // よい（`Tab`・`1`〜`3`・矢印・`Enter`・`Alt`+英字・未束縛の英字）ので、後段のどれに
        // 任せても奪われるか素通しされる。ここで消費すれば `TranslateMessage` を通らないので、
        // `WM_CHAR` / `WM_SYSCHAR` も生まれない（`Alt`+英字の 2 打目がメニューバーのニーモニック
        // 照合へ流れない）。
        //
        // 一覧 / ツリーの外（アドレスバー・プレビュー・インラインリネームの EDIT）への打鍵は
        // 待ちを解いてから通常どおり流す。フォーカス獲得での解除は一覧 / ツリー / ホームにしか
        // 張っていないので、クリックでアドレスバーへ移ったときの解除はここが担う。
        if KeyPrefixController::is_pending(state) {
            let active = unsafe { self.determine_active_control(state, focus_hwnd, message) };
            let in_view = matches!(active, ActiveControl::ListView | ActiveControl::TreeView);
            let lparam = message.lParam.0 as u32;
            let alt_down = lparam & (KF_ALTDOWN << 16) != 0;
            let repeat = lparam & (1 << 30) != 0;
            match pending_key_action(in_view, vkey, alt_down, repeat) {
                PendingKeyAction::Keep => {}
                PendingKeyAction::Swallow => return true,
                PendingKeyAction::Forward => {
                    send_key_event_via(self.provider.as_ref(), self.main_hwnd, vkey);
                    return true;
                }
                PendingKeyAction::Cancel => KeyPrefixController::cancel(state),
            }
        }

        // WM_SYSKEYDOWN（Alt 併用キーと、単独 / Shift 併用の F10）: Omnibar のドロップダウン
        // 起動キーの抑止、プレビュー本文の矩形選択（Alt+Shift+矢印、#2050）、束縛テーブルから
        // 引ける chord（履歴移動 Alt+←/→、#1037 ほか）だけを消費する。それ以外（Alt メニュー・
        // Alt+F4 の通常ウィンドウ処理など）は既定へ委ねる。
        if is_syskey {
            let active = unsafe { self.determine_active_control(state, focus_hwnd, message) };

            // Alt+↓ / Alt+↑ のみ抑止。Alt+F4（ウィンドウを閉じる標準ショートカット）は含めない。
            let is_dropdown_key = vkey == VK_DOWN.0 || vkey == VK_UP.0;
            if is_dropdown_key && matches!(active, ActiveControl::FilterInput) {
                return true;
            }

            // WM_SYSKEYDOWN は Alt 併用時だけでなく **単独の F10** でも届くため、lParam の
            // KF_ALTDOWN（bit 29）で Alt 押下を確かめる。
            let alt_down = (message.lParam.0 as u32) & (KF_ALTDOWN << 16) != 0;

            // プレビュー本文（#2050）: `Alt+Shift+矢印/Home/End` で矩形選択を作る・伸ばす。
            // 束縛表は引かない（一覧 / ツリーの Alt レーンとは別物で、`[keybindings]` の割当が
            // ここへ流れることはない）。消費しなかったキーは EDIT の既定処理へ素通し
            // （`Alt+←` 等は EDIT が何もしない）。
            if matches!(active, ActiveControl::Preview) {
                let Some(host) = state.ui.ui_components.preview_host.as_ref() else {
                    return false;
                };
                if !alt_down {
                    return false;
                }
                return self.preview_handler.handle_body_syskey(
                    vkey,
                    self.provider.get_key_state(VK_CONTROL.0 as i32) < 0,
                    self.provider.get_key_state(VK_SHIFT.0 as i32) < 0,
                    host.hwnd(),
                    host.body_key_state(),
                    self.provider.as_ref(),
                );
            }

            // 横取りはリスト / ツリーにフォーカスがあるときだけ（テキスト入力中の Omnibar 等では
            // 行わない）。転送先の dispatch が chord の alt 込みで scope 別の解決を行う。
            let Some(scope) = (match active {
                ActiveControl::ListView => Some(binding::Scope::List),
                ActiveControl::TreeView => Some(binding::Scope::Tree),
                _ => None,
            }) else {
                return false;
            };

            // 素通し集合のキー（矢印 / PageUp / PageDown / F10）は、Alt 押下の有無に依らず
            // 完全一致レーンで判定する（#1575）。vkey 単位の Alt レーンへ渡すと
            // 「書いた chord そのもの・フォーカスした側だけ」という約束が Alt 段でだけ破れる
            // ——`Alt+PageUp` だけを割り当てても修飾フォールバックで `Shift+Alt+PageUp` が同じ
            // コマンドになり、List 専用の割当がツリー側の `Alt+←` まで飲み込む。
            //
            // 未割当なら従来どおり既定処理へ委ねる（F10 = メニューバー起動、Shift+F10 =
            // DefWindowProc が生む WM_CONTEXTMENU、Alt+↑/↓ = 何もしない）。#1575 以前、この
            // 帯の非 Alt 側はどのレーンにも載らず「割り当てても効かないのに警告も出ない」
            // 状態だった。
            let intercepted = if key_mapping::is_pass_through_key(vkey) {
                key_mapping::intercept_pass_through_key(
                    vkey,
                    self.provider.get_key_state(VK_CONTROL.0 as i32) < 0,
                    self.provider.get_key_state(VK_SHIFT.0 as i32) < 0,
                    alt_down,
                    scope,
                )
            } else {
                // 素通し集合の外は従来どおり vkey 単位の Alt レーン。Alt 押下を確かめないと、
                // 設定（#41）で `Alt+F10` を割り当てたときに単独 F10 まで消費してしまう。
                // このレーンはインクリメンタルサーチの起動修飾が Alt を含む設定（#1380）の
                // 横取りも兼ねる——`intercept_alt_isearch_with` が内包する。
                intercept_alt_isearch_with(
                    vkey,
                    self.provider.get_key_state(VK_CONTROL.0 as i32) < 0,
                    self.provider.get_key_state(VK_SHIFT.0 as i32) < 0,
                    alt_down,
                    binding::isearch_keys(),
                    scope,
                )
            };
            if intercepted {
                // ここで消費して構わない。DefWindowProc へ通さないと Alt 解放でメニューバーが
                // 開くのでは、という懸念があるが、実機で確認したところ開かない（Windows は
                // メニュー活性化の要否を入力キュー側で追跡しており、他キーの打鍵自体で解除
                // される）。TranslateMessage も通らないため、未対応ニーモニックの WM_SYSCHAR
                // による警告音も鳴らない。
                send_key_event_via(self.provider.as_ref(), self.main_hwnd, vkey);
                return true;
            }
            return false;
        }

        // インラインリネーム（#899）中は一切横取りしない。重ねた EDIT はリストビューの子
        // ウィンドウで、`determine_active_control` はどれにも当たらず素通しになるが、その手前の
        // グローバルハンドラーが `Shift+Q` / `Tab` を奪ってしまう（`Q` を打つとクラウド管理
        // ダイアログが開く）。編集中はここで打ち切り、EDIT の既定処理へ全部渡す。
        // **ここはフォーカス非依存コマンド（#906）も通さない。** 早期 return の手前で許可リストを
        // 評価すれば `F1` は編集中でも開くが、モーダルの生成でフォーカスが移った瞬間に EDIT が
        // `WM_KILLFOCUS`（`wparam` = ダイアログ ≠ NULL）を受け、`inline_edit` の**確定経路**へ
        // 入る（実測: 一覧の EDIT が破棄される。名前を打った状態なら**その改名が確定する**）。
        // ヘルプを見ようとしただけで改名が走るのは、F1 が効かないことより悪い。
        // 非アクティブ化と同じ「park」で凌ぐ手もあるが、ダイアログを閉じた後の復帰先は
        // メインウィンドウなので `refocus_if_parked`（一覧の `WM_SETFOCUS` が起点）に載らない。
        if self.is_inline_rename_edit(state, focus_hwnd) {
            return false;
        }

        // プレビューの検索バー（#1362）も**テキストを打つ場所**なので、グローバル段より手前で
        // 打ち切る。通すと `Shift+Q` がクラウド管理ダイアログを開き、語に `Q` を打てない
        // （インラインリネームの EDIT を早期 return で守っているのと同じ理由）。
        if let Some(host) = state.ui.ui_components.preview_host.as_ref()
            && host.focus_kind(focus_hwnd) == Some(PreviewFocus::Find)
        {
            // **ただしフォーカス非依存コマンド（#906）は先に引く。** ここを飛ばすと、
            // 検索の帯に居る間だけ `F1`（ヘルプ）と `F3`（プレビューの開閉）が死ぬ
            // ——特に `F3` は「自分が今いるペインを閉じられない」片道の状態になる（実測）。
            //
            // インラインリネームの早期 return が許可リストを**意図して**飛ばしているのとは
            // 逆の判断で、根拠は許可リストが**ファンクションキーに限られている**こと
            // （`focus_independent_command_for`）。文字を生まないキーなので、語の打鍵は
            // 1 つも奪わない。
            if self.take_focus_independent(state, vkey) {
                return true;
            }
            let shift = self.provider.get_key_state(VK_SHIFT.0 as i32) < 0;
            return self.preview_handler.handle_find(
                vkey,
                shift,
                host.hwnd(),
                self.provider.as_ref(),
            );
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

        // 2. アクティブコントロールを判定して個別ハンドラーに委譲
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
            // プレビュー本文（#1362）。消費するのは検索の開閉だけで、選択・コピー・スクロールは
            // 本文の EDIT の既定処理へ渡す。
            ActiveControl::Preview => match state.ui.ui_components.preview_host.as_ref() {
                Some(host) => self.preview_handler.handle_body(
                    vkey,
                    ctrl_pressed,
                    host.hwnd(),
                    // 器（右ドックか別窓か, #1443）はホストが知らないのでここで詰める。
                    PreviewBodyState {
                        floating_window: state
                            .ui
                            .ui_components
                            .preview_window
                            .as_ref()
                            .map(|w| w.hwnd()),
                        ..host.body_key_state()
                    },
                    self.provider.as_ref(),
                ),
                None => false,
            },
            // 検索の入力欄は下のグローバル段より手前で打ち切っているので、ここへは来ない。
            // 網羅のために同じ処理へ繋いでおく（到達したとしても挙動は変わらない）。
            ActiveControl::PreviewFind => match state.ui.ui_components.preview_host.as_ref() {
                Some(host) => {
                    let shift = self.provider.get_key_state(VK_SHIFT.0 as i32) < 0;
                    self.preview_handler.handle_find(
                        vkey,
                        shift,
                        host.hwnd(),
                        self.provider.as_ref(),
                    )
                }
                None => false,
            },
            ActiveControl::Unknown => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // #895: プロバイダーのモックと WindowState 生成は、キーボード層の共有ヘルパを使う
    // （かつては同型のものを本ファイルの中で私有していた）。
    use crate::presentation::keyboard::handlers::test_support::{
        RecordingProvider, Sent, key_msg, test_hwnd,
    };
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockListView;
    use windows::Win32::Foundation::LPARAM;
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

    /// Omnibar の入力欄にフォーカスがあるとき、モードがキーの振り分け先を決める。
    /// 一覧 / ツリーの絞り込み・検索・マークは `FilterInput`（Esc/Enter を横取り・履歴キーを握り潰す）、
    /// コマンド・タブ一覧は `CommandInput`、パス編集とパンくずは `AddressBar`。
    ///
    /// 落ちる条件: TreeFilter が `FilterInput` 以外へ振られる（`Esc` / `Enter` がアプリへ届かず、
    /// ツリー絞り込みから抜けられない・履歴ドロップダウンが開く）。
    #[test]
    fn omnibar_mode_decides_which_handler_owns_the_input_box() {
        use crate::presentation::components::omnibar::OmnibarMode;
        use crate::tests::mocks::MockAddressBar;

        let main_hwnd = test_hwnd(1);
        let ab_hwnd = test_hwnd(4);
        let provider = RecordingProvider::new();
        provider.set_focus(ab_hwnd);
        provider.set_parent(ab_hwnd, main_hwnd);
        let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));

        let cases = [
            (OmnibarMode::Filter, "FilterInput"),
            (OmnibarMode::TreeFilter, "FilterInput"),
            (OmnibarMode::Search, "FilterInput"),
            (OmnibarMode::Mark, "FilterInput"),
            (OmnibarMode::Command, "CommandInput"),
            (OmnibarMode::Tabs, "CommandInput"),
            (OmnibarMode::Go, "CommandInput"),
            (OmnibarMode::Edit, "AddressBar"),
            (OmnibarMode::Breadcrumb, "AddressBar"),
        ];
        for (mode, expected) in cases {
            let mut state = create_test_state();
            let mut ab = MockAddressBar::new();
            ab.handle = ab_hwnd;
            state.ui.ui_components.address_bar = Some(Box::new(ab));
            state.ui.ui_components.omnibar_mode = mode;

            let active = unsafe {
                filter.determine_active_control(&state, ab_hwnd, &key_msg(ab_hwnd, VK_TAB.0))
            };
            let actual = match active {
                ActiveControl::FilterInput => "FilterInput",
                ActiveControl::CommandInput => "CommandInput",
                ActiveControl::AddressBar => "AddressBar",
                _ => "other",
            };
            assert_eq!(actual, expected, "{mode:?}");
        }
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

    /// インラインリネーム（#899）中は、グローバルショートカットも含めて一切横取りしない。
    ///
    /// 重ねた EDIT はリストビューの子なので、素通しにしないと `Q`（`Shift+Q` = クラウド管理）や
    /// `Tab` を打っただけでコマンドが走ってしまう。編集していないとき（フォーカスがリストビュー
    /// 自身）は従来どおり横取りされることも同じ表で押さえる。
    #[test]
    fn inline_rename_edit_passes_every_key_through() {
        let main_hwnd = test_hwnd(1);
        let lv_hwnd = test_hwnd(2);
        let edit_hwnd = test_hwnd(3);

        let mut state = create_test_state();
        let mut mock_lv = MockListView::new();
        mock_lv.handle = lv_hwnd;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock_lv));
        let state_box = Box::new(state);

        // (フォーカス先, 期待する消費, 説明)
        let cases: &[(HWND, bool, &str)] = &[
            (
                edit_hwnd,
                false,
                "編集中の EDIT 上では Shift+Q を横取りしない",
            ),
            (lv_hwnd, true, "編集していなければ従来どおりクラウド管理へ"),
        ];
        for (focus, expected, why) in cases {
            let provider = RecordingProvider::new();
            provider.set_focus(*focus);
            provider.set_parent(lv_hwnd, main_hwnd);
            provider.set_parent(edit_hwnd, lv_hwnd);
            provider.press_shift();
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );
            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));

            let consumed = unsafe {
                filter.process_keydown(&key_msg(
                    *focus,
                    crate::presentation::keyboard::constants::KEY_Q,
                ))
            };
            assert_eq!(consumed, *expected, "{why}");
            let _ = provider.take_sent();
        }
    }

    /// ツリーのインラインリネーム（#1050）中も同じく一切横取りしない。
    ///
    /// EDIT はツリービューの子として重なる。リストビューだけを見ていると、ツリーで名前を
    /// 打っている最中の `Q` がクラウド管理ダイアログを開いてしまう。
    #[test]
    fn tree_inline_rename_edit_passes_every_key_through() {
        use crate::tests::mocks::MockTreeView;

        let main_hwnd = test_hwnd(1);
        let tree_hwnd = test_hwnd(4);
        let edit_hwnd = test_hwnd(5);

        let mut state = create_test_state();
        let mut mock_tv = MockTreeView::new(Vec::new());
        mock_tv.handle = tree_hwnd;
        state.ui.tree_view_state.view = Some(Box::new(mock_tv));
        let state_box = Box::new(state);

        // (フォーカス先, 期待する消費, 説明)
        let cases: &[(HWND, bool, &str)] = &[
            (
                edit_hwnd,
                false,
                "ツリーで編集中の EDIT 上では Shift+Q を横取りしない",
            ),
            (
                tree_hwnd,
                true,
                "編集していなければ従来どおりクラウド管理へ",
            ),
        ];
        for (focus, expected, why) in cases {
            let provider = RecordingProvider::new();
            provider.set_focus(*focus);
            provider.set_parent(tree_hwnd, main_hwnd);
            provider.set_parent(edit_hwnd, tree_hwnd);
            provider.press_shift();
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );
            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));

            let consumed = unsafe {
                filter.process_keydown(&key_msg(
                    *focus,
                    crate::presentation::keyboard::constants::KEY_Q,
                ))
            };
            assert_eq!(consumed, *expected, "{why}");
            let _ = provider.take_sent();
        }
    }

    /// インラインリネーム中は **`F1`（フォーカス非依存コマンド, #906）も**素通しする。
    ///
    /// `binding::FOCUS_INDEPENDENT_COMMANDS` は「アドレスバーや Omnibar に入力中でも効く」
    /// ためのものだが、その場編集の EDIT だけは意図的に外す。モーダルの生成でフォーカスが
    /// 移った瞬間に EDIT が `WM_KILLFOCUS`（`wparam` ≠ NULL）を受け、`inline_edit` の確定経路へ
    /// 入る＝**打ちかけの名前で改名が確定してしまう**（実測）。ここが緩むと、ヘルプを見ようと
    /// しただけでファイルの名前が変わる。編集していなければ従来どおり開くことも同じ表で押さえる。
    #[test]
    fn inline_rename_edit_also_swallows_the_help_key() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F1;

        let main_hwnd = test_hwnd(1);
        let lv_hwnd = test_hwnd(2);
        let edit_hwnd = test_hwnd(3);

        let mut state = create_test_state();
        let mut mock_lv = MockListView::new();
        mock_lv.handle = lv_hwnd;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock_lv));
        let state_box = Box::new(state);

        // (フォーカス先, 期待する消費, 説明)
        let cases: &[(HWND, bool, &str)] = &[
            (edit_hwnd, false, "編集中の EDIT 上では F1 も横取りしない"),
            (lv_hwnd, true, "編集していなければ従来どおり一覧が開く"),
        ];
        for (focus, expected, why) in cases {
            let provider = RecordingProvider::new();
            provider.set_focus(*focus);
            provider.set_parent(lv_hwnd, main_hwnd);
            provider.set_parent(edit_hwnd, lv_hwnd);
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );
            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));

            let consumed = unsafe { filter.process_keydown(&key_msg(*focus, VK_F1.0)) };
            assert_eq!(consumed, *expected, "{why}");
            let _ = provider.take_sent();
        }
    }

    /// `WM_SYSKEYDOWN` の `MSG`。`lParam` に Alt 押下（`KF_ALTDOWN`）を立てる。
    fn syskey_msg(hwnd: HWND, vkey: u16) -> MSG {
        MSG {
            message: WM_SYSKEYDOWN,
            lParam: LPARAM((KF_ALTDOWN << 16) as isize),
            ..key_msg(hwnd, vkey)
        }
    }

    /// Alt を伴わない `WM_SYSKEYDOWN`（単独 `F10` がこの形で届く）。
    fn syskey_msg_without_alt(hwnd: HWND, vkey: u16) -> MSG {
        MSG {
            message: WM_SYSKEYDOWN,
            ..key_msg(hwnd, vkey)
        }
    }

    /// リストにフォーカスがある状態で `MSG` を通し、`(消費したか, 送信記録)` を返す（#1037）。
    fn press_in_list(msg_of: fn(HWND, u16) -> MSG, vkey: u16) -> (bool, Vec<Sent>) {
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
        (consumed, provider.take_sent())
    }

    /// 履歴移動（#1037）: `Alt+←` / `Alt+→` はリストフォーカス時に横取りしてメインウィンドウへ
    /// 転送する（chord → Command ID の解決は転送先の dispatch が行う）。
    #[test]
    fn alt_arrows_are_forwarded_from_the_list_view() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT};
        for vkey in [VK_LEFT.0, VK_RIGHT.0] {
            let (consumed, sent) = press_in_list(syskey_msg, vkey);
            assert!(consumed, "Alt+{vkey:#x} は消費されるべき");
            assert_eq!(sent, vec![Sent::KeyEvent(vkey)]);
        }
    }

    /// `Alt` 無しの `←` / `→` は従来どおりリストの既定（列移動）へ素通しする（#1037）。
    #[test]
    fn plain_arrows_still_pass_through() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT};
        for vkey in [VK_LEFT.0, VK_RIGHT.0] {
            let (consumed, sent) = press_in_list(key_msg, vkey);
            assert!(!consumed, "修飾なしの {vkey:#x} は素通しすべき");
            assert!(sent.is_empty());
        }
    }

    /// Alt を伴わない `WM_SYSKEYDOWN` は、Alt 束縛のあるキーでも横取りしない（#1037）。
    /// 単独の `F10` がこの形で届くため、`lParam` の `KF_ALTDOWN` を見ずに vkey だけで判定すると、
    /// 設定（#41）で `Alt+F10` を割り当てたときに単独 `F10` の既定動作まで消えてしまう。
    #[test]
    fn syskeydown_without_alt_context_is_not_intercepted() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT};
        for vkey in [VK_LEFT.0, VK_RIGHT.0] {
            let (consumed, sent) = press_in_list(syskey_msg_without_alt, vkey);
            assert!(!consumed, "Alt 非押下の {vkey:#x} は既定処理へ委ねるべき");
            assert!(sent.is_empty());
        }
    }

    /// 単独 / `Shift` 併用の `F10` は、**割当が無いかぎり**既定処理へ委ねる（#1575）。
    ///
    /// `F10` は Windows がメニューバー起動キーとして扱うため、`Alt` を押していなくても
    /// `WM_SYSKEYDOWN` で届く（`Shift+F10` も同じ。実測）。#1575 でこの帯にも完全一致レーンを
    /// 通したので「割り当てれば効く」ようになったが、**未割当のあいだはメニューバー起動と
    /// `Shift+F10` のコンテキストメニューを 1 ミリも損なわない**のが前提。ここが落ちるのは
    /// レーンの条件を緩めたとき（未束縛でも消費してしまい、F10 の既定動作だけが消える）。
    ///
    /// 逆向き（割り当てたら消費される）は実効表がプロセス全体で 1 つのため単体では見られない。
    /// レーン自体の性質は `binding::merge` 側、経路の疎通は実機検証で見ている。
    #[test]
    fn f10_is_left_to_the_menu_bar_while_unbound() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F10, VK_SHIFT};
        for shift in [false, true] {
            let main_hwnd = test_hwnd(1);
            let lv_hwnd = test_hwnd(2);
            let provider = RecordingProvider::new();
            provider.set_focus(lv_hwnd);
            provider.set_parent(lv_hwnd, main_hwnd);
            if shift {
                provider.set_key_state(VK_SHIFT.0 as i32, -1);
            }
            let mut state = create_test_state();
            let mut mock_lv = MockListView::new();
            mock_lv.handle = lv_hwnd;
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock_lv));
            let state_box = Box::new(state);
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );

            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));
            let consumed =
                unsafe { filter.process_keydown(&syskey_msg_without_alt(lv_hwnd, VK_F10.0)) };
            assert!(
                !consumed,
                "未割当の F10（shift={shift}）は既定処理へ委ねるべき"
            );
            assert!(provider.take_sent().is_empty());
        }
    }

    /// `Shift+Alt+←` は横取りしない（#1575。PR#1602 のレビュー指摘）。
    ///
    /// 既定表にあるのは `Alt+←` だけ。素通し集合のキーは `Alt` 段も**完全一致**で判定するので、
    /// `Shift` を足した段は未束縛のまま既定処理へ落ちる。#1575 以前は vkey 単位の Alt レーンが
    /// 拾い、転送先の修飾フォールバックで `Alt+←` と同じ履歴移動になっていた——`Alt+PageUp` を
    /// 割り当てたときに `Shift+Alt+PageUp` まで巻き込むのと同じ形。
    ///
    /// 素の `Alt+←` が効き続けることは `alt_arrows_are_forwarded_from_the_list_view` が見ている。
    #[test]
    fn shift_alt_arrow_is_not_intercepted() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT, VK_SHIFT};
        for vkey in [VK_LEFT.0, VK_RIGHT.0] {
            let main_hwnd = test_hwnd(1);
            let lv_hwnd = test_hwnd(2);
            let provider = RecordingProvider::new();
            provider.set_focus(lv_hwnd);
            provider.set_parent(lv_hwnd, main_hwnd);
            provider.set_key_state(VK_SHIFT.0 as i32, -1);
            let mut state = create_test_state();
            let mut mock_lv = MockListView::new();
            mock_lv.handle = lv_hwnd;
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock_lv));
            let state_box = Box::new(state);
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );

            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));
            let consumed = unsafe { filter.process_keydown(&syskey_msg(lv_hwnd, vkey)) };
            assert!(!consumed, "Shift+Alt+{vkey:#x} は既定処理へ委ねるべき");
            assert!(provider.take_sent().is_empty());
        }
    }

    /// Alt 束縛の無いキーの `WM_SYSKEYDOWN`（メニューバーのニーモニック等）は横取りしない。
    #[test]
    fn other_alt_keys_are_left_to_the_default_menu_handling() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F4, VK_MENU};
        for vkey in [VK_F.0, VK_F4.0, VK_MENU.0] {
            let (consumed, sent) = press_in_list(syskey_msg, vkey);
            assert!(!consumed, "Alt+{vkey:#x} は既定処理へ委ねるべき");
            assert!(sent.is_empty());
        }
    }

    /// `intercept_alt_isearch_with`（#1380）: 実効起動修飾に Alt を含む設定でだけ、`WM_SYSKEYDOWN`
    /// の英字を横取りする。グローバル [`binding::isearch_keys`] を差し替えられないので、
    /// 判定ヘルパーを直接叩く。
    #[test]
    fn alt_isearch_letters_are_intercepted_on_syskey() {
        use crate::presentation::keyboard::binding::{IncrementalSearchKeys, Modifiers};
        use crate::presentation::keyboard::constants::{KEY_F, KEY_K};

        let alt_keys = IncrementalSearchKeys {
            forward: Some(Modifiers {
                ctrl: false,
                shift: false,
                alt: true,
            }),
            backward: None,
        };
        assert!(
            intercept_alt_isearch_with(KEY_K, false, false, true, alt_keys, binding::Scope::List),
            "Alt 設定の Alt+K（alt_down）は横取りする"
        );

        let default_keys = IncrementalSearchKeys::default();
        assert!(
            !intercept_alt_isearch_with(
                KEY_F,
                false,
                false,
                true,
                default_keys,
                binding::Scope::List
            ),
            "既定設定（forward=Ctrl）の Alt+F はニーモニックを奪わない"
        );

        let alt_shift_keys = IncrementalSearchKeys {
            forward: None,
            backward: Some(Modifiers {
                ctrl: false,
                shift: true,
                alt: true,
            }),
        };
        assert!(
            intercept_alt_isearch_with(
                KEY_K,
                false,
                true,
                true,
                alt_shift_keys,
                binding::Scope::List
            ),
            "Alt+Shift 設定の Alt+Shift+K は横取りする"
        );

        assert!(
            !intercept_alt_isearch_with(KEY_K, false, false, false, alt_keys, binding::Scope::List),
            "alt_down=false（単独 F10 相当）では英字でも横取りしない"
        );
    }

    // ─── プレビューの検索バー（#1362） ────────────────────────────────────────

    /// 実 HWND を持つプレビューホストを載せた検証用の状態。
    ///
    /// 検索の入力欄は本物の EDIT で、当たり判定（`focus_kind`）が HWND の一致で効くため、
    /// モックでは経路を再現できない。message-only ウィンドウを親にして 1 つだけ立てる
    /// （`virtual_data_object` のテストと同じ流儀）。
    fn state_with_open_find_bar() -> (WindowState, HWND, HWND) {
        use crate::presentation::components::preview_host::{PreviewColors, PreviewContent};
        use crate::presentation::theme::{AccentColors, ColorTokens};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::w;

        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("message-only な親ウィンドウ");

        let colors =
            PreviewColors::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT), false);
        let mut host =
            crate::presentation::components::preview_host::PreviewHost::create(parent, colors)
                .expect("プレビューホスト");
        // 帯が開くのはテキストを映しているときだけ。
        host.set_content(PreviewContent::Text("foo bar".into()));
        host.open_find_for_test();
        let find_hwnd = host.find_input_hwnd_for_test().expect("検索の入力欄");

        let mut state = create_test_state();
        state.ui.ui_components.preview_host = Some(host);
        (state, parent, find_hwnd)
    }

    /// 検索の帯に居るあいだも `F3`（プレビューの開閉）と `F1`（ヘルプ）は効く（#1362）。
    ///
    /// この経路は**グローバル段より手前で早期 return する**ので、許可リスト（#906）を
    /// 自分で引かないと素通りしてしまう。実機ではペインを閉じられなくなる（`F3` の再検証で
    /// 実際に落ちた項目）。
    #[test]
    fn focus_independent_keys_still_work_inside_the_find_bar() {
        use crate::presentation::components::menu::{IDM_HELP_SHORTCUTS, IDM_VIEW_PREVIEW};
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F1, VK_F3};

        for (vkey, expected) in [(VK_F3.0, IDM_VIEW_PREVIEW), (VK_F1.0, IDM_HELP_SHORTCUTS)] {
            let main_hwnd = test_hwnd(1);
            let (state, parent, find_hwnd) = state_with_open_find_bar();
            let provider = RecordingProvider::new();
            provider.set_focus(find_hwnd);
            provider.set_parent(find_hwnd, main_hwnd);

            let state_box = Box::new(state);
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );
            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));
            let consumed = unsafe { filter.process_keydown(&key_msg(find_hwnd, vkey)) };

            assert!(consumed, "vkey={vkey:#x} は帯の中でも消費されるべき");
            assert_eq!(
                provider.take_sent(),
                vec![Sent::Command(expected)],
                "vkey={vkey:#x}"
            );
            drop(state_box);
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(parent);
            }
        }
    }

    /// 本文の EDIT にフォーカスがある状態（帯は閉じている）。`(状態, 親, 本文の HWND)`。
    fn state_with_text_body() -> (WindowState, HWND, HWND) {
        let (mut state, parent, _find) = state_with_open_find_bar();
        let host = state
            .ui
            .ui_components
            .preview_host
            .as_mut()
            .expect("ホスト");
        let body_hwnd = host.body_hwnd_for_test().expect("本文の EDIT");
        (state, parent, body_hwnd)
    }

    /// **`Alt+Shift+↓` はプレビュー本文のレーンへ届き、矩形の 1 歩として消費される**（#2050）。
    /// `Shift` 無しの `Alt+↓`（Omnibar ならドロップダウン、一覧なら束縛表）はこのレーンでは
    /// 素通し——`Alt+←` / `Alt+→` を `Shift` の有無で区別する約束の実証。
    #[test]
    fn alt_shift_arrow_reaches_the_preview_block_lane() {
        use crate::presentation::components::preview_host::NFPV_BLOCK_STEP;
        use crate::presentation::components::preview_host::block_selection::BlockStep;

        for (shift, expected) in [
            (
                true,
                (
                    true,
                    vec![Sent::Other(NFPV_BLOCK_STEP, BlockStep::Down.to_wparam())],
                ),
            ),
            (false, (false, vec![])),
        ] {
            let main_hwnd = test_hwnd(1);
            let (state, parent, body_hwnd) = state_with_text_body();
            let provider = RecordingProvider::new();
            provider.set_focus(body_hwnd);
            provider.set_parent(body_hwnd, main_hwnd);
            if shift {
                provider.press_shift();
            }

            let state_box = Box::new(state);
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );
            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));
            let consumed = unsafe { filter.process_keydown(&syskey_msg(body_hwnd, VK_DOWN.0)) };

            assert_eq!((consumed, provider.take_sent()), expected, "shift={shift}");
            drop(state_box);
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(parent);
            }
        }
    }

    /// 語の打鍵は帯へ渡る。許可リストを引く位置を誤って文字キーまで拾うと、ここが落ちる。
    ///
    /// `F` は一覧では未割当の空きキー、`/` は本文側で検索を開くキーで、どちらも帯の中では
    /// **ただの文字**でなければならない。
    #[test]
    fn typing_still_reaches_the_find_bar() {
        use crate::presentation::keyboard::constants::KEY_SLASH;

        for vkey in [VK_F.0, KEY_SLASH] {
            let main_hwnd = test_hwnd(1);
            let (state, parent, find_hwnd) = state_with_open_find_bar();
            let provider = RecordingProvider::new();
            provider.set_focus(find_hwnd);
            provider.set_parent(find_hwnd, main_hwnd);

            let state_box = Box::new(state);
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );
            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));
            let consumed = unsafe { filter.process_keydown(&key_msg(find_hwnd, vkey)) };

            assert!(!consumed, "vkey={vkey:#x} は入力欄へ渡すべき");
            assert!(provider.take_sent().is_empty(), "vkey={vkey:#x}");
            drop(state_box);
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(parent);
            }
        }
    }

    /// **フローティングの別窓（#1443）の中のキーは、主窓のプレビューのレーンへ届く。**
    ///
    /// 別窓は主窓の子ではないので、フォーカスの関門（`is_child(main, focus)`）だけだと素通しに
    /// なる。落ちる条件: `in_floating_preview` が抜ける（別窓では `F3`・送り・`/`・`Esc` が
    /// 一切効かない）か、`floating_window` を詰め忘れる（`→` が右ドックと同じ素通しに戻る）。
    /// 対照として、別窓を持たない状態では同じフォーカスのキーを処理しない。
    #[test]
    fn keys_inside_the_floating_preview_reach_the_preview_lane() {
        use crate::presentation::components::menu::IDM_PREVIEW_NEXT;
        use crate::presentation::components::preview_host::{
            PreviewColors, PreviewContent, PreviewHost,
        };
        use crate::presentation::components::preview_window::PreviewWindow;
        use crate::presentation::theme::{AccentColors, ColorTokens};
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_RIGHT;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
        };
        use windows::core::w;

        for floating in [true, false] {
            let owner = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    w!(""),
                    WS_OVERLAPPEDWINDOW,
                    -32000,
                    -32000,
                    400,
                    300,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .expect("オーナー");
            let colors =
                PreviewColors::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT), false);
            let mut host = PreviewHost::create(owner, colors).expect("プレビューホスト");
            host.set_content(PreviewContent::Meta {
                icon_path: None,
                title: "a.bin".into(),
                lines: vec![],
            });
            let window = PreviewWindow::create(
                owner,
                &mut host,
                RECT {
                    left: -32000,
                    top: -32000,
                    right: -31600,
                    bottom: -31700,
                },
                false,
                false,
            )
            .expect("別窓");

            let main_hwnd = test_hwnd(1);
            let provider = RecordingProvider::new();
            provider.set_focus(host.hwnd());
            if floating {
                provider.set_parent(host.hwnd(), window.hwnd());
            }
            let mut state = create_test_state();
            let host_hwnd = host.hwnd();
            state.ui.ui_components.preview_host = Some(host);
            state.ui.ui_components.preview_window = floating.then_some(window);
            let state_box = Box::new(state);
            provider.set_window_long_ptr(
                main_hwnd,
                GWLP_USERDATA.0,
                &*state_box as *const _ as isize,
            );
            let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));
            let consumed = unsafe { filter.process_keydown(&key_msg(host_hwnd, VK_RIGHT.0)) };

            if floating {
                assert!(consumed, "別窓の → は送りとして消費される");
                assert_eq!(provider.take_sent(), vec![Sent::Command(IDM_PREVIEW_NEXT)]);
            } else {
                assert!(!consumed, "主窓の外のフォーカスは素通し");
                assert!(provider.take_sent().is_empty());
            }
            drop(state_box);
            unsafe {
                let _ = DestroyWindow(owner);
            }
        }
    }

    // ===== 二段ストロークの 2 打目（#1351）=====

    /// 待ち中の打鍵の扱い: 修飾キーは待ちを保ち、一覧 / ツリーへの打鍵は転送、外は解除。
    #[test]
    fn pending_key_action_by_target_and_key() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            VK_CONVERT, VK_F4, VK_LCONTROL, VK_NUMLOCK, VK_OEM_AUTO, VK_OEM_ENLW, VK_PROCESSKEY,
            VK_SPACE,
        };
        for vk in [
            VK_CONTROL.0,
            VK_LCONTROL.0,
            VK_SHIFT.0,
            VK_MENU.0,
            VK_PROCESSKEY.0,
            VK_NUMLOCK.0,
            VK_CONVERT.0,
            VK_OEM_AUTO.0,
            VK_OEM_ENLW.0,
        ] {
            for in_view in [true, false] {
                assert_eq!(
                    pending_key_action(in_view, vk, false, false),
                    PendingKeyAction::Keep,
                    "{vk:#x}"
                );
            }
        }
        let act = pending_key_action;
        assert_eq!(act(true, VK_F.0, false, false), PendingKeyAction::Forward);
        assert_eq!(act(false, VK_F.0, false, false), PendingKeyAction::Cancel);
        // `Alt` 併用でも一般のキーは 2 打目。
        assert_eq!(act(true, VK_F.0, true, false), PendingKeyAction::Forward);
        // 1 打目の長押し（リピート）は待ちを保って捨てる。
        assert_eq!(act(true, VK_F.0, false, true), PendingKeyAction::Swallow);
        // `Alt+F4` / `Alt+Space` は待ちを解いて OS へ通す（予約キー）。`F4` 単独は 2 打目。
        assert_eq!(act(true, VK_F4.0, true, false), PendingKeyAction::Cancel);
        assert_eq!(act(true, VK_SPACE.0, true, false), PendingKeyAction::Cancel);
        assert_eq!(act(true, VK_F4.0, false, false), PendingKeyAction::Forward);
    }

    /// 1 打目の長押し（キーリピート）は後段へ流さない（PR#2345 のレビュー指摘）。`X` は既定で
    /// 束縛のあるキーなので、流すと一覧の横取りレーンが dispatch へ転送し、2 打目として待ちを
    /// 解いてしまう。判定の純関数だけでは、この後段への流出を検出できない。
    #[test]
    fn a_repeat_of_the_prefix_is_swallowed_and_keeps_waiting() {
        fn repeat_msg(hwnd: HWND, vkey: u16) -> MSG {
            MSG {
                lParam: LPARAM(1 << 30),
                ..key_msg(hwnd, vkey)
            }
        }
        let (consumed, sent, pending) = press_while_pending(true, repeat_msg, b'X' as u16, false);
        assert!(consumed, "リピートがコントロール既定へ落ちる");
        assert!(
            sent.is_empty(),
            "リピートが dispatch へ転送された: {sent:?}"
        );
        assert!(pending);
    }

    /// 待っている間の `Alt+F4` は飲み込まず、待ちを解いて既定処理（ウィンドウを閉じる）へ通す。
    #[test]
    fn alt_f4_while_pending_reaches_the_default_handling() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F4;
        let (consumed, sent, pending) = press_while_pending(true, syskey_msg, VK_F4.0, false);
        assert!(!consumed, "Alt+F4 を消費するとウィンドウを閉じられない");
        assert!(sent.is_empty());
        assert!(!pending);
    }

    /// リストにフォーカスがあり 2 打目を待っている状態で `MSG` を通し、
    /// `(消費したか, 送信記録, まだ待っているか)` を返す。
    fn press_while_pending(
        focus_in_list: bool,
        msg: fn(HWND, u16) -> MSG,
        vkey: u16,
        shift: bool,
    ) -> (bool, Vec<Sent>, bool) {
        use crate::presentation::keyboard::binding::{Chord, Scope};
        let main_hwnd = test_hwnd(1);
        let lv_hwnd = test_hwnd(2);
        let provider = RecordingProvider::new();
        let focus = if focus_in_list { lv_hwnd } else { main_hwnd };
        provider.set_focus(focus);
        provider.set_parent(lv_hwnd, main_hwnd);
        if shift {
            provider.set_key_state(VK_SHIFT.0 as i32, -1);
        }

        let mut state = create_test_state();
        let mut mock_lv = MockListView::new();
        mock_lv.handle = lv_hwnd;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock_lv));
        state.ui.pending_prefix.set(Some(
            crate::presentation::windows::window_state::PendingPrefix {
                chord: Chord {
                    key: b'X' as u16,
                    ctrl: false,
                    shift: false,
                    alt: false,
                },
                scope: Scope::List,
            },
        ));

        let state_box = Box::new(state);
        provider.set_window_long_ptr(main_hwnd, GWLP_USERDATA.0, &*state_box as *const _ as isize);
        let filter = KeyEventFilter::new_with_provider(main_hwnd, Box::new(provider.clone()));

        let consumed = unsafe { filter.process_keydown(&msg(focus, vkey)) };
        let still_pending = state_box.ui.pending_prefix.get().is_some();
        (consumed, provider.take_sent(), still_pending)
    }

    /// 素通し集合のキー（`↓`）も 2 打目としては転送する。待っていなければコントロール既定へ
    /// 素通しされるキー（`test_navigation_keys_pass_through`）なので、ここを外すと二段の 2 打目に
    /// 矢印が使えず、打っても一覧のカーソルが動くだけになる。
    #[test]
    fn pending_prefix_forwards_a_pass_through_key() {
        let (consumed, sent, pending) = press_while_pending(true, key_msg, VK_DOWN.0, false);
        assert!(consumed);
        assert_eq!(sent, vec![Sent::KeyEvent(VK_DOWN.0)]);
        assert!(pending, "待ちを取り出すのは dispatch の仕事");
    }

    /// グローバル段より手前で拾う: `Shift+Q`（クラウド管理を直接 `WM_COMMAND` で開く）が
    /// 2 打目ならコマンドは送らず、キーとして dispatch へ回す。
    #[test]
    fn pending_prefix_is_taken_before_the_global_stage() {
        const VK_Q: u16 = b'Q' as u16;
        let (consumed, sent, _) = press_while_pending(true, key_msg, VK_Q, true);
        assert!(consumed);
        assert_eq!(sent, vec![Sent::KeyEvent(VK_Q)]);
    }

    /// `Alt` 併用の 2 打目（`WM_SYSKEYDOWN`）も転送する。Alt 束縛の無いキーは待っていなければ
    /// メニューのニーモニックへ素通しされる。
    #[test]
    fn pending_prefix_forwards_an_alt_second_stroke() {
        let (consumed, sent, _) = press_while_pending(true, syskey_msg, VK_F.0, false);
        assert!(consumed);
        assert_eq!(sent, vec![Sent::KeyEvent(VK_F.0)]);
    }

    /// 修飾キーの押し下げ（`Ctrl+K` の `Ctrl`）では待ちが解けない。
    #[test]
    fn modifier_down_keeps_the_pending_prefix() {
        let (_, sent, pending) = press_while_pending(true, key_msg, VK_CONTROL.0, false);
        assert!(pending);
        assert!(!sent.contains(&Sent::KeyEvent(VK_CONTROL.0)));
    }

    /// 一覧 / ツリーの外への打鍵は待ちを解き、通常の処理（ここではグローバル段の `Tab`）へ流す。
    #[test]
    fn a_key_outside_the_views_cancels_the_pending_prefix() {
        let (consumed, sent, pending) = press_while_pending(false, key_msg, VK_TAB.0, false);
        assert!(!pending, "アドレスバー等へ打った文字が 2 打目になる");
        assert!(consumed);
        assert_eq!(
            sent,
            vec![Sent::KeyEvent(VK_TAB.0)],
            "通常の Tab 処理が走らない"
        );
    }
}
