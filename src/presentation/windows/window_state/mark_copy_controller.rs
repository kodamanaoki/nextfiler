//! Copying marks to the opposite pane (#1459 M3, the equivalent of Directory Opus's Select
//! SOURCETODEST / DESTTOSOURCE).
//!
//! Copies the **names** of the active pane's marks (the checked displayed rows) as marks onto the
//! same-named displayed rows of the opposite pane (the reverse direction is handled by the same
//! route). The check key is the name — between panes the real entity the path points at differs,
//! and in Google Drive / Box the path is an item ID, so it cannot be the check key. The identity of
//! names follows the stricter of the two **folders'** rules, as in folder comparison
//! ([`FolderCompareController::folder_rule`], #3392), and the view decides with
//! [`path_identity::same_name`] (the deciding side does not fold case on its own, the convention of
//! #970).
//!
//! The destination is **additive** (existing marks are not removed; the same semantics as the other
//! mark commands). Rows hidden by the instant filter at the destination and `..` are not marked
//! (only displayed rows). Checks hidden at the source are not included either (only the checks the
//! model currently holds).
//!
//! [`path_identity::same_name`]: crate::infrastructure::path_identity::same_name

use super::{FolderCompareController, StatusUiController, WindowState};
use crate::domain::file_system::NameEquivalence;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::utils::is_non_folder_listing;

/// The direction in which marks are copied.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum MarkCopyDirection {
    /// Active pane → opposite pane (the equivalent of Select SOURCETODEST).
    ToOther,
    /// Opposite pane → active pane (the equivalent of Select DESTTOSOURCE).
    FromOther,
}

pub struct MarkCopyController;

impl MarkCopyController {
    /// The entrance of `mark-copy-to-other` / `mark-copy-from-other`.
    ///
    /// Refusal conditions (in this order; each reports by toast and changes nothing):
    /// 1. Fewer than 2 panes
    /// 2. Either pane's current path is a list that is not a real folder (`is_non_folder_listing`,
    ///    #2289. A Shell that is not a file system, such as This PC, is included too; #2298)
    /// 3. 0 marks at the source
    ///
    /// On success, the number of displayed rows whose names matched at the destination (rows
    /// already marked included) is reported by toast even when it is 0 (to avoid it looking as if
    /// nothing took effect, the same as the folder comparison mark). The active pane is not
    /// switched.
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

        // This operation copies by name, so if either is a synthetic view (search results, etc.)
        // same-named files from different folders line up and it spreads to unintended rows (the
        // same reason and the same predicate as folder_compare_controller).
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

        // The stricter rule of the two folders shown. It is asked per folder because a
        // case-sensitive attribute belongs to a single folder (#3392): by the rule of the whole
        // file system, `a.txt` would also mark an unrelated `A.txt`, and a following delete or
        // move would include it.
        let case = FolderCompareController::folder_rule(state, src_index)
            .stricter(FolderCompareController::folder_rule(state, dst_index));

        let matched = state
            .ui
            .pane_manager
            .panes
            .get(dst_index)
            .and_then(|pane| pane.active_tab().list_view.as_ref())
            .map(|view| view.mark_by_names(&names, case))
            .unwrap_or(0);

        Self::toast(
            state,
            ToastOptions::info(crate::fl!("toast-mark-copy-marked", count = matched)),
        );
        StatusUiController::update_status_bar(state);
    }

    /// The name rule of the same-kind marks (`mark-same-extension` / `mark-same-basename`, #3396):
    /// the rule of the folder shown in the pane ([`FolderCompareController::folder_rule`]), the same
    /// one as copying marks. In a case-sensitive folder `.TXT` is another kind than `.txt`, and
    /// `R.log` another base name than `r.txt`: such a folder exists to keep them apart, and a
    /// following delete or move would include a file the user never meant.
    ///
    /// A list that is not a real folder (search results, tags, the Recycle Bin, …; see
    /// `is_non_folder_listing`) has no folder of its own, and its rows come from many folders, so a
    /// case variant in another folder is no evidence: it keeps the rule of the whole file system.
    pub fn similar_rule(state: &WindowState, pane_index: usize) -> NameEquivalence {
        let pane = &state.ui.pane_manager.panes[pane_index];
        if is_non_folder_listing(pane.get_current_path()) {
            return pane.get_current_fs().name_equivalence();
        }
        FolderCompareController::folder_rule(state, pane_index)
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

    /// Builds a `MockListView` that has only names. `checked` is the row number (0-based) excluding
    /// the leading `..`.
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

    /// Advances the specified pane's current location to a synthetic view (here a section heading)
    /// (#2289).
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
        // It refused, so the marks do not change.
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
        assert!(
            dst_names.is_empty(),
            "nothing is copied when a synthetic view is involved"
        );
    }

    /// A Shell that is not a file system (This PC) is also refused as "a list that is not a real
    /// folder" (#2298). What line up are drives, and there is no point in matching their names
    /// against the names of real folders.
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
        assert!(
            dst_names.is_empty(),
            "nothing is copied when This PC is involved"
        );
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
        assert!(
            dst_names.is_empty(),
            "nothing is copied when the source has 0 marks"
        );
    }

    /// It copies by name (#1459 M3). Copying the active pane's (0) mark `a.txt` to the opposite
    /// pane (1) checks the same-named displayed row. The active pane is not switched.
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
            "the active pane must not be switched"
        );
    }

    /// The reverse direction (#1459 M3). Copies the opposite pane's (1) marks to the active pane
    /// (0).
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

    /// Where a folder has no rule of its own, that of its FS counts, and the stricter side wins
    /// ([`NameEquivalence::stricter`], #970). When the opposite pane has an FS that distinguishes
    /// case (`Exact`) open, `A.TXT` → `a.txt` is not matched (with `MockFileSystem`'s default
    /// `IgnoreCase` as it is, both would match).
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
            "the stricter one (Exact) wins, so `A.TXT` and `a.txt` do not match"
        );
    }

    /// Two panes on `C:\l` and `C:\r`. The marked rows are those of the left pane when the
    /// direction is `ToOther`, and those of the right pane when it is `FromOther`.
    fn copy_between(
        fs: Arc<MockFileSystem>,
        direction: MarkCopyDirection,
        src: &[&str],
        checked: &[usize],
        dst: &[&str],
        dst_hidden: &[&str],
    ) -> Vec<String> {
        let mut state = create_test_state_with_fs(fs);
        push_second_pane(&mut state);
        let (src_index, dst_index) = match direction {
            MarkCopyDirection::ToOther => (0, 1),
            MarkCopyDirection::FromOther => (1, 0),
        };
        let dst_view = lv_with_names(dst, &[]);
        for name in dst_hidden {
            let path = PathBuf::from(format!("C:\\dir\\{name}"));
            dst_view
                .unfiltered_items
                .lock()
                .unwrap()
                .push(FileItem::new(
                    (*name).to_string(),
                    path,
                    FileType::File,
                    0,
                    None,
                    0,
                ));
        }
        for (index, view) in [
            (src_index, lv_with_names(src, checked)),
            (dst_index, dst_view),
        ] {
            let tab = state.ui.pane_manager.panes[index].active_tab_mut();
            tab.list_view = Some(view);
            let dir = if index == 0 { r"C:\l" } else { r"C:\r" };
            tab.navigator
                .set_current_path_for_test(VirtualPath::from_physical(dir.into()));
        }
        MarkCopyController::copy_marks(&mut state, direction);
        state.ui.pane_manager.panes[dst_index]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap()
            .checked_names()
    }

    /// The name rule is the stricter one of the two folders shown (#3392).
    ///
    /// Fails when: the rule is taken from the whole file system (`a.txt` also marks an unrelated
    /// `A.txt`), only one of the panes is asked, or an ordinary folder stops folding case.
    #[test]
    fn tells_case_variants_apart_in_a_case_sensitive_folder() {
        for direction in [MarkCopyDirection::ToOther, MarkCopyDirection::FromOther] {
            for (sensitive, expected) in [
                (None, vec!["A.txt".to_string()]),
                (Some(r"C:\l"), vec![]),
                (Some(r"C:\r"), vec![]),
            ] {
                let fs = Arc::new(MockFileSystem::new(vec![]));
                if let Some(dir) = sensitive {
                    fs.set_name_equivalence_in(dir.into(), NameEquivalence::Exact);
                }
                let marked =
                    copy_between(fs, direction, &["a.txt"], &[0], &["A.txt", "b.txt"], &[]);
                assert_eq!(marked, expected, "{direction:?} {sensitive:?}");
            }
        }
    }

    /// Where the attribute cannot be read, a listing with both spellings decides, even if one of
    /// them is hidden by the filter (#3392).
    ///
    /// Fails when: the listing is not handed over, or only the displayed rows are, or
    /// only the destination is asked.
    #[test]
    fn takes_both_spellings_in_the_listing_as_evidence() {
        for (dst, hidden) in [
            (&["A.txt", "a.txt"][..], &[][..]),
            (&["a.txt"][..], &["A.txt"][..]),
        ] {
            for (src, expected) in [("a.txt", vec!["a.txt".to_string()]), ("A.TXT", vec![])] {
                let fs = Arc::new(MockFileSystem::new(vec![]));
                let marked =
                    copy_between(fs, MarkCopyDirection::ToOther, &[src], &[0], dst, hidden);
                assert_eq!(marked, expected, "{src} {dst:?} {hidden:?}");
            }
        }
        // The source side is evidence too: only `a.txt` is marked there.
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let (src, dst) = (&["A.txt", "a.txt"], &["A.txt"]);
        let marked = copy_between(fs, MarkCopyDirection::ToOther, src, &[1], dst, &[]);
        assert!(marked.is_empty(), "{marked:?}");
    }

    /// A single pane on `C:\l` that lists `names`, with `fs` as its file system.
    fn single_pane_on(fs: Arc<MockFileSystem>, names: &[&str]) -> WindowState {
        let mut state = create_test_state_with_fs(fs);
        let tab = state.ui.pane_manager.panes[0].active_tab_mut();
        tab.list_view = Some(lv_with_names(names, &[]));
        tab.navigator
            .set_current_path_for_test(VirtualPath::from_physical(r"C:\l".into()));
        state
    }

    /// The same-kind marks take the rule of the folder shown (#3396): a folder set to distinguish
    /// case, or a listing with both spellings, makes `.TXT` another kind than `.txt`.
    ///
    /// Fails when: the rule of the whole file system is taken (it stays `IgnoreCase` throughout).
    #[test]
    fn similar_rule_follows_the_shown_folder() {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let state = single_pane_on(fs, &["t.txt", "s.TXT"]);
        assert_eq!(
            MarkCopyController::similar_rule(&state, 0),
            NameEquivalence::IgnoreCase,
            "an ordinary folder folds case as before"
        );

        let fs = Arc::new(MockFileSystem::new(vec![]));
        fs.set_name_equivalence_in(r"C:\l".into(), NameEquivalence::Exact);
        let state = single_pane_on(fs, &["t.txt", "s.TXT"]);
        assert_eq!(
            MarkCopyController::similar_rule(&state, 0),
            NameEquivalence::Exact
        );

        let fs = Arc::new(MockFileSystem::new(vec![]));
        let state = single_pane_on(fs, &["a.txt", "A.txt"]);
        assert_eq!(
            MarkCopyController::similar_rule(&state, 0),
            NameEquivalence::Exact,
            "both spellings in the listing prove the folder distinguishes case"
        );
    }

    /// A list that is not a real folder has rows from many folders, so `a.txt` and `A.txt` there
    /// prove nothing: the rule of the whole file system stays (#3396).
    ///
    /// Fails when: the guard is dropped and the listing turns the rule into `Exact`.
    #[test]
    fn similar_rule_keeps_the_fs_rule_in_a_non_folder_listing() {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let mut state = single_pane_on(fs, &["a.txt", "A.txt"]);
        navigate_pane_to_section(&mut state, 0);
        assert_eq!(
            MarkCopyController::similar_rule(&state, 0),
            NameEquivalence::IgnoreCase
        );
    }
}
