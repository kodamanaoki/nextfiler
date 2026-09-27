//! 逆ペインへのマーク転写（#1459 M3, Directory Opus の Select SOURCETODEST / DESTTOSOURCE 相当）。
//!
//! アクティブペインのマーク（表示中のチェック行）の**名前**を、逆ペインの同名の表示中の行へ
//! マークとして写す（逆方向も同じ経路で扱う）。照合キーは名前——ペイン間ではパスが指す実体が
//! 違い、Google Drive / Box ではパスが項目 ID なので照合キーにできない。名前の同一性は
//! 両ペインの FS の厳しい方（[`NameEquivalence::stricter`]）に従い、キーは
//! [`NameEquivalence::name_key`] を通す（判定側で独自に大文字小文字を畳まない、#970 の規約）。
//!
//! 転写先は**加算**（既存のマークは外さない。他のマーク系コマンドと同じ意味論）。転写先で
//! 即時フィルターに隠れた行と `..` はマークしない（表示中の行だけ）。転写元で隠れている
//! チェックも含めない（モデルが今持つチェックだけ）。

use super::{StatusUiController, WindowState};
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::utils::is_non_folder_listing;
use std::collections::HashSet;

/// マークを転写する向き。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum MarkCopyDirection {
    /// アクティブペイン → 逆ペイン（Select SOURCETODEST 相当）。
    ToOther,
    /// 逆ペイン → アクティブペイン（Select DESTTOSOURCE 相当）。
    FromOther,
}

pub struct MarkCopyController;

impl MarkCopyController {
    /// `mark-copy-to-other` / `mark-copy-from-other` の入口。
    ///
    /// 断る条件（この順、いずれもトーストで知らせ何も変えない）:
    /// 1. ペインが 2 未満
    /// 2. どちらかのペインの現在パスが実フォルダーでない一覧（`is_non_folder_listing`、#2289。PC のようなファイルシステムでない Shell も含む #2298）
    /// 3. 転写元にマークが 0 件
    ///
    /// 成功時は転写先で名前が一致した表示中の行数（既にマーク済みの行も含む）を、0 件でも
    /// トーストで知らせる（効いていないように見えるのを避ける、フォルダー比較マークと同じ）。
    /// アクティブペインは切り替えない。
    pub fn copy_marks(state: &mut WindowState, direction: MarkCopyDirection) {
        if state.ui.pane_manager.panes.len() < 2 {
            Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-mark-copy-needs-dual")),
            );
            return;
        }
        let active_index = state.ui.pane_manager.active_pane_index();
        let other_index = if active_index == 0 { 1 } else { 0 };
        let (src_index, dst_index) = match direction {
            MarkCopyDirection::ToOther => (active_index, other_index),
            MarkCopyDirection::FromOther => (other_index, active_index),
        };

        // 名前で写す操作なので、どちらかが合成ビュー（検索結果等）だと別フォルダーの同名
        // ファイルが並び、意図しない行まで広がる（folder_compare_controller と同じ理由・
        // 同じ述語）。
        if is_non_folder_listing(state.ui.pane_manager.panes[active_index].get_current_path())
            || is_non_folder_listing(state.ui.pane_manager.panes[other_index].get_current_path())
        {
            Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-mark-copy-synthetic-view")),
            );
            return;
        }

        let names = state
            .ui
            .pane_manager
            .panes
            .get(src_index)
            .and_then(|pane| pane.active_tab().list_view.as_ref())
            .map(|view| view.checked_names())
            .unwrap_or_default();
        if names.is_empty() {
            Self::toast(
                state,
                ToastOptions::info(crate::fl!("toast-mark-copy-none")),
            );
            return;
        }

        // 名前照合の同一性規則は両ペインの FS 能力から決める（#970）。ペインごとに別の FS を
        // 開いていることがあるため両方見る。
        let case = state.ui.pane_manager.panes[active_index]
            .get_current_fs()
            .name_equivalence()
            .stricter(
                state.ui.pane_manager.panes[other_index]
                    .get_current_fs()
                    .name_equivalence(),
            );
        let keys: HashSet<String> = names.iter().map(|name| case.name_key(name)).collect();

        let matched = state
            .ui
            .pane_manager
            .panes
            .get(dst_index)
            .and_then(|pane| pane.active_tab().list_view.as_ref())
            .map(|view| view.mark_by_names(&keys, case))
            .unwrap_or(0);

        Self::toast(
            state,
            ToastOptions::info(crate::fl!("toast-mark-copy-marked", count = matched)),
        );
        StatusUiController::update_status_bar(state);
    }

    fn toast(state: &mut WindowState, options: ToastOptions) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::FileItemModel;
    use crate::application::navigator::{NavCommit, NavKind};
    use crate::domain::FileItem;
    use crate::domain::file_system::{FileType, NameEquivalence};
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::components::specs::ListViewOperation;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state_with_fs, push_second_pane,
    };
    use crate::tests::mocks::MockFileSystem;
    use crate::tests::mocks::ui_mock::MockListView;
    use std::path::PathBuf;
    use std::sync::Arc;

    /// 名前だけを持つ `MockListView` を組む。`checked` は先頭 `..` を除いた（0 始まりの）行番号。
    fn lv_with_names(names: &[&str], checked: &[usize]) -> Box<MockListView> {
        let items: Vec<FileItem> = names
            .iter()
            .map(|name| {
                FileItem::new(
                    (*name).to_string(),
                    PathBuf::from(format!("C:\\dir\\{name}")),
                    FileType::File,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        let mock_lv = Box::new(MockListView::new());
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        {
            let mut c = mock_lv.checked_indices.lock().unwrap();
            for &i in checked {
                c.push(i as i32);
            }
        }
        mock_lv
    }

    fn dual_pane_state() -> WindowState {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut state = create_test_state_with_fs(fs);
        push_second_pane(&mut state);
        state
    }

    /// 指定ペインのカレントを合成ビュー（ここではセクション見出し）へ進める（#2289）。
    fn navigate_pane_to_section(state: &mut WindowState, pane_index: usize) {
        state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::from_physical(PathBuf::from(
                    crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH,
                )),
                fs: state.services.file_system.clone(),
                kind: NavKind::Push,
                target_name: None,
            });
    }

    #[test]
    fn refuses_single_pane() {
        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec!["C:\\a"])));
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(lv_with_names(&["a.txt"], &[0]));
        assert_eq!(state.ui.pane_manager.panes.len(), 1);
        MarkCopyController::copy_marks(&mut state, MarkCopyDirection::ToOther);
        // 断ったのでマークは変わらない。
        let names = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap()
            .checked_names();
        assert_eq!(names, vec!["a.txt".to_string()]);
    }

    #[test]
    fn refuses_non_folder_listing() {
        let mut state = dual_pane_state();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(lv_with_names(&["a.txt"], &[0]));
        state.ui.pane_manager.panes[1].active_tab_mut().list_view =
            Some(lv_with_names(&["a.txt"], &[]));
        navigate_pane_to_section(&mut state, 1);

        MarkCopyController::copy_marks(&mut state, MarkCopyDirection::ToOther);

        let dst_names = state.ui.pane_manager.panes[1]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap()
            .checked_names();
        assert!(dst_names.is_empty(), "合成ビューが絡むときは何も写さない");
    }

    /// ファイルシステムでない Shell（PC）も「実フォルダーでない一覧」として断る（#2298）。
    /// 並ぶのはドライブで、その名前を実フォルダーの名前と突き合わせる意味が無い。
    #[test]
    fn refuses_a_non_filesystem_shell_location() {
        let mut state = dual_pane_state();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(lv_with_names(&["a.txt"], &[0]));
        state.ui.pane_manager.panes[1].active_tab_mut().list_view =
            Some(lv_with_names(&["a.txt"], &[]));
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Shell(
                "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string(),
            ));

        MarkCopyController::copy_marks(&mut state, MarkCopyDirection::ToOther);

        let dst_names = state.ui.pane_manager.panes[1]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap()
            .checked_names();
        assert!(dst_names.is_empty(), "PC が絡むときは何も写さない");
    }

    #[test]
    fn refuses_when_nothing_is_marked() {
        let mut state = dual_pane_state();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(lv_with_names(&["a.txt"], &[]));
        state.ui.pane_manager.panes[1].active_tab_mut().list_view =
            Some(lv_with_names(&["a.txt"], &[]));

        MarkCopyController::copy_marks(&mut state, MarkCopyDirection::ToOther);

        let dst_names = state.ui.pane_manager.panes[1]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap()
            .checked_names();
        assert!(dst_names.is_empty(), "転写元が 0 件のときは何も写さない");
    }

    /// 名前で写る（#1459 M3）。アクティブペイン（0）のマーク `a.txt` を逆ペイン（1）へ写すと、
    /// 同名の表示中の行がチェックされる。アクティブペインは切り替わらない。
    #[test]
    fn copies_by_name_to_the_other_pane() {
        let mut state = dual_pane_state();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(lv_with_names(&["a.txt", "b.txt"], &[0]));
        state.ui.pane_manager.panes[1].active_tab_mut().list_view =
            Some(lv_with_names(&["a.txt", "c.txt"], &[]));
        let active_before = state.ui.pane_manager.active_pane_index();

        MarkCopyController::copy_marks(&mut state, MarkCopyDirection::ToOther);

        let dst_names = state.ui.pane_manager.panes[1]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap()
            .checked_names();
        assert_eq!(dst_names, vec!["a.txt".to_string()]);
        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            active_before,
            "アクティブペインは切り替えない"
        );
    }

    /// 逆方向（#1459 M3）。逆ペイン（1）のマークをアクティブペイン（0）へ写す。
    #[test]
    fn copies_by_name_from_the_other_pane() {
        let mut state = dual_pane_state();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(lv_with_names(&["a.txt", "b.txt"], &[]));
        state.ui.pane_manager.panes[1].active_tab_mut().list_view =
            Some(lv_with_names(&["b.txt", "c.txt"], &[0]));

        MarkCopyController::copy_marks(&mut state, MarkCopyDirection::FromOther);

        let dst_names = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap()
            .checked_names();
        assert_eq!(dst_names, vec!["b.txt".to_string()]);
    }

    /// 両ペインの FS の厳しい方（[`NameEquivalence::stricter`]）に従う（#970）。逆ペインが
    /// 大小を区別する FS（`Exact`）を開いているときは、`A.TXT` → `a.txt` を一致させない
    /// （`MockFileSystem` の既定 `IgnoreCase` のままでは両方が一致してしまう）。
    #[test]
    fn copies_under_the_stricter_equivalence() {
        let mut state = dual_pane_state();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(lv_with_names(&["A.TXT"], &[0]));
        state.ui.pane_manager.panes[1].active_tab_mut().list_view =
            Some(lv_with_names(&["a.txt"], &[]));

        let strict_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        strict_fs.set_name_equivalence(NameEquivalence::Exact);
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::from_physical(PathBuf::from("C:\\")),
                fs: strict_fs,
                kind: NavKind::Push,
                target_name: None,
            });

        MarkCopyController::copy_marks(&mut state, MarkCopyDirection::ToOther);

        let dst_names = state.ui.pane_manager.panes[1]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap()
            .checked_names();
        assert!(
            dst_names.is_empty(),
            "厳しい方（Exact）が勝つので `A.TXT` と `a.txt` は一致しない"
        );
    }
}
