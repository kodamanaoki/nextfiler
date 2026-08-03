//! ファイル検証（#643）のコマンド本体。
//!
//! 選択ファイルのハッシュを計算するジョブを投げ、完了通知（`op_type = HASH_FILES`）で結果
//! ダイアログを出す。`FolderSyncController`（#940）と同じ「投げて戻る → 完了で続き」の形で、
//! 計算を UI スレッドで同期実行すると大きいファイルで固まりキャンセルもできない。
//!
//! 対象は `open_read` を持つ FS すべて（ローカル / アーカイブ内 / クラウド / 接続型）。
//! ストリーミングで読むだけなので FS ごとの追加コストが無く、「ダウンロードする前に
//! クラウド上のファイルを検証する」「zip の中のファイルのハッシュを取る」が同じ経路で通る。
//!
//! [`on_hash_complete`]: FileVerifyController::on_hash_complete

use super::{FileOperationController, WindowState};
use crate::application::file_hash::{FileHashEntry, HashAlgorithm, HashTarget};
use crate::domain::FileSystem;
use crate::domain::file_system::FileType;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// 計算ジョブの完了で引く情報。
///
/// 収集先だけでよい（結果に対象の素性が入っている）。`PendingSync` と違って完了後に
/// ペインを読み直す必要がないため、パスや FS は抱えない。
pub struct PendingVerify {
    pub collected: Arc<Mutex<Vec<FileHashEntry>>>,
}

pub struct FileVerifyController;

impl FileVerifyController {
    /// `IDM_TOOLS_FILE_VERIFY` の本体。選択ファイルのハッシュ計算を投入する。
    pub fn start(state: &mut WindowState, pane_index: usize) {
        let (fs, targets) = Self::collect_targets(state, pane_index);

        // 「`open_read` を持つか」の事前判定はしない。`FileSystem` にその能力述語は無く
        // （`as_writable` のような分岐点が読み取りには無い）、`open_read` を実装しない疑似 FS
        // （`drives://` / `wsl://` / `pinned://`）が持つのはディレクトリだけなので、下の
        // 「対象のファイルが無い」で先に落ちる。万一ファイルを持つ FS が非対応だった場合は
        // ジョブが 1 件ずつ理由付きで失敗を返し、一覧にその理由が出る（黙って消えない）。
        if targets.is_empty() {
            // フォルダーだけを選んでいる場合もここへ来る。「選択が無い」ではなく
            // 「対象のファイルが無い」と言う（フォルダーは対象外だと伝わる）。
            Self::toast_warn(state, crate::fl!("toast-file-verify-no-files"));
            return;
        }

        let pending = PendingVerify {
            collected: Arc::new(Mutex::new(Vec::new())),
        };
        let collected = pending.collected.clone();

        state.ui.current_op_label = Some(crate::fl!("progress-operation-hash-files"));
        let mut submitted = None;
        FileOperationController::with_job_manager_history(state, None, |jm| {
            let id = jm.request_file_hashes(targets, fs, HashAlgorithm::ALL.to_vec(), collected);
            submitted = id;
            id
        });
        if let Some(id) = submitted {
            state.ui.pending_file_verify.insert(id, pending);
        }
    }

    /// 計算ジョブの完了で結果ダイアログを出す。
    ///
    /// 呼び出し側（`FileOperationController`）が進捗ダイアログを閉じたあとに呼ぶ。閉じる前に
    /// 呼ぶと計算の進捗ダイアログの上に結果が重なる（#940 と同じ）。
    pub fn on_hash_complete(state: &mut WindowState, window: HWND, pending: PendingVerify) {
        let entries = pending
            .collected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // 1 件も集まらなかった（＝投入直後にキャンセルされた等）ときは、空の一覧を閉じるだけの
        // ダイアログになるので出さない。
        if entries.is_empty() {
            return;
        }
        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();
        let dialog_service = state.services.dialog_service.clone();
        dialog_service.show_file_verify_dialog(window, entries, h_font);
        LayoutController::restore_focus(state);
    }

    /// 対象ペインの現在 FS と、検証対象のファイル群を取り出す。
    ///
    /// ディレクトリと `..` は落とす。`..` の `FileItem` は path が親フォルダー自身なので、
    /// フォーカスフォールバックで拾うと親フォルダーを対象にしてしまう（#1113 / #939 と同じ
    /// 入口ガード）。ディレクトリを落とすのは、中身の再帰ハッシュという別の機能に化けるため
    /// （それが要るなら重複ファイル検索 #879 の領分）。
    fn collect_targets(
        state: &WindowState,
        pane_index: usize,
    ) -> (Arc<dyn FileSystem>, Vec<HashTarget>) {
        let pane = &state.ui.pane_manager.panes[pane_index];
        let targets = pane
            .get_selected_file_items()
            .into_iter()
            .filter(|item| item.file_type != FileType::ParentDir && !item.is_dir())
            .map(|item| HashTarget {
                path: item.path,
                name: item.name,
                size: item.size,
            })
            .collect();
        (pane.get_current_fs(), targets)
    }

    fn toast_warn(state: &mut WindowState, message: String) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
        LayoutController::restore_focus(state);
    }
}
