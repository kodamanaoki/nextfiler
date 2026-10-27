use super::{KeyHandler, KeyboardStateProvider, shift_pressed};
use crate::presentation::keyboard::binding::Scope;
use crate::presentation::windows::main_window::app_message::send_key_event_via;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_MENU;
use windows::Win32::UI::WindowsAndMessaging::MSG;

pub struct TreeViewKeyHandler {
    main_hwnd: HWND,
}

impl TreeViewKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }

    fn is_tree_navigation_key(&self, vkey: u16) -> bool {
        crate::presentation::keyboard::key_mapping::is_tree_navigation_key(vkey)
    }

    fn should_handle_as_command(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        shift_pressed: bool,
        alt_pressed: bool,
        is_alpha: bool,
        is_searching: bool,
    ) -> bool {
        crate::presentation::keyboard::key_mapping::should_handle_in_list_view(
            vkey,
            ctrl_pressed,
            shift_pressed,
            alt_pressed,
            is_alpha,
            is_searching,
            crate::presentation::keyboard::binding::Scope::Tree,
        )
    }
}

impl KeyHandler for TreeViewKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // デフォルト挙動（展開・選択）を優先する。完全一致の割当があるときだけ横取りへ回すのは
        // リストと同じ（#1575）。`scope` が違うので、`Left` を一覧用コマンドへ割り当てても
        // ツリーの折りたたみは生き残る。
        if self.is_tree_navigation_key(vkey) {
            // 検索中の `↑`/`↓`（修飾なし）は、該当の移動（#2293）としてメインウィンドウへ
            // 転送する——コントロール既定のカーソル移動より優先する（`ListViewKeyHandler` と
            // 同じ分岐）。
            if state.ui.search_state.is_searching
                && crate::presentation::keyboard::search::forwards_during_search(
                    vkey,
                    ctrl_pressed,
                    shift_pressed(provider),
                    false,
                )
            {
                send_key_event_via(provider, self.main_hwnd, vkey);
                return true;
            }
            if crate::presentation::keyboard::key_mapping::intercept_pass_through_key(
                vkey,
                ctrl_pressed,
                shift_pressed(provider),
                // WM_KEYDOWN 経路には Alt 併用キーが来ない（あちらは WM_SYSKEYDOWN）。
                false,
                Scope::Tree,
            ) {
                send_key_event_via(provider, self.main_hwnd, vkey);
                return true;
            }
            return false;
        }

        let is_alpha = (0x41..=0x5A).contains(&vkey);
        // インクリメンタルサーチの起動修飾が Alt を含む設定（#1380）でも判定できるよう、
        // ここで Alt 押下も読んで渡す（`GlobalKeyHandler::handle` と同じ書き方）。
        let alt_pressed = provider.get_key_state(VK_MENU.0 as i32) < 0;
        if self.should_handle_as_command(
            vkey,
            ctrl_pressed,
            shift_pressed(provider),
            alt_pressed,
            is_alpha,
            state.ui.search_state.is_searching,
        ) {
            send_key_event_via(provider, self.main_hwnd, message.wParam.0 as u16);
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::keyboard::constants::*;
    use crate::presentation::keyboard::handlers::test_support::{
        Outcome, RecordingProvider, key_msg, outcome_of, test_hwnd,
    };
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F5, VK_F7, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN,
        VK_RIGHT, VK_SPACE, VK_UP,
    };

    /// 検索中の `↑`/`↓`（修飾なし）は、ツリーにフォーカスがあっても該当移動として転送する
    /// （#2293 セルフレビュー medium）。検索していなければ従来どおり素通し。`Shift+↓`
    /// （範囲選択）は検索中でも素通しのまま（`list_view` の
    /// `search_arrow_keys_are_forwarded_only_when_searching_and_unmodified` と対）。
    #[test]
    fn search_arrow_keys_are_forwarded_only_when_searching_and_unmodified() {
        let cases: &[(u16, bool, bool, Outcome, &str)] = &[
            (
                VK_UP.0,
                false,
                true,
                Outcome::Forward(VK_UP.0),
                "検索中の↑は該当移動へ転送",
            ),
            (
                VK_DOWN.0,
                false,
                true,
                Outcome::Forward(VK_DOWN.0),
                "検索中の↓は該当移動へ転送",
            ),
            (
                VK_UP.0,
                false,
                false,
                Outcome::PassThrough,
                "検索していなければ従来どおり素通し",
            ),
            (
                VK_DOWN.0,
                false,
                false,
                Outcome::PassThrough,
                "検索していなければ従来どおり素通し",
            ),
        ];

        for (vkey, ctrl, is_searching, expected, why) in cases {
            let got = press(*vkey, *ctrl, *is_searching);
            assert_eq!(
                got, *expected,
                "vkey={vkey:#x} ctrl={ctrl} searching={is_searching}: {why}"
            );
        }
    }

    /// 検索中でも `Shift+↓`（範囲選択）は素通しのまま（修飾なしだけが転送対象）。
    #[test]
    fn search_down_with_shift_stays_pass_through_while_searching() {
        let main_hwnd = test_hwnd(1);
        let tree_hwnd = test_hwnd(2);
        let mut state = create_test_state();
        state.ui.search_state.is_searching = true;
        let provider = RecordingProvider::new();
        provider.press_shift();
        let handler = TreeViewKeyHandler::new(main_hwnd);
        let msg = key_msg(tree_hwnd, VK_DOWN.0);
        let got = outcome_of(
            handler.handle(VK_DOWN.0, false, &state, &msg, &provider),
            provider.take_sent(),
        );
        assert_eq!(
            got,
            Outcome::PassThrough,
            "検索中でも Shift+↓ は範囲選択のまま素通しする"
        );
    }

    /// ツリーにフォーカスがある状態でキー 1 打を通す。
    fn press(vkey: u16, ctrl: bool, is_searching: bool) -> Outcome {
        let main_hwnd = test_hwnd(1);
        let tree_hwnd = test_hwnd(3);
        let mut state = create_test_state();
        state.ui.search_state.is_searching = is_searching;

        let provider = RecordingProvider::new();
        let handler = TreeViewKeyHandler::new(main_hwnd);
        let msg = key_msg(tree_hwnd, vkey);
        let consumed = handler.handle(vkey, ctrl, &state, &msg, &provider);
        outcome_of(consumed, provider.take_sent())
    }

    /// [`press`] の `Shift` 押下版（`ctrl` を併せて指定できる）。
    fn press_shifted(vkey: u16, ctrl: bool, is_searching: bool) -> Outcome {
        let main_hwnd = test_hwnd(1);
        let view_hwnd = test_hwnd(3);
        let mut state = create_test_state();
        state.ui.search_state.is_searching = is_searching;

        let provider = RecordingProvider::new();
        provider.press_shift();
        let handler = TreeViewKeyHandler::new(main_hwnd);
        let msg = key_msg(view_hwnd, vkey);
        let consumed = handler.handle(vkey, ctrl, &state, &msg, &provider);
        outcome_of(consumed, provider.take_sent())
    }

    /// 同じ [`crate::presentation::keyboard::key_mapping::should_handle_in_list_view`] を使うが、
    /// 素通しさせる集合（`is_tree_navigation_key`）とフォールスルーの扱いがリストと異なる（#895）。
    #[test]
    fn tree_view_key_routing_table() {
        // (vkey, ctrl, 検索中, 期待, 説明)
        let cases: &[(u16, bool, bool, Outcome, &str)] = &[
            // --- ツリーの既定（展開・選択・ページ移動）を優先 ---
            (VK_UP.0, false, false, Outcome::PassThrough, "↑ は選択移動"),
            (
                VK_DOWN.0,
                false,
                false,
                Outcome::PassThrough,
                "↓ は選択移動",
            ),
            (VK_LEFT.0, false, false, Outcome::PassThrough, "← は折畳み"),
            (VK_RIGHT.0, false, false, Outcome::PassThrough, "→ は展開"),
            (
                VK_PRIOR.0,
                false,
                false,
                Outcome::PassThrough,
                "PageUp は 1 ページ移動",
            ),
            (
                VK_NEXT.0,
                false,
                false,
                Outcome::PassThrough,
                "PageDown も同様",
            ),
            (
                VK_RETURN.0,
                false,
                false,
                Outcome::PassThrough,
                "Enter はツリー側へ渡す（リストの is_navigation_key と違い、束縛も無いので結果的に素通し）",
            ),
            // --- 束縛テーブルにコマンドを持つキーは転送 ---
            (
                KEY_K,
                false,
                false,
                Outcome::Forward(KEY_K),
                "K = 新規フォルダー（フォーカス非依存）",
            ),
            (
                VK_DELETE.0,
                false,
                false,
                Outcome::Forward(VK_DELETE.0),
                "Delete = 削除",
            ),
            (
                KEY_I,
                false,
                false,
                Outcome::Forward(KEY_I),
                "I はツリーでは別コマンドへ解決される（振り分けは dispatch 側）",
            ),
            (
                KEY_E,
                false,
                false,
                Outcome::Forward(KEY_E),
                "List 専用の E も横取りは共通（転送先で未束縛＝握り潰し）",
            ),
            (
                VK_SPACE.0,
                false,
                false,
                Outcome::Forward(VK_SPACE.0),
                "Space も横取りは共通",
            ),
            (
                VK_F5.0,
                false,
                false,
                Outcome::Forward(VK_F5.0),
                "F5 = 最新の情報に更新（フォーカス非依存, #1044）",
            ),
            (
                VK_ESCAPE.0,
                false,
                false,
                Outcome::Forward(VK_ESCAPE.0),
                "Esc は特殊段へ転送",
            ),
            // --- インクリメンタルサーチ ---
            (
                KEY_F,
                true,
                false,
                Outcome::PassThrough,
                "未割当の Ctrl+英字はインクリメンタルサーチを始めず、素の英字と同じ未束縛の扱い（#2585。開始は Shift+英字）",
            ),
            (
                KEY_B,
                true,
                false,
                Outcome::Forward(KEY_B),
                "Ctrl+B は束縛あり（登録フォルダー、#2585 で Shift+L から退避。Any スコープ）なので転送",
            ),
            (
                KEY_F,
                false,
                true,
                Outcome::Forward(KEY_F),
                "検索中の英字は照合語へ追加",
            ),
            // --- 未束縛キー ---
            (
                KEY_F,
                false,
                false,
                Outcome::PassThrough,
                "未束縛の英字はツリーへ素通しする（リストと違い消費しない）",
            ),
            (
                KEY_W,
                false,
                false,
                Outcome::PassThrough,
                "#1525 で束縛を手放した W もツリーでは素通し（ツリーは英字を扱わず何も起きない、#2348）",
            ),
            (
                VK_END.0,
                false,
                false,
                Outcome::PassThrough,
                "End も同様に素通しし、ツリーの既定（末尾のノードへ）へ戻る",
            ),
            (
                VK_END.0,
                true,
                false,
                Outcome::Forward(VK_END.0),
                "Ctrl+End はツリーでも命令経路（末尾ノードへのジャンプ）へ転送する（#1390）",
            ),
            (
                KEY_4,
                false,
                false,
                Outcome::PassThrough,
                "4 は #1526 で束縛を手放した。ツリーでも素通し（ツリーに数字の既定は無く何も起きない）",
            ),
            (
                // `F6` は #1404 で `focus-other-pane` の既定キーになったので、未束縛の代表は
                // `F7` に移した。
                VK_F7.0,
                false,
                false,
                Outcome::PassThrough,
                "未割当 chord は飲み込まずツリーの既定へフォールスルーする",
            ),
            (
                KEY_INSERT,
                false,
                false,
                Outcome::PassThrough,
                "単独 Insert は #1576 でハードコード併記を外した。ツリーでも素通しする",
            ),
            (
                KEY_F4,
                false,
                false,
                Outcome::PassThrough,
                "単独 F4 も同様（横取りは共通判定なので、リスト側と対で固定する）",
            ),
        ];

        for (vkey, ctrl, is_searching, expected, why) in cases {
            let got = press(*vkey, *ctrl, *is_searching);
            assert_eq!(
                got, *expected,
                "vkey={vkey:#x} ctrl={ctrl} searching={is_searching}: {why}"
            );
        }
    }

    /// `Shift`+英字・`Ctrl+Shift`+英字はツリーフォーカス時もインクリメンタルサーチの予約
    /// （#895 / #2585）。A–Z の全 26 文字がコマンドとして横取りされず、必ずメインウィンドウへ
    /// 転送されること。
    #[test]
    fn shift_alpha_is_always_forwarded_for_incremental_search() {
        for vkey in KEY_A..=KEY_Z {
            for ctrl in [false, true] {
                assert_eq!(
                    press_shifted(vkey, ctrl, false),
                    Outcome::Forward(vkey),
                    "{}Shift+{} が検索へ届いていない",
                    if ctrl { "Ctrl+" } else { "" },
                    char::from(vkey as u8)
                );
            }
        }
    }

    /// ツリーでも素通し集合のキーは完全一致の束縛があるときだけ奪われる（#1575）。
    ///
    /// リスト側（`list_view` の
    /// `pass_through_keys_are_stolen_only_on_an_exact_default_binding`）と対の固定。**ツリーの
    /// `←` / `→`（折りたたみ / 展開）は矢印の中でも特に失うと痛い**ので、**単押しと `Shift`
    /// 併用は 1 つも奪われない**ことをこちら側でも見る。奪われるのは `Any` スコープの
    /// `Ctrl` 段だけ——タブ操作（#878）とドライブ巡回（#1491）、タブ一覧（#1392）で、
    /// どれも完全一致のときに限る。
    #[test]
    fn pass_through_keys_are_stolen_only_on_an_exact_default_binding() {
        for vkey in [
            VK_UP.0, VK_DOWN.0, VK_LEFT.0, VK_RIGHT.0, VK_PRIOR.0, VK_NEXT.0,
        ] {
            for ctrl in [false, true] {
                for shift in [false, true] {
                    let main_hwnd = test_hwnd(1);
                    let tree_hwnd = test_hwnd(2);
                    let state = create_test_state();
                    let provider = RecordingProvider::new();
                    if shift {
                        provider.press_shift();
                    }
                    let handler = TreeViewKeyHandler::new(main_hwnd);
                    let msg = key_msg(tree_hwnd, vkey);
                    let got = outcome_of(
                        handler.handle(vkey, ctrl, &state, &msg, &provider),
                        provider.take_sent(),
                    );
                    let is_ctrl_binding = ctrl
                        && !shift
                        && (vkey == VK_PRIOR.0
                            || vkey == VK_NEXT.0
                            || vkey == VK_LEFT.0
                            || vkey == VK_RIGHT.0
                            || vkey == VK_DOWN.0);
                    let expected = if is_ctrl_binding {
                        Outcome::Forward(vkey)
                    } else {
                        Outcome::PassThrough
                    };
                    assert_eq!(
                        got, expected,
                        "vkey={vkey:#x} ctrl={ctrl} shift={shift} の振り分けが違う"
                    );
                }
            }
        }
    }
}
