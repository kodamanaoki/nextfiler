//! プレビューを次/前の「ファイル」へ送る（#1408 M1）。
//!
//! プレビューペインは一覧のカーソルへ追随する設計（[`PreviewController`]）なので、「送る」の
//! 実体は一覧のカーソル移動でしかない。この器は
//!
//! 1. 送り先の行を決める（ディレクトリと `..` を飛ばす）
//! 2. カーソル（ハイライト）だけを動かす（チェック集合は触らない）
//! 3. プレビューを送り先へ追随させる
//!
//! の 3 手を 1 つの動詞にまとめる。#2 の後始末で [`PreviewController::update_for_selection`]
//! を**明示的に呼ぶ**のは、`set_selected_item` がビューの外から呼ぶ操作だから。実機でも
//! `ILVN_COMMAND_TARGET_CHANGED` はその場では飛ばず、`invalidate()` が起こす次の `WM_PAINT`
//! の出口（`item_list_view.rs::wnd_proc` → `notify_command_target_if_changed`）でようやく
//! 飛ぶ。モックのビューにはメッセージループが無いのでこの経路は永久に飛ばない
//! （`SearchController::perform_search_and_jump` と `toggle_selection_and_advance` も同じ理由で
//! 同じ手当てをしている）。合流点を直接呼べば実機でもテストでも決定的に追随する。
//! 二重に呼ばれても `update_for_selection` は `preview_shown` の比較で弾くので害はない。

use super::{PreviewController, RolesController, WindowState};

/// 送りの向き。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvanceDirection {
    Next,
    Prev,
}

pub struct PreviewAdvanceController;

impl PreviewAdvanceController {
    /// `preview-next` / `preview-prev` の本体。
    ///
    /// プレビューが非表示のとき（[`PreviewController::is_active`] が false）はカーソルを動かさず
    /// トースト（`toast-preview-advance-unavailable`）で返る。送り先が無い（その方向にファイル
    /// 行が無い）ときもカーソルを動かさずトースト（`toast-preview-advance-no-more`）で返る。
    pub fn advance(state: &mut WindowState, dir: AdvanceDirection) {
        use crate::presentation::components::toast_notification::ToastOptions;

        if !PreviewController::is_active(state) {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-preview-advance-unavailable"
                )));
            }
            return;
        }

        let pane_index = state.ui.pane_manager.active_pane_index();
        let target = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| {
                let len = lv.get_item_count().max(0) as usize;
                let from = lv.get_focused_item_index().map(|i| i.max(0) as usize);
                let is_file = |i: usize| lv.item_at(i).is_some_and(|item| !item.file_type.is_dir());
                Self::next_file_index(len, from, dir, &is_file)
            });

        let Some(index) = target else {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-preview-advance-no-more"
                )));
            }
            return;
        };

        if let Some(lv) = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref()
        {
            lv.set_selected_item(index as i32);
            lv.ensure_visible(index as i32);
        }
        // ビューの借用を手放した後に呼ぶ（プログラム的スクロールは親へ通知されないため、
        // #1116 と同じ手当て）。
        RolesController::update_roles_viewport_for_active_tab(state, pane_index);
        // 上のモジュール doc のとおり、合流点を明示的に呼ぶ。
        PreviewController::update_for_selection(state, pane_index);
    }

    /// 送り先の行を決める純関数。
    ///
    /// `from` は現在のカーソル行（無ければ `None`）。`is_file(i)` は i 行目が「送りの対象になる
    /// ファイル」か（ディレクトリと `..` は false）。`from` 自身は含めずその次/前から走査し、
    /// 折り返しはしない（端に達したら `None`）。
    pub(crate) fn next_file_index(
        len: usize,
        from: Option<usize>,
        dir: AdvanceDirection,
        is_file: &dyn Fn(usize) -> bool,
    ) -> Option<usize> {
        match dir {
            AdvanceDirection::Next => {
                let start = from.map(|f| f + 1).unwrap_or(0);
                (start..len).find(|&i| is_file(i))
            }
            AdvanceDirection::Prev => {
                let end = from.unwrap_or(len);
                (0..end).rev().find(|&i| is_file(i))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::{FileItem, FileType};
    use crate::presentation::windows::window_state::DirectoryListingController;
    use crate::presentation::windows::window_state::pane_test_support::{
        attach_mock_list_view, create_test_state, mk_item,
    };

    fn parent_dir_item() -> FileItem {
        FileItem::new(
            "..".to_string(),
            std::path::PathBuf::from("C:\\"),
            FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    fn dir_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(format!("C:\\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// プレビューを開いた状態で `items` を一覧へ載せ、`target` の行へカーソルを置く。
    fn state_with_items(items: Vec<FileItem>, target: &str) -> WindowState {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        state.ui.layout_state.preview_visible = true;
        DirectoryListingController::apply_items_to_pane(&mut state, 0, items, Some(target), true)
            .expect("apply_items_to_pane should succeed");
        state
    }

    fn focused_index(state: &WindowState) -> Option<i32> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()?
            .get_focused_item_index()
    }

    /// チェック（マーク）が付いている行の実体パス。
    ///
    /// **`get_selected_item_indices()` は使わない。** あれは実ビューではハイライト選択を返し
    /// （`ports.rs` が `selected_indices()` へ委譲する）、`MockListView` ではチェック集合を
    /// 返す——意味がモックと実物で食い違うので、チェックを見る道具にはならない。
    fn checked_paths(state: &WindowState) -> Vec<std::path::PathBuf> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("一覧がある")
            .checked_paths()
    }

    /// 送りがフォルダー行を飛ばして次のファイルへ進むこと。
    ///
    /// **`..` の取りこぼしはここでは見えない。** `..` は必ず表示順の先頭にあり、Next の走査は
    /// カーソルの次から始まるので一度も評価されない。`..` を踏むのは Prev で先頭まで戻るとき
    /// だけなので、そちらは
    /// [`advancing_backwards_stops_at_the_first_file`](self::advancing_backwards_stops_at_the_first_file)
    /// が見る（`FileItem::is_dir` を使った誤実装を入れて、落ちるのがあちらだけであることを
    /// 確認済み）。
    #[test]
    fn advancing_skips_folders_and_the_parent_entry() {
        let mut state = state_with_items(
            vec![
                parent_dir_item(),     // 0: ..
                dir_item("folder-a"),  // 1: フォルダー
                mk_item("first.txt"),  // 2: ファイル
                dir_item("folder-b"),  // 3: フォルダー
                mk_item("second.txt"), // 4: ファイル
            ],
            "first.txt",
        );
        assert_eq!(
            focused_index(&state),
            Some(2),
            "前提: first.txt にカーソルがある"
        );

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        assert_eq!(
            focused_index(&state),
            Some(4),
            "フォルダーを飛ばして次のファイル行へ進むこと"
        );
    }

    #[test]
    fn advancing_at_the_last_file_reports_the_boundary() {
        let mut state = state_with_items(
            vec![
                mk_item("first.txt"),
                dir_item("folder-a"),
                mk_item("second.txt"),
            ],
            "second.txt",
        );
        assert_eq!(focused_index(&state), Some(2));

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        assert_eq!(
            focused_index(&state),
            Some(2),
            "末尾のファイルからさらに Next してもカーソルは動かないこと"
        );
    }

    /// 先頭のファイルより前へは行かないこと。**`..` を飛ばすかを実際に見る唯一のテスト。**
    ///
    /// 並びの先頭に `..`、その次にフォルダーを置き、最初のファイルから Prev する。判定に
    /// `FileItem::is_dir`（`FileType::Directory` としか比較せず、`ParentDir` に false を返す）を
    /// 使った実装だと、`..` を「ファイル」と読んで index 0 へカーソルが飛ぶ。Next 方向の
    /// テストではこの誤りは捕まらない（`..` は先頭にしか無く、前へ走査しないと踏まない）。
    #[test]
    fn advancing_backwards_stops_at_the_first_file() {
        let mut state = state_with_items(
            vec![
                parent_dir_item(),     // 0: ..
                dir_item("folder-a"),  // 1: フォルダー
                mk_item("first.txt"),  // 2: 最初のファイル
                mk_item("second.txt"), // 3
            ],
            "first.txt",
        );
        assert_eq!(
            focused_index(&state),
            Some(2),
            "前提: 最初のファイルにカーソルがある"
        );

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Prev);

        assert_eq!(
            focused_index(&state),
            Some(2),
            "`..` もフォルダーもファイルではないので、カーソルは動かないこと"
        );
    }

    /// 送りが動かすのは**カーソル（ハイライト）だけ**で、チェック（マーク）は残ること。
    ///
    /// 見るのは `checked_paths()` である。`get_selected_item_indices()` は**実ビューでは
    /// ハイライトを返す**（`ports.rs` は `selected_indices()` へ委譲する）のに、`MockListView`
    /// はチェック集合を返す——つまりあちらを「チェック」として読むテストは、モックの上でしか
    /// 成り立たない主張になる。`checked_paths()` は両方でチェック集合を指す。
    #[test]
    fn advancing_moves_the_highlight_without_touching_the_checks() {
        let mut state = state_with_items(
            vec![
                mk_item("first.txt"),
                mk_item("second.txt"),
                mk_item("third.txt"),
            ],
            "first.txt",
        );
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.toggle_selection(1);
            lv.toggle_selection(2);
        }
        let before = checked_paths(&state);
        assert_eq!(before.len(), 2, "前提: 2 件チェック済み: {before:?}");

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        assert_eq!(focused_index(&state), Some(1), "カーソルは動く");
        assert_eq!(
            checked_paths(&state),
            before,
            "送ってもチェック集合は変わらないこと"
        );
    }

    /// 送った後に `preview_shown` が送り先のファイルを指していること。
    ///
    /// **`update_for_selection` の明示呼び出しを外すと落ちる**（モックのビューには
    /// `WM_PAINT` を起こすメッセージループが無いので、それに乗る通知経路は永久に飛ばない）。
    #[test]
    fn advancing_updates_the_preview_without_waiting_for_a_paint() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        let shown = state
            .ui
            .layout_state
            .preview_shown
            .as_ref()
            .expect("プレビュー表示中なら対象が決まっているはず");
        assert!(
            matches!(shown, crate::presentation::windows::window_state::layout_state::PreviewShown::File { name, .. } if name == "second.txt"),
            "送り先（second.txt）を映していること: {shown:?}"
        );
    }

    #[test]
    fn advancing_while_the_preview_is_hidden_does_nothing() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        state.ui.layout_state.preview_visible = false;

        PreviewAdvanceController::advance(&mut state, AdvanceDirection::Next);

        assert_eq!(
            focused_index(&state),
            Some(0),
            "プレビュー非表示ならカーソルを動かさないこと"
        );
    }

    // ─── `next_file_index`（純関数）───────────────────────────────────────

    #[test]
    fn next_file_index_from_none_finds_the_first_file_forward() {
        let is_file = |i: usize| i != 0; // index 0 だけディレクトリ相当
        assert_eq!(
            PreviewAdvanceController::next_file_index(3, None, AdvanceDirection::Next, &is_file),
            Some(1)
        );
    }

    #[test]
    fn next_file_index_from_none_finds_the_last_file_backward() {
        let is_file = |i: usize| i != 2; // index 2 だけディレクトリ相当
        assert_eq!(
            PreviewAdvanceController::next_file_index(3, None, AdvanceDirection::Prev, &is_file),
            Some(1)
        );
    }

    #[test]
    fn next_file_index_does_not_wrap_around() {
        let is_file = |_: usize| true;
        assert_eq!(
            PreviewAdvanceController::next_file_index(3, Some(2), AdvanceDirection::Next, &is_file),
            None
        );
        assert_eq!(
            PreviewAdvanceController::next_file_index(3, Some(0), AdvanceDirection::Prev, &is_file),
            None
        );
    }
}
