//! 重複ファイル検索（#879）のコマンド本体。
//!
//! 起点フォルダー配下を走査するジョブを投げ、完了通知（`op_type = FIND_DUPLICATES`）で結果
//! ダイアログを出し、選ばれたファイルを既存の削除経路へ渡す。`FolderSyncController`（#940）と
//! 同じ「投げて戻る → 完了で続き」の形で、走査とハッシュ計算を UI スレッドで同期実行すると
//! 大きいフォルダーで固まりキャンセルもできない。
//!
//! 判定そのものは [`duplicate_finder`](crate::application::duplicate_finder) と
//! `DuplicateScanJob` が持ち、ここは「どこを起点にするか」「ダイアログをどう挟むか」
//! 「削除へどう繋ぐか」だけを担う。
//!
//! [`on_scan_complete`]: DuplicateFinderController::on_scan_complete

use super::{FileOperationController, OpLabel, WindowState, popup_host};
use crate::application::duplicate_finder::{DuplicateCandidate, DuplicateMode, DuplicateScan};
use crate::application::item_condition::ItemCondition;
use crate::application::job_manager::{DuplicateReference, DuplicateScanRoot};
use crate::domain::FileSystem;
use crate::domain::file_system::FileType;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptionsRequest;
use crate::presentation::utils::is_non_folder_listing;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// 走査ジョブの完了で引く情報。
///
/// FS を抱えるのは、削除を**走査したときの FS**へ出すため。完了時にアクティブペインから
/// 引き直すと、走査中にペインが別の場所（別 FS）へ移っていた場合に、そちらへ削除を出してしまう。
pub struct PendingDuplicateScan {
    pub collected: Arc<Mutex<DuplicateScan>>,
    /// 結果ダイアログの見出し（何をどこで探したか）。投入時に組んだ文字列を運ぶ。
    pub heading: String,
    /// 削除先の FS ＝探索先（roots）の FS。基準モードでは基準側（自ペイン）ではなく逆ペインの FS。
    pub fs: Arc<dyn FileSystem>,
}

/// ダイアログを開く前（区間 1）に値で揃えた材料。モーダル中にペインが遷移しても
/// 再解決しない（走査先は利用者がダイアログで見た場所）。
struct OptionsContext {
    /// 全重複モードの起点（自ペインの選択フォルダー。無ければ現在フォルダー）。
    roots: Vec<VirtualPath>,
    own_fs: Arc<dyn FileSystem>,
    /// 基準候補（選択ファイル）。
    references: Vec<DuplicateCandidate>,
    /// 基準モードの探す場所（逆ペインの現在フォルダーとその FS）。使えなければ `None`。
    other: Option<(VirtualPath, Arc<dyn FileSystem>)>,
    initial: (DuplicateMode, String),
    font: windows::Win32::Graphics::Gdi::HFONT,
    dialog_service: Arc<dyn crate::presentation::dialogs::service::DialogService>,
}

pub struct DuplicateFinderController;

impl DuplicateFinderController {
    /// `IDM_TOOLS_FIND_DUPLICATES` の本体。オプションダイアログを投函するだけ。
    ///
    /// ここで開くと `run_modal_loop` の中へ `&mut WindowState` を持ち込むことになる（#1942）。
    /// 起点も基準も逆ペインも `WindowState` から取り直せるので、材料は載せない。
    pub fn start(window: HWND) {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::DuplicateOptions),
        );
    }

    /// 走査前オプションの本体（[`ModalDialogKind::DuplicateOptions`] の配送先, #1466）。
    ///
    /// 借用は 3 区間（`open_result` と同じ形）: 開く前に材料を値で取り、モーダル中は借用ゼロ、
    /// 閉じた後に取り直してジョブを投入する。
    ///
    /// [`ModalDialogKind::DuplicateOptions`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::DuplicateOptions
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_options(window: HWND) {
        // --- 1. 開く前 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let ctx = Self::options_context(state);
        let request = DuplicateOptionsRequest {
            root_labels: ctx.roots.iter().map(|r| r.address_bar_path()).collect(),
            reference_names: ctx.references.iter().map(|c| c.name.clone()).collect(),
            reference_search_root: ctx.other.as_ref().map(|(p, _)| p.address_bar_path()),
            initial_mode: ctx.initial.0,
            initial_filter: ctx.initial.1.clone(),
        };

        // --- 2. モーダル中: `WindowState` の借用はゼロ ---
        let options = ctx
            .dialog_service
            .show_duplicate_options_dialog(window, request, ctx.font);

        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(options) = options else {
            LayoutController::restore_focus(state);
            return;
        };
        state.ui.ui_components.duplicate_options =
            Some((options.mode, options.filter_text.clone()));
        // 検証はダイアログが済ませている。
        let filter = (!options.filter_text.trim().is_empty())
            .then(|| ItemCondition::parse(&options.filter_text).condition);

        match options.mode {
            DuplicateMode::All => {
                let heading = crate::fl!(
                    "duplicate-root",
                    path = ctx
                        .roots
                        .iter()
                        .map(|r| r.address_bar_path())
                        .collect::<Vec<_>>()
                        .join("; ")
                );
                let labels = Self::root_labels(&ctx.roots);
                let roots = ctx
                    .roots
                    .iter()
                    .zip(labels)
                    .map(|(r, label)| Self::scan_root(r, label, ctx.own_fs.clone()))
                    .collect();
                Self::submit(state, roots, Vec::new(), filter, heading, ctx.own_fs);
            }
            DuplicateMode::Reference => {
                let Some((search_root, other_fs)) = ctx.other else {
                    LayoutController::restore_focus(state);
                    return;
                };
                if ctx.references.is_empty() {
                    LayoutController::restore_focus(state);
                    return;
                }
                let heading = crate::fl!(
                    "duplicate-root-reference",
                    count = ctx.references.len(),
                    path = search_root.address_bar_path()
                );
                let references = ctx
                    .references
                    .into_iter()
                    .map(|candidate| DuplicateReference {
                        candidate,
                        fs: ctx.own_fs.clone(),
                    })
                    .collect();
                let label = Self::root_labels(std::slice::from_ref(&search_root)).remove(0);
                let roots = vec![Self::scan_root(&search_root, label, other_fs.clone())];
                Self::submit(state, roots, references, filter, heading, other_fs);
            }
        }
    }

    fn scan_root(root: &VirtualPath, label: String, fs: Arc<dyn FileSystem>) -> DuplicateScanRoot {
        DuplicateScanRoot {
            path: root.to_fs_path(),
            label,
            fs,
        }
    }

    /// 走査ジョブを投入し、完了で引く `pending` を控える。`fs` は削除先（探索先）の FS。
    fn submit(
        state: &mut WindowState,
        roots: Vec<DuplicateScanRoot>,
        references: Vec<DuplicateReference>,
        filter: Option<ItemCondition>,
        heading: String,
        fs: Arc<dyn FileSystem>,
    ) {
        let pending = PendingDuplicateScan {
            collected: Arc::new(Mutex::new(DuplicateScan::default())),
            heading,
            fs,
        };
        let collected = pending.collected.clone();

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!(
            "progress-operation-find-duplicates"
        )));
        // 採番された JobId に `pending` を紐付ける必要があるため、投入したものをクロージャの
        // 外へ持ち出す。Undo 文脈は登録しない（走査は何も変えない。削除の Undo はこの後の
        // 削除ジョブ側が登録する）。
        let mut submitted = None;
        FileOperationController::with_job_manager_history(state, None, |jm| {
            let id = jm.request_duplicate_scan(roots, references, filter, collected);
            submitted = Some(id);
            Some(id)
        });
        if let Some(id) = submitted {
            state.ui.pending_duplicate_scan.insert(id, pending);
        }
    }

    /// ダイアログを開く前（区間 1）に、起点・基準・逆ペインを値で揃える。
    ///
    /// 起点は**選択されたフォルダーすべて**、無ければ現在フォルダー。`..` は落とす。`..` の
    /// `FileItem` は path が親フォルダー自身なので、拾うと**カレントの外**を走査する
    /// （#1113 / #643 と同じ入口ガード）。基準は選択されたファイル。
    fn options_context(state: &WindowState) -> OptionsContext {
        let pane_count = state.ui.pane_manager.panes.len();
        let active = state.ui.pane_manager.active_pane_index();
        let pane = &state.ui.pane_manager.panes[active];
        let current = pane.get_current_path().clone();
        let own_fs = pane.get_current_fs();
        let location = current.address_bar_path();
        let own_is_listing = is_non_folder_listing(&current);

        // リンク（シンボリックリンク・ジャンクション・その他の opaque な reparse point）か。
        // 走査ジョブの `walk` が配下で辿らないのと同じ規則。
        let is_link = |item: &crate::domain::FileItem| {
            item.file_type == FileType::Symlink || item.is_opaque_reparse_point()
        };
        // (起点, リンクか)。リンクの扱いは選び終えてから決める。
        let mut root_candidates: Vec<(VirtualPath, bool)> = Vec::new();
        let mut references = Vec::new();
        for item in pane.get_selected_file_items() {
            if item.file_type == FileType::ParentDir {
                continue;
            }
            if item.is_dir() {
                root_candidates.push((
                    current.child_for_listing_item(&item.path.to_string_lossy(), &item.name),
                    is_link(&item),
                ));
            } else if is_link(&item) {
                // リンクを基準にしない。リンクと実体を組にして実体を消すと、リンクが宙吊りになる。
                continue;
            } else {
                references.push(DuplicateCandidate {
                    path: item.path,
                    name: item.name,
                    size: item.size,
                    modified: item.last_modified,
                    location: location.clone(),
                    source: 0,
                    is_reference: true,
                });
            }
        }
        // 起点が 2 つ以上のとき、リンクのフォルダー（`A` と、`A` を指す junction `J` を両方選ぶ
        // 等）は起点にしない。両方を辿ると `A\x` と `J\x` が同じ実体の「重複」として組になる。
        // 1 つだけ選んだ場合は自己組が起きないので従来どおり辿る。
        let roots = Self::choose_roots(root_candidates, current);

        // 逆ペインの引き方はフォルダー比較と同じ。2 ペインでない・どちらかが実体のフォルダーで
        // ない一覧（合成ビュー等）のときは基準モードを選べなくする。
        let other = if pane_count >= 2 && !own_is_listing {
            let other_pane = &state.ui.pane_manager.panes[if active == 0 { 1 } else { 0 }];
            let path = other_pane.get_current_path();
            (!is_non_folder_listing(path)).then(|| (path.clone(), other_pane.get_current_fs()))
        } else {
            None
        };

        OptionsContext {
            roots,
            own_fs,
            references,
            other,
            initial: state
                .ui
                .ui_components
                .duplicate_options
                .clone()
                .unwrap_or_default(),
            font: state.ui.theme_state.ui_font.unwrap_or_default(),
            dialog_service: state.services.dialog_service.clone(),
        }
    }

    /// 起点の候補（`(起点, リンクか)`）から実際の起点を決める。候補が 2 つ以上ならリンクを外し、
    /// 何も残らなければ現在フォルダー 1 つ。
    fn choose_roots(
        candidates: Vec<(VirtualPath, bool)>,
        current: VirtualPath,
    ) -> Vec<VirtualPath> {
        let multiple = candidates.len() > 1;
        let roots: Vec<VirtualPath> = candidates
            .into_iter()
            .filter(|(_, link)| !(multiple && *link))
            .map(|(root, _)| root)
            .collect();
        if roots.is_empty() {
            vec![current]
        } else {
            roots
        }
    }

    /// 起点の表示名（結果の「場所」の先頭に付く）。通常はフォルダー名だが、別の場所の同名
    /// フォルダーを選べる（検索結果の一覧など）ので、**衝突した名前はアドレスバーのパスにする**。
    /// 同名のままだと結果の場所列で起点が見分けられない。
    fn root_labels(roots: &[VirtualPath]) -> Vec<String> {
        let names: Vec<String> = roots
            .iter()
            .map(|r| r.file_name().unwrap_or_else(|| r.address_bar_path()))
            .collect();
        roots
            .iter()
            .zip(&names)
            .map(|(root, name)| {
                if names.iter().filter(|n| *n == name).count() > 1 {
                    root.address_bar_path()
                } else {
                    name.clone()
                }
            })
            .collect()
    }

    /// 走査ジョブの完了で結果を出し、選ばれたファイルを削除へ渡す。
    ///
    /// 呼び出し側（`FileOperationController`）が進捗ダイアログを閉じたあとに呼ぶ。閉じる前に
    /// 呼ぶと走査の進捗ダイアログの上に結果が重なる（#940 / #643 と同じ）。
    /// **ここでは開かず投函する**（#1942）。呼び出し元は `&mut WindowState` を握っており、
    /// 一覧のモーダルループはその借用と重なる。走査の結果は完了時点で確定しているので、
    /// `pending` をそのまま連れていく。
    pub fn on_scan_complete(window: HWND, pending: PendingDuplicateScan) {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::DuplicateResult {
                pending: Box::new(pending),
            }),
        );
    }

    /// 重複の一覧を出す（[`ModalDialogKind::DuplicateResult`] の配送先, #1942）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    /// 1. **開く前**——フォントとサービスを**値で**取る（重複ゼロならここで畳む）。
    /// 2. **モーダル中**——借用ゼロ。
    /// 3. **閉じた後**——取り直して、選ばれた対象を既存の削除経路へ渡す。
    ///
    /// [`ModalDialogKind::DuplicateResult`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::DuplicateResult
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_result(window: HWND, pending: PendingDuplicateScan) {
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let scan = pending
            .collected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // 重複ゼロで一覧を出すと、空の表を閉じるだけの操作になる。結果は toast で返す。
        //
        // ただし読めなかったものがあるなら「見つかりませんでした」で終えてはいけない——
        // その分だけ走査は不完全で、**重複でないことを確かめられていない**。件数を示す
        // ダイアログを出す（削除対象が無いので「削除」は無効のまま）。#940 / #643 と同じ判断。
        if scan.groups.is_empty() && scan.is_conclusively_empty() {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::info(crate::fl!("toast-duplicates-none")));
            }
            LayoutController::restore_focus(state);
            return;
        }

        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();
        let dialog_service = state.services.dialog_service.clone();
        let root_label = pending.heading.clone();

        // --- 2. モーダル中: `WindowState` の借用はゼロ ---
        let targets = dialog_service.show_duplicate_dialog(window, scan, &root_label, h_font);

        // --- 3. 閉じた後: 取り直してから続きをやる ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(targets) = targets else {
            LayoutController::restore_focus(state);
            return;
        };

        // 削除は既存の経路へ渡す——確認ダイアログ・ごみ箱・Undo（#563）がそのまま効く。
        // **FS は走査したときのもの**を渡す（アクティブペインから引き直さない）。
        FileOperationController::handle_delete_paths_with_fs(
            state, targets, pending.fs, window, false,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn physical(path: &str) -> VirtualPath {
        VirtualPath::Physical(std::path::PathBuf::from(path))
    }

    /// 別の場所の同名フォルダーを選んだとき、衝突した起点はアドレスバーのパスで区別する。
    /// 衝突しなかった起点はフォルダー名のまま。
    /// 落ちる条件: 衝突を見ずに常にフォルダー名を使う（場所列で 2 つの起点が同じ文字列になる）。
    #[test]
    fn root_labels_are_unique_when_names_collide() {
        let roots = vec![
            physical(r"C:\a\data"),
            physical(r"C:\b\data"),
            physical(r"C:\c\other"),
        ];
        let labels = DuplicateFinderController::root_labels(&roots);
        assert_eq!(
            labels,
            vec![
                r"C:\a\data".to_string(),
                r"C:\b\data".to_string(),
                "other".to_string()
            ]
        );
        let mut unique = labels.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), labels.len());
    }
}
