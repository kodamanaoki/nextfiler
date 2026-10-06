//! 直前のファイル操作前のマーク状態を復元する（#1394）。
//!
//! - **直前 1 世代だけ**を覚える。ウィンドウ全体で 1 スロットで、ファイル操作をまたぐたびに
//!   上書きする（履歴は持たない）。
//! - **永続化しない。** ウィンドウを閉じれば消える一時的な控えで、`config.toml` へは書かない。
//! - **場所が一致するときだけ復元する**（狭い側へ倒す）。保存時の [`VirtualPath`] とアクティブ
//!   タブの現在パスが一致しないと、`set_checks_by_path` の実体パス照合が別の場所（別 SFTP
//!   ホストの同一パス等）へ意図せず広がりかねない。
//! - **マークが 0 件のときは上書きしない。** 何もマークせずに行ったファイル操作（例: マーク無しの
//!   1 行操作）で前の世代を潰さないため。
//! - **即時フィルターで隠れているマークは採れない。** `checked_paths()` は表示中の行から引くため
//!   （#1407 と同じ制約）。

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::toast_notification::ToastOptions;

use super::WindowState;

/// 直前 1 世代ぶんの、マーク採取時の場所と実体パス集合。
pub struct SavedMarks {
    pub location: VirtualPath,
    pub paths: HashSet<PathBuf>,
    /// 控えるたびに振る通し番号。[`CaptureUndo::revert`] が「スロットがまだ自分の入れた世代か」を
    /// 見分けるためだけに使う（中身が同じ別の控えと区別するので、パス集合では代わりにならない）。
    generation: u64,
}

/// [`SavedMarks::generation`] の採番元。ウィンドウをまたいで一意なら足りる。
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(0);

/// [`MarkMemoryController::capture`] が上書きした前の世代（#2448）。
///
/// 控えた後で操作が始まらなかった・何も転送せずに終わったとき（右ドラッグを始められなかった、
/// ドラッグを Esc で取り消した等, #2463）に [`revert`](Self::revert) へ渡し、何も起きなかった
/// 操作が前の世代を潰さないようにする。
///
/// **ドラッグの終端まで持ち越してよい。** 手動の内部 D&D はメッセージループをまたいで持つので、
/// 間に別の控え（ドラッグ中のキー操作など）が入りうる。`revert` はスロットが自分の入れた世代の
/// ままのときだけ戻し、後から入った世代は潰さない。
#[must_use = "操作が始まらなかったときに revert で控えを取り消す"]
pub struct CaptureUndo {
    /// 上書きした場合だけ `Some((上書き前のスロット, 入れた世代))`。マーク 0 件などで上書き
    /// しなかったら `None`——取り消しても何もしない（その間に控えられた別の世代を潰さない）。
    replaced: Option<(Option<SavedMarks>, u64)>,
}

impl CaptureUndo {
    /// 控えを取り消し、スロットを [`MarkMemoryController::capture`] の前へ戻す。スロットが
    /// 既に別の控えで上書きされていたら何もしない（そちらが新しい「直前のマーク」）。
    pub fn revert(self, state: &mut WindowState) {
        let Some((previous, installed)) = self.replaced else {
            return;
        };
        if state
            .ui
            .mark_memory
            .as_ref()
            .is_some_and(|s| s.generation == installed)
        {
            state.ui.mark_memory = previous;
        }
    }
}

pub struct MarkMemoryController;

impl MarkMemoryController {
    /// アクティブペインのアクティブタブのマークを控える。マークが 0 件なら何もしない
    /// （前の世代を残す）。戻り値は上書きした前の世代で、操作が実行されると決まっている
    /// 呼び出し側は捨ててよい。
    pub fn capture(state: &mut WindowState) -> CaptureUndo {
        let unchanged = CaptureUndo { replaced: None };
        let active_pane_idx = state.ui.pane_manager.active_pane_index();
        let Some(pane) = state.ui.pane_manager.panes.get(active_pane_idx) else {
            return unchanged;
        };
        let tab = pane.active_tab();
        let Some(list_view) = &tab.list_view else {
            return unchanged;
        };
        let paths: HashSet<PathBuf> = list_view.checked_paths().into_iter().collect();
        if paths.is_empty() {
            return unchanged;
        }
        let location = tab.navigator.get_current_path().clone();
        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let previous = state.ui.mark_memory.replace(SavedMarks {
            location,
            paths,
            generation,
        });
        CaptureUndo {
            replaced: Some((previous, generation)),
        }
    }

    /// 控えたマークを復元する。スロットが無い・場所が違う・現在の一覧に一致する行が 0 件の
    /// いずれでも何もせずトーストで知らせる。スロットは消さない。
    pub fn restore(state: &mut WindowState) {
        let active_pane_idx = state.ui.pane_manager.active_pane_index();
        let restored = (|| {
            let saved = state.ui.mark_memory.as_ref()?;
            let pane = state.ui.pane_manager.panes.get(active_pane_idx)?;
            let tab = pane.active_tab();
            if tab.navigator.get_current_path() != &saved.location {
                return None;
            }
            let list_view = tab.list_view.as_ref()?;
            // 一致件数は「復元前に控えておいたマークを、一致 0 件なら戻す」形で判定する
            // （表示中の行から事前に数える手段が `checked_paths()`/`set_checks_by_path` しか
            // 無いため）。
            let previous = list_view.checked_paths();
            list_view.set_checks_by_path(&saved.paths);
            if list_view.checked_paths().is_empty() {
                let previous: HashSet<PathBuf> = previous.into_iter().collect();
                list_view.set_checks_by_path(&previous);
                None
            } else {
                Some(())
            }
        })();

        if restored.is_none()
            && let Some(toast) = &mut state.ui.toast_manager
        {
            toast.show(ToastOptions::info(crate::fl!("toast-mark-restore-none")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::DirectoryListingController;
    use crate::presentation::windows::window_state::pane_test_support::{
        attach_mock_list_view, create_test_state, mk_item,
    };

    fn seed_items(state: &mut WindowState, names: &[&str]) {
        attach_mock_list_view(state);
        let items = names.iter().map(|n| mk_item(n)).collect();
        DirectoryListingController::apply_items_to_pane(state, 0, items, None, true)
            .expect("apply_items_to_pane should succeed");
    }

    fn checked_paths(state: &WindowState) -> HashSet<PathBuf> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("一覧がある")
            .checked_paths()
            .into_iter()
            .collect()
    }

    fn mark_by_name(state: &WindowState, names: &[&str]) {
        let paths: HashSet<PathBuf> = names.iter().map(|n| mk_item(n).path).collect();
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("一覧がある")
            .set_checks_by_path(&paths);
    }

    #[test]
    fn capture_then_restore_rechecks_the_same_paths() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
        mark_by_name(&state, &["a.txt", "b.txt", "c.txt"]);

        let _ = MarkMemoryController::capture(&mut state);
        mark_by_name(&state, &[]);
        assert!(checked_paths(&state).is_empty(), "前提: 一旦全解除");

        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            ["a.txt", "b.txt", "c.txt"]
                .iter()
                .map(|n| mk_item(n).path)
                .collect::<HashSet<_>>(),
        );
    }

    #[test]
    fn capture_with_no_marks_keeps_the_previous_generation() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt"]);
        mark_by_name(&state, &["a.txt"]);

        let _ = MarkMemoryController::capture(&mut state);
        mark_by_name(&state, &[]);

        // 2 回目は空のまま capture する（前の世代を潰さないこと）。
        let _ = MarkMemoryController::capture(&mut state);

        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            [mk_item("a.txt").path].into_iter().collect::<HashSet<_>>(),
            "空の capture は前の世代を上書きしないこと"
        );
    }

    #[test]
    fn restore_replaces_current_marks() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
        mark_by_name(&state, &["a.txt"]);

        let _ = MarkMemoryController::capture(&mut state);
        mark_by_name(&state, &["c.txt"]);

        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            [mk_item("a.txt").path].into_iter().collect::<HashSet<_>>(),
            "復元は置き換え。復元前の別行のマークは外れること"
        );
    }

    #[test]
    fn restore_in_another_location_does_nothing() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt"]);
        mark_by_name(&state, &["a.txt"]);

        let _ = MarkMemoryController::capture(&mut state);
        mark_by_name(&state, &["b.txt"]);

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from("D:\\other")));

        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            [mk_item("b.txt").path].into_iter().collect::<HashSet<_>>(),
            "場所違いでは何も変わらないこと"
        );
    }

    #[test]
    fn restore_drops_paths_that_no_longer_exist() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
        mark_by_name(&state, &["a.txt", "b.txt", "c.txt"]);

        let _ = MarkMemoryController::capture(&mut state);

        // b.txt が消えた状態を模す（一覧から外れる）。
        seed_items(&mut state, &["a.txt", "c.txt"]);

        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            ["a.txt", "c.txt"]
                .iter()
                .map(|n| mk_item(n).path)
                .collect::<HashSet<_>>(),
            "残っている行だけがマークされること"
        );
    }

    #[test]
    fn restore_with_no_match_keeps_the_current_marks() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
        mark_by_name(&state, &["a.txt"]);

        let _ = MarkMemoryController::capture(&mut state);

        // a.txt が消え、利用者は c.txt をマークし直している。
        seed_items(&mut state, &["b.txt", "c.txt"]);
        mark_by_name(&state, &["c.txt"]);

        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            [mk_item("c.txt").path].into_iter().collect::<HashSet<_>>(),
            "一致 0 件の復元は今のマークを消さないこと"
        );
    }

    #[test]
    fn restore_without_a_saved_generation_changes_nothing() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt"]);
        mark_by_name(&state, &["b.txt"]);

        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            [mk_item("b.txt").path].into_iter().collect::<HashSet<_>>(),
        );
    }

    /// 始まらなかった操作（#2448: 右ドラッグを始められなかった）の控えを取り消すと、
    /// 上書きされた前の世代が戻る。
    #[test]
    fn revert_after_capture_restores_the_previous_generation() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
        mark_by_name(&state, &["a.txt"]);
        let _ = MarkMemoryController::capture(&mut state);

        mark_by_name(&state, &["b.txt"]);
        let undo = MarkMemoryController::capture(&mut state);
        undo.revert(&mut state);

        mark_by_name(&state, &["c.txt"]);
        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            [mk_item("a.txt").path].into_iter().collect::<HashSet<_>>(),
            "取り消した控え（b.txt）ではなく前の世代（a.txt）が復元されること"
        );
    }

    /// 最初の控えを取り消すと、スロットは空へ戻る（今のマークを覚えたまま残さない）。
    #[test]
    fn revert_of_the_first_capture_leaves_no_generation() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt"]);
        mark_by_name(&state, &["a.txt"]);

        let undo = MarkMemoryController::capture(&mut state);
        undo.revert(&mut state);

        assert!(
            state.ui.mark_memory.is_none(),
            "控える前のスロット（空）へ戻ること"
        );
    }

    /// マーク 0 件で上書きしなかった控えの取り消しは何もしない——前の世代を消さない。
    #[test]
    fn revert_of_a_no_op_capture_keeps_the_slot() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt"]);
        mark_by_name(&state, &["a.txt"]);
        let _ = MarkMemoryController::capture(&mut state);

        mark_by_name(&state, &[]);
        let undo = MarkMemoryController::capture(&mut state);
        undo.revert(&mut state);

        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            [mk_item("a.txt").path].into_iter().collect::<HashSet<_>>(),
            "上書きしなかった控えの取り消しで前の世代が消えないこと"
        );
    }

    /// ドラッグの終端まで持ち越した控え（#2463）を取り消しても、その間に入った別の控えは
    /// 潰さない。**落ちる条件**: `revert` が世代を見ずにスロットを戻す（ドラッグ中の操作が
    /// 控えた「直前のマーク」が、取り消したドラッグの巻き添えで消える）。
    #[test]
    fn revert_leaves_a_later_capture_alone() {
        let mut state = create_test_state();
        seed_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
        mark_by_name(&state, &["a.txt"]);
        let carried = MarkMemoryController::capture(&mut state);

        mark_by_name(&state, &["b.txt"]);
        let _ = MarkMemoryController::capture(&mut state);
        carried.revert(&mut state);

        mark_by_name(&state, &["c.txt"]);
        MarkMemoryController::restore(&mut state);

        assert_eq!(
            checked_paths(&state),
            [mk_item("b.txt").path].into_iter().collect::<HashSet<_>>(),
            "後から入った控え（b.txt）が残ること"
        );
    }
}
