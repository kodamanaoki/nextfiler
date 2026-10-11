//! リモートファイルの編集（#1458、`E` の非ローカル分岐）。
//!
//! # 流れ
//!
//! 1. **取得** — 対象を `%TEMP%\nextfiler-edit\<session>\<名前>` へ取得するジョブを投入する
//!    （[`request_edit_fetch`]）。取得と同時に内容の SHA-256 を取り、これが基準値になる。
//! 2. **起動** — 取得が済んだら、外部エディターを**プロセスのハンドル付きで**起動する
//!    （`[editor] command` があればそれ、無ければ `edit` 動詞）。
//! 3. **保存の検知** — セッションのフォルダーを [`DirectoryWatcher`] で見張り、変化のたびに
//!    監視スレッドでハッシュを取って [`AppMessage::RemoteEditSaved`] を投函する。変わっていれば
//!    書き戻すかを尋ね（[`ModalDialogKind::RemoteEditUpload`]）、［はい］で上書きの転送を投入する。
//! 4. **終了** — プロセスの終了は [`ProcessExitWaiter`] が待ち、終了時点のハッシュを添えて
//!    [`AppMessage::RemoteEditProcessExited`] を投函する。単一インスタンス型のエディター
//!    （起動したプロセスが既存の窓へ引き渡してすぐ終わる）は、判定（[`RemoteEditSession`]）が
//!    「短時間で・内容を変えずに終わった」ことから見分けて監視を続ける。
//!
//! **保存の検知を主にしている**のは、プロセスの終了だけでは単一インスタンス型のエディター
//! （VS Code・Notepad++・Windows 11 のメモ帳など）で編集を一切拾えないため。終了は
//! セッションを締める合図にだけ使い、追えない（ハンドルが返らない・引き渡し）ときは窓を
//! 閉じるまで監視を続ける。
//!
//! # 判断と副作用の分離
//!
//! 「尋ねるか・書き戻すか・締めるか」は [`RemoteEditSession`]（application 層の純粋な判定）が
//! 決め、ここはその結果どおりに投函・投入・後始末するだけにしてある。
//!
//! # 一時コピーの後始末
//!
//! [`ActiveRemoteEdit`] の `Drop` が 1 か所で受け持つ。書き戻していない変更が無ければ消し、
//! 残っていれば**消さない**（利用者の編集が一時コピーにしか無い）。残したものは起動時の掃除
//! （[`diff_temp::EDIT_STALE_AFTER`]）が消す。窓を閉じたときも同じ `Drop` を通る。
//!
//! [`request_edit_fetch`]: crate::application::job_manager::JobManager::request_edit_fetch
//! [`DirectoryWatcher`]: crate::infrastructure::directory_watcher::DirectoryWatcher
//! [`ProcessExitWaiter`]: crate::infrastructure::process_exit_wait::ProcessExitWaiter
//! [`AppMessage::RemoteEditSaved`]: crate::presentation::windows::main_window::app_message::AppMessage::RemoteEditSaved
//! [`AppMessage::RemoteEditProcessExited`]: crate::presentation::windows::main_window::app_message::AppMessage::RemoteEditProcessExited
//! [`ModalDialogKind::RemoteEditUpload`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::RemoteEditUpload

use super::{FileExecuteController, FileOperationController, OpLabel, WindowState};
use crate::application::job_manager::{DiffFetchTarget, JobId};
use crate::application::remote_edit::{
    AnswerDecision, ContentHash, EndOutcome, ExitDecision, RemoteEditSession, SaveDecision,
    UploadFollowUp,
};
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::diff_temp;
use crate::infrastructure::directory_watcher::DirectoryWatcher;
use crate::infrastructure::process_exit_wait::ProcessExitWaiter;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;

/// 1 つの編集セッションの識別子（窓ごとに採番）。
pub type RemoteEditId = u64;

/// 保存の通知をまとめる窓。エディターの保存は「一時ファイルへ書いて改名」など複数の変更として
/// 届くので、まとめてから 1 回だけハッシュを取る。
const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);

/// `E` の判定（`edit_action`）が決めた、リモート編集 1 件の材料。
pub(crate) struct RemoteEditRequest {
    /// 対象の置き場所の FS（`open_target` で行ごとに解決済み）。
    pub fs: Arc<dyn FileSystem>,
    /// `fs` が受け取る形のパス（取得に使う）。
    pub path: PathBuf,
    /// 表示名（一時ファイル名の元・書き戻すときの名前）。
    pub name: String,
    /// 一覧が持つサイズ（取得の進捗の総量）。
    pub size: u64,
    /// 書き戻し先のフォルダー（項目の親）。
    pub dest_dir: VirtualPath,
    /// `[editor] command`。`None` は `edit` 動詞。
    pub command: Option<String>,
}

/// 取得ジョブの完了を待つ間の控え（[`RemoteEditState::pending_fetch`]）。
pub struct PendingEditFetch {
    request: RemoteEditRequest,
    session_dir: PathBuf,
    local: PathBuf,
    digest: Arc<OnceLock<ContentHash>>,
}

/// 動いている編集セッション 1 件。
pub struct ActiveRemoteEdit {
    session: RemoteEditSession,
    fs: Arc<dyn FileSystem>,
    dest_dir: VirtualPath,
    name: String,
    local: PathBuf,
    session_dir: PathBuf,
    started: Instant,
    /// 監視と終了待ちは `Drop` で**フォルダーを消す前に**止める（監視ハンドルが残っていると
    /// フォルダーを消せない）ので `Option` で持ち、先に `take` する。
    watcher: Option<DirectoryWatcher>,
    waiter: Option<ProcessExitWaiter>,
}

impl Drop for ActiveRemoteEdit {
    fn drop(&mut self) {
        // 終了待ちの `Drop` は停止イベントで待ちを抜けさせて join する（`on_exit` は呼ばない）。
        self.waiter.take();
        self.watcher.take();
        match self.session.end_outcome() {
            EndOutcome::DeleteTemp => {
                if let Err(e) = diff_temp::remove_session(&self.session_dir)
                    && self.session_dir.exists()
                {
                    log::warn!(
                        "リモート編集の一時フォルダーを消せない（起動時の掃除で消える）: {:?}: {e}",
                        self.session_dir
                    );
                }
            }
            EndOutcome::KeepTemp => log::info!(
                "書き戻していない変更があるので一時コピーを残す: {:?}",
                self.local
            ),
        }
    }
}

/// 窓ごとのリモート編集の状態（`state.ui.remote_edits`）。
#[derive(Default)]
pub struct RemoteEditState {
    next_id: RemoteEditId,
    active: HashMap<RemoteEditId, ActiveRemoteEdit>,
    /// 実行中の取得ジョブ（`op_type = FETCH_FOR_EDIT`）。
    pending_fetch: HashMap<JobId, PendingEditFetch>,
    /// 実行中の書き戻しジョブ。完了で [`RemoteEditSession::on_upload_done`] へ渡す。
    pending_upload: HashMap<JobId, RemoteEditId>,
}

impl RemoteEditState {
    /// 取得ジョブの控えを取り出す（どの結末でも取り除く）。
    pub(crate) fn take_fetch(&mut self, job_id: JobId) -> Option<PendingEditFetch> {
        self.pending_fetch.remove(&job_id)
    }

    /// 書き戻しジョブの控えを取り出す（どの結末でも取り除く）。
    pub(crate) fn take_upload(&mut self, job_id: JobId) -> Option<RemoteEditId> {
        self.pending_upload.remove(&job_id)
    }
}

pub struct RemoteEditController;

impl RemoteEditController {
    /// 取得ジョブを投入する（`E` の判定がリモート編集を返したとき）。
    pub(crate) fn start(state: &mut WindowState, request: RemoteEditRequest) {
        let session_dir = diff_temp::new_session_dir(&diff_temp::edit_root());
        let local = session_dir.join(diff_temp::sanitize_file_name(&request.name));
        let digest = Arc::new(OnceLock::new());
        let target = DiffFetchTarget {
            fs: request.fs.clone(),
            path: request.path.clone(),
            name: request.name.clone(),
            size: request.size,
            dest: local.clone(),
            digest: Some(digest.clone()),
        };

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!(
            "progress-operation-fetch-for-edit"
        )));
        // 採番された JobId に控えを紐付けるため、投入したものをクロージャの外へ持ち出す
        // （差分ツールの取得と同じ）。Undo 文脈は登録しない（取得は何も変えない）。
        let mut submitted = None;
        FileOperationController::with_job_manager_history(state, None, |jm| {
            let id = jm.request_edit_fetch(target);
            submitted = Some(id);
            Some(id)
        });
        match submitted {
            Some(id) => {
                state.ui.remote_edits.pending_fetch.insert(
                    id,
                    PendingEditFetch {
                        request,
                        session_dir,
                        local,
                        digest,
                    },
                );
            }
            None => {
                let _ = diff_temp::remove_session(&session_dir);
            }
        }
    }

    /// 取得ジョブの完了。成功ならエディターを起動して監視を始める。失敗・キャンセルなら一時
    /// フォルダーを消す（失敗の通知は汎用経路が済ませている）。
    ///
    /// 呼び出し側（`FileOperationController`）が進捗ダイアログを閉じた後に呼ぶ。
    pub(crate) fn on_fetch_complete(
        state: &mut WindowState,
        window: HWND,
        pending: PendingEditFetch,
        result: &Result<(), AppError>,
    ) {
        let PendingEditFetch {
            request,
            session_dir,
            local,
            digest,
        } = pending;
        let baseline = match (result, digest.get()) {
            (Ok(()), Some(hash)) => *hash,
            _ => {
                let _ = diff_temp::remove_session(&session_dir);
                return;
            }
        };

        let launched = match &request.command {
            Some(command) => {
                crate::infrastructure::external_app_launch::open_in_external_app_tracked(
                    command, &local,
                )
                .map(Some)
            }
            None => {
                crate::infrastructure::local_filesystem::shell_action::shell_edit_tracked(&local)
            }
        };
        let process = match launched {
            Ok(process) => process,
            Err(error) => {
                let _ = diff_temp::remove_session(&session_dir);
                FileExecuteController::notify_error(window, &error);
                return;
            }
        };

        let edits = &mut state.ui.remote_edits;
        let id = edits.next_id;
        edits.next_id += 1;
        // `HWND` は `Send` でないので、監視・待機スレッドへは整数で渡す。
        let hwnd_raw = window.0 as isize;

        let watcher = {
            let local = local.clone();
            DirectoryWatcher::new(
                &session_dir,
                Box::new(move || {
                    // 改名で保存するエディターでは、通知の瞬間にファイルが無いことがある。
                    // 読めなければ次の通知に任せる（保存が済めば必ずもう一度届く）。
                    if let Some(hash) = hash_file(&local) {
                        post_app_message(
                            HWND(hwnd_raw as *mut _),
                            AppMessage::RemoteEditSaved { id, hash },
                        );
                    }
                }),
                None,
                SAVE_DEBOUNCE,
                false,
            )
            .map_err(|e| log::warn!("リモート編集の監視を始められない: {session_dir:?}: {e}"))
            .ok()
        };
        let waiter = process.and_then(|process| {
            let local = local.clone();
            ProcessExitWaiter::new(
                process,
                Box::new(move || {
                    // 終了の直前の保存は、監視の通知（まとめ待ちの分だけ遅れる）より先に終了が
                    // 届きうる。終了時点の内容を添えて、最後の保存を取りこぼさない。
                    post_app_message(
                        HWND(hwnd_raw as *mut _),
                        AppMessage::RemoteEditProcessExited {
                            id,
                            hash: hash_file(&local),
                        },
                    );
                }),
            )
            .map_err(|e| log::warn!("エディターの終了を待てない（窓を閉じるまで監視）: {e}"))
            .ok()
        });

        edits.active.insert(
            id,
            ActiveRemoteEdit {
                session: RemoteEditSession::new(baseline),
                fs: request.fs,
                dest_dir: request.dest_dir,
                name: request.name.clone(),
                local,
                session_dir,
                started: Instant::now(),
                watcher,
                waiter,
            },
        );
        Self::show_toast(
            state,
            ToastOptions::info(crate::fl!(
                "toast-remote-edit-started",
                name = request.name.as_str()
            )),
        );
    }

    /// 一時コピーが保存された（監視スレッドからの投函）。
    pub(crate) fn on_saved(
        state: &mut WindowState,
        window: HWND,
        id: RemoteEditId,
        hash: ContentHash,
    ) {
        let Some(edit) = state.ui.remote_edits.active.get_mut(&id) else {
            return;
        };
        match edit.session.on_saved(hash) {
            SaveDecision::Ask(hash) => Self::post_ask(window, id, hash),
            SaveDecision::Ignore => {}
        }
    }

    /// エディターのプロセスが終わった（待機スレッドからの投函）。
    pub(crate) fn on_process_exit(
        state: &mut WindowState,
        window: HWND,
        id: RemoteEditId,
        hash: Option<ContentHash>,
    ) {
        let Some(edit) = state.ui.remote_edits.active.get_mut(&id) else {
            return;
        };
        // 待機スレッドは役目を終えている（join は即座に返る）。
        edit.waiter.take();
        // 終了時点の内容を読めなかった（消された・ロック中）ときは、最後に観測した内容で判断する。
        let hash = hash.unwrap_or_else(|| edit.session.latest());
        match edit.session.on_process_exit(edit.started.elapsed(), hash) {
            ExitDecision::KeepWatching | ExitDecision::Wait => {}
            ExitDecision::Ask(hash) => Self::post_ask(window, id, hash),
            ExitDecision::End => Self::end(state, id),
        }
    }

    /// 書き戻すかを尋ねて、答えに従う（[`ModalDialogKind::RemoteEditUpload`] の配送先）。
    ///
    /// 借用は 3 区間（`confirm_apply_view_props` と同じ形, #1957）。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn confirm_upload(window: HWND, id: RemoteEditId, hash: ContentHash) {
        use crate::presentation::windows::window_state::popup_host;

        // --- 1. 開く前 ---
        let Some((dialog_service, name, location)) = (unsafe { popup_host::state_of(window) })
            .and_then(|state| {
                let edit = state.ui.remote_edits.active.get(&id)?;
                Some((
                    state.services.dialog_service.clone(),
                    edit.name.clone(),
                    edit.dest_dir.address_bar_path(),
                ))
            })
        else {
            return;
        };
        // --- 2. モーダル中: 借用ゼロ ---
        let title = crate::fl!("confirm-remote-edit-upload-title");
        let message = crate::fl!(
            "confirm-remote-edit-upload-message",
            name = name.as_str(),
            location = location.as_str()
        );
        let upload = dialog_service.show_confirm_dialog(Some(window), &title, &message);
        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(edit) = state.ui.remote_edits.active.get_mut(&id) else {
            return;
        };
        debug_assert!(
            edit.session.is_asking(hash),
            "尋ねた内容と判定が待つ内容が一致する"
        );
        match edit.session.on_answer(upload) {
            AnswerDecision::Upload(hash) => Self::upload(state, window, id, hash),
            AnswerDecision::Ask(hash) => Self::post_ask(window, id, hash),
            AnswerDecision::End => Self::end(state, id),
            AnswerDecision::Idle => {}
        }
    }

    /// 書き戻しジョブの完了。
    pub(crate) fn on_upload_complete(
        state: &mut WindowState,
        window: HWND,
        id: RemoteEditId,
        result: &Result<(), AppError>,
    ) {
        let Some(edit) = state.ui.remote_edits.active.get_mut(&id) else {
            return;
        };
        match edit.session.on_upload_done(result.is_ok()) {
            UploadFollowUp::Ask(hash) => Self::post_ask(window, id, hash),
            UploadFollowUp::End => Self::end(state, id),
            UploadFollowUp::Idle => {}
        }
    }

    /// 上書きの転送を投入する。投入できなければ失敗として判定へ返す。
    fn upload(state: &mut WindowState, window: HWND, id: RemoteEditId, _hash: ContentHash) {
        let Some(edit) = state.ui.remote_edits.active.get(&id) else {
            return;
        };
        let local = edit.local.clone();
        let name = edit.name.clone();
        let dest_dir = edit.dest_dir.clone();
        let fs = edit.fs.clone();
        match FileOperationController::submit_write_back(state, local, name, dest_dir, fs, window) {
            Some(job) => {
                state.ui.remote_edits.pending_upload.insert(job, id);
            }
            None => Self::on_upload_complete(state, window, id, &Err(AppError::OperationCancelled)),
        }
    }

    /// セッションを締める。一時コピーの後始末は `Drop` が受け持つ。残す場合だけ知らせる。
    fn end(state: &mut WindowState, id: RemoteEditId) {
        let Some(edit) = state.ui.remote_edits.active.remove(&id) else {
            return;
        };
        if edit.session.end_outcome() == EndOutcome::KeepTemp {
            let path = edit.local.display().to_string();
            Self::show_toast(
                state,
                ToastOptions::warning(crate::fl!("toast-remote-edit-kept", path = path.as_str())),
            );
        }
        drop(edit);
    }

    /// 確認は投函してから出す（#1957。ここは `&mut WindowState` を握った文脈）。
    fn post_ask(window: HWND, id: RemoteEditId, hash: ContentHash) {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::RemoteEditUpload { id, hash }),
        );
    }

    fn show_toast(state: &mut WindowState, options: ToastOptions) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }
}

/// ファイル内容の SHA-256。読めなければ `None`（保存の途中・ロック中）。
fn hash_file(path: &Path) -> Option<ContentHash> {
    use sha2::{Digest as _, Sha256};
    use std::io::Read as _;

    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Some(hasher.finalize().into())
}
