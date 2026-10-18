//! 似た名前のフォルダーへの自動仕分けコピー / 移動（#1368, あふw の SimilarCopy 由来）の
//! コマンド本体。
//!
//! 流れ（除外してコピー / 移動 #1406 と同じ「押した時点で確定 → 投函 → ダイアログ → 投入」）:
//!
//! 1. [`handle_similar_sort`](FileOperationController::handle_similar_sort) — 対象（一覧の選択）・
//!    候補のフォルダー（走査対象ごと）・宛先を押した時点で確定させ、
//!    [`ModalDialogKind::SimilarSort`] を投函する。
//! 2. [`open_similar_sort`](FileOperationController::open_similar_sort)（配送先）— プレビューを開く。
//! 3. [`finish_similar_sort`](FileOperationController::finish_similar_sort) — 確定した行に仕分け先の
//!    サブフォルダー（[`TransferSource::rel_dir`]）を載せ、**通常の転送の合流点**
//!    （[`FileOperationController::submit_transfer`]）へ渡す。
//!
//! # 1 回の転送に載せる
//!
//! 宛先は走査対象のフォルダーそのもので、各項目は `rel_dir = [仕分け先の名前]` を持つ——階層を
//! 保ったコピー / 移動（#1645）と同じ運び方。宛先ごとに転送を分けると、1 回の仕分けが Undo の
//! 記録を仕分け先の数だけ積み、`Z` を N 回要求する（[`OperationRecord::Duplicate`] の doc が
//! 退けた形）。配置は `PendingTransfer::from_sources` が項目ごとに記録へ残すので、Redo も同じ
//! 仕分けをやり直す。
//!
//! 合流点を通すので、操作前の確認（#1484）・無人モード（#1448）・タグ追従（#1319）・完了一覧
//! （#1904）はそのまま効く。プレビューで確定しても、`before_move` / `before_copy` を有効にした
//! 利用者にはもう一度訊く——確認の設定は入口ごとに意味を変えない（#1484 が合流点へ置いた理由）。
//!
//! # 候補は一覧の表示行から採る
//!
//! 走査対象は「このフォルダー」と「反対側のペインのフォルダー」で、どちらもペインが既に
//! 列挙している表示行（[`Pane::listed_folders`]）から候補を採る。UI スレッドで FS を列挙
//! しない（SMB で数十秒止まりうる）。
//!
//! [`OperationRecord::Duplicate`]: crate::presentation::windows::window_state::undo_controller::OperationRecord::Duplicate
//! [`Pane::listed_folders`]: crate::presentation::components::pane::Pane::listed_folders

use super::FileOperationController;
use super::operations::PasteFollowUp;
use crate::application::tag_follow::TagSourceKeys;
use crate::domain::FileSystem;
use crate::domain::file_system::{TransferPlacement, TransferSource};
use crate::domain::similar_name::{SortItem, plan_sort};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::dialogs::similar_sort_dialog::{
    SimilarSortChoice, SimilarSortRequest, SimilarSortTarget,
};
use crate::presentation::windows::main_window::app_message::ModalDialogKind;
use crate::presentation::windows::window_state::FocusedPane;
use crate::presentation::windows::window_state::OpLabel;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::popup_host;
use crate::presentation::windows::window_state::state::WindowState;
use std::path::PathBuf;
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

/// プレビューへ連れていく材料（押した時点で確定させたもの）。
///
/// **配送先は何も引き直さない**——モーダル中もナビゲーションや監視イベントは配送されるので、
/// 閉じた後に選択や宛先を取り直すと、プレビューで見た内容と違う転送になる
/// （[`FileOperationController::confirm_transfer_and_submit`] と同じ規約）。
pub struct SimilarSortModal {
    pub(super) request: SimilarSortRequest,
    /// `request.items` と同順・同数。
    pub(super) sources: Vec<TransferSource>,
    pub(super) tag_keys: TagSourceKeys,
    pub(super) undo_src_dir: Option<PathBuf>,
    /// `request.targets` と同順・同数。
    pub(super) dests: Vec<SortDest>,
}

/// 走査対象の宛先（そのフォルダー自身）。
pub(super) struct SortDest {
    pub(super) path: VirtualPath,
    pub(super) fs: Arc<dyn FileSystem>,
}

/// 仕分けの対象・候補にできる一覧か。
///
/// 断るのは、行が「その場所の直下」を表さない一覧——合成ビュー（検索結果・タグ集約）・
/// 横断集約一覧（`pinned://` 等）・Shell 一覧（ごみ箱を含む）。検索結果のフォルダー行は任意の
/// 深さにあり、カレント（`search:`）の下に `rel_dir` を継いでも実体の場所にならない。
fn sortable_listing(path: &VirtualPath) -> bool {
    !path.is_synthetic_view()
        && !crate::application::navigator::is_cross_fs_listing(path)
        && !path.is_shell()
}

/// 候補にしてはいけないフォルダーの添字。
///
/// 行き先が次のどれかになる候補を落とす——プレビューでは最高一致に見えるので、利用者が
/// 止める手掛かりが無い:
///
/// - **選んだ項目そのもの**（自分の中へは運べない）。
/// - **選んだフォルダーの配下**（自分の配下への移動 / コピー。ローカルはシェルが拒否するが、
///   ストリーミングで運ぶ FS が拒否する保証は無い）。
/// - **出所の今いるフォルダー**（反対側のペインが親を開いているとき。運んでも動かない転送に
///   なり、衝突の方針しだいで自分自身への上書きになる）。通常の転送では
///   `is_redundant_transfer` が落とす形だが、あちらは全項目の一致でしか判定しないので、行ごとに
///   ここで落とす。
/// - **同じ名前が複数あるフォルダー**（Google Drive など同名を許す FS）。運ぶときは名前で
///   宛先を引き直す（`ensure_dest_subdir`）ので、プレビューで見た方へ入る保証が無い。
///
/// 最初の 3 つ（パスの比較）は **`same_store` のときだけ**行う。一覧の行が持つ `FileItem::path`
/// は保存先の中のパスでしかなく、別の保存先どうしでも綴りが一致しうる——SFTP / FTP はホストを
/// 含まない `/work/ABC` を返すので、host-a の出所と host-b のフォルダーを比べると、正当な
/// 仕分け先を「今いる場所」と誤って落とす（PR#2729 レビュー P2）。同名の除外は保存先に
/// 関係なく要る。
fn unreachable_candidates(
    folders: &[crate::domain::FileItem],
    selected: &[crate::domain::FileItem],
    same_store: bool,
) -> Vec<usize> {
    folders
        .iter()
        .enumerate()
        .filter(|(_, f)| {
            (same_store
                && selected.iter().any(|s| {
                    f.path == s.path
                        || (s.is_dir() && f.path.starts_with(&s.path))
                        || s.path.parent() == Some(f.path.as_path())
                }))
                || folders.iter().filter(|other| other.name == f.name).count() > 1
        })
        .map(|(index, _)| index)
        .collect()
}

impl FileOperationController {
    /// `sort-similar` の入口。
    ///
    /// 断る順は転送の入口（`transfer_paths_inner`）に揃える: 空の選択は黙って戻り、ルートは
    /// 「転送できません」、出所を組めなければ合流点（#2115）の文言。仕分けに固有の門番
    /// （ツリー起点・場所・候補なし）はトーストで伝える。
    pub fn handle_similar_sort(state: &mut WindowState, window: HWND) {
        // 候補は一覧から採るので、対象も一覧の選択に限る。ツリーのノードを出所にすると、
        // 「どのフォルダーの直下へ仕分けるか」が利用者の見ている場所とずれる。
        if state.ui.layout_state.last_focused_pane == FocusedPane::TreeView {
            Self::warn_and_restore(state, crate::fl!("toast-similar-sort-tree"));
            return;
        }
        let active_index = state.ui.pane_manager.active_pane_index();
        let items = state.ui.pane_manager.panes[active_index].get_selected_file_items();
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        let current = state.ui.pane_manager.panes[active_index]
            .get_current_path()
            .clone();
        if !sortable_listing(&current) {
            Self::warn_and_restore(state, crate::fl!("toast-similar-sort-unsupported"));
            return;
        }
        if Self::selection_contains_root(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-root-not-transferable"),
            );
            LayoutController::restore_focus(state);
            return;
        }
        // 保持フィルター（#2229）は付ける——メニューから選ぶコピー / 移動の入口で、F5 / F6 と
        // 同じく「見えているものだけ」を運ぶ（候補も表示行から採っている）。マスク付きなら
        // 合流点が設定に関わらず確認する。
        let (sources, tag_keys) = match Self::selection_transfer_sources_scoped_with_tag_keys(
            state,
            TransferPlacement::Flat,
        ) {
            Ok(resolved) => resolved,
            Err(failure) => {
                Self::notify_source_resolve_failure(state, window, &failure);
                return;
            }
        };
        // 出所は一覧の選択（`pane_selection_entries`）から同じ順で組まれる。数が合わなければ
        // 行と出所を結べないので、黙って別の項目を運ぶより断る。
        if sources.len() != items.len() {
            log::error!(
                "自動仕分け: 選択 {} 件に対して出所 {} 件",
                items.len(),
                sources.len()
            );
            Self::warn_and_restore(state, crate::fl!("toast-similar-sort-unsupported"));
            return;
        }
        let sort_items: Vec<SortItem> = items
            .iter()
            .map(|item| SortItem {
                name: item.name.clone(),
                is_dir: item.is_dir(),
            })
            .collect();

        let (targets, dests) = Self::similar_sort_targets(state, active_index, &current, &items);
        if targets.is_empty() {
            Self::warn_and_restore(state, crate::fl!("toast-similar-sort-no-folders"));
            return;
        }
        // どの走査対象でも 1 件も候補が無いなら、開いても実行できないプレビューになる。
        let any_candidate = targets.iter().any(|t| {
            plan_sort(&sort_items, &t.folders, &t.excluded)
                .iter()
                .any(Option::is_some)
        });
        if !any_candidate {
            Self::warn_and_restore(state, crate::fl!("toast-similar-sort-no-candidates"));
            return;
        }
        // 出所から消せない選択はコピーだけを選ばせる（転送の入口が移動を断るのと同じ 2 つ:
        // 同期フォルダーのルート #2440、読み取り専用の場所からの移動 #1328）。
        let move_allowed = !Self::synced_root_selection(state)
            && sources.iter().all(|s| s.fs.as_writable().is_some());
        let undo_src_dir = Self::selection_src_parent(state);
        Self::post_modal(
            window,
            ModalDialogKind::SimilarSort {
                request: Box::new(SimilarSortModal {
                    request: SimilarSortRequest {
                        items: sort_items,
                        targets,
                        move_allowed,
                    },
                    sources,
                    tag_keys,
                    undo_src_dir,
                    dests,
                }),
            },
        );
    }

    /// 走査対象（このフォルダー、反対側のペインのフォルダー）と、その宛先。候補のフォルダーが
    /// 1 つも無い対象は並べない。
    fn similar_sort_targets(
        state: &WindowState,
        active_index: usize,
        current: &VirtualPath,
        selected: &[crate::domain::FileItem],
    ) -> (Vec<SimilarSortTarget>, Vec<SortDest>) {
        let mut targets = Vec::new();
        let mut dests = Vec::new();
        let panes = &state.ui.pane_manager.panes;

        let folders = panes[active_index].listed_folders();
        if !folders.is_empty() {
            // 出所と同じペインの一覧なので、保存先は必ず同じ。
            let excluded = unreachable_candidates(&folders, selected, true);
            targets.push(SimilarSortTarget {
                label: crate::fl!(
                    "similar-sort-target-current",
                    count = folders.len(),
                    place = current.address_bar_path()
                ),
                folders: folders.into_iter().map(|f| f.name).collect(),
                excluded,
            });
            dests.push(SortDest {
                path: current.clone(),
                fs: panes[active_index].get_current_fs(),
            });
        }

        if panes.len() > 1 {
            let opposite_index = if active_index == 0 { 1 } else { 0 };
            let opposite = panes[opposite_index].get_current_path();
            if opposite != current && sortable_listing(opposite) {
                let folders = panes[opposite_index].listed_folders();
                if !folders.is_empty() {
                    // 反対側が出所の親や選んだフォルダーの中を開いていることがある（PR 前の
                    // セルフレビュー）。同じ規則で落とさないと、今いる場所や自分の配下へ運ぶ。
                    let same_store = crate::domain::file_system::is_same_store(
                        panes[active_index].get_current_fs().as_ref(),
                        panes[opposite_index].get_current_fs().as_ref(),
                    );
                    let excluded = unreachable_candidates(&folders, selected, same_store);
                    targets.push(SimilarSortTarget {
                        label: crate::fl!(
                            "similar-sort-target-opposite",
                            count = folders.len(),
                            place = opposite.address_bar_path()
                        ),
                        folders: folders.into_iter().map(|f| f.name).collect(),
                        excluded,
                    });
                    dests.push(SortDest {
                        path: opposite.clone(),
                        fs: panes[opposite_index].get_current_fs(),
                    });
                }
            }
        }
        (targets, dests)
    }

    /// 自動仕分けのプレビュー（[`ModalDialogKind::SimilarSort`] の配送先）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）。門番は [`Self::handle_similar_sort`] で済んでいる。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn open_similar_sort(window: HWND, modal: SimilarSortModal) {
        // --- 1. 開く前 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let dialog_service = state.services.dialog_service.clone();
        let font = state.ui.theme_state.ui_font.unwrap_or_default();

        // --- 2. モーダル中: `WindowState` の借用はゼロ ---
        let choice = dialog_service.show_similar_sort_dialog(window, &modal.request, font);

        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        Self::finish_similar_sort(state, window, modal, choice);
    }

    /// プレビューを閉じた後（[`Self::open_similar_sort`] の 3 区間目）。`choice` が `None`
    /// （キャンセル）なら何も運ばない。
    pub(super) fn finish_similar_sort(
        state: &mut WindowState,
        window: HWND,
        modal: SimilarSortModal,
        choice: Option<SimilarSortChoice>,
    ) {
        let Some(choice) = choice else {
            LayoutController::restore_focus(state);
            return;
        };
        let SimilarSortModal {
            request,
            sources,
            tag_keys,
            undo_src_dir,
            mut dests,
        } = modal;
        let (Some(target), true) = (
            request.targets.get(choice.target),
            choice.target < dests.len(),
        ) else {
            LayoutController::restore_focus(state);
            return;
        };
        // ダイアログは移動を選べないときコピーしか並べないが、確定値の側でも縛る。
        let is_move = choice.is_move && request.move_allowed;
        let picked: Vec<TransferSource> = choice
            .rows
            .iter()
            .filter_map(|&(item, folder)| {
                let source = sources.get(item)?.clone();
                let name = target.folders.get(folder)?.clone();
                // 照合（`similar_name`）も同じ判定で絞っているが、宛先の下に切る段なので
                // 投入元でも確かめる（`with_rel_segments` は検査しない）。
                if !crate::domain::fs_boundary_path::is_plain_child_name(&name) {
                    return None;
                }
                Some(source.with_rel_segments(vec![name]))
            })
            .collect();
        if picked.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        let dest = dests.swap_remove(choice.target);
        if !Self::writable_or_warn(state, &dest.fs) {
            return;
        }
        state.ui.current_op_label = Some(OpLabel::new(if is_move {
            crate::fl!("progress-operation-move")
        } else {
            crate::fl!("progress-operation-copy")
        }));
        Self::submit_transfer(
            state,
            is_move,
            picked,
            dest.path,
            dest.fs,
            window,
            undo_src_dir,
            tag_keys,
            PasteFollowUp::default(),
        );
        LayoutController::restore_focus(state);
    }
}

#[cfg(test)]
mod tests {
    use super::unreachable_candidates;
    use crate::domain::{FileItem, FileType};
    use std::path::PathBuf;

    fn item(path: &str, is_dir: bool) -> FileItem {
        let path = PathBuf::from(path);
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        FileItem::new(
            name,
            path,
            if is_dir {
                FileType::Directory
            } else {
                FileType::File
            },
            0,
            None,
            0,
        )
    }

    /// 反対側のペインが出所の親を開いている: 出所の今いるフォルダーは候補にならない
    /// （そこへ運ぶと動かない転送・自分自身への上書きになる）。
    #[test]
    fn source_parent_is_not_a_candidate() {
        let folders = [
            item(r"C:\取引先\ABC商事", true),
            item(r"C:\取引先\DEF物産", true),
        ];
        let selected = [item(r"C:\取引先\ABC商事\ABC商事_見積.pdf", false)];
        assert_eq!(unreachable_candidates(&folders, &selected, true), vec![0]);
    }

    /// 反対側のペインが選んだフォルダーの中を開いている: 配下のフォルダーは候補にならない。
    #[test]
    fn folder_under_selected_folder_is_not_a_candidate() {
        let folders = [
            item(r"C:\a\ABC商事\ABC商事_2023", true),
            item(r"C:\b\ABC商事_2023x", true),
        ];
        let selected = [item(r"C:\a\ABC商事", true)];
        assert_eq!(unreachable_candidates(&folders, &selected, true), vec![0]);
    }

    /// 選んだフォルダー自身は候補にならない。名前が前方一致するだけの兄弟は落とさない。
    #[test]
    fn selected_folder_itself_is_not_a_candidate() {
        let folders = [item(r"C:\a\ABC", true), item(r"C:\a\ABC2", true)];
        let selected = [item(r"C:\a\ABC", true)];
        assert_eq!(unreachable_candidates(&folders, &selected, true), vec![0]);
    }

    /// 別の保存先（SFTP の別ホストなど）では、パスの綴りが一致しても今いる場所とはみなさない。
    /// 同名の除外だけは残る。
    #[test]
    fn path_rules_apply_only_within_the_same_store() {
        let folders = [
            item("/work/ABC", true),
            item("/work/DEF", true),
            item("/x/DEF", true),
        ];
        let selected = [item("/work/ABC/ABC_見積.pdf", false)];
        assert_eq!(
            unreachable_candidates(&folders, &selected, true),
            vec![0, 1, 2]
        );
        assert_eq!(
            unreachable_candidates(&folders, &selected, false),
            vec![1, 2]
        );
    }

    /// 同じ名前が複数あるフォルダー（同名を許す FS）は、どちらへ入るか決まらないので候補にしない。
    #[test]
    fn duplicated_folder_names_are_not_candidates() {
        let folders = [
            item(r"C:\x\1\ガイド", true),
            item(r"C:\x\2\ガイド", true),
            item(r"C:\x\ABC", true),
        ];
        let selected = [item(r"C:\y\ガイド.txt", false)];
        assert_eq!(
            unreachable_candidates(&folders, &selected, true),
            vec![0, 1]
        );
    }
}
