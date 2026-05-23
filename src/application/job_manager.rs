use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::ProgressInfo;
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::thread;
use std::time::SystemTime;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

mod jobs;
pub use jobs::{
    ChangeAttributesJob, CompressJob, CopyJob, CreateDirJob, CreateFileJob, DeleteJob,
    DuplicateJob, ExtractJob, FileJob, JobContext, JobLane, MoveJob, RenameJob,
    UpdateTimestampsJob,
};

// Custom message constants (values relative to WM_APP = 0x8000)
const WM_APP: u32 = 0x8000;
pub const WM_APP_FILE_OP_COMPLETE: u32 =
    WM_APP + crate::presentation::constants::msg::WM_APP_OFFSET_FILE_OP_COMPLETE;
pub const WM_APP_FILE_OP_PROGRESS: u32 =
    WM_APP + crate::presentation::constants::msg::WM_APP_OFFSET_FILE_OP_PROGRESS;
pub const WM_APP_FILE_OP_CANCEL: u32 =
    WM_APP + crate::presentation::constants::msg::WM_APP_OFFSET_FILE_OP_CANCEL;
pub trait FileOperationNotifier: Send + Sync {
    fn notify_progress(&self, job_id: JobId, info: crate::domain::file_system::ProgressInfo);
    fn notify_complete(&self, job_id: JobId, op_type: usize, result: Result<(), AppError>);
}

/// COM の初期化とクリーンアップを RAII で管理する構造体。
///
/// `CoInitializeEx` が `S_OK` または `S_FALSE`（同一スレッドで既に初期化済み）を返した
/// 場合のみ Drop 時に `CoUninitialize` を呼び出す。
/// `RPC_E_CHANGED_MODE` 等の失敗時は `CoUninitialize` を呼ばないため、
/// COM 初期化カウントの不整合が生じない。
struct ComScope {
    initialized: bool,
}

impl ComScope {
    fn new() -> Self {
        let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
        Self { initialized }
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

type CancellationTokenStore =
    Arc<std::sync::Mutex<HashMap<JobId, Arc<std::sync::atomic::AtomicBool>>>>;

/// 1 ジョブ (`JobId`) に対応するキャンセルトークンを管理する構造体。
///
/// トークンはジョブ投入時 (`submit`) にストアへ登録され、本ガードが実行スレッドで
/// 当該 `JobId` のトークンを取得（無ければ生成）して保持し、Drop 時にストアから削除する。
/// これにより、キュー待機中のジョブも `request_cancel(JobId)` でキャンセルできる。
struct CancellationGuard {
    store: CancellationTokenStore,
    id: JobId,
    token: Arc<std::sync::atomic::AtomicBool>,
}

impl CancellationGuard {
    fn new(store: &CancellationTokenStore, id: JobId) -> Self {
        let token = if let Ok(mut guard) = store.lock() {
            guard
                .entry(id)
                .or_insert_with(|| Arc::new(std::sync::atomic::AtomicBool::new(false)))
                .clone()
        } else {
            Arc::new(std::sync::atomic::AtomicBool::new(false))
        };
        Self {
            store: store.clone(),
            id,
            token,
        }
    }

    fn token(&self) -> &std::sync::atomic::AtomicBool {
        &self.token
    }
}

impl Drop for CancellationGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.store.lock() {
            guard.remove(&self.id);
        }
    }
}

/// バックエンドへ投入された 1 ジョブを識別するハンドル。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct JobId(u64);

impl JobId {
    /// Win32 メッセージの `WPARAM` 等へ載せるための生値へ変換する。
    pub fn to_raw(self) -> u64 {
        self.0
    }

    /// `to_raw` で得た生値から `JobId` を復元する。
    pub fn from_raw(value: u64) -> Self {
        JobId(value)
    }
}

/// JobManager が追跡するジョブの状態。
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum JobStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

type JobRegistry = Arc<std::sync::Mutex<HashMap<JobId, JobStatus>>>;

/// ファイル操作ジョブを受け取り、`JobId` を払い出して実行・状態を追跡するバックエンド。
///
/// 2 つのレーンを持つ:
/// - `Exclusive`: 単一ワーカースレッド + キューで 1 件ずつ直列実行する（進捗ダイアログ系）。
/// - `Concurrent`: ジョブごとにスレッドを生成して並列実行する（ダイアログを伴わない読み取り系）。
pub struct JobManager {
    sender: Sender<(JobId, Box<dyn FileJob>)>,
    // Drop 時にワーカースレッドのライフタイムを管理するために保持する（値の読み取りは不要）
    _worker_thread: Option<thread::JoinHandle<()>>,
    cancellation_tokens: CancellationTokenStore,
    next_id: AtomicU64,
    registry: JobRegistry,
    // Concurrent レーンの spawn スレッドへ渡すために保持する。
    notifier: Arc<dyn FileOperationNotifier>,
}

impl JobManager {
    pub fn new(notifier: Arc<dyn FileOperationNotifier>) -> Self {
        let (sender, receiver) = unbounded();
        let cancellation_tokens: CancellationTokenStore =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        let registry: JobRegistry = Arc::new(std::sync::Mutex::new(HashMap::new()));

        let worker_notifier = notifier.clone();
        let worker_tokens = cancellation_tokens.clone();
        let worker_registry = registry.clone();
        let thread_handle = thread::spawn(move || {
            Self::worker_loop(receiver, worker_notifier, worker_tokens, worker_registry);
        });

        Self {
            sender,
            _worker_thread: Some(thread_handle),
            cancellation_tokens,
            next_id: AtomicU64::new(1),
            registry,
            notifier,
        }
    }

    /// 指定した `JobId` のジョブをキャンセルする。実行中・キュー待機中のいずれも対象。
    pub fn request_cancel(&self, id: JobId) {
        if let Ok(tokens) = self.cancellation_tokens.lock()
            && let Some(token) = tokens.get(&id)
        {
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// 投入済みジョブの現在の状態を返す。未知の `JobId` なら `None`。
    pub fn job_status(&self, id: JobId) -> Option<JobStatus> {
        self.registry.lock().ok().and_then(|r| r.get(&id).cloned())
    }

    /// ジョブを採番し、レーンに応じて実行へ回して `JobId` を返す。
    ///
    /// 投入時点でキャンセルトークンを登録するため、キュー待機中のジョブも
    /// `request_cancel(JobId)` でキャンセルできる。
    fn submit(&self, job: Box<dyn FileJob>) -> JobId {
        let id = JobId(
            self.next_id
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        if let Ok(mut reg) = self.registry.lock() {
            reg.insert(id, JobStatus::Queued);
        }
        if let Ok(mut tokens) = self.cancellation_tokens.lock() {
            tokens.insert(id, Arc::new(std::sync::atomic::AtomicBool::new(false)));
        }

        match job.lane() {
            JobLane::Exclusive => {
                let _ = self.sender.send((id, job));
            }
            JobLane::Concurrent => {
                let notifier = self.notifier.clone();
                let tokens = self.cancellation_tokens.clone();
                let registry = self.registry.clone();
                thread::spawn(move || {
                    let _com = ComScope::new();
                    Self::run_job(id, job, &notifier, &tokens, &registry);
                });
            }
        }
        id
    }

    pub fn request_create_dir(
        &self,
        target_path: PathBuf,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<HWND>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(CreateDirJob {
            path: target_path,
            fs,
            hwnd: hwnd.map(|h| h.0 as isize),
        })))
    }

    pub fn request_create_file(
        &self,
        parent_path: PathBuf,
        fs: Arc<dyn FileSystem>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(CreateFileJob { parent_path, fs })))
    }

    pub fn request_rename(
        &self,
        target: PathBuf,
        new_name: String,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<HWND>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(RenameJob {
            target,
            new_name,
            fs,
            hwnd: hwnd.map(|h| h.0 as isize),
        })))
    }

    pub fn request_change_attributes(
        &self,
        target: PathBuf,
        attributes: u32,
        fs: Arc<dyn FileSystem>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(ChangeAttributesJob {
            target,
            attributes,
            fs,
        })))
    }

    pub fn request_delete_items(
        &self,
        paths: Vec<PathBuf>,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<HWND>,
    ) -> Option<JobId> {
        if paths.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(DeleteJob {
            paths,
            fs,
            hwnd: hwnd.map(|h| h.0 as isize),
        })))
    }

    pub fn request_copy_items(
        &self,
        srcs: Vec<PathBuf>,
        src_fs: Arc<dyn FileSystem>,
        dst: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
        hwnd: Option<HWND>,
    ) -> Option<JobId> {
        if srcs.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(CopyJob {
            srcs,
            src_fs,
            dest: dst,
            dest_fs,
            hwnd: hwnd.map(|h| h.0 as isize),
        })))
    }

    pub fn request_move_items(
        &self,
        srcs: Vec<PathBuf>,
        src_fs: Arc<dyn FileSystem>,
        dst: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
        hwnd: Option<HWND>,
    ) -> Option<JobId> {
        if srcs.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(MoveJob {
            srcs,
            src_fs,
            dest: dst,
            dest_fs,
            hwnd: hwnd.map(|h| h.0 as isize),
        })))
    }

    pub fn request_duplicate_item(
        &self,
        source: PathBuf,
        new_name: String,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<HWND>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(DuplicateJob {
            source,
            new_name,
            fs,
            hwnd: hwnd.map(|h| h.0 as isize),
        })))
    }

    pub fn request_compress_items(
        &self,
        srcs: Vec<PathBuf>,
        src_fs: Arc<dyn FileSystem>,
        dst: PathBuf,
        _dest_fs: Arc<dyn FileSystem>,
    ) -> Option<JobId> {
        if srcs.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(CompressJob {
            srcs,
            src_fs,
            dest: dst,
        })))
    }

    pub fn request_extract_items(
        &self,
        src: PathBuf,
        src_fs: Arc<dyn FileSystem>,
        dst: PathBuf,
        _dest_fs: Arc<dyn FileSystem>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(ExtractJob {
            src,
            src_fs,
            dest: dst,
        })))
    }

    pub fn request_update_timestamps(
        &self,
        path: PathBuf,
        created: Option<SystemTime>,
        modified: Option<SystemTime>,
        accessed: Option<SystemTime>,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<HWND>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(UpdateTimestampsJob {
            path,
            created,
            modified,
            accessed,
            fs,
            hwnd: hwnd.map(|h| h.0 as isize),
        })))
    }

    /// Exclusive レーンの単一ワーカー。キューから取り出したジョブを直列実行する。
    fn worker_loop(
        receiver: Receiver<(JobId, Box<dyn FileJob>)>,
        notifier: Arc<dyn FileOperationNotifier>,
        cancellation_tokens: CancellationTokenStore,
        registry: JobRegistry,
    ) {
        let _com = ComScope::new();

        while let Ok((id, job)) = receiver.recv() {
            Self::run_job(id, job, &notifier, &cancellation_tokens, &registry);
        }
    }

    /// 1 ジョブを実行し、状態遷移と完了通知を行う。
    ///
    /// Exclusive レーン（`worker_loop`）と Concurrent レーン（`submit` の spawn）の双方から
    /// 呼ばれる。COM の初期化は呼び出し側スレッドの責務とする。
    fn run_job(
        id: JobId,
        job: Box<dyn FileJob>,
        notifier: &Arc<dyn FileOperationNotifier>,
        cancellation_tokens: &CancellationTokenStore,
        registry: &JobRegistry,
    ) {
        let op_type = job.op_type();
        let cancellation_guard = CancellationGuard::new(cancellation_tokens, id);

        // キュー待機中にキャンセルされていた場合は実行せず Cancelled として完了する。
        if cancellation_guard
            .token()
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            Self::set_status(registry, id, JobStatus::Cancelled);
            notifier.notify_complete(id, op_type, Err(AppError::OperationCancelled));
            return;
        }

        Self::set_status(registry, id, JobStatus::Running);

        let notifier_clone = notifier.clone();
        let progress_callback = move |info: ProgressInfo| {
            notifier_clone.notify_progress(id, info);
        };

        let ctx = JobContext {
            progress: &progress_callback,
            cancellation_token: cancellation_guard.token(),
        };
        let result = job.execute(&ctx);

        Self::set_status(registry, id, Self::status_from_result(&result));
        notifier.notify_complete(id, op_type, result);
        // cancellation_guard の Drop でトークンを自動クリア
    }

    fn set_status(registry: &JobRegistry, id: JobId, status: JobStatus) {
        if let Ok(mut reg) = registry.lock() {
            reg.insert(id, status);
        }
    }

    fn status_from_result(result: &Result<(), AppError>) -> JobStatus {
        match result {
            Ok(()) => JobStatus::Succeeded,
            Err(AppError::OperationCancelled) => JobStatus::Cancelled,
            Err(_) => JobStatus::Failed,
        }
    }
}

/// ワーカースレッドからクロスFS競合ダイアログを表示するコールバックを生成する。
///
/// HWND がある場合は Win32 上書き確認ダイアログを表示し、ない場合は常に上書きを返す。
/// ダイアログはワーカースレッド上で直接作成・実行される（Win32 はスレッド不問）。
pub(crate) fn make_conflict_callback(
    hwnd: Option<isize>,
) -> impl Fn(&str, bool) -> crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice
+ Send
+ Sync {
    move |file_name: &str, show_all_buttons: bool| {
        use crate::presentation::dialogs::overwrite_confirm_dialog::{
            OverwriteChoice, OverwriteConfirmDialog,
        };
        if let Some(h) = hwnd {
            let parent = windows::Win32::Foundation::HWND(h as *mut _);
            let dialog = OverwriteConfirmDialog::new(parent);
            dialog.show(
                file_name,
                windows::Win32::Graphics::Gdi::HFONT(std::ptr::null_mut()),
                show_all_buttons,
            )
        } else {
            OverwriteChoice::Overwrite
        }
    }
}

/// Join a destination path with a file name, handling SharePoint's `|`-delimited path format.
///
/// SharePoint paths use `site_url|drive_id|item_path` (with `/` inside `item_path`).
/// A plain `PathBuf::join` would insert an OS path separator (`\`) before the name, which
/// `parse_drive_path` cannot correctly handle.
fn join_dest_path(dest: &std::path::Path, name: &str) -> PathBuf {
    let s = dest.to_string_lossy();
    if s.starts_with("https://") {
        // https:// 形式の URL (SharePoint / OneDrive / Dropbox 等) — "/" で連結
        PathBuf::from(format!("{}/{}", s.trim_end_matches('/'), name))
    } else {
        // ローカルパスまたはアーカイブパス
        dest.join(name)
    }
}

pub(crate) fn cross_fs_copy_items(
    srcs: Vec<PathBuf>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
    progress_callback: &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    conflict_callback: &(
         dyn Fn(
        &str,
        bool,
    ) -> crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice
             + Send
             + Sync
     ),
) -> Result<(), AppError> {
    use crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice;

    let w_dest_fs = dest_fs.as_writable().ok_or_else(|| {
        AppError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Destination file system does not support writing",
        ))
    })?;

    // basic directory traversal and stream copy logic
    let mut processed_items = 0;
    let total_items = srcs.len();
    let show_all_buttons = total_items > 1;

    // 「すべて〜」選択時の状態
    let mut overwrite_all = false;
    let mut skip_all = false;

    let mut copy_queue = Vec::new();
    for src in srcs.into_iter().rev() {
        copy_queue.push((src, dest_dir.clone()));
    }

    while let Some((src_path, current_dest_dir)) = copy_queue.pop() {
        if cancellation_token.is_some_and(|token| token.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Err(AppError::OperationCancelled);
        }

        let item = src_fs.get_item(&src_path)?;
        let target_path = join_dest_path(&current_dest_dir, &item.name);

        if item.is_dir() {
            // create directory
            let _ = w_dest_fs.create_dir(&target_path, None);

            // list inner (skip parent-dir ".." entries to avoid infinite recursion)
            if let Ok(children) = src_fs.list_directory(&src_path) {
                for child in children {
                    if child.file_type != crate::domain::file_system::FileType::ParentDir {
                        copy_queue.push((child.path, target_path.clone()));
                    }
                }
            }
        } else {
            // 競合チェック: コピー先に同名ファイルが存在する場合はユーザーに確認する
            if dest_fs.exists(&target_path) {
                if skip_all {
                    processed_items += 1;
                    continue;
                }
                if !overwrite_all {
                    match conflict_callback(&item.name, show_all_buttons) {
                        OverwriteChoice::Overwrite => {}
                        OverwriteChoice::OverwriteAll => overwrite_all = true,
                        OverwriteChoice::Skip => {
                            processed_items += 1;
                            continue;
                        }
                        OverwriteChoice::SkipAll => {
                            skip_all = true;
                            processed_items += 1;
                            continue;
                        }
                        OverwriteChoice::Cancel => return Err(AppError::OperationCancelled),
                    }
                }
            }

            // copy file content (per-file progress)
            let file_total_bytes = item.size;
            let mut file_processed_bytes: u64 = 0;

            progress_callback(crate::domain::file_system::ProgressInfo {
                total_items,
                processed_items,
                total_bytes: file_total_bytes,
                processed_bytes: 0,
                current_item_name: item.name.clone(),
            });

            let mut reader = src_fs.open_read(&src_path)?;
            let mut writer = w_dest_fs.open_write(&target_path, Some(item.size), None, None)?;

            let mut chunk = [0u8; 8192];
            loop {
                if cancellation_token
                    .is_some_and(|token| token.load(std::sync::atomic::Ordering::Relaxed))
                {
                    return Err(AppError::OperationCancelled);
                }
                let n = reader.read(&mut chunk).map_err(AppError::Io)?;
                if n == 0 {
                    break;
                }
                writer.write_all(&chunk[..n]).map_err(AppError::Io)?;
                file_processed_bytes += n as u64;

                progress_callback(crate::domain::file_system::ProgressInfo {
                    total_items,
                    processed_items,
                    total_bytes: file_total_bytes,
                    processed_bytes: file_processed_bytes,
                    current_item_name: item.name.clone(),
                });
            }
            writer.flush().map_err(AppError::Io)?;
            processed_items += 1;
            // flush() 完了後（クラウド FS では HTTP アップロード完了後）に進捗を報告する。
            // processed_items == total_items のとき is_complete = true となり throttle をバイパスする。
            progress_callback(crate::domain::file_system::ProgressInfo {
                total_items,
                processed_items,
                total_bytes: file_total_bytes,
                processed_bytes: file_processed_bytes,
                current_item_name: item.name.clone(),
            });
        }
    }

    Ok(())
}

#[cfg(test)]
#[path = "job_manager_test.rs"]
mod tests;
