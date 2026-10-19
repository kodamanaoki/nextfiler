use super::{KeyHandler, KeyboardStateProvider};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::main_window::app_message::send_key_event_via;
use crate::presentation::windows::window_state::{OmnibarController, WindowState};
use std::sync::Mutex;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::MSG;

enum AddressBarMode {
    Normal,
    History { cursor: usize, saved_text: String },
    RegisteredFolder { cursor: usize, saved_text: String },
}

struct ModeState {
    mode: AddressBarMode,
}

pub struct AddressBarKeyHandler {
    main_hwnd: HWND,
    mode_state: Mutex<ModeState>,
}

impl AddressBarKeyHandler {
    pub fn new(main_hwnd: HWND) -> Self {
        Self {
            main_hwnd,
            mode_state: Mutex::new(ModeState {
                mode: AddressBarMode::Normal,
            }),
        }
    }
}

impl KeyHandler for AddressBarKeyHandler {
    fn handle(
        &self,
        vkey: u16,
        ctrl_pressed: bool,
        state: &WindowState,
        message: &MSG,
        provider: &dyn KeyboardStateProvider,
    ) -> bool {
        // ↑/↓（Ctrl なし）: サブフォルダー補完（#1377）の候補が開いている間は COMBOBOX へ
        // 素通しして候補を選ばせる（選択変更は `CBN_SELCHANGE`。候補中は移動しない）。
        if !ctrl_pressed
            && (vkey == VK_UP.0 || vkey == VK_DOWN.0)
            && OmnibarController::path_completion_open(state)
        {
            return false;
        }

        // ↑/↓（Ctrl なし）: カスタムモードナビゲーション
        if !ctrl_pressed && (vkey == VK_UP.0 || vkey == VK_DOWN.0) {
            return self.handle_arrow_key(vkey, state);
        }

        // Ctrl+Backspace: 直前のパスセグメントを削除する（#1139）。COMBOBOX の既定にも
        // メインウィンドウにも渡さず、ここで完結させる。
        if ctrl_pressed && vkey == VK_BACK.0 {
            self.reset_mode();
            if let Some(ab) = &state.ui.ui_components.address_bar {
                ab.delete_word_backwards();
            }
            return true;
        }

        // Enter / Tab: モードリセット後に通常処理
        if vkey == VK_RETURN.0 || vkey == VK_TAB.0 {
            // Enter キーのとき、履歴/登録フォルダー循環中なら nav_path をアドレスバーにセット
            if vkey == VK_RETURN.0 {
                self.restore_nav_path_for_enter(state);
            }
            self.reset_mode();
            send_key_event_via(provider, self.main_hwnd, message.wParam.0 as u16);
            return true;
        }

        // Escape: モード中であれば元テキストを復元してからメインウィンドウへ送る
        if vkey == VK_ESCAPE.0 {
            self.restore_and_reset(state);
            send_key_event_via(provider, self.main_hwnd, message.wParam.0 as u16);
            return true;
        }

        // その他のキー（印字可能文字など）でモードをリセット
        if !ctrl_pressed {
            self.reset_mode();
        }

        // COMBOBOX の標準動作に委ねる
        false
    }
}

impl AddressBarKeyHandler {
    fn reset_mode(&self) {
        if let Ok(mut ms) = self.mode_state.lock() {
            ms.mode = AddressBarMode::Normal;
        }
    }

    /// 履歴/登録フォルダー循環中に Enter が押された場合、表示テキストを nav_path に置き換える。
    /// これにより main_window の handle_return_key が from_string() でパース可能な文字列を受け取る。
    fn restore_nav_path_for_enter(&self, state: &WindowState) {
        let Ok(ms) = self.mode_state.lock() else {
            return;
        };
        let nav = match &ms.mode {
            AddressBarMode::History { cursor, .. } => state
                .services
                .history_manager
                .get_history()
                .unwrap_or_default()
                .get(*cursor)
                .cloned(),
            AddressBarMode::RegisteredFolder { cursor, .. } => state
                .services
                .registered_folder_manager
                .get()
                .get(*cursor)
                .map(|f| f.path.clone()),
            AddressBarMode::Normal => None,
        };
        drop(ms);
        if let Some(nav) = nav
            && let Some(ab) = &state.ui.ui_components.address_bar
        {
            ab.set_path(&nav);
        }
    }

    fn restore_and_reset(&self, state: &WindowState) {
        if let Ok(mut ms) = self.mode_state.lock() {
            let saved = match &ms.mode {
                AddressBarMode::History { saved_text, .. } => Some(saved_text.clone()),
                AddressBarMode::RegisteredFolder { saved_text, .. } => Some(saved_text.clone()),
                AddressBarMode::Normal => None,
            };
            ms.mode = AddressBarMode::Normal;
            drop(ms); // ロック解放してから address_bar へアクセス

            if let Some(text) = saved
                && let Some(ab) = &state.ui.ui_components.address_bar
            {
                ab.set_path(&text);
            }
        }
    }

    fn handle_arrow_key(&self, vkey: u16, state: &WindowState) -> bool {
        let Ok(mut ms) = self.mode_state.lock() else {
            return false;
        };

        match &ms.mode {
            AddressBarMode::Normal => {
                if vkey == VK_UP.0 {
                    // 履歴モードへ遷移（履歴 0 件なら何もしない）
                    let history = state
                        .services
                        .history_manager
                        .get_history()
                        .unwrap_or_default();
                    if history.is_empty() {
                        return true;
                    }
                    let saved_text = get_address_bar_text(state);
                    let first = history[0].clone();
                    let first_display = VirtualPath::from_string(&first).address_bar_path();
                    ms.mode = AddressBarMode::History {
                        cursor: 0,
                        saved_text,
                    };
                    drop(ms);
                    set_address_bar_text(state, &first_display);
                } else {
                    // 登録フォルダーモードへ遷移（0 件なら何もしない）
                    let folders = state.services.registered_folder_manager.get();
                    if folders.is_empty() {
                        return true;
                    }
                    let saved_text = get_address_bar_text(state);
                    let first = folders[0].path.clone();
                    let first_display = VirtualPath::from_string(&first).address_bar_path();
                    ms.mode = AddressBarMode::RegisteredFolder {
                        cursor: 0,
                        saved_text,
                    };
                    drop(ms);
                    set_address_bar_text(state, &first_display);
                }
                true
            }

            AddressBarMode::History { cursor, saved_text } => {
                let history = state
                    .services
                    .history_manager
                    .get_history()
                    .unwrap_or_default();
                let cursor = *cursor;
                let saved_text = saved_text.clone();

                if vkey == VK_UP.0 {
                    // 古い履歴へ（末尾で停止、循環なし）
                    if cursor + 1 < history.len() {
                        let new_cursor = cursor + 1;
                        let path = history[new_cursor].clone();
                        let display = VirtualPath::from_string(&path).address_bar_path();
                        ms.mode = AddressBarMode::History {
                            cursor: new_cursor,
                            saved_text,
                        };
                        drop(ms);
                        set_address_bar_text(state, &display);
                    }
                    // 末尾なら何もしない
                } else {
                    // ↓: 新しい履歴へ、または通常モードへ
                    if cursor == 0 {
                        ms.mode = AddressBarMode::Normal;
                        drop(ms);
                        set_address_bar_text(state, &saved_text);
                    } else {
                        let new_cursor = cursor - 1;
                        let path = history[new_cursor].clone();
                        let display = VirtualPath::from_string(&path).address_bar_path();
                        ms.mode = AddressBarMode::History {
                            cursor: new_cursor,
                            saved_text,
                        };
                        drop(ms);
                        set_address_bar_text(state, &display);
                    }
                }
                true
            }

            AddressBarMode::RegisteredFolder { cursor, saved_text } => {
                let folders = state.services.registered_folder_manager.get();
                let cursor = *cursor;
                let saved_text = saved_text.clone();

                if vkey == VK_DOWN.0 {
                    // 次の登録フォルダーへ（末尾で停止、循環なし）
                    if cursor + 1 < folders.len() {
                        let new_cursor = cursor + 1;
                        let path = folders[new_cursor].path.clone();
                        let display = VirtualPath::from_string(&path).address_bar_path();
                        ms.mode = AddressBarMode::RegisteredFolder {
                            cursor: new_cursor,
                            saved_text,
                        };
                        drop(ms);
                        set_address_bar_text(state, &display);
                    }
                    // 末尾なら何もしない
                } else {
                    // ↑: 前の登録フォルダーへ、または通常モードへ
                    if cursor == 0 {
                        ms.mode = AddressBarMode::Normal;
                        drop(ms);
                        set_address_bar_text(state, &saved_text);
                    } else {
                        let new_cursor = cursor - 1;
                        let path = folders[new_cursor].path.clone();
                        let display = VirtualPath::from_string(&path).address_bar_path();
                        ms.mode = AddressBarMode::RegisteredFolder {
                            cursor: new_cursor,
                            saved_text,
                        };
                        drop(ms);
                        set_address_bar_text(state, &display);
                    }
                }
                true
            }
        }
    }
}

fn get_address_bar_text(state: &WindowState) -> String {
    state
        .ui
        .ui_components
        .address_bar
        .as_ref()
        .map(|ab| ab.get_path())
        .unwrap_or_default()
}

fn set_address_bar_text(state: &WindowState, path: &str) {
    if let Some(ab) = &state.ui.ui_components.address_bar {
        ab.set_path(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::specs::AddressBarOperation;
    use crate::presentation::keyboard::constants::KEY_A;
    use crate::presentation::keyboard::handlers::test_support::{
        Outcome, RecordingProvider, key_msg, outcome_of, test_hwnd,
    };
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockAddressBar;

    /// アドレスバー（Omnibar のパス編集モード）にフォーカスがある状態を再現する。
    /// ハンドラーは履歴 / 登録フォルダー循環のモードを内部に持つので、1 つの `Fixture` で
    /// 連続したキー操作を通す。
    struct Fixture {
        state: WindowState,
        address_bar: MockAddressBar,
        provider: RecordingProvider,
        handler: AddressBarKeyHandler,
        omnibar_hwnd: HWND,
    }

    impl Fixture {
        /// `history` は**表示順（新しい順）**、`registered` は登録順で与える。
        fn new(history: &[&str], registered: &[&str], initial_text: &str) -> Self {
            let mut state = create_test_state();
            // add_history は先頭へ積むため、表示順の逆から入れる。
            for path in history.iter().rev() {
                state
                    .services
                    .history_manager
                    .add_history((*path).to_string())
                    .unwrap();
            }
            for path in registered {
                state
                    .services
                    .registered_folder_manager
                    .add((*path).to_string());
            }
            let address_bar = MockAddressBar::new();
            address_bar.set_path(initial_text);
            state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));

            Self {
                state,
                address_bar,
                provider: RecordingProvider::new(),
                handler: AddressBarKeyHandler::new(test_hwnd(1)),
                omnibar_hwnd: test_hwnd(4),
            }
        }

        fn press(&self, vkey: u16, ctrl: bool) -> Outcome {
            let msg = key_msg(self.omnibar_hwnd, vkey);
            let consumed = self
                .handler
                .handle(vkey, ctrl, &self.state, &msg, &self.provider);
            outcome_of(consumed, self.provider.take_sent())
        }

        /// 現在アドレスバーに表示されている文字列。
        fn text(&self) -> String {
            self.address_bar.path()
        }
    }

    /// `↑` で履歴モードへ入り、古い方へ辿って末尾で止まり、`↓` で戻って通常テキストへ復帰する。
    #[test]
    fn arrow_up_walks_history_and_returns_to_saved_text() {
        let f = Fixture::new(&["C:\\newer", "C:\\older"], &[], "C:\\current");

        assert_eq!(f.press(VK_UP.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\newer", "↑ で最新の履歴へ");
        assert_eq!(f.press(VK_UP.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\older", "さらに ↑ で 1 つ古い履歴へ");
        assert_eq!(f.press(VK_UP.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\older", "末尾では停止する（循環しない）");
        assert_eq!(f.press(VK_DOWN.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\newer", "↓ で新しい方へ戻る");
        assert_eq!(f.press(VK_DOWN.0, false), Outcome::Swallow);
        assert_eq!(
            f.text(),
            "C:\\current",
            "先頭からさらに ↓ で元テキストへ復帰"
        );
    }

    /// `↓` で登録フォルダーモードへ入り、末尾で止まり、`↑` で戻って通常テキストへ復帰する。
    #[test]
    fn arrow_down_walks_registered_folders_and_returns_to_saved_text() {
        let f = Fixture::new(&[], &["C:\\reg1", "C:\\reg2"], "C:\\current");

        assert_eq!(f.press(VK_DOWN.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\reg1", "↓ で最初の登録フォルダーへ");
        assert_eq!(f.press(VK_DOWN.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\reg2");
        assert_eq!(f.press(VK_DOWN.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\reg2", "末尾では停止する");
        assert_eq!(f.press(VK_UP.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\reg1");
        assert_eq!(f.press(VK_UP.0, false), Outcome::Swallow);
        assert_eq!(
            f.text(),
            "C:\\current",
            "先頭からさらに ↑ で元テキストへ復帰"
        );
    }

    /// 履歴 0 件 / 登録フォルダー 0 件でも消費はするが、テキストは動かさない。
    #[test]
    fn empty_sources_keep_the_text_untouched() {
        let f = Fixture::new(&[], &[], "C:\\current");

        assert_eq!(f.press(VK_UP.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\current", "履歴 0 件なら履歴モードへ入らない");
        assert_eq!(f.press(VK_DOWN.0, false), Outcome::Swallow);
        assert_eq!(
            f.text(),
            "C:\\current",
            "登録フォルダー 0 件なら登録モードへ入らない"
        );
    }

    /// 循環中の `Esc` は元テキストを復元したうえでメインウィンドウへ転送する。
    #[test]
    fn escape_restores_saved_text_and_forwards() {
        let f = Fixture::new(&["C:\\newer"], &[], "C:\\current");

        f.press(VK_UP.0, false);
        assert_eq!(f.text(), "C:\\newer");
        assert_eq!(f.press(VK_ESCAPE.0, false), Outcome::Forward(VK_ESCAPE.0));
        assert_eq!(f.text(), "C:\\current", "Esc で編集前のテキストへ戻す");
    }

    /// 循環中の `Enter` は、表示用文字列ではなく `from_string()` でパースできる**生パス**を
    /// 書き戻してから転送する（メインウィンドウ側の `handle_return_key` がパースするため）。
    #[test]
    fn enter_writes_back_the_raw_nav_path_and_forwards() {
        // 表示名（"OneDrive"）と生パス（"onedrive-root://"）が食い違う疑似ルートで、
        // 書き戻されるのが生パスの側であることを確かめる。
        let f = Fixture::new(&["onedrive-root://"], &[], "C:\\current");

        f.press(VK_UP.0, false);
        assert_eq!(f.text(), "OneDrive", "循環中の表示はフレンドリ名");
        assert_eq!(f.press(VK_RETURN.0, false), Outcome::Forward(VK_RETURN.0));
        assert_eq!(
            f.text(),
            "onedrive-root://",
            "Enter ではパース可能な生パスへ差し替える"
        );
    }

    /// `Tab` はモードをリセットしてから転送する（リセット漏れがあると次の `↓` が
    /// 履歴モードの続きとして振る舞ってしまう）。
    #[test]
    fn tab_resets_the_mode_and_forwards() {
        let f = Fixture::new(&["C:\\newer"], &["C:\\reg1"], "C:\\current");

        f.press(VK_UP.0, false);
        assert_eq!(f.text(), "C:\\newer");
        assert_eq!(f.press(VK_TAB.0, false), Outcome::Forward(VK_TAB.0));
        // リセット済みなら、次の ↓ は通常モードからの遷移＝登録フォルダーモードになる。
        f.press(VK_DOWN.0, false);
        assert_eq!(f.text(), "C:\\reg1");
    }

    /// `Ctrl+Backspace` はここで単語削除まで完結させる（#1139）。転送もコントロールへの
    /// 素通しもせず、`delete_word_backwards()` の結果がアドレスバーに反映される。
    #[test]
    fn ctrl_backspace_deletes_the_last_segment() {
        let f = Fixture::new(&["C:\\newer"], &[], "C:\\Users\\user\\");

        assert_eq!(f.press(VK_BACK.0, true), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\Users\\", "直前のセグメントごと消える");
        assert_eq!(f.press(VK_BACK.0, true), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\", "繰り返すと 1 段ずつ浅くなる");
        // Ctrl なしの Backspace は COMBOBOX の既定（1 文字削除）へ素通しする。
        assert_eq!(f.press(VK_BACK.0, false), Outcome::PassThrough);
        assert_eq!(
            f.text(),
            "C:\\",
            "素通し時はハンドラー側でテキストを触らない"
        );
    }

    /// 履歴/登録フォルダー循環中の `Ctrl+Backspace` はモードを抜けてから削除する
    /// （リセット漏れがあると次の `↓` が循環の続きとして振る舞ってしまう）。
    #[test]
    fn ctrl_backspace_resets_the_mode() {
        let f = Fixture::new(&["C:\\newer"], &["C:\\reg1"], "C:\\current");

        f.press(VK_UP.0, false);
        assert_eq!(f.text(), "C:\\newer");
        f.press(VK_BACK.0, true);
        // リセット済みなら、次の ↓ は通常モードからの遷移＝登録フォルダーモードになる。
        f.press(VK_DOWN.0, false);
        assert_eq!(f.text(), "C:\\reg1");
    }

    /// 印字可能キーは COMBOBOX へ素通ししつつモードをリセットする。
    #[test]
    fn printable_key_passes_through_and_resets_the_mode() {
        let f = Fixture::new(&["C:\\newer"], &["C:\\reg1"], "C:\\current");

        f.press(VK_UP.0, false);
        assert_eq!(f.press(KEY_A, false), Outcome::PassThrough);
        // リセット済みなら、次の ↓ は登録フォルダーモードへの遷移になる。
        f.press(VK_DOWN.0, false);
        assert_eq!(f.text(), "C:\\reg1");
    }

    /// サブフォルダー補完（#1377）の候補が**開いている**間の `↑` / `↓` は循環に入らず COMBOBOX へ
    /// 素通しする（候補の選択）。候補が並んでいても閉じていれば従来どおり循環する。
    #[test]
    fn arrows_pick_completion_candidates_only_while_they_are_open() {
        use crate::presentation::components::omnibar::OmnibarMode;
        use crate::presentation::components::specs::AddressBarOperation;
        use crate::presentation::windows::window_state::ui_components::{
            CompletionRow, PathCompletionState, PathListing,
        };

        let mut f = Fixture::new(&["C:\\newer"], &["C:\\reg1"], "C:\\W");
        f.state.ui.ui_components.omnibar_mode = OmnibarMode::Edit;
        f.state.ui.ui_components.path_completion = Some(PathCompletionState {
            parent_text: "C:\\".into(),
            listing: PathListing::Ready(vec!["Windows".into()]),
            shown: vec![CompletionRow {
                row: "C:\\Windows".into(),
                accept: "C:\\Windows\\".into(),
            }],
        });
        f.address_bar.show_dropdown();

        assert_eq!(f.press(VK_DOWN.0, false), Outcome::PassThrough);
        assert_eq!(f.press(VK_UP.0, false), Outcome::PassThrough);
        assert_eq!(f.text(), "C:\\W", "循環で書き換えない");

        f.address_bar.close_dropdown();
        assert_eq!(f.press(VK_DOWN.0, false), Outcome::Swallow);
        assert_eq!(f.text(), "C:\\reg1", "閉じていれば従来の登録フォルダー循環");
    }

    /// `Ctrl+↑` / `Ctrl+↓` は循環に使わず COMBOBOX の既定へ素通しする。
    #[test]
    fn ctrl_arrow_keys_pass_through() {
        let f = Fixture::new(&["C:\\newer"], &["C:\\reg1"], "C:\\current");

        assert_eq!(f.press(VK_UP.0, true), Outcome::PassThrough);
        assert_eq!(f.press(VK_DOWN.0, true), Outcome::PassThrough);
        assert_eq!(f.text(), "C:\\current", "テキストは動かない");
    }
}
