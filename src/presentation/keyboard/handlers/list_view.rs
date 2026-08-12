use super::{KeyHandler, KeyboardStateProvider};
use crate::presentation::windows::main_window::app_message::send_key_event_via;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::HWND;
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
        is_alpha: bool,
        is_searching: bool,
    ) -> bool {
        crate::presentation::keyboard::key_mapping::should_handle_in_list_view(
            vkey,
            ctrl_pressed,
            is_alpha,
            is_searching,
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
        // ナビゲーションキーは通常処理を許可
        if self.is_navigation_key(vkey) {
            return false;
        }

        let is_alpha = (0x41..=0x5A).contains(&vkey);
        if self.should_handle_as_command(
            vkey,
            ctrl_pressed,
            is_alpha,
            state.ui.search_state.is_searching,
        ) {
            send_key_event_via(provider, self.main_hwnd, message.wParam.0 as u16);
            return true;
        }

        // A-Z キーは WM_CHAR を生成させないために消費する
        // （ListView の組み込みタイプアヘッドを抑制する）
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
        VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F2, VK_F5, VK_F6, VK_HOME, VK_LEFT,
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
                "/ = 即時フィルタ起動",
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
            (
                KEY_INSERT,
                false,
                false,
                Outcome::Forward(KEY_INSERT),
                "単独 Insert は抑止のみの予約（転送先で未束縛）",
            ),
            (
                KEY_F4,
                false,
                false,
                Outcome::Forward(KEY_F4),
                "単独 F4 も抑止のみの予約",
            ),
            // --- インクリメンタルサーチ（Ctrl+英字 / 検索中の英字）---
            (
                KEY_F,
                true,
                false,
                Outcome::Forward(KEY_F),
                "Ctrl+英字はインクリメンタルサーチ開始",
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
                "未束縛の英字は消費のみ（ListView 組み込みタイプアヘッドの抑止）",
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
                VK_F6.0,
                false,
                false,
                Outcome::PassThrough,
                "未割当 chord は飲み込まずリストの既定へフォールスルーする",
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

    /// Ctrl+英字はインクリメンタルサーチの予約（既存方針の回帰ガード, #895）。
    /// A–Z の全 26 文字がコマンドとして横取りされず、必ずメインウィンドウへ転送されること。
    #[test]
    fn ctrl_alpha_is_always_forwarded_for_incremental_search() {
        for vkey in KEY_A..=KEY_Z {
            assert_eq!(
                press(vkey, true, false),
                Outcome::Forward(vkey),
                "Ctrl+{} が検索へ届いていない",
                char::from(vkey as u8)
            );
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
}
