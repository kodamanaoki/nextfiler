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
use crate::application::duplicate_finder::DuplicateScan;
use crate::application::job_manager::DuplicateScanRoot;
use crate::domain::FileSystem;
use crate::domain::file_system::FileType;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// 走査ジョブの完了で引く情報。
///
/// 起点と FS を抱えるのは、削除を**走査したときの FS**へ出すため。完了時にアクティブペインから
/// 引き直すと、走査中にペインが別の場所（別 FS）へ移っていた場合に、そちらへ削除を出してしまう。
pub struct PendingDuplicateScan {
    pub collected: Arc<Mutex<DuplicateScan>>,
    /// 走査した起点（ダイアログの見出しに出す）。
    pub root: VirtualPath,
    pub fs: Arc<dyn FileSystem>,
}

pub struct DuplicateFinderController;

impl DuplicateFinderController {
    /// `IDM_TOOLS_FIND_DUPLICATES` の本体。起点を決めて走査ジョブを投入する。
    pub fn start(state: &mut WindowState, pane_index: usize) {
        let (fs, root) = Self::resolve_root(state, pane_index);

        let pending = PendingDuplicateScan {
            collected: Arc::new(Mutex::new(DuplicateScan::default())),
            root: root.clone(),
            fs: fs.clone(),
        };
        let collected = pending.collected.clone();
        let root_path = root.to_fs_path();
        let root_label = root.file_name().unwrap_or_else(|| root.address_bar_path());

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!(
            "progress-operation-find-duplicates"
        )));
        // 採番された JobId に `pending` を紐付ける必要があるため、投入したものをクロージャの
        // 外へ持ち出す。Undo 文脈は登録しない（走査は何も変えない。削除の Undo はこの後の
        // 削除ジョブ側が登録する）。
        let mut submitted = None;
        FileOperationController::with_job_manager_history(state, None, |jm| {
            // 暫定: 従来の単一起点（M3 で複数起点・基準・絞り込みに書き換える）。
            let roots = vec![DuplicateScanRoot {
                path: root_path,
                label: root_label,
                fs,
            }];
            let id = jm.request_duplicate_scan(roots, Vec::new(), None, collected);
            submitted = Some(id);
            Some(id)
        });
        if let Some(id) = submitted {
            state.ui.pending_duplicate_scan.insert(id, pending);
        }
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
        let root_label = crate::fl!("duplicate-root", path = pending.root.address_bar_path());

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

    /// 走査の起点と、その FS を決める。
    ///
    /// **選択されたフォルダーがちょうど 1 つならそれ、それ以外は現在フォルダー。** 0 個
    /// （＝フォルダーを選んでいない）はもちろん、2 個以上のときも現在フォルダーへ倒す——
    /// 複数の起点を同時に走査すると、入れ子になった選択で同じファイルが 2 回候補に入り、
    /// 「自分自身と重複している」組ができてしまう。
    ///
    /// `..` は落とす。`..` の `FileItem` は path が親フォルダー自身なので、フォーカス
    /// フォールバックで拾うと**カレントの外**を走査する（#1113 / #643 と同じ入口ガード）。
    fn resolve_root(state: &WindowState, pane_index: usize) -> (Arc<dyn FileSystem>, VirtualPath) {
        let pane = &state.ui.pane_manager.panes[pane_index];
        let mut dirs = pane
            .get_selected_file_items()
            .into_iter()
            .filter(|item| item.file_type != FileType::ParentDir && item.is_dir());
        let root = match (dirs.next(), dirs.next()) {
            (Some(only), None) => pane
                .get_current_path()
                .child_for_listing_item(&only.path.to_string_lossy(), &only.name),
            _ => pane.get_current_path().clone(),
        };
        (pane.get_current_fs(), root)
    }
}
