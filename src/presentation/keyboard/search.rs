use super::KeyboardHandler;
use super::binding::{self, Chord, IncrementalSearchKeys, SearchDirection};
use crate::presentation::windows::window_state::{RolesController, SearchController, WindowState};
use windows::Win32::Foundation::LRESULT;

/// `handle_search` が chord から取るべき振る舞い（#1380）。
///
/// 起動修飾は [`IncrementalSearchKeys`] で設定から決まるため、`Ctrl` を直に見ていた頃の分岐
/// （正方向 / 逆方向 / 文字追加 / 対象外）を、実効値を引数に取る純関数へ切り出した
/// （テストからグローバル [`binding::isearch_keys`] を差し替えられないため）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IsearchAction {
    /// 次候補（正方向）のサーチ起動。
    Forward,
    /// 前候補（逆方向）のサーチ起動。
    Backward,
    /// 検索中の照合語への文字追加。
    Append,
    /// インクリメンタルサーチ対象外（`handler.rs` の検索終了処理へ委ねる）。
    None,
}

/// `chord` と実効起動修飾 `keys`・検索中かどうか `is_searching` から [`IsearchAction`] を返す。
///
/// A〜Z 以外は常に `None`。起動キー（`keys.direction` が `Some`）ならその方向。起動キーで
/// なければ、検索中かつ `Ctrl`/`Alt` を伴わない打鍵（修飾なし or `Shift` だけ）だけを文字追加
/// として扱う——`Ctrl` や `Alt` を伴う非起動 chord（例: `Ctrl+Alt+K`）は検索中でも追加しない。
fn isearch_action(chord: Chord, keys: IncrementalSearchKeys, is_searching: bool) -> IsearchAction {
    if !(0x41..=0x5A).contains(&chord.key) {
        return IsearchAction::None;
    }

    match keys.direction(chord) {
        Some(SearchDirection::Forward) => IsearchAction::Forward,
        Some(SearchDirection::Backward) => IsearchAction::Backward,
        None => {
            if is_searching && !chord.ctrl && !chord.alt {
                IsearchAction::Append
            } else {
                IsearchAction::None
            }
        }
    }
}

impl KeyboardHandler {
    pub fn handle_search(
        state: &mut WindowState,
        window: windows::Win32::Foundation::HWND,
        chord: Chord,
    ) -> Option<LRESULT> {
        let c = (chord.key as u8) as char;

        match isearch_action(
            chord,
            binding::isearch_keys(),
            state.ui.search_state.is_searching,
        ) {
            IsearchAction::None => None,
            IsearchAction::Append => {
                Self::handle_search_input(state, window, c);
                Some(LRESULT(0))
            }
            // 逆方向サーチの起動キー（既定 Ctrl+Shift）。
            IsearchAction::Backward => {
                let c_lower = c.to_ascii_lowercase();
                if state.ui.search_state.is_searching
                    && state.ui.search_state.query().ends_with(c_lower)
                {
                    // 前項目サーチ: 現在位置より前のマッチへ移動
                    state.ui.search_state.last_input = std::time::Instant::now();
                    Self::perform_search_and_jump_backward(state, true);
                    use crate::presentation::constants::{time, timer};
                    use windows::Win32::UI::WindowsAndMessaging::SetTimer;
                    unsafe {
                        let _ = SetTimer(
                            Some(window),
                            timer::SEARCH_TIMER_ID,
                            time::SEARCH_RESET_TIMEOUT.as_millis() as u32,
                            None,
                        );
                    }
                } else {
                    // 新規逆方向検索: 現在カーソル位置の1つ前から逆順に検索
                    let current_focused_index = {
                        let active_pane =
                            &state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()];
                        active_pane
                            .active_tab()
                            .list_view
                            .as_ref()
                            .and_then(|lv| lv.get_focused_item_index())
                    };

                    SearchController::start_search(state, window, c);
                    state.ui.search_state.last_match_index = current_focused_index;
                    Self::perform_search_and_jump_backward(state, true);
                }
                Some(LRESULT(0))
            }
            // 正方向サーチの起動キー（既定 Ctrl）: 常に検索入力として処理（新規開始または追加）。
            IsearchAction::Forward => {
                let c_lower = c.to_ascii_lowercase();
                if state.ui.search_state.is_searching
                    && state.ui.search_state.query().ends_with(c_lower)
                {
                    state.ui.search_state.last_input = std::time::Instant::now();
                    Self::perform_search_and_jump(state, true);
                    // タイマーリセットのために再設定
                    use crate::presentation::constants::{time, timer};
                    use windows::Win32::UI::WindowsAndMessaging::SetTimer;
                    unsafe {
                        let _ = SetTimer(
                            Some(window),
                            timer::SEARCH_TIMER_ID,
                            time::SEARCH_RESET_TIMEOUT.as_millis() as u32,
                            None,
                        );
                    }
                } else {
                    // 現在の項目が既に新しいクエリへ該当するなら、その**次**のマッチへ飛ぶ。
                    //
                    // 判定は `start_search` で照合器を組んだ**後**に行う（#864）。ここで
                    // `starts_with` を直に書くと、走査側が migemo で当てる名前をこちらだけが
                    // 見落とし、同じキーを押しているのに 1 回目だけ現在位置に留まる。
                    SearchController::start_search(state, window, c);

                    let current_focused_index = {
                        let active_pane =
                            &state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()];
                        active_pane
                            .active_tab()
                            .list_view
                            .as_ref()
                            .and_then(|lv| lv.get_focused_item_index())
                    };
                    let start_from_current = current_focused_index
                        .and_then(|idx| {
                            let active_pane = &state.ui.pane_manager.panes
                                [state.ui.pane_manager.active_pane_index()];
                            active_pane
                                .active_tab()
                                .list_view
                                .as_ref()
                                .and_then(|lv| lv.item_at(idx as usize))
                        })
                        .is_some_and(|item| state.ui.search_state.matches(&item.name));

                    if start_from_current {
                        state.ui.search_state.last_match_index = current_focused_index;
                        Self::perform_search_and_jump(state, true);
                    } else {
                        Self::perform_search_and_jump(state, false);
                    }
                }
                Some(LRESULT(0))
            }
        }
    }

    /// migemo 辞書の読み込みが終わった（#864、`AppMessage::MigemoDictionaryLoaded`）。
    ///
    /// 読み込み中に打たれた分は、該当が無いたびにクエリが末尾 1 文字へリセットされている
    /// （その挙動は従来どおりで正しい）。辞書が届いた今なら、**打鍵列そのもの**で当たる
    /// 可能性があるので、そちらで評価し直して当たれば採用する。
    ///
    /// 当たらなければ現在のクエリへ戻す——打鍵列が単なる打ち間違いだった場合に、画面の
    /// クエリ表示だけが勝手に伸びるのを避ける。
    pub fn on_migemo_dictionary_loaded(state: &mut WindowState) {
        if !state.ui.search_state.is_searching {
            return;
        }
        let dict = state.ui.migemo.dictionary();
        let typed = state.ui.search_state.typed().to_string();
        if typed == state.ui.search_state.query() {
            // 打った内容がそのままクエリ。走査のやり直しだけで足りる。
            Self::perform_search_and_jump(state, false);
            return;
        }

        let fallback = state.ui.search_state.query().to_string();
        state.ui.search_state.restore_typed(dict.clone());
        if SearchController::find_matching_item_from(state, None).is_some() {
            state.ui.search_state.last_match_index = None;
            Self::perform_search_and_jump(state, false);
        } else {
            state
                .ui
                .search_state
                .reset_query_keeping_typed(fallback, dict);
            // 走査をやり直さない唯一の分岐（クエリを戻しただけ）。他の 3 か所と同じく、
            // 照合器が変わり得た以上ここでもハイライトを追随させる（#1469 M2）。
            SearchController::sync_highlight(state);
        }
    }

    pub fn perform_search_and_jump_backward(state: &mut WindowState, find_prev: bool) {
        // 辞書の読み込みが背景で終わっていたら、走査の前に照合器を追随させる（#864）。
        // 次項目・前項目サーチは `set_query` を通らないので、ここで拾わないと
        // 「読み込み完了後も、その検索だけ日本語名に当たらない」が残る。
        let dict = state.ui.migemo.dictionary();
        state.ui.search_state.sync_matcher(dict);

        let start_from = if find_prev {
            state.ui.search_state.last_match_index
        } else {
            None
        };

        if let Some(index) = SearchController::find_matching_item_before(state, start_from) {
            let pane_index = state.ui.pane_manager.active_pane_index();
            if let Some(lv) = &state.ui.pane_manager.panes[pane_index]
                .active_tab()
                .list_view
            {
                lv.clear_all_selection_and_focus();
                lv.set_selected_item(index);
                lv.ensure_visible(index);
            }
            // 一致行が遠ければ `ensure_visible` で大きくスクロールする。ビューはこのプログラム的
            // スクロールを親へ通知しないため、現れた行のアイコン／サムネイル解決をここで投入する
            // （#1116）。ビューの借用を手放した後に呼ぶ。
            RolesController::update_roles_viewport_for_active_tab(state, pane_index);
            state.ui.search_state.last_match_index = Some(index);
        }

        if let Some(sb) = &state.ui.ui_components.status_bar {
            sb.set_text(&crate::fl!(
                "status-search",
                query = state.ui.search_state.query().to_string()
            ));
        }
        SearchController::sync_highlight(state);
    }

    pub fn perform_search_and_jump(state: &mut WindowState, find_next: bool) {
        // 逆方向と同じく、走査の前に辞書の差し替えへ追随する（#864）。
        let dict = state.ui.migemo.dictionary();
        state.ui.search_state.sync_matcher(dict);

        let start_from = if find_next {
            state.ui.search_state.last_match_index
        } else {
            None
        };

        if let Some(index) = SearchController::find_matching_item_from(state, start_from) {
            let pane_index = state.ui.pane_manager.active_pane_index();
            if let Some(lv) = &state.ui.pane_manager.panes[pane_index]
                .active_tab()
                .list_view
            {
                lv.clear_all_selection_and_focus();
                lv.set_selected_item(index);
                lv.ensure_visible(index);
            }
            // 逆方向と同じく、ジャンプで現れた行のロール解決を投入する（#1116）。
            RolesController::update_roles_viewport_for_active_tab(state, pane_index);
            state.ui.search_state.last_match_index = Some(index);
        }

        if let Some(sb) = &state.ui.ui_components.status_bar {
            sb.set_text(&crate::fl!(
                "status-search",
                query = state.ui.search_state.query().to_string()
            ));
        }
        SearchController::sync_highlight(state);
    }

    pub fn handle_search_input(
        state: &mut WindowState,
        window: windows::Win32::Foundation::HWND,
        c: char,
    ) {
        let c_lower = c.to_ascii_lowercase();

        // タイマーリセット
        use crate::presentation::constants::{time, timer};
        use windows::Win32::UI::WindowsAndMessaging::SetTimer;
        unsafe {
            let _ = SetTimer(
                Some(window),
                timer::SEARCH_TIMER_ID,
                time::SEARCH_RESET_TIMEOUT.as_millis() as u32,
                None,
            );
        }

        // 辞書は `Arc` で取り出してから渡す（`search_state` の可変借用と同居させるため）。
        let dict = state.ui.migemo.dictionary();
        state.ui.search_state.extend_query(c_lower, dict.clone());

        // 拡張したクエリに該当が無ければ、入力した 1 文字だけのクエリへ置き換えて検索し直す。
        //
        // **この挙動は辞書の有無・読み込み状態にかかわらず一定**（#864）。読み込み中だけ
        // リセットを止めると、そのあいだ ASCII 前方一致の当たり方が従来と変わってしまう
        // （`nice.txt` へ飛べなくなる）。打った内容は `SearchState::typed` が別に保つので、
        // 辞書が遅れて届いたときはそちらで評価し直せばよい（[`on_migemo_dictionary_loaded`]）。
        //
        // [`on_migemo_dictionary_loaded`]: Self::on_migemo_dictionary_loaded
        if SearchController::find_matching_item_from(state, None).is_none() {
            state
                .ui
                .search_state
                .reset_query_keeping_typed(c_lower.to_string(), dict);
        }
        state.ui.search_state.last_input = std::time::Instant::now();
        state.ui.search_state.last_match_index = None;
        Self::perform_search_and_jump(state, false);
    }
}

#[cfg(test)]
mod migemo_wiring_tests {
    //! migemo（#864）が**インクリメンタルサーチの 3 つの入口すべて**へ届いていること。
    //!
    //! 該当判定は元々、順方向の走査・逆方向の走査・検索開始時の「現在の項目が既に該当するか」
    //! の 3 か所に `starts_with` が直接書かれていた。判定を [`SearchState::matches`] へ寄せた
    //! のはそのためだが、**寄せたことと 3 つの入口が実際にそこを通ることは別**（#708）。
    //! ここは後者を見る——1 つでも直書きに戻れば、日本語名がその経路でだけ当たらなくなる。

    use super::*;
    use crate::application::migemo::MigemoDictionary;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, seed_list_with_viewport,
    };
    use std::path::PathBuf;
    use windows::Win32::Foundation::HWND;

    fn item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    }

    /// 「決算資料.xlsx」を 3 番目に置いた一覧。前後は英字名なので、ASCII 前方一致では
    /// `kessan` はどれにも当たらない（＝当たったなら migemo が効いている）。
    fn state_with_japanese_names() -> WindowState {
        let mut state = create_test_state();
        seed_list_with_viewport(
            &mut state,
            vec![
                item("alpha.txt"),
                item("bravo.txt"),
                item("決算資料.xlsx"),
                item("charlie.txt"),
            ],
            10,
        );
        state
            .ui
            .migemo
            .set_dictionary_for_test(MigemoDictionary::parse("けっさん\t決算\n"));
        state
    }

    /// 入口 1: 順方向の走査（`Ctrl+[A-Z]` の初回ジャンプ・次項目サーチ）。
    #[test]
    fn forward_scan_finds_japanese_name_by_romaji() {
        let mut state = state_with_japanese_names();
        let dict = state.ui.migemo.dictionary();
        state.ui.search_state.set_query("kessan", dict);

        assert_eq!(
            SearchController::find_matching_item_from(&state, None),
            Some(2),
            "順方向の走査がローマ字で日本語名へ当たる"
        );
    }

    /// 入口 2: 逆方向の走査（`Shift+Ctrl+[A-Z]`）。
    #[test]
    fn backward_scan_finds_japanese_name_by_romaji() {
        let mut state = state_with_japanese_names();
        let dict = state.ui.migemo.dictionary();
        state.ui.search_state.set_query("kessan", dict);

        assert_eq!(
            SearchController::find_matching_item_before(&state, None),
            Some(2),
            "逆方向の走査も同じ規則で当たる"
        );
    }

    /// 入口 3: 検索開始時の「現在の項目が既に該当するか」。
    ///
    /// 該当していれば**次**のマッチへ進む。ここだけ `starts_with` のままだと、
    /// カーソルが既に「決算資料.xlsx」にある状態で `Ctrl+K` を押しても先頭から探し直し、
    /// 同じ行に留まる（同じキーをもう一度押して初めて動く）。
    ///
    /// 該当を **2 件**置いて 1 件目にカーソルを乗せるのがこのテストの肝。1 件しか無いと
    /// 「現在項目から次へ」も「先頭から」もラップアラウンドで同じ行に着き、判定が
    /// どちらに転んでも結果が変わらない＝入口 3 を見張れないテストになる。
    #[test]
    fn start_search_sees_the_current_item_through_the_same_rule() {
        let mut state = create_test_state();
        seed_list_with_viewport(
            &mut state,
            vec![
                item("alpha.txt"),
                item("決算資料.xlsx"),
                item("bravo.txt"),
                item("決算報告.docx"),
            ],
            10,
        );
        state
            .ui
            .migemo
            .set_dictionary_for_test(MigemoDictionary::parse("けっさん\t決算\n"));

        // 1 件目の該当（index 1）にカーソルを置く。
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("一覧がある")
            .set_selected_item(1);

        // `Ctrl+K`。`k` は「決算(けっさん)」の読みの 1 文字目。
        KeyboardHandler::handle_search(
            &mut state,
            HWND::default(),
            Chord {
                key: b'K' as u16,
                ctrl: true,
                shift: false,
                alt: false,
            },
        );

        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(3),
            "現在の項目が該当と判定され、その次の該当（index 3）へ進んでいる。\
             index 1 に留まったなら現在項目チェックが migemo を見ていない"
        );
        assert!(
            state.ui.search_state.has_migemo_candidates(),
            "検索開始時点で migemo の候補が組まれている"
        );
    }

    /// 通常のキー入力経路で `Ctrl+K` → `essan` と打つ。
    fn type_kessan(state: &mut WindowState) {
        KeyboardHandler::handle_search(
            state,
            HWND::default(),
            Chord {
                key: b'K' as u16,
                ctrl: true,
                shift: false,
                alt: false,
            },
        );
        for &c in b"ESSAN" {
            KeyboardHandler::handle_search(
                state,
                HWND::default(),
                Chord {
                    key: c as u16,
                    ctrl: false,
                    shift: false,
                    alt: false,
                },
            );
        }
    }

    /// 日本語名しか無い一覧を、辞書の読み込み中に**通常のキー入力経路で**打ち切る。
    ///
    /// レビュー（PR#1321）で 2 度指摘された end-to-end の穴。`handle_search_input` は
    /// 拡張したクエリに該当が無いと末尾 1 文字へリセットするので、辞書が届く前は 1 文字ごとに
    /// 空振りし、`kessan` が `n` まで潰れる。照合器だけ組み直しても**元の入力が残っていない**。
    ///
    /// リセット自体は従来どおり起こる（止めると下の ASCII fallback が壊れる）。打鍵列を
    /// `SearchState::typed` が別に保ち、辞書が届いた時点でそちらを使う。
    #[test]
    fn typed_input_survives_the_reset_and_is_used_once_the_dictionary_arrives() {
        let mut state = create_test_state();
        // 英字名を置かない。置くと途中のクエリが偶然当たってリセットを免れ、
        // 打鍵列を保っていなくてもテストが通ってしまう。
        seed_list_with_viewport(
            &mut state,
            vec![item("決算資料.xlsx"), item("報告書.docx")],
            10,
        );
        state.ui.migemo.set_loading_for_test();

        type_kessan(&mut state);

        assert_eq!(
            state.ui.search_state.query(),
            "n",
            "クエリは従来どおり末尾 1 文字へリセットされる"
        );
        assert_eq!(
            state.ui.search_state.typed(),
            "kessan",
            "打鍵列はリセットの影響を受けず残る"
        );

        // 読み込み完了 → 完了通知の処理。
        state
            .ui
            .migemo
            .set_dictionary_for_test(MigemoDictionary::parse("けっさん\t決算\n"));
        KeyboardHandler::on_migemo_dictionary_loaded(&mut state);

        assert_eq!(
            state.ui.search_state.query(),
            "kessan",
            "打鍵列で当たったのでクエリもそちらへ戻る"
        );
        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(0),
            "「決算資料.xlsx」へ飛ぶ"
        );
    }

    /// **読み込み中でも ASCII 前方一致の当たり方は従来どおり。**
    ///
    /// レビューで指摘された退行。読み込み中だけリセットを止めていた版では、この一覧で
    /// `kessan` と打つとクエリが `kessan` のまま何も選ばれなかった。辞書の状態に関わらず
    /// `n` へリセットして `nice.txt` へ飛ぶのが従来の挙動。
    #[test]
    fn ascii_fallback_is_unchanged_while_the_dictionary_is_loading() {
        let mut state = create_test_state();
        seed_list_with_viewport(&mut state, vec![item("alpha.txt"), item("nice.txt")], 10);
        state.ui.migemo.set_loading_for_test();

        type_kessan(&mut state);

        assert_eq!(
            state.ui.search_state.query(),
            "n",
            "読み込み中でも末尾 1 文字へリセットする"
        );
        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(1),
            "`n` で `nice.txt` に当たる（従来どおり）"
        );
    }

    /// 辞書を使わない構成でも同じ（対照）。
    #[test]
    fn ascii_fallback_is_unchanged_without_a_dictionary() {
        let mut state = create_test_state();
        seed_list_with_viewport(&mut state, vec![item("alpha.txt"), item("nice.txt")], 10);
        // 辞書は無効（`Disabled`）のまま。

        type_kessan(&mut state);

        assert_eq!(state.ui.search_state.query(), "n");
        assert_eq!(state.ui.search_state.last_match_index, Some(1));
    }

    /// 打鍵列でも当たらないなら、クエリ表示は勝手に伸びない。
    ///
    /// 打ち間違いで終わった検索に辞書が届いたとき、画面のクエリだけが `kessan` へ伸びて
    /// 何も選ばれない、という状態を作らない。
    #[test]
    fn dictionary_arrival_keeps_the_query_when_the_typed_input_still_misses() {
        let mut state = create_test_state();
        seed_list_with_viewport(&mut state, vec![item("alpha.txt"), item("nice.txt")], 10);
        state.ui.migemo.set_loading_for_test();

        type_kessan(&mut state);
        assert_eq!(
            state.ui.search_state.query(),
            "n",
            "前提: `n` へリセット済み"
        );

        // 「けっさん」を引けない辞書が届く。
        state
            .ui
            .migemo
            .set_dictionary_for_test(MigemoDictionary::parse("ほうこく\t報告\n"));
        KeyboardHandler::on_migemo_dictionary_loaded(&mut state);

        assert_eq!(
            state.ui.search_state.query(),
            "n",
            "打鍵列でも当たらないのでクエリは戻さない"
        );
        assert_eq!(state.ui.search_state.last_match_index, Some(1));
    }

    /// 検索の途中で辞書の読み込みが終わったら、次のジャンプから migemo が効く。
    ///
    /// 起動直後は辞書が背景で読み込まれており、その間に打ったクエリは ASCII の照合器で
    /// 固定される。**次項目サーチは `set_query` を通らない**ので、走査の入口で辞書へ
    /// 追随していないと「読み込みが終わっているのに、その検索だけ日本語名に当たらない」
    /// が残る。ここは走査の入口（`perform_search_and_jump`）がそれを拾うことを見る。
    #[test]
    fn jump_picks_up_a_dictionary_that_finished_loading_mid_search() {
        let mut state = create_test_state();
        seed_list_with_viewport(
            &mut state,
            vec![item("alpha.txt"), item("bravo.txt"), item("決算資料.xlsx")],
            10,
        );

        // 読み込み中に `kessan` まで打った状態（辞書はまだ無い）。
        state.ui.search_state.set_query("kessan", None);
        KeyboardHandler::perform_search_and_jump(&mut state, false);
        assert_eq!(
            state.ui.search_state.last_match_index, None,
            "前提: 辞書が無いうちは日本語名に当たらない"
        );

        // ここで読み込みが完了する。
        state
            .ui
            .migemo
            .set_dictionary_for_test(MigemoDictionary::parse("けっさん\t決算\n"));

        // 次項目サーチ（`set_query` を通らない経路）でも当たる。
        KeyboardHandler::perform_search_and_jump(&mut state, true);
        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(2),
            "読み込み完了後は同じクエリのまま日本語名へ飛ぶ"
        );
    }

    /// 逆方向の走査も同じく辞書へ追随する。
    #[test]
    fn backward_jump_picks_up_a_dictionary_that_finished_loading() {
        let mut state = create_test_state();
        seed_list_with_viewport(
            &mut state,
            vec![item("alpha.txt"), item("bravo.txt"), item("決算資料.xlsx")],
            10,
        );
        state.ui.search_state.set_query("kessan", None);

        state
            .ui
            .migemo
            .set_dictionary_for_test(MigemoDictionary::parse("けっさん\t決算\n"));

        KeyboardHandler::perform_search_and_jump_backward(&mut state, false);
        assert_eq!(state.ui.search_state.last_match_index, Some(2));
    }

    /// 辞書が無ければ 3 つの入口すべてが従来どおり（受け入れ基準の 2 つ目）。
    #[test]
    fn without_dictionary_all_entry_points_keep_ascii_behaviour() {
        let mut state = create_test_state();
        seed_list_with_viewport(
            &mut state,
            vec![item("alpha.txt"), item("決算資料.xlsx"), item("kessan.txt")],
            10,
        );
        state.ui.search_state.set_query("kessan", None);

        assert_eq!(
            SearchController::find_matching_item_from(&state, None),
            Some(2),
            "辞書が無ければ ASCII 前方一致の `kessan.txt` だけに当たる"
        );
        assert_eq!(
            SearchController::find_matching_item_before(&state, None),
            Some(2),
            "逆方向も同じ"
        );
        assert!(
            !state.ui.search_state.has_migemo_candidates(),
            "候補集合を持たない"
        );
    }
}

/// 一致範囲ハイライト（#1469 M2）の配線。`SearchController::sync_highlight` の呼び出しが
/// 4 か所（前方/後方ジャンプ・`end_search`・migemo fallback 分岐）のどれか 1 つでも欠けると
/// 落ちる。
#[cfg(test)]
mod search_highlight_wiring_tests {
    use super::*;
    use crate::application::incremental_matcher::IncrementalMatcher;
    use crate::application::migemo::MigemoDictionary;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::windows::window_state::SearchController;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, enable_role_resolve_jobs,
    };
    use crate::tests::mocks::MockListView;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use windows::Win32::Foundation::HWND;

    type HighlightHandle = Arc<Mutex<Option<Arc<IncrementalMatcher>>>>;

    fn item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    }

    /// `pane_idx`/`tab_index` へ観測可能な `MockListView` を差し込み、`set_search_highlight` で
    /// 配られた値を覗くハンドルを返す。
    fn attach_highlight_mock(
        state: &mut WindowState,
        pane_idx: usize,
        tab_index: usize,
    ) -> HighlightHandle {
        let mock = MockListView::new();
        mock.set_viewport(0, 10);
        let handle = mock.search_highlight.clone();
        state.ui.pane_manager.panes[pane_idx].tabs[tab_index].list_view = Some(Box::new(mock));
        handle
    }

    fn seed_active_pane(state: &mut WindowState, items: Vec<FileItem>) -> HighlightHandle {
        let handle = attach_highlight_mock(state, 0, 0);
        enable_role_resolve_jobs(state);
        crate::presentation::windows::window_state::DirectoryListingController::apply_items_to_pane(
            state, 0, items, None, true,
        )
        .expect("apply_items_to_pane should succeed");
        handle
    }

    fn current(handle: &HighlightHandle) -> Option<Arc<IncrementalMatcher>> {
        handle.lock().unwrap().clone()
    }

    fn state_with_names() -> (WindowState, HighlightHandle) {
        let mut state = create_test_state();
        let handle = seed_active_pane(
            &mut state,
            vec![item("alpha.txt"), item("bravo.txt"), item("charlie.txt")],
        );
        (state, handle)
    }

    /// 検索していない間はハイライトが配られない（前提の確認）。
    #[test]
    fn no_highlight_before_searching() {
        let (state, handle) = state_with_names();
        assert!(!state.ui.search_state.is_searching);
        assert!(current(&handle).is_none());
    }

    /// 開始・追加入力・次項目・Backspace 相当・辞書読み込み完了(fallback) のいずれの後も
    /// アクティブビューのハイライトが現在の照合器と一致し、`end_search` で外れること。
    #[test]
    fn highlight_follows_every_entry() {
        let (mut state, handle) = state_with_names();
        let window = HWND::default();

        // 入口 1: 検索開始（`start_search` 経由）。
        SearchController::start_search(&mut state, window, 'a');
        KeyboardHandler::perform_search_and_jump(&mut state, false);
        assert!(state.ui.search_state.is_searching);
        assert!(
            Arc::ptr_eq(
                &current(&handle).expect("開始後はハイライトが付く"),
                state.ui.search_state.matcher()
            ),
            "開始直後、ハイライトの照合器が現在の照合器と一致しない"
        );

        // 入口 2: 追加入力（`handle_search_input`）。
        KeyboardHandler::handle_search_input(&mut state, window, 'l');
        assert!(
            Arc::ptr_eq(
                &current(&handle).expect("追加入力後もハイライトが付く"),
                state.ui.search_state.matcher()
            ),
            "追加入力後、ハイライトの照合器が追随していない"
        );

        // 入口 3: 次項目サーチ。
        KeyboardHandler::perform_search_and_jump(&mut state, true);
        assert!(
            Arc::ptr_eq(
                &current(&handle).expect("次項目サーチ後もハイライトが付く"),
                state.ui.search_state.matcher()
            ),
            "次項目サーチ後、ハイライトの照合器が追随していない"
        );

        // 入口 4: Backspace 相当（`pop_char` + `perform_search_and_jump`）。
        let dict = state.ui.migemo.dictionary();
        state.ui.search_state.pop_char(dict);
        KeyboardHandler::perform_search_and_jump(&mut state, false);
        assert!(
            Arc::ptr_eq(
                &current(&handle).expect("Backspace 相当のあともハイライトが付く"),
                state.ui.search_state.matcher()
            ),
            "Backspace 相当のあと、ハイライトの照合器が追随していない"
        );

        // `end_search` でハイライトが外れる。
        SearchController::end_search(&mut state, window);
        assert!(
            current(&handle).is_none(),
            "end_search 後もハイライトが残っている"
        );
    }

    /// `on_migemo_dictionary_loaded` の fallback 分岐（走査をやり直さない唯一の経路）でも
    /// ハイライトが追随すること。
    #[test]
    fn highlight_follows_the_migemo_fallback_branch() {
        let mut state = create_test_state();
        let handle = seed_active_pane(&mut state, vec![item("alpha.txt"), item("nice.txt")]);
        let window = HWND::default();

        state.ui.migemo.set_loading_for_test();
        SearchController::start_search(&mut state, window, 'k');
        KeyboardHandler::perform_search_and_jump(&mut state, false);
        for c in ['e', 's', 's', 'a', 'n'] {
            KeyboardHandler::handle_search_input(&mut state, window, c);
        }
        // 読み込み中はどの候補にも当たらず `n` へ潰れているはず（前提）。
        assert_eq!(state.ui.search_state.query(), "n");
        assert!(current(&handle).is_some(), "前提: 検索中はハイライトが付く");

        // 「けっさん」を引けない辞書が届く → fallback 分岐（当たらないので `reset_query_keeping_typed`）。
        state
            .ui
            .migemo
            .set_dictionary_for_test(MigemoDictionary::parse("ほうこく\t報告\n"));
        KeyboardHandler::on_migemo_dictionary_loaded(&mut state);

        assert!(
            Arc::ptr_eq(
                &current(&handle).expect("fallback 後もハイライトが付く"),
                state.ui.search_state.matcher()
            ),
            "migemo fallback 分岐のあと、ハイライトの照合器が追随していない"
        );
    }

    /// アクティブペインのアクティブタブだけがハイライトを受け取る。
    #[test]
    fn only_active_tab_gets_highlight() {
        let mut state = create_test_state();
        // 2 つ目のタブを同じペインへ足す（非アクティブタブ）。
        let second_tab = state.ui.pane_manager.panes[0].add_tab(
            crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from("C:\\")),
        );
        let active_handle = attach_highlight_mock(&mut state, 0, 0);
        let other_tab_handle = attach_highlight_mock(&mut state, 0, second_tab);
        enable_role_resolve_jobs(&mut state);
        crate::presentation::windows::window_state::DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![item("alpha.txt"), item("bravo.txt")],
            None,
            true,
        )
        .expect("apply_items_to_pane should succeed");

        // 2 つ目のペインも足す（非アクティブペイン）。
        crate::presentation::windows::window_state::pane_test_support::push_second_pane(&mut state);
        let other_pane_handle = attach_highlight_mock(&mut state, 1, 0);

        let window = HWND::default();
        SearchController::start_search(&mut state, window, 'a');
        KeyboardHandler::perform_search_and_jump(&mut state, false);

        assert!(
            current(&active_handle).is_some(),
            "アクティブペイン・アクティブタブはハイライトを受け取る"
        );
        assert!(
            current(&other_tab_handle).is_none(),
            "同じペインの非アクティブタブはハイライトを受け取らない"
        );
        assert!(
            current(&other_pane_handle).is_none(),
            "非アクティブペインはハイライトを受け取らない"
        );
    }

    /// 検索中のペイン 0 と、非アクティブなペイン 1 を持つ状態。
    fn searching_with_second_pane() -> (WindowState, HighlightHandle) {
        let (mut state, handle) = state_with_names();
        crate::presentation::windows::window_state::pane_test_support::push_second_pane(&mut state);
        attach_highlight_mock(&mut state, 1, 0);
        SearchController::start_search(&mut state, HWND::default(), 'a');
        KeyboardHandler::perform_search_and_jump(&mut state, false);
        assert!(
            current(&handle).is_some(),
            "前提: 検索元にハイライトが付いている"
        );
        (state, handle)
    }

    /// マウスでのペイン切り替え（`url_changed` へ合流する）で検索が終わり、検索元の
    /// ハイライトが外れる（#2296）。`url_changed` からの呼び出しが欠けると落ちる。
    #[test]
    fn search_ends_when_active_pane_switches() {
        let (mut state, handle) = searching_with_second_pane();
        state.ui.pane_manager.set_active_pane_index(1);
        crate::presentation::panels::PanelHost::url_changed(&mut state, HWND::default());
        assert!(
            !state.ui.search_state.is_searching,
            "ペイン切り替えで検索が終わる"
        );
        assert!(current(&handle).is_none(), "検索元にハイライトが残っている");
    }

    /// 同じペイン内のタブ切り替えでも検索が終わる（#2296）。
    #[test]
    fn search_ends_when_active_tab_switches() {
        let (mut state, handle) = state_with_names();
        let second_tab = state.ui.pane_manager.panes[0].add_tab(
            crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from("C:\\")),
        );
        attach_highlight_mock(&mut state, 0, second_tab);
        SearchController::start_search(&mut state, HWND::default(), 'a');
        KeyboardHandler::perform_search_and_jump(&mut state, false);
        assert!(
            current(&handle).is_some(),
            "前提: 検索元にハイライトが付いている"
        );

        state.ui.pane_manager.panes[0].set_active_tab_index(second_tab);
        crate::presentation::panels::PanelHost::url_changed(&mut state, HWND::default());
        assert!(
            !state.ui.search_state.is_searching,
            "タブ切り替えで検索が終わる"
        );
        assert!(current(&handle).is_none(), "検索元にハイライトが残っている");
    }

    /// ビューが変わらない `url_changed`（同じビューの再列挙の完了など）では検索を続ける
    /// （#2296）。判定を「呼ばれたら終える」にすると落ちる。
    #[test]
    fn search_survives_url_changed_on_the_same_view() {
        let (mut state, handle) = searching_with_second_pane();
        crate::presentation::panels::PanelHost::url_changed(&mut state, HWND::default());
        assert!(
            state.ui.search_state.is_searching,
            "同じビューでは検索を続ける"
        );
        assert!(
            Arc::ptr_eq(
                &current(&handle).expect("ハイライトは残る"),
                state.ui.search_state.matcher()
            ),
            "ハイライトの照合器が現在の照合器と一致しない"
        );
    }

    /// 検索元が分からない（`start_search` を通らずに検索中になった）ときは、ビューが
    /// 変わっても判定を見送る（#2296）。見送りを外すと `None` との比較で終わってしまい落ちる。
    #[test]
    fn search_without_origin_is_left_alone_on_url_changed() {
        let (mut state, _handle) = state_with_names();
        crate::presentation::windows::window_state::pane_test_support::push_second_pane(&mut state);
        state.ui.search_state.is_searching = true;
        assert!(
            state.ui.search_state.origin_view.is_none(),
            "前提: 検索元が不明"
        );

        state.ui.pane_manager.set_active_pane_index(1);
        crate::presentation::panels::PanelHost::url_changed(&mut state, HWND::default());
        assert!(
            state.ui.search_state.is_searching,
            "検索元が不明なら切り替えでも検索を続ける"
        );
    }

    /// 別ペインのホームビューがフォーカスを得た（`HVN_GOT_FOCUS`・`url_changed` を通らない）
    /// ときも検索が終わる（#2296）。
    #[test]
    fn search_ends_when_home_view_gains_focus_in_other_pane() {
        use crate::presentation::components::home_view::HVN_GOT_FOCUS;
        use windows::Win32::Foundation::LPARAM;
        use windows::Win32::UI::Controls::NMHDR;

        let (mut state, handle) = searching_with_second_pane();
        let nmhdr = NMHDR {
            hwndFrom: HWND::default(),
            idFrom: crate::presentation::constants::id::HOME_VIEW_2 as usize,
            code: HVN_GOT_FOCUS,
        };
        let handled = unsafe {
            crate::presentation::windows::home_view_notify_handler::handle(
                &mut state,
                HWND::default(),
                LPARAM(&nmhdr as *const NMHDR as isize),
                HVN_GOT_FOCUS,
            )
        };
        assert!(handled.is_some(), "前提: HVN_GOT_FOCUS が処理された");
        assert_eq!(state.ui.pane_manager.active_pane_index(), 1);
        assert!(
            !state.ui.search_state.is_searching,
            "ホームへの移動で検索が終わる"
        );
        assert!(current(&handle).is_none(), "検索元にハイライトが残っている");
    }
}

#[cfg(test)]
mod tests {
    //! インクリメンタルサーチのジャンプが、`ensure_visible` のプログラム的スクロールで初めて
    //! 可視になった行のロール解決（アイコン／サムネイル）を投入すること（#1116）。
    //!
    //! ビューは `ensure_visible` を親へ通知しない（`ILVN_VIEWPORT_CHANGED` はユーザーのスクロールと
    //! リサイズだけ）。投入しないとユーザーが手でスクロールするまで仮アイコンが残る。
    use super::*;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, icon_role_submitted, seed_list_with_viewport,
    };
    use std::path::PathBuf;

    /// 名前順に並べても入力順が保たれる一覧（`f000.txt`..）＋末尾に `zebra.txt`。
    /// 一致行を末尾に置くことで、バッファ（`DEFAULT_VIEWPORT_BUFFER` = 10 件）では届かない
    /// 距離のジャンプになる。
    fn far_match_items(count: usize) -> Vec<FileItem> {
        let mut items: Vec<FileItem> = (0..count)
            .map(|i| {
                let name = format!("f{i:03}.txt");
                FileItem::new(
                    name.clone(),
                    PathBuf::from(format!("C:\\{name}")),
                    FileType::File,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        items.push(FileItem::new(
            "zebra.txt".to_string(),
            PathBuf::from("C:\\zebra.txt"),
            FileType::File,
            0,
            None,
            0,
        ));
        items
    }

    /// 先頭 10 行だけが見える 101 件の一覧を用意する。末尾 `zebra.txt` の表示 index は 100。
    fn state_with_far_match() -> WindowState {
        let mut state = create_test_state();
        seed_list_with_viewport(&mut state, far_match_items(100), 10);
        assert!(
            !icon_role_submitted(&state, 100),
            "前提: 窓の外（表示 index 100）は列挙完了時の seed では未投入"
        );
        state
    }

    #[test]
    fn forward_jump_submits_role_resolve_for_revealed_row() {
        let mut state = state_with_far_match();
        state.ui.search_state.set_query("zebra", None);

        KeyboardHandler::perform_search_and_jump(&mut state, false);

        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(100),
            "前提: 末尾の一致行へ飛んでいる"
        );
        assert!(
            icon_role_submitted(&state, 100),
            "ジャンプのスクロールで初めて可視になった行にもロール解決が投入される（#1116）"
        );
    }

    #[test]
    fn backward_jump_submits_role_resolve_for_revealed_row() {
        let mut state = state_with_far_match();
        state.ui.search_state.set_query("zebra", None);

        // 逆方向は末尾から探すので、先頭にいる状態でも末尾の一致行へ飛ぶ。
        KeyboardHandler::perform_search_and_jump_backward(&mut state, false);

        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(100),
            "前提: 末尾の一致行へ飛んでいる"
        );
        assert!(
            icon_role_submitted(&state, 100),
            "逆方向サーチのジャンプでも投入される（#1116）"
        );
    }
}

#[cfg(test)]
mod isearch_action_tests {
    //! `isearch_action`（#1380）: chord × 実効起動修飾 × 検索中かどうか → 振る舞い。
    //!
    //! グローバル [`binding::isearch_keys`] はテストから差し替えられない（`OnceLock`）ため、
    //! [`IncrementalSearchKeys`] を直接組み立てて渡す。

    use super::*;
    use crate::presentation::keyboard::constants::KEY_K;

    fn chord(key: u16, ctrl: bool, shift: bool, alt: bool) -> Chord {
        Chord {
            key,
            ctrl,
            shift,
            alt,
        }
    }

    fn modifiers(ctrl: bool, shift: bool, alt: bool) -> binding::Modifiers {
        binding::Modifiers { ctrl, shift, alt }
    }

    /// 既定設定（forward=Ctrl / backward=Ctrl+Shift）での振る舞い。
    #[test]
    fn isearch_action_follows_keys() {
        let default_keys = IncrementalSearchKeys::default();

        assert_eq!(
            isearch_action(chord(KEY_K, true, false, false), default_keys, false),
            IsearchAction::Forward,
            "既定の Ctrl+K は正方向起動"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, true, true, false), default_keys, false),
            IsearchAction::Backward,
            "既定の Ctrl+Shift+K は逆方向起動"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, true, false, true), default_keys, true),
            IsearchAction::None,
            "Ctrl+Alt+K はどちらの起動キーとも一致せず、検索中でも追加しない"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, false, false, false), default_keys, true),
            IsearchAction::Append,
            "検索中の修飾なし K は照合語へ追加"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, false, true, false), default_keys, true),
            IsearchAction::Append,
            "検索中の Shift+K も追加（Shift だけなら Ctrl/Alt を伴わない）"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, false, false, false), default_keys, false),
            IsearchAction::None,
            "非検索中の修飾なし K は対象外"
        );

        // Alt 設定（forward=Alt, backward=Alt+Shift）。
        let alt_keys = IncrementalSearchKeys {
            forward: Some(modifiers(false, false, true)),
            backward: Some(modifiers(false, true, true)),
        };
        assert_eq!(
            isearch_action(chord(KEY_K, false, false, true), alt_keys, false),
            IsearchAction::Forward,
            "Alt 設定では Alt+K が正方向起動"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, true, false, false), alt_keys, false),
            IsearchAction::None,
            "Alt 設定では Ctrl+K はもう起動キーでない"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, true, false, false), alt_keys, true),
            IsearchAction::None,
            "Alt 設定の検索中でも Ctrl+K は追加しない（Ctrl を伴うため）"
        );

        // Shift 設定（forward=Shift, backward=割り当てなし）。
        let shift_keys = IncrementalSearchKeys {
            forward: Some(modifiers(false, true, false)),
            backward: None,
        };
        assert_eq!(
            isearch_action(chord(KEY_K, false, true, false), shift_keys, false),
            IsearchAction::Forward,
            "Shift 設定では Shift+K が正方向起動"
        );
        assert_eq!(
            isearch_action(chord(KEY_K, false, true, false), shift_keys, true),
            IsearchAction::Forward,
            "検索中でも起動キーそのものは常に起動として扱う（Append にならない）"
        );
    }
}
