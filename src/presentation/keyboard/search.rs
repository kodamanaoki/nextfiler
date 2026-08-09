use super::KeyboardHandler;
use crate::presentation::windows::window_state::{RolesController, SearchController, WindowState};
use windows::Win32::Foundation::LRESULT;

impl KeyboardHandler {
    pub fn handle_search(
        state: &mut WindowState,
        window: windows::Win32::Foundation::HWND,
        vkey: u16,
        ctrl_pressed: bool,
        shift_pressed: bool,
    ) -> Option<LRESULT> {
        // A-Z 以外は検索対象外 -> None -> handler.rs で検索終了処理へ
        if !(0x41..=0x5A).contains(&vkey) {
            return None;
        }

        let c = (vkey as u8) as char;

        // Shift+Ctrl: 逆方向サーチ
        if shift_pressed && ctrl_pressed {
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
                        &state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index];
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
            return Some(LRESULT(0));
        }

        // Ctrlキー押下時: 常に検索入力として処理（新規開始または追加）
        if ctrl_pressed {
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
                        &state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index];
                    active_pane
                        .active_tab()
                        .list_view
                        .as_ref()
                        .and_then(|lv| lv.get_focused_item_index())
                };
                let start_from_current = current_focused_index
                    .and_then(|idx| {
                        let active_pane =
                            &state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index];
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
            return Some(LRESULT(0));
        }

        // Ctrlなし: 検索中なら文字追加として処理
        if state.ui.search_state.is_searching {
            Self::handle_search_input(state, window, c);
            return Some(LRESULT(0));
        }

        None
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
            let pane_index = state.ui.pane_manager.active_pane_index;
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
            let pane_index = state.ui.pane_manager.active_pane_index;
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
    }

    pub fn handle_search_input(
        state: &mut WindowState,
        window: windows::Win32::Foundation::HWND,
        c: char,
    ) {
        let c_lower = c.to_ascii_lowercase();
        let current_query = state.ui.search_state.query().to_string();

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
        // 辞書がまだ読み込み中か（#864）。下のリセット判定で使う。
        let dictionary_loading = matches!(
            state.ui.migemo.status(),
            crate::presentation::windows::window_state::MigemoStatus::Loading
        );
        let combined_query = format!("{}{}", current_query, c_lower);
        state
            .ui
            .search_state
            .set_query(combined_query, dict.clone());

        // 拡張したクエリに該当が無ければ、入力した 1 文字だけのクエリへ置き換えて検索し直す。
        //
        // **ただし辞書の読み込み中はリセットしない（#864）。** リセットは「打ち間違い、または
        // 別のファイルを探し始めた」と読むための仕組みだが、読み込み中に該当が無いのはクエリの
        // せいではなく辞書がまだ無いせいでもある。日本語名しか無いフォルダーで `kessan` と
        // 打つと 1 文字ごとに空振りし、`ke` の時点で `e`、最後は `n` だけが残る——読み込みが
        // 終わった頃には元の入力が消えている。読み込み中は入力列を保ち、完了時に届く
        // `MigemoDictionaryLoaded` でクエリ全体を評価し直す。
        if !dictionary_loading && SearchController::find_matching_item_from(state, None).is_none() {
            state.ui.search_state.set_query(c_lower.to_string(), dict);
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
        KeyboardHandler::handle_search(&mut state, HWND::default(), b'K' as u16, true, false);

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

    /// 日本語名しか無い一覧を、辞書の読み込み中に**通常のキー入力経路で**打ち切る。
    ///
    /// レビュー（PR#1321）で指摘された end-to-end の穴。`handle_search_input` は拡張した
    /// クエリに該当が無いと末尾 1 文字へリセットするので、辞書が届く前は 1 文字ごとに空振りし、
    /// `kessan` が `n` まで潰れる。`sync_matcher` で照合器を組み直しても、その頃には
    /// **元の入力が残っていない**。読み込み中はリセットを抑え、完了時にクエリ全体を
    /// 評価し直す（`MigemoDictionaryLoaded` の処理に相当）。
    #[test]
    fn query_survives_typing_while_the_dictionary_is_still_loading() {
        let mut state = create_test_state();
        // 英字名を置かない。置くと途中のクエリが偶然当たってリセットを免れ、
        // 抑制が効いていなくてもテストが通ってしまう。
        seed_list_with_viewport(
            &mut state,
            vec![item("決算資料.xlsx"), item("報告書.docx")],
            10,
        );
        state.ui.migemo.set_loading_for_test();

        // `Ctrl+K` → `e` `s` `s` `a` `n`。すべて通常のキー入力経路を通す。
        KeyboardHandler::handle_search(&mut state, HWND::default(), b'K' as u16, true, false);
        for &c in b"ESSAN" {
            KeyboardHandler::handle_search(&mut state, HWND::default(), c as u16, false, false);
        }

        assert_eq!(
            state.ui.search_state.query(),
            "kessan",
            "読み込み中は空振りでリセットせず入力列を保つ"
        );

        // 読み込み完了 → 完了通知の処理（走査のやり直し）。
        state
            .ui
            .migemo
            .set_dictionary_for_test(MigemoDictionary::parse("けっさん\t決算\n"));
        KeyboardHandler::perform_search_and_jump(&mut state, false);

        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(0),
            "完了後、打ち切った `kessan` のまま「決算資料.xlsx」へ飛ぶ"
        );
    }

    /// 辞書を使わない構成では、リセットの挙動は従来どおり。
    ///
    /// 上の抑制は**読み込み中に限る**。常に抑えてしまうと、打ち間違えたクエリが
    /// 伸び続けて別のファイルを探し直せなくなる（既存仕様の退行）。
    #[test]
    fn query_still_resets_when_no_dictionary_is_loading() {
        let mut state = create_test_state();
        seed_list_with_viewport(&mut state, vec![item("alpha.txt"), item("nice.txt")], 10);
        // 辞書は無効（`Disabled`）のまま。

        KeyboardHandler::handle_search(&mut state, HWND::default(), b'K' as u16, true, false);
        for &c in b"ESSAN" {
            KeyboardHandler::handle_search(&mut state, HWND::default(), c as u16, false, false);
        }

        assert_eq!(
            state.ui.search_state.query(),
            "n",
            "該当が無ければ末尾 1 文字へリセットする（従来どおり）"
        );
        assert_eq!(
            state.ui.search_state.last_match_index,
            Some(1),
            "`n` で `nice.txt` に当たる"
        );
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
