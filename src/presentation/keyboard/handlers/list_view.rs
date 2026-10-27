use super::{KeyHandler, KeyboardStateProvider, shift_pressed};
use crate::presentation::keyboard::binding::Scope;
use crate::presentation::windows::main_window::app_message::send_key_event_via;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_MENU;
use windows::Win32::UI::WindowsAndMessaging::MSG;

pub struct ListViewKeyHandler {
    main_hwnd: HWND,
}

impl ListViewKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self { main_hwnd }
    }

    fn is_navigation_key(&self, vkey: u16) -> bool {
        crate::presentation::keyboard::key_mapping::is_navigation_key(vkey)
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
            crate::presentation::keyboard::binding::Scope::List,
        )
    }
}

impl KeyHandler for ListViewKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // ナビゲーションキーは通常処理を許可する。ただし押している修飾とフォーカスに**完全一致**
        // する割当があるときだけは横取りへ回す（#1575）。既定表はこれらのキーを束縛していないので、
        // 利用者が `[keybindings]` に書かないかぎりここは従来どおり素通しする。
        if self.is_navigation_key(vkey) {
            // 検索中の `↑`/`↓`（修飾なし）は、該当の移動（#2293）としてメインウィンドウへ
            // 転送する——コントロール既定のカーソル移動より優先する。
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
                Scope::List,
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

        // 未束縛の A-Z キーは消費するだけで何もしない（WM_CHAR も生まれない）。ネイティブ
        // ListView 時代は組み込みタイプアヘッドの抑止だったが、#480 以降の一覧には先頭文字
        // ジャンプ自体が無い（#2348）。ツリー側は素通しだが、届いた先で何も起きないのは同じ。
        if is_alpha {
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
        VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F2, VK_F5, VK_F7, VK_HOME, VK_LEFT,
        VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
    };

    /// リストにフォーカスがある状態でキー 1 打を通す。
    fn press(vkey: u16, ctrl: bool, is_searching: bool) -> Outcome {
        let main_hwnd = test_hwnd(1);
        let list_hwnd = test_hwnd(2);
        let mut state = create_test_state();
        state.ui.search_state.is_searching = is_searching;

        let provider = RecordingProvider::new();
        let handler = ListViewKeyHandler::new(main_hwnd);
        let msg = key_msg(list_hwnd, vkey);
        let consumed = handler.handle(vkey, ctrl, &state, &msg, &provider);
        outcome_of(consumed, provider.take_sent())
    }

    /// [`press`] の `Shift` 押下版（`ctrl` を併せて指定できる）。
    fn press_shifted(vkey: u16, ctrl: bool, is_searching: bool) -> Outcome {
        let main_hwnd = test_hwnd(1);
        let view_hwnd = test_hwnd(2);
        let mut state = create_test_state();
        state.ui.search_state.is_searching = is_searching;

        let provider = RecordingProvider::new();
        provider.press_shift();
        let handler = ListViewKeyHandler::new(main_hwnd);
        let msg = key_msg(view_hwnd, vkey);
        let consumed = handler.handle(vkey, ctrl, &state, &msg, &provider);
        outcome_of(consumed, provider.take_sent())
    }

    /// chord × 期待される振り分けの表（#895）。`ListViewKeyHandler` は
    /// 「素通し / メインウィンドウへ転送 / 消費のみ」の 3 択に振り分ける。
    /// 転送された先で chord → Command ID を引くのは `binding` の担当（そちらのテスト）。
    #[test]
    fn list_view_key_routing_table() {
        // (vkey, ctrl, 検索中, 期待, 説明)
        let cases: &[(u16, bool, bool, Outcome, &str)] = &[
            // --- ナビゲーションキーはリストの既定へ素通し（is_navigation_key）---
            (VK_UP.0, false, false, Outcome::PassThrough, "↑ は選択移動"),
            (
                VK_DOWN.0,
                false,
                false,
                Outcome::PassThrough,
                "↓ は選択移動",
            ),
            (VK_LEFT.0, false, false, Outcome::PassThrough, "← は列移動"),
            (VK_RIGHT.0, false, false, Outcome::PassThrough, "→ は列移動"),
            (
                VK_PRIOR.0,
                false,
                false,
                Outcome::PassThrough,
                "PageUp は 1 ページ移動（横取りすると dispatch 側に処理が無く no-op になる）",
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
                "Enter はリスト側の実行通知に委ねる",
            ),
            (
                VK_BACK.0,
                false,
                false,
                Outcome::PassThrough,
                "Backspace はリスト側が ILVN_BACKSPACE として扱う",
            ),
            (
                VK_TAB.0,
                false,
                false,
                Outcome::PassThrough,
                "Tab は手前の GlobalKeyHandler が先に拾う",
            ),
            // --- 束縛テーブルにコマンドを持つキーは転送 ---
            (
                KEY_K,
                false,
                false,
                Outcome::Forward(KEY_K),
                "K = 新規フォルダー",
            ),
            (KEY_D, false, false, Outcome::Forward(KEY_D), "D = 削除"),
            (
                VK_DELETE.0,
                false,
                false,
                Outcome::Forward(VK_DELETE.0),
                "Delete = 削除",
            ),
            (
                VK_SPACE.0,
                false,
                false,
                Outcome::Forward(VK_SPACE.0),
                "Space = 選択トグル",
            ),
            (
                VK_HOME.0,
                false,
                false,
                Outcome::Forward(VK_HOME.0),
                "Home = 全マークトグル",
            ),
            (
                VK_HOME.0,
                true,
                false,
                Outcome::Forward(VK_HOME.0),
                "Ctrl+Home = 先頭へ移動（#1390）",
            ),
            (
                VK_END.0,
                true,
                false,
                Outcome::Forward(VK_END.0),
                "Ctrl+End = 末尾へ移動（#1390）。単押し End の PassThrough とは別に転送する",
            ),
            (
                VK_F2.0,
                false,
                false,
                Outcome::Forward(VK_F2.0),
                "F2 = 名前の変更",
            ),
            (
                VK_F5.0,
                false,
                false,
                Outcome::Forward(VK_F5.0),
                "F5 = 最新の情報に更新（#1044 で is_navigation_key の素通しから外した）",
            ),
            (
                KEY_BACKSLASH,
                false,
                false,
                Outcome::Forward(KEY_BACKSLASH),
                "\\ = ルートへ",
            ),
            (
                KEY_1,
                false,
                false,
                Outcome::Forward(KEY_1),
                "1 = 単一ペイン",
            ),
            (
                KEY_CARET,
                false,
                false,
                Outcome::Forward(KEY_CARET),
                "^ = ピン留めトグル",
            ),
            // --- 束縛テーブル外の特殊段キーも転送（dispatch 側で処理する）---
            (
                KEY_SLASH,
                false,
                false,
                Outcome::Forward(KEY_SLASH),
                "/ = 即時フィルター起動",
            ),
            (
                KEY_COLON,
                false,
                false,
                Outcome::Forward(KEY_COLON),
                ": = コマンドパレット起動",
            ),
            (
                KEY_S,
                false,
                false,
                Outcome::Forward(KEY_S),
                "S = 検索モード起動",
            ),
            (
                VK_ESCAPE.0,
                false,
                false,
                Outcome::Forward(VK_ESCAPE.0),
                "Esc = 検索終了・D&D 中止",
            ),
            // --- インクリメンタルサーチ（Shift+英字 / 検索中の英字）---
            (
                KEY_F,
                true,
                false,
                Outcome::Swallow,
                "未割当の Ctrl+英字はインクリメンタルサーチを始めず、素の英字と同じ未束縛の扱い（#2585。開始は Shift+英字）",
            ),
            (
                KEY_K,
                true,
                false,
                Outcome::Forward(KEY_K),
                "Ctrl+K は束縛あり（登録転送、#2585 で Shift+C から退避）なので転送",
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
                Outcome::Swallow,
                "未束縛の英字は消費のみ（一覧に先頭文字ジャンプは無い、#2348）",
            ),
            (
                KEY_W,
                false,
                false,
                Outcome::Swallow,
                "W も #1525 で既定キーを手放して未束縛の英字になった（ツリーでは素通し）",
            ),
            (
                VK_END.0,
                false,
                false,
                Outcome::PassThrough,
                "End も #1525 で束縛を手放し、リストの既定（末尾へ移動）へ戻った",
            ),
            (
                KEY_4,
                false,
                false,
                Outcome::PassThrough,
                "4 は #1526 で束縛を手放した。英字ではないので消費もせずリストの既定へ落ちる",
            ),
            (
                // `F6` は #1404 で `focus-other-pane` の既定キーになったので、未束縛の代表は
                // `F7` に移した。
                VK_F7.0,
                false,
                false,
                Outcome::PassThrough,
                "未割当 chord は飲み込まずリストの既定へフォールスルーする",
            ),
            (
                KEY_INSERT,
                false,
                false,
                Outcome::PassThrough,
                "単独 Insert も #1576 でハードコード併記（抑止のみの予約）を外し、素通しへ戻った",
            ),
            (
                KEY_F4,
                false,
                false,
                Outcome::PassThrough,
                "単独 F4 も同様（この 2 キーは Ctrl 併用だけがタブ操作）",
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

    /// 検索中の `↑`/`↓`（修飾なし）は、該当移動としてメインウィンドウへ転送する（#2293）。
    /// 検索していなければ従来どおり素通し。`Shift+↓`（範囲選択）は検索中でも素通しのまま。
    #[test]
    fn search_arrow_keys_are_forwarded_only_when_searching_and_unmodified() {
        let cases: &[(u16, bool, bool, Outcome, &str)] = &[
            (
                VK_UP.0,
                true,
                false,
                Outcome::Forward(VK_UP.0),
                "検索中の↑は該当移動へ転送",
            ),
            (
                VK_DOWN.0,
                true,
                false,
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
            (
                VK_DOWN.0,
                true,
                true,
                Outcome::PassThrough,
                "検索中でも Shift+↓（範囲選択）は素通しのまま",
            ),
        ];

        for (vkey, is_searching, shift, expected, why) in cases {
            let main_hwnd = test_hwnd(1);
            let list_hwnd = test_hwnd(2);
            let mut state = create_test_state();
            state.ui.search_state.is_searching = *is_searching;

            let provider = RecordingProvider::new();
            if *shift {
                provider.press_shift();
            }
            let handler = ListViewKeyHandler::new(main_hwnd);
            let msg = key_msg(list_hwnd, *vkey);
            let got = outcome_of(
                handler.handle(*vkey, false, &state, &msg, &provider),
                provider.take_sent(),
            );
            assert_eq!(got, *expected, "{why}");
        }
    }

    /// `Ctrl+Space`（全マーク）・`Shift+Space`（マークサーチトグル）は検索中でも
    /// `intercept_in_view` が修飾に依らず転送する（#2293、Space は List スコープで修飾なし
    /// 束縛を持つため）。検索専用操作の入口として実際に転送されることを確かめる。
    #[test]
    fn ctrl_and_shift_space_are_forwarded_during_search() {
        for (ctrl, shift, why) in [
            (true, false, "Ctrl+Space が検索中の全マークへ届く"),
            (
                false,
                true,
                "Shift+Space が検索中のマークサーチトグルへ届く",
            ),
        ] {
            let main_hwnd = test_hwnd(1);
            let list_hwnd = test_hwnd(2);
            let mut state = create_test_state();
            state.ui.search_state.is_searching = true;

            let provider = RecordingProvider::new();
            if shift {
                provider.press_shift();
            }
            let handler = ListViewKeyHandler::new(main_hwnd);
            let msg = key_msg(list_hwnd, VK_SPACE.0);
            let got = outcome_of(
                handler.handle(VK_SPACE.0, ctrl, &state, &msg, &provider),
                provider.take_sent(),
            );
            assert_eq!(got, Outcome::Forward(VK_SPACE.0), "{why}");
        }
    }

    /// `Shift`+英字・`Ctrl+Shift`+英字はリストフォーカス時もインクリメンタルサーチの予約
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

    /// 検索中は A–Z の全てが照合語として転送される（コマンドキーでも横取りしない）。
    #[test]
    fn alpha_during_search_is_always_forwarded() {
        for vkey in KEY_A..=KEY_Z {
            assert_eq!(
                press(vkey, false, true),
                Outcome::Forward(vkey),
                "検索中の {} が照合語へ届いていない",
                char::from(vkey as u8)
            );
        }
    }

    /// 素通し集合のキーは、**既定表で完全一致する束縛があるときだけ**奪われる（#1575）。
    ///
    /// 完全一致レーンを足したことで、これらのキーは初めて「条件つきで横取りされうる」ように
    /// なった。既定表が非 `Ctrl` で束縛しているものは 1 つも無い
    /// （`free_keys::no_default_binding_lands_on_a_pass_through_key`）ので、素の状態で奪われるのは
    /// `Ctrl` 段の 5 つ——タブ操作の `Ctrl+PageUp` / `Ctrl+PageDown` と、ドライブ巡回の
    /// `Ctrl+←` / `Ctrl+→`（#1491）と、タブ一覧の `Ctrl+↓`（#1392）——だけになる。レーンの条件を
    /// 緩める変異
    /// （完全一致を `intercept_in_view` の vkey 単位へ戻す等）はここで落ちる——`Shift+↑` や
    /// 単押しの `PageUp` まで Forward になるため。
    ///
    /// `Ctrl+PageUp` / `Ctrl+PageDown` は実機では手前の `GlobalKeyHandler` が消費するので、
    /// ここが Forward でも挙動は変わらない（転送先で引くのは同じ `IDM_TAB_PREV` /
    /// `IDM_TAB_NEXT`）。`Ctrl` レーンが元々このキーを横取り対象と見なしていた
    /// （`key_mapping` の `test_should_handle_in_list_view_ctrl_only_bindings`）のに、素通しの
    /// 早期 return がその手前にあって届いていなかったのが揃った形。
    ///
    /// **逆向き（利用者が割り当てたら横取りされる）はここでは見られない。** 横取りの可否は
    /// プロセス全体で 1 つの実効表（`binding::table()`）に依存し、テストからは差し替えられない
    /// ため。そちらは束縛表を明示的に渡せる `binding::merge` 側
    /// （`pass_through_keys_can_be_bound_and_are_intercepted` ほか）と実機検証で見ている。
    #[test]
    fn pass_through_keys_are_stolen_only_on_an_exact_default_binding() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F10;
        // `F10` は WM_SYSKEYDOWN 経路（`key_event_filter`）なのでここには来ないが、
        // 万一 WM_KEYDOWN で来ても奪わないことまで固定しておく。
        let keys = [
            VK_UP.0, VK_DOWN.0, VK_LEFT.0, VK_RIGHT.0, VK_PRIOR.0, VK_NEXT.0, VK_F10.0,
        ];
        for vkey in keys {
            for ctrl in [false, true] {
                for shift in [false, true] {
                    let main_hwnd = test_hwnd(1);
                    let list_hwnd = test_hwnd(2);
                    let state = create_test_state();
                    let provider = RecordingProvider::new();
                    if shift {
                        provider.press_shift();
                    }
                    let handler = ListViewKeyHandler::new(main_hwnd);
                    let msg = key_msg(list_hwnd, vkey);
                    let got = outcome_of(
                        handler.handle(vkey, ctrl, &state, &msg, &provider),
                        provider.take_sent(),
                    );
                    // 既定表がこの帯で握っているのは `Ctrl` 段の 5 つだけ——タブ操作の
                    // `Ctrl+PageUp` / `Ctrl+PageDown`（#878）と、ドライブ巡回の
                    // `Ctrl+←` / `Ctrl+→`（#1491）と、タブ一覧の `Ctrl+↓`（#1392）。`Shift` を
                    // 足すと完全一致しないので素通しへ戻る（`Ctrl+Shift+←` は範囲選択のまま）。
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
