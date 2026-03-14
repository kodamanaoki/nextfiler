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

pub struct FileService {
    sender: Sender<FileOperationRequest>,
    #[allow(dead_code)]
    worker_thread: Option<thread::JoinHandle<()>>,
    cancellation_token_store: Arc<std::sync::Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>>,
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
            worker_thread: Some(thread_handle),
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
        cancellation_token_store: Arc<std::sync::Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>>,
    ) {
        // Initialize COM on this thread
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }

        while let Ok(request) = receiver.recv() {
            // Setup cancellation token
            let token = Arc::new(std::sync::atomic::AtomicBool::new(false));
            {
                if let Ok(mut guard) = cancellation_token_store.lock() {
                    *guard = Some(token.clone());
                }
            }

            // Setup progress callback
            let notifier_clone = notifier.clone();
            let progress_callback = move |info: crate::domain::file_system::ProgressInfo| {
                notifier_clone.notify_progress(info);
            };
            let cb_ref = &progress_callback;
            let token_ref = Some(&*token);

            let (op_type, result) = match request {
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
                        cross_fs_copy_items(srcs, src_fs, dest, dest_fs, cb_ref, token_ref)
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
                        let res = cross_fs_copy_items(
                            srcs.clone(),
                            src_fs.clone(),
                            dest,
                            dest_fs,
                            cb_ref,
                            token_ref,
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
            };

            // Clear cancellation token
            {
                if let Ok(mut guard) = cancellation_token_store.lock() {
                    *guard = None;
                }
            }

            // Notify main window of completion
            notifier.notify_complete(op_type, result);
        }

        unsafe {
            CoUninitialize();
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
    let pipe_count = s.chars().filter(|&c| c == '|').count();
    if pipe_count >= 2 {
        // "site_url|drive_id|item_path" — append name inside item_path using '/'
        let mut parts = s.splitn(3, '|');
        let site = parts.next().unwrap_or("");
        let drive = parts.next().unwrap_or("");
        let item_path = parts.next().unwrap_or("").replace('\\', "/");
        let new_item = if item_path.is_empty() {
            name.to_string()
        } else {
            format!("{}/{}", item_path.trim_end_matches('/'), name)
        };
        PathBuf::from(format!("{}|{}|{}", site, drive, new_item))
    } else if pipe_count == 1 {
        // "site_url|drive_id" (drive root) — add item_path segment
        PathBuf::from(format!("{}|{}", s, name))
    } else {
        // Local or archive path — standard join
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
) -> Result<(), AppError> {
    let w_dest_fs = dest_fs.as_writable().ok_or_else(|| {
        AppError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Destination file system does not support writing",
        ))
    })?;

    // basic directory traversal and stream copy logic
    let mut total_bytes = 0;
    let mut processed_bytes = 0;

    // Very simplified counting
    for src in &srcs {
        if let Ok(item) = src_fs.get_item(src) {
            total_bytes += item.size;
        }
    }

    let mut processed_items = 0;
    let total_items = srcs.len();

    let mut copy_queue = Vec::new();
    for src in srcs {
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
            // copy file content
            progress_callback(crate::domain::file_system::ProgressInfo {
                total_items,
                processed_items,
                total_bytes,
                processed_bytes,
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
                processed_bytes += n as u64;

                progress_callback(crate::domain::file_system::ProgressInfo {
                    total_items,
                    processed_items,
                    total_bytes,
                    processed_bytes,
                    current_item_name: item.name.clone(),
                });
            }
            writer.flush().map_err(AppError::Io)?;
            processed_items += 1;
        }
    }

    Ok(())
}

#[cfg(test)]
#[path = "file_service_test.rs"]
mod tests;
