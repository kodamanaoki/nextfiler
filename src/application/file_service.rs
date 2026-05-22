use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::is_same_filesystem;
use crate::presentation::constants::file_op;
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

pub enum FileOperationRequest {
    CreateDir(PathBuf, Arc<dyn FileSystem>, Option<isize>),
    CreateFile(PathBuf, Arc<dyn FileSystem>), // CreateFile は std::fs を使うため HWND 不要
    Rename(PathBuf, String, Arc<dyn FileSystem>, Option<isize>),
    ChangeAttributes(PathBuf, u32, Arc<dyn FileSystem>),
    DeleteItems(Vec<PathBuf>, Arc<dyn FileSystem>, Option<isize>),
    CopyItems(
        Vec<PathBuf>,
        Arc<dyn FileSystem>,
        PathBuf,
        Arc<dyn FileSystem>,
        Option<isize>,
    ),
    MoveItems(
        Vec<PathBuf>,
        Arc<dyn FileSystem>,
        PathBuf,
        Arc<dyn FileSystem>,
        Option<isize>,
    ),
    DuplicateItem(PathBuf, String, Arc<dyn FileSystem>, Option<isize>),
    CompressItems(
        Vec<PathBuf>,
        Arc<dyn FileSystem>,
        PathBuf,
        Arc<dyn FileSystem>,
    ), // Zip処理は HWND 不要
    ExtractItems(PathBuf, Arc<dyn FileSystem>, PathBuf, Arc<dyn FileSystem>), // Zip処理は HWND 不要
    UpdateTimestamps(
        PathBuf,
        Option<std::time::SystemTime>,
        Option<std::time::SystemTime>,
        Option<std::time::SystemTime>,
        Arc<dyn FileSystem>,
        Option<isize>,
    ),
}

// Custom message constants (values relative to WM_APP = 0x8000)
const WM_APP: u32 = 0x8000;
pub const WM_APP_FILE_OP_COMPLETE: u32 =
    WM_APP + crate::presentation::constants::msg::WM_APP_OFFSET_FILE_OP_COMPLETE;
pub const WM_APP_FILE_OP_PROGRESS: u32 =
    WM_APP + crate::presentation::constants::msg::WM_APP_OFFSET_FILE_OP_PROGRESS;
pub const WM_APP_FILE_OP_CANCEL: u32 =
    WM_APP + crate::presentation::constants::msg::WM_APP_OFFSET_FILE_OP_CANCEL;
pub trait FileOperationNotifier: Send + Sync {
    fn notify_progress(&self, info: crate::domain::file_system::ProgressInfo);
    fn notify_complete(&self, op_type: usize, result: Result<(), AppError>);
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

type CancellationTokenStore = Arc<std::sync::Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>>;

/// 1 回のファイル操作に対応するキャンセルトークンを管理する構造体。
/// `new()` でストアにトークンをセットし、Drop 時に自動クリアする。
struct CancellationGuard {
    store: CancellationTokenStore,
    token: Arc<std::sync::atomic::AtomicBool>,
}

impl CancellationGuard {
    fn new(store: &CancellationTokenStore) -> Self {
        let token = Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let Ok(mut guard) = store.lock() {
            *guard = Some(token.clone());
        }
        Self {
            store: store.clone(),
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
            *guard = None;
        }
    }
}

pub struct FileService {
    sender: Sender<FileOperationRequest>,
    // Drop 時にワーカースレッドのライフタイムを管理するために保持する（値の読み取りは不要）
    _worker_thread: Option<thread::JoinHandle<()>>,
    cancellation_token_store: CancellationTokenStore,
}

impl FileService {
    pub fn new(notifier: Arc<dyn FileOperationNotifier>) -> Self {
        let (sender, receiver) = unbounded();
        let cancellation_token_store = Arc::new(std::sync::Mutex::new(None));
        let store_clone = cancellation_token_store.clone();

        let thread_handle = thread::spawn(move || {
            Self::worker_loop(receiver, notifier, store_clone);
        });

        Self {
            sender,
            _worker_thread: Some(thread_handle),
            cancellation_token_store,
        }
    }

    pub fn request_cancel(&self) {
        if let Ok(guard) = self.cancellation_token_store.lock()
            && let Some(token) = &*guard
        {
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub fn request_create_dir(
        &self,
        target_path: PathBuf,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<HWND>,
    ) {
        let _ = self.sender.send(FileOperationRequest::CreateDir(
            target_path,
            fs,
            hwnd.map(|h| h.0 as isize),
        ));
    }

    pub fn request_create_file(&self, parent_path: PathBuf, fs: Arc<dyn FileSystem>) {
        let _ = self
            .sender
            .send(FileOperationRequest::CreateFile(parent_path, fs));
    }

    pub fn request_rename(
        &self,
        target: PathBuf,
        new_name: String,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<HWND>,
    ) {
        let _ = self.sender.send(FileOperationRequest::Rename(
            target,
            new_name,
            fs,
            hwnd.map(|h| h.0 as isize),
        ));
    }

    pub fn request_change_attributes(
        &self,
        target: PathBuf,
        attributes: u32,
        fs: Arc<dyn FileSystem>,
    ) {
        let _ = self.sender.send(FileOperationRequest::ChangeAttributes(
            target, attributes, fs,
        ));
    }

    pub fn request_delete_items(
        &self,
        paths: Vec<PathBuf>,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<HWND>,
    ) {
        if paths.is_empty() {
            return;
        }
        let _ = self.sender.send(FileOperationRequest::DeleteItems(
            paths,
            fs,
            hwnd.map(|h| h.0 as isize),
        ));
    }

    pub fn request_copy_items(
        &self,
        srcs: Vec<PathBuf>,
        src_fs: Arc<dyn FileSystem>,
        dst: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
        hwnd: Option<HWND>,
    ) {
        if srcs.is_empty() {
            return;
        }
        let _ = self.sender.send(FileOperationRequest::CopyItems(
            srcs,
            src_fs,
            dst,
            dest_fs,
            hwnd.map(|h| h.0 as isize),
        ));
    }

    pub fn request_move_items(
        &self,
        srcs: Vec<PathBuf>,
        src_fs: Arc<dyn FileSystem>,
        dst: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
        hwnd: Option<HWND>,
    ) {
        if srcs.is_empty() {
            return;
        }
        let _ = self.sender.send(FileOperationRequest::MoveItems(
            srcs,
            src_fs,
            dst,
            dest_fs,
            hwnd.map(|h| h.0 as isize),
        ));
    }

    pub fn request_duplicate_item(
        &self,
        source: PathBuf,
        new_name: String,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<HWND>,
    ) {
        let _ = self.sender.send(FileOperationRequest::DuplicateItem(
            source,
            new_name,
            fs,
            hwnd.map(|h| h.0 as isize),
        ));
    }

    pub fn request_compress_items(
        &self,
        srcs: Vec<PathBuf>,
        src_fs: Arc<dyn FileSystem>,
        dst: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
    ) {
        if srcs.is_empty() {
            return;
        }
        let _ = self.sender.send(FileOperationRequest::CompressItems(
            srcs, src_fs, dst, dest_fs,
        ));
    }

    pub fn request_extract_items(
        &self,
        src: PathBuf,
        src_fs: Arc<dyn FileSystem>,
        dst: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
    ) {
        let _ = self.sender.send(FileOperationRequest::ExtractItems(
            src, src_fs, dst, dest_fs,
        ));
    }

    pub fn request_update_timestamps(
        &self,
        path: PathBuf,
        created: Option<std::time::SystemTime>,
        modified: Option<std::time::SystemTime>,
        accessed: Option<std::time::SystemTime>,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<HWND>,
    ) {
        let _ = self.sender.send(FileOperationRequest::UpdateTimestamps(
            path,
            created,
            modified,
            accessed,
            fs,
            hwnd.map(|h| h.0 as isize),
        ));
    }

    fn worker_loop(
        receiver: Receiver<FileOperationRequest>,
        notifier: Arc<dyn FileOperationNotifier>,
        cancellation_token_store: CancellationTokenStore,
    ) {
        let _com = ComScope::new();

        while let Ok(request) = receiver.recv() {
            let cancellation_guard = CancellationGuard::new(&cancellation_token_store);

            let notifier_clone = notifier.clone();
            let progress_callback = move |info: crate::domain::file_system::ProgressInfo| {
                notifier_clone.notify_progress(info);
            };

            let (op_type, result) =
                Self::dispatch_request(request, &progress_callback, cancellation_guard.token());

            notifier.notify_complete(op_type, result);
            // cancellation_guard の Drop でトークンを自動クリア
        }
    }

    /// ファイル操作リクエストをディスパッチし、操作種別と結果を返す。
    ///
    /// この関数は `worker_loop` から分離されているため、スレッドを介さずに
    /// `MockFileSystem` で直接テストできる。
    fn dispatch_request<F>(
        request: FileOperationRequest,
        progress_callback: &F,
        token: &std::sync::atomic::AtomicBool,
    ) -> (usize, Result<(), AppError>)
    where
        F: Fn(crate::domain::file_system::ProgressInfo) + Send + Sync,
    {
        let cb_ref =
            progress_callback as &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync);
        let token_ref = Some(token);

        match request {
            FileOperationRequest::CreateDir(path, fs, hwnd) => (
                file_op::CREATE_DIR,
                fs.as_writable()
                    .map(|w| w.create_dir(&path, hwnd))
                    .unwrap_or_else(|| {
                        Err(AppError::Io(std::io::Error::new(
                            std::io::ErrorKind::Unsupported,
                            "File system does not support write operations",
                        )))
                    }),
            ),
            FileOperationRequest::CreateFile(parent_path, fs) => {
                // 一意なファイル名を生成
                let mut base_name = "New File".to_string();
                let mut counter = 2;
                let mut target_path = parent_path.join(&base_name);

                while fs.exists(&target_path) {
                    base_name = format!("New File ({})", counter);
                    target_path = parent_path.join(&base_name);
                    counter += 1;
                }

                let result = if let Some(w) = fs.as_writable() {
                    w.create_file(&parent_path, &base_name).map(|_| ())
                } else {
                    Err(AppError::Io(std::io::Error::new(
                        std::io::ErrorKind::Unsupported,
                        "File system does not support write operations",
                    )))
                };
                (file_op::CREATE_FILE, result)
            }
            FileOperationRequest::Rename(target, new_name, fs, hwnd) => (
                file_op::RENAME,
                fs.as_writable()
                    .map(|w| w.rename(&target, &new_name, hwnd))
                    .unwrap_or_else(|| {
                        Err(AppError::Io(std::io::Error::new(
                            std::io::ErrorKind::Unsupported,
                            "File system does not support write operations",
                        )))
                    }),
            ),
            FileOperationRequest::ChangeAttributes(target, attributes, fs) => (
                file_op::CHANGE_ATTRIBUTES,
                fs.as_writable()
                    .map(|w| w.set_attributes(&target, attributes))
                    .unwrap_or_else(|| {
                        Err(AppError::Io(std::io::Error::new(
                            std::io::ErrorKind::Unsupported,
                            "File system does not support write operations",
                        )))
                    }),
            ),
            FileOperationRequest::DeleteItems(paths, fs, hwnd) => (
                file_op::DELETE_ITEMS,
                fs.as_writable()
                    .map(|w| w.delete_items(&paths, hwnd, Some(cb_ref), token_ref))
                    .unwrap_or_else(|| {
                        Err(AppError::Io(std::io::Error::new(
                            std::io::ErrorKind::Unsupported,
                            "File system does not support write operations",
                        )))
                    }),
            ),
            FileOperationRequest::CopyItems(srcs, src_fs, dest, dest_fs, hwnd) => (
                file_op::COPY_ITEMS,
                if is_same_filesystem(src_fs.as_ref(), dest_fs.as_ref()) {
                    // 同じファイルシステムの場合はネイティブの copy_items を使用
                    src_fs
                        .as_writable()
                        .map(|w| w.copy_items(&srcs, &dest, hwnd, Some(cb_ref), token_ref))
                        .unwrap_or_else(|| {
                            Err(AppError::Io(std::io::Error::new(
                                std::io::ErrorKind::Unsupported,
                                "File system does not support write operations",
                            )))
                        })
                } else {
                    // 異なるFS間のコピー
                    let conflict_cb = make_conflict_callback(hwnd);
                    cross_fs_copy_items(
                        srcs,
                        src_fs,
                        dest,
                        dest_fs,
                        cb_ref,
                        token_ref,
                        &conflict_cb,
                    )
                },
            ),
            FileOperationRequest::MoveItems(srcs, src_fs, dest, dest_fs, hwnd) => (
                file_op::MOVE_ITEMS,
                if is_same_filesystem(src_fs.as_ref(), dest_fs.as_ref()) {
                    src_fs
                        .as_writable()
                        .map(|w| w.move_items(&srcs, &dest, hwnd, Some(cb_ref), token_ref))
                        .unwrap_or_else(|| {
                            Err(AppError::Io(std::io::Error::new(
                                std::io::ErrorKind::Unsupported,
                                "File system does not support write operations",
                            )))
                        })
                } else {
                    // 異なるFS間の移動は、コピーして削除でエミュレートする
                    let conflict_cb = make_conflict_callback(hwnd);
                    let res = cross_fs_copy_items(
                        srcs.clone(),
                        src_fs.clone(),
                        dest,
                        dest_fs,
                        cb_ref,
                        token_ref,
                        &conflict_cb,
                    );
                    if res.is_ok() {
                        src_fs
                            .as_writable()
                            .map(|w| w.delete_items(&srcs, hwnd, Some(cb_ref), token_ref))
                            .unwrap_or_else(|| {
                                Err(AppError::Io(std::io::Error::new(
                                    std::io::ErrorKind::Unsupported,
                                    "File system does not support write operations",
                                )))
                            })
                    } else {
                        res
                    }
                },
            ),
            FileOperationRequest::DuplicateItem(source, new_name, fs, hwnd) => (
                file_op::DUPLICATE_ITEM,
                fs.as_writable()
                    .map(|w| w.duplicate_item(&source, &new_name, hwnd))
                    .unwrap_or_else(|| {
                        Err(AppError::Io(std::io::Error::new(
                            std::io::ErrorKind::Unsupported,
                            "File system does not support write operations",
                        )))
                    }),
            ),
            FileOperationRequest::CompressItems(srcs, src_fs, dest, _dest_fs) => (
                file_op::COMPRESS_ITEMS,
                src_fs
                    .as_compressible()
                    .map(|c| c.compress_items(&srcs, &dest, None, Some(cb_ref), token_ref))
                    .unwrap_or_else(|| {
                        Err(AppError::Io(std::io::Error::new(
                            std::io::ErrorKind::Unsupported,
                            "File system does not support compression operations",
                        )))
                    }),
            ),
            FileOperationRequest::ExtractItems(src, src_fs, dest, _dest_fs) => (
                file_op::EXTRACT_ITEMS,
                src_fs
                    .as_compressible()
                    .map(|c| c.extract_items(&src, &dest, None, Some(cb_ref), token_ref))
                    .unwrap_or_else(|| {
                        Err(AppError::Io(std::io::Error::new(
                            std::io::ErrorKind::Unsupported,
                            "File system does not support extraction operations",
                        )))
                    }),
            ),
            FileOperationRequest::UpdateTimestamps(path, c, m, a, fs, hwnd) => (
                file_op::UPDATE_TIMESTAMPS,
                fs.as_writable()
                    .map(|w| w.update_timestamps(&path, c, m, a, hwnd))
                    .unwrap_or_else(|| {
                        Err(AppError::Io(std::io::Error::new(
                            std::io::ErrorKind::Unsupported,
                            "File system does not support write operations",
                        )))
                    }),
            ),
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
#[path = "file_service_test.rs"]
mod tests;
