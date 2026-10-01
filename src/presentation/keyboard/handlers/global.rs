use super::{KeyHandler, KeyboardStateProvider};
use crate::presentation::components::menu::IDM_CLOUD_MANAGE;
use crate::presentation::keyboard::binding;
use crate::presentation::keyboard::constants::KEY_Q;
use crate::presentation::windows::main_window::app_message::send_key_event_via;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_F4, VK_INSERT, VK_MENU, VK_NEXT, VK_PRIOR, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{MSG, WM_COMMAND};

pub struct GlobalKeyHandler {
    main_hwnd: HWND,
}

impl GlobalKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }
}

/// `Shift+Q` がインクリメンタルサーチの起動キーに重なっているか（#1380）。
///
/// グローバル [`binding::isearch_keys`] はプロセスで 1 つの値で、テストから差し替えると並行する他のテストへ漏れるため、
/// 実効起動修飾 `keys` を引数に取る純関数版で切り出してある。
fn shift_q_overlaps_isearch_with(
    shift_pressed: bool,
    alt_pressed: bool,
    keys: binding::IncrementalSearchKeys,
) -> bool {
    keys.direction(binding::Chord {
        key: KEY_Q,
        ctrl: false,
        shift: shift_pressed,
        alt: alt_pressed,
    })
    .is_some()
}

/// 打鍵の送り先が一覧（各ペインのアクティブタブ）かツリーなら、その束縛表の scope（#1351）。
fn view_scope_of(
    state: &WindowState,
    hwnd: windows::Win32::Foundation::HWND,
) -> Option<binding::Scope> {
    let is_list = state
        .ui
        .pane_manager
        .panes
        .iter()
        .filter_map(|pane| pane.active_tab().list_view.as_ref())
        .any(|lv| lv.get_handle() == hwnd);
    if is_list {
        return Some(binding::Scope::List);
    }
    let is_tree = state
        .ui
        .tree_view_state
        .view
        .as_ref()
        .is_some_and(|tv| tv.get_handle() == hwnd);
    is_tree.then_some(binding::Scope::Tree)
}

impl KeyHandler for GlobalKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // Shift+Q → クラウドストレージ接続先の管理ダイアログ。
        // ただし `Shift+Q` がインクリメンタルサーチの起動キーに重なる設定（#1380）では道を
        // 譲り、後段の一覧 / ツリーハンドラーへ落としてサーチを起動させる。
        let shift_pressed = provider.get_key_state(0x10) < 0;
        let alt_pressed_for_isearch = provider.get_key_state(VK_MENU.0 as i32) < 0;
        if vkey == KEY_Q
            && shift_pressed
            && !ctrl_pressed
            && !shift_q_overlaps_isearch_with(
                shift_pressed,
                alt_pressed_for_isearch,
                binding::isearch_keys(),
            )
        {
            provider.send_message(
                self.main_hwnd,
                WM_COMMAND,
                WPARAM(IDM_CLOUD_MANAGE),
                LPARAM(0),
            );
            return true;
        }

        // 束縛テーブルのうち「テキスト入力中でも効かせる」コマンド（#906 のショートカット一覧）。
        // 上の `Shift+Q` と違い chord は固定で持たず表から引くので、#41 で再割当しても
        // 追随する。ここで拾うのは、フォーカス判定より手前でないとアドレスバーや Omnibar の
        // 各モードで専用ハンドラーに消費され、束縛テーブルまで届かないため。
        let chord = binding::Chord {
            key: vkey,
            ctrl: ctrl_pressed,
            shift: shift_pressed,
            alt: alt_pressed_for_isearch,
        };
        // 一覧 / ツリーからの打鍵はそのビューの scope で引き、二段ストロークのプレフィックスには
        // 譲る（#1351。譲らないと `Shift+F1 K` の 1 打目が修飾フォールバックで F1 のヘルプになる）。
        // 入力欄に居るときは、戻る先のペインの割当で引く（文脈別の節で分割された束縛）。
        let command = match view_scope_of(state, message.hwnd) {
            Some(scope) => binding::focus_independent_command_in_view(chord, scope),
            None => binding::focus_independent_command_for(
                chord,
                state.ui.layout_state.last_focused_pane.binding_scope(),
            ),
        };
        if let Some(id) = command {
            provider.send_message(self.main_hwnd, WM_COMMAND, WPARAM(id), LPARAM(0));
            return true;
        }

        // Tab キーの処理
        if vkey == VK_TAB.0 {
            send_key_event_via(provider, self.main_hwnd, vkey);
            return true;
        }

        // 1, 2, 3 キーによるビュー操作 (リストビューフォーカス時のみ)
        //
        // `4`（アドレスバーへフォーカス）は #1526 で既定割当を手放したのでここからも外した。
        // 束縛テーブル由来の横取り（`intercept_in_view`）と違いこの条件はハードコードなので、
        // 残すと未束縛の `4` をグローバル段が飲み込み続け、無反応キーになる。
        if vkey == 0x31 || vkey == 0x32 || vkey == 0x33 {
            let mut active_list_views = Vec::new();
            for pane in &state.ui.pane_manager.panes {
                if let Some(lv) = &pane.active_tab().list_view {
                    active_list_views.push(lv.get_handle());
                }
            }
            if active_list_views.contains(&message.hwnd) {
                send_key_event_via(provider, self.main_hwnd, vkey);
                return true;
            }
        }

        // タブ操作ショートカット (Ctrl + Insert, Ctrl + F4, Ctrl + PageUp, Ctrl + PageDown)
        if ctrl_pressed
            && (vkey == VK_INSERT.0 || vkey == VK_F4.0 || vkey == VK_PRIOR.0 || vkey == VK_NEXT.0)
        {
            send_key_event_via(provider, self.main_hwnd, vkey);
            return true;
        }

        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::menu::IDM_HELP_SHORTCUTS;
    use crate::presentation::keyboard::constants::{
        KEY_1, KEY_2, KEY_3, KEY_4, KEY_A, KEY_K, KEY_Z,
    };
    use crate::presentation::keyboard::handlers::test_support::{
        Outcome, RecordingProvider, key_msg, outcome_of, test_hwnd,
    };
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockListView;
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_F11;

    /// メッセージの送信元。`1`〜`3` はリストビュー由来のときだけ横取りされる。
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum From {
        ListView,
        Other,
    }

    fn press(vkey: u16, ctrl: bool, shift: bool, from: From) -> Outcome {
        let main_hwnd = test_hwnd(1);
        let list_hwnd = test_hwnd(2);
        let other_hwnd = test_hwnd(9);

        let mut state = create_test_state();
        let mut list_view = MockListView::new();
        list_view.handle = list_hwnd;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(list_view));

        let provider = RecordingProvider::new();
        if shift {
            provider.press_shift();
        }
        let handler = GlobalKeyHandler::new(main_hwnd);
        let msg = key_msg(
            match from {
                From::ListView => list_hwnd,
                From::Other => other_hwnd,
            },
            vkey,
        );
        let consumed = handler.handle(vkey, ctrl, &state, &msg, &provider);
        outcome_of(consumed, provider.take_sent())
    }

    /// 表の 1 行: `(vkey, ctrl, shift, 送信元, 期待する振り分け, 説明)`。
    type Case = (u16, bool, bool, From, Outcome, &'static str);

    /// フォーカスに依らず先に走るグローバル段の振り分け表（#895）。
    /// 通らなかったキーは `false` を返してフォーカス別ハンドラーへ落ちる。
    #[test]
    fn global_key_routing_table() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F1, VK_F5};

        let cases: &[Case] = &[
            // --- テーブルを経由せず固定コマンドを送るキー ---
            (
                KEY_Q,
                false,
                true,
                From::Other,
                Outcome::Command(IDM_CLOUD_MANAGE),
                "Shift+Q = クラウド管理",
            ),
            (
                KEY_Q,
                false,
                false,
                From::Other,
                Outcome::PassThrough,
                "単独 Q は束縛テーブル側（登録フォルダートグル）へ落とす",
            ),
            (
                KEY_Q,
                true,
                true,
                From::Other,
                Outcome::PassThrough,
                "Ctrl 併用は除外（Ctrl+英字はインクリメンタルサーチの予約）",
            ),
            (
                VK_F11.0,
                false,
                false,
                From::Other,
                Outcome::PassThrough,
                "F11 はこの段で固定処理しない（#1531 でプレビュー切替は F3 の通常束縛へ移り、\
                 F11 は予約も割当も無い状態になった）",
            ),
            // ショートカット一覧（#906）。フォーカスがどこでも（＝リストビュー由来でなくても）
            // グローバル段で拾う。アドレスバー / Omnibar では専用ハンドラーに消費されて
            // 束縛テーブルまで届かないため、ここで拾わないと開けない。
            (
                VK_F1.0,
                false,
                false,
                From::Other,
                Outcome::Command(IDM_HELP_SHORTCUTS),
                "F1 = ショートカット一覧（入力欄にフォーカスがあっても効く）",
            ),
            (
                VK_F1.0,
                true,
                true,
                From::Other,
                Outcome::Command(IDM_HELP_SHORTCUTS),
                "修飾フォールバックで Ctrl+Shift+F1 も同じコマンドへ",
            ),
            // --- メインウィンドウへ転送するキー ---
            (
                VK_TAB.0,
                false,
                false,
                From::Other,
                Outcome::Forward(VK_TAB.0),
                "Tab = ペイン間フォーカス移動",
            ),
            (
                KEY_1,
                false,
                false,
                From::ListView,
                Outcome::Forward(KEY_1),
                "1 = 単一ペイン（リストビュー由来のときのみ）",
            ),
            (
                KEY_3,
                false,
                false,
                From::ListView,
                Outcome::Forward(KEY_3),
                "3 = フォルダーツリー切り替え（数字段の端）",
            ),
            (
                KEY_4,
                false,
                false,
                From::ListView,
                Outcome::PassThrough,
                "4 は #1526 で既定割当を失ったのでグローバル段では拾わない",
            ),
            (
                KEY_1,
                false,
                false,
                From::Other,
                Outcome::PassThrough,
                "リストビュー以外からの 1 はグローバル段では拾わない",
            ),
            // --- タブ操作は Ctrl 併用が条件 ---
            (
                VK_INSERT.0,
                true,
                false,
                From::Other,
                Outcome::Forward(VK_INSERT.0),
                "Ctrl+Insert = タブ追加",
            ),
            (
                VK_F4.0,
                true,
                false,
                From::Other,
                Outcome::Forward(VK_F4.0),
                "Ctrl+F4 = タブを閉じる",
            ),
            (
                VK_PRIOR.0,
                true,
                false,
                From::Other,
                Outcome::Forward(VK_PRIOR.0),
                "Ctrl+PageUp = 前のタブ",
            ),
            (
                VK_NEXT.0,
                true,
                false,
                From::Other,
                Outcome::Forward(VK_NEXT.0),
                "Ctrl+PageDown = 次のタブ",
            ),
            (
                VK_INSERT.0,
                false,
                false,
                From::Other,
                Outcome::PassThrough,
                "単独 Insert はグローバル段では拾わない",
            ),
            (
                VK_PRIOR.0,
                false,
                false,
                From::ListView,
                Outcome::PassThrough,
                "単独 PageUp はコントロールのページ移動へ",
            ),
            // --- グローバル段に無いキーはフォーカス別ハンドラーへ落ちる ---
            (
                KEY_K,
                false,
                false,
                From::ListView,
                Outcome::PassThrough,
                "通常のコマンドキーは per-control ハンドラーの担当",
            ),
            (
                VK_F5.0,
                false,
                false,
                From::ListView,
                Outcome::PassThrough,
                "F5（更新）もグローバル段には無く、束縛テーブル側（per-control ハンドラー）の担当",
            ),
        ];

        for (vkey, ctrl, shift, from, expected, why) in cases {
            let got = press(*vkey, *ctrl, *shift, *from);
            assert_eq!(
                got, *expected,
                "vkey={vkey:#x} ctrl={ctrl} shift={shift} from={from:?}: {why}"
            );
        }
    }

    /// Ctrl+英字はインクリメンタルサーチの予約なので、グローバル段はどの文字も消費しない（#895）。
    /// `Q` だけは `Shift+Q`（クラウド管理）を持つが、Ctrl 併用時は除外される。
    #[test]
    fn ctrl_alpha_is_never_consumed_globally() {
        for vkey in KEY_A..=KEY_Z {
            for shift in [false, true] {
                assert_eq!(
                    press(vkey, true, shift, From::ListView),
                    Outcome::PassThrough,
                    "Ctrl+{}{} をグローバル段が消費している",
                    if shift { "Shift+" } else { "" },
                    char::from(vkey as u8)
                );
            }
        }
    }

    /// グローバル段が束縛テーブルから拾うのは [`FOCUS_INDEPENDENT_COMMANDS`] だけ（#906 / #1362）。
    ///
    /// 他のファンクションキー束縛（`F2` = その場編集 / `F5` = 更新）までここで拾ってしまうと、
    /// アドレスバーでパスを打っている最中に一覧が動いたり編集が始まったりする。フォーカス別
    /// ハンドラーへ落ちる（＝リスト / ツリーでだけ効く）ことを固定する。
    ///
    /// **`F3`（プレビューの開閉）は #1362 で許可リストへ移った**ので、ここでは拾われる側。
    /// プレビュー自身がフォーカスを持てるようになり、そこに居ると閉じられなくなったため。
    ///
    /// [`FOCUS_INDEPENDENT_COMMANDS`]: crate::presentation::keyboard::binding::FOCUS_INDEPENDENT_COMMANDS
    #[test]
    fn only_the_allowlisted_commands_are_taken_globally() {
        use crate::presentation::components::menu::IDM_VIEW_PREVIEW;
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F2, VK_F3, VK_F5};
        for vkey in [VK_F2.0, VK_F5.0] {
            assert_eq!(
                press(vkey, false, false, From::ListView),
                Outcome::PassThrough,
                "vkey={vkey:#x} はフォーカス別ハンドラーの担当"
            );
        }
        assert_eq!(
            press(VK_F3.0, false, false, From::ListView),
            Outcome::Command(IDM_VIEW_PREVIEW),
            "F3 はフォーカスに依らずグローバル段で拾う（#1362）"
        );
    }

    /// 一覧を文字キーへ再割当しても、入力欄の打鍵は奪わない（#906）。
    ///
    /// [`focus_independent_command_for`] はファンクションキーに限っているので、`K` のような
    /// 文字キーはグローバル段を素通りしてフォーカス別ハンドラーへ落ちる。ここが緩むと、
    /// `[keybindings]` で `"K" = "shortcuts_help"` と書いた利用者がアドレスバーに `K` を
    /// 打てなくなる。
    ///
    /// [`focus_independent_command_for`]: crate::presentation::keyboard::binding::focus_independent_command_for
    #[test]
    fn character_keys_never_reach_the_global_allowlist() {
        use crate::presentation::keyboard::binding::{Chord, Scope, focus_independent_command_for};
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_HOME, VK_SPACE};
        for key in [KEY_K, KEY_Z, VK_SPACE.0, VK_HOME.0] {
            assert_eq!(
                focus_independent_command_for(
                    Chord {
                        key,
                        ctrl: false,
                        shift: false,
                        alt: false,
                    },
                    Scope::List
                ),
                None,
                "key={key:#x} はグローバル段で拾わない"
            );
        }
    }

    /// `2` もリストビュー由来のときだけ転送される（表の代表 2 件と同じ規則）。
    ///
    /// 横取りするのは表示モードの `1`〜`3` だけ。`4` は #1526 で既定割当を手放したので、
    /// 送信元に関わらずフォーカス別ハンドラーへ落ちる（この条件は束縛テーブルから導出されない
    /// ハードコードなので、ここで固定しないと無反応キーとして飲み込まれ続ける）。
    #[test]
    fn view_mode_digits_require_list_view_origin() {
        for vkey in [KEY_1, KEY_2, KEY_3] {
            assert_eq!(
                press(vkey, false, false, From::ListView),
                Outcome::Forward(vkey)
            );
            assert_eq!(press(vkey, false, false, From::Other), Outcome::PassThrough);
        }
        for from in [From::ListView, From::Other] {
            assert_eq!(press(KEY_4, false, false, from), Outcome::PassThrough);
        }
    }

    /// `Shift+Q` はインクリメンタルサーチの起動キーに重なる設定（#1380）では道を譲る。
    ///
    /// グローバル [`binding::isearch_keys`] を差し替えられないので、判定ヘルパー
    /// [`shift_q_overlaps_isearch_with`] を直接叩く（実経路は既定設定分だけ [`press`] で見る）。
    #[test]
    fn shift_q_yields_to_isearch_when_shift_is_the_modifier() {
        use crate::presentation::keyboard::binding::{IncrementalSearchKeys, Modifiers};

        let shift_keys = IncrementalSearchKeys {
            forward: Some(Modifiers {
                ctrl: false,
                shift: true,
                alt: false,
            }),
            backward: None,
        };
        assert!(
            shift_q_overlaps_isearch_with(true, false, shift_keys),
            "Shift 設定では Shift+Q がサーチ起動キーへ重なる"
        );

        let default_keys = IncrementalSearchKeys::default();
        assert!(
            !shift_q_overlaps_isearch_with(true, false, default_keys),
            "既定設定（forward=Ctrl）では Shift+Q は重ならない"
        );

        // 既定設定での実経路: 従来どおり Shift+Q はクラウド管理へ送られる。
        assert_eq!(
            press(KEY_Q, false, true, From::Other),
            Outcome::Command(IDM_CLOUD_MANAGE),
            "既定設定では従来どおり Shift+Q でクラウド管理が開く"
        );
    }
}
