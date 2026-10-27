use super::{KeyHandler, KeyboardStateProvider};
use crate::presentation::keyboard::binding;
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
        // かつてはこの手前に `Shift+Q`（クラウド管理）の直書きがあった。#2585 で `Shift`+英字を
        // インクリメンタルサーチの正方向へ明け渡したので撤去した（コマンドはネットワークメニューと
        // コマンドパレットに残り、`[keybindings]` で割り当て直せる）。

        // 束縛テーブルのうち「テキスト入力中でも効かせる」コマンド（#906 のショートカット一覧）。
        // chord は固定で持たず表から引くので、#41 で再割当しても追随する。ここで拾うのは、
        // フォーカス判定より手前でないとアドレスバーや Omnibar の各モードで専用ハンドラーに
        // 消費され、束縛テーブルまで届かないため。
        let chord = binding::Chord {
            key: vkey,
            ctrl: ctrl_pressed,
            shift: provider.get_key_state(0x10) < 0,
            alt: provider.get_key_state(VK_MENU.0 as i32) < 0,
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
        KEY_1, KEY_2, KEY_3, KEY_4, KEY_A, KEY_K, KEY_Q, KEY_Z,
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
            // --- かつて固定コマンドを送っていたキー ---
            (
                KEY_Q,
                false,
                true,
                From::Other,
                Outcome::PassThrough,
                "Shift+Q は #2585 でクラウド管理の直書きを撤去した（入力欄では大文字の Q、\
                 一覧ではインクリメンタルサーチの起動キー）",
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

    /// 修飾 + 英字はグローバル段がどの文字も消費しない（#895）。`Shift`+英字は入力欄の大文字と
    /// インクリメンタルサーチの起動（#2585）、`Ctrl`+英字は一覧 / ツリーの束縛（`Ctrl` レーン）が
    /// 受け持つ。グローバル段が拾うのはファンクションキーの許可リストだけ。
    #[test]
    fn modified_alpha_is_never_consumed_globally() {
        for vkey in KEY_A..=KEY_Z {
            for (ctrl, shift) in [(true, false), (true, true), (false, true)] {
                assert_eq!(
                    press(vkey, ctrl, shift, From::ListView),
                    Outcome::PassThrough,
                    "{}{}{} をグローバル段が消費している",
                    if ctrl { "Ctrl+" } else { "" },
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
        for key in [KEY_K, KEY_Q, VK_SPACE.0, VK_HOME.0] {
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
}
