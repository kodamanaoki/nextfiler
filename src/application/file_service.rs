use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::presentation::constants::file_op;
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::thread;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub enum FileOperationRequest {
    CreateDir(PathBuf, Option<isize>),
    CreateFile(PathBuf), // CreateFile は std::fs を使うため HWND 不要
    Rename(PathBuf, String, Option<isize>),
    ChangeAttributes(PathBuf, u32),
    DeleteItems(Vec<PathBuf>, Option<isize>),
    CopyItems(Vec<PathBuf>, PathBuf, Option<isize>),
    MoveItems(Vec<PathBuf>, PathBuf, Option<isize>),
    DuplicateItem(PathBuf, String, Option<isize>),
    CompressItems(Vec<PathBuf>, PathBuf), // Zip処理は HWND 不要
    ExtractItems(PathBuf, PathBuf),       // Zip処理は HWND 不要
}

// Custom message to notify main window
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

pub struct FileOperationWindowsNotifier {
    hwnd: AtomicIsize,
    last_update_time: std::sync::Mutex<Option<std::time::Instant>>,
}

unsafe impl Send for FileOperationWindowsNotifier {}
unsafe impl Sync for FileOperationWindowsNotifier {}

impl FileOperationWindowsNotifier {
    pub fn new(hwnd: HWND) -> Self {
        Self {
            hwnd: AtomicIsize::new(hwnd.0 as isize),
            last_update_time: std::sync::Mutex::new(None),
        }
    }

    pub fn set_hwnd(&self, hwnd: HWND) {
        self.hwnd.store(hwnd.0 as isize, Ordering::Relaxed);
    }
}

impl FileOperationNotifier for FileOperationWindowsNotifier {
    fn notify_progress(&self, info: crate::domain::file_system::ProgressInfo) {
        // 100%完了時は必ず送る
        let is_complete = info.total_items > 0 && info.processed_items >= info.total_items;

        if !is_complete && let Ok(mut last_time) = self.last_update_time.lock() {
            let now = std::time::Instant::now();
            if let Some(time) = *last_time
                && now.duration_since(time) < std::time::Duration::from_millis(100)
            {
                return; // 100ms経過していない場合はスキップ
            }
            *last_time = Some(now);
        }

        let info_box = Box::new(info);
        let ptr = Box::into_raw(info_box);
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        unsafe {
            if hwnd_val != 0 {
                let _ = PostMessageW(
                    Some(HWND(hwnd_val as *mut _)),
                    WM_APP_FILE_OP_PROGRESS,
                    windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(ptr as isize),
                );
            }
        }
    }

    fn notify_complete(&self, op_type: usize, result: Result<(), AppError>) {
        let lparam_val = match &result {
            Ok(()) => 0isize,
            Err(e) => {
                if matches!(e, AppError::OperationCancelled) {
                    log::info!("File operation cancelled (op_type={})", op_type);
                    0isize
                } else {
                    log::error!("File operation failed (op_type={}): {:?}", op_type, e);
                    let error_msg = Box::new(format!("{}", e));
                    Box::into_raw(error_msg) as isize
                }
            }
        };

        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        unsafe {
            if hwnd_val != 0 {
                let _ = PostMessageW(
                    Some(HWND(hwnd_val as *mut _)),
                    WM_APP_FILE_OP_COMPLETE,
                    windows::Win32::Foundation::WPARAM(op_type),
                    windows::Win32::Foundation::LPARAM(lparam_val),
                );
            }
        }
    }
}

pub struct FileService {
    sender: Sender<FileOperationRequest>,
    #[allow(dead_code)]
    worker_thread: Option<thread::JoinHandle<()>>,
    cancellation_token_store: Arc<std::sync::Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>>,
}

impl FileService {
    pub fn new(notifier: Arc<dyn FileOperationNotifier>, fs: Arc<dyn FileSystem>) -> Self {
        let (sender, receiver) = unbounded();
        let cancellation_token_store = Arc::new(std::sync::Mutex::new(None));
        let store_clone = cancellation_token_store.clone();

        let thread_handle = thread::spawn(move || {
            Self::worker_loop(receiver, notifier, fs, store_clone);
        });

        Self {
            sender,
            worker_thread: Some(thread_handle),
            cancellation_token_store,
        }
    }

    pub fn cancel_current_operation(&self) {
        if let Ok(guard) = self.cancellation_token_store.lock()
            && let Some(token) = &*guard
        {
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub fn request_create_dir(&self, target_path: PathBuf, hwnd: Option<HWND>) {
        let _ = self.sender.send(FileOperationRequest::CreateDir(
            target_path,
            hwnd.map(|h| h.0 as isize),
        ));
    }

    pub fn request_create_file(&self, parent_path: PathBuf) {
        let _ = self
            .sender
            .send(FileOperationRequest::CreateFile(parent_path));
    }

    pub fn request_rename(&self, target: PathBuf, new_name: String, hwnd: Option<HWND>) {
        let _ = self.sender.send(FileOperationRequest::Rename(
            target,
            new_name,
            hwnd.map(|h| h.0 as isize),
        ));
    }

    pub fn request_change_attributes(&self, target: PathBuf, attributes: u32) {
        let _ = self
            .sender
            .send(FileOperationRequest::ChangeAttributes(target, attributes));
    }

    pub fn request_delete_items(&self, paths: Vec<PathBuf>, hwnd: Option<HWND>) {
        if paths.is_empty() {
            return;
        }
        let _ = self.sender.send(FileOperationRequest::DeleteItems(
            paths,
            hwnd.map(|h| h.0 as isize),
        ));
    }

    pub fn request_copy_items(&self, srcs: Vec<PathBuf>, dst: PathBuf, hwnd: Option<HWND>) {
        if srcs.is_empty() {
            return;
        }
        let _ = self.sender.send(FileOperationRequest::CopyItems(
            srcs,
            dst,
            hwnd.map(|h| h.0 as isize),
        ));
    }

    pub fn request_move_items(&self, srcs: Vec<PathBuf>, dst: PathBuf, hwnd: Option<HWND>) {
        if srcs.is_empty() {
            return;
        }
        let _ = self.sender.send(FileOperationRequest::MoveItems(
            srcs,
            dst,
            hwnd.map(|h| h.0 as isize),
        ));
    }

    pub fn request_duplicate_item(&self, source: PathBuf, new_name: String, hwnd: Option<HWND>) {
        let _ = self.sender.send(FileOperationRequest::DuplicateItem(
            source,
            new_name,
            hwnd.map(|h| h.0 as isize),
        ));
    }

    pub fn request_compress_items(&self, srcs: Vec<PathBuf>, dst: PathBuf) {
        if srcs.is_empty() {
            return;
        }
        let _ = self
            .sender
            .send(FileOperationRequest::CompressItems(srcs, dst));
    }

    pub fn request_extract_items(&self, src: PathBuf, dst: PathBuf) {
        let _ = self
            .sender
            .send(FileOperationRequest::ExtractItems(src, dst));
    }

    fn worker_loop(
        receiver: Receiver<FileOperationRequest>,
        notifier: Arc<dyn FileOperationNotifier>,
        fs: Arc<dyn FileSystem>,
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
                FileOperationRequest::CreateDir(path, hwnd) => {
                    (file_op::CREATE_DIR, fs.create_dir(&path, hwnd))
                }
                FileOperationRequest::CreateFile(parent_path) => {
                    // 一意なファイル名を生成
                    let mut base_name = "New File".to_string();
                    let mut counter = 2;
                    let mut target_path = parent_path.join(&base_name);

                    while fs.exists(&target_path) {
                        base_name = format!("New File ({})", counter);
                        target_path = parent_path.join(&base_name);
                        counter += 1;
                    }

                    let result = fs.create_file(&parent_path, &base_name).map(|_| ());
                    (file_op::CREATE_FILE, result)
                }
                FileOperationRequest::Rename(target, new_name, hwnd) => {
                    (file_op::RENAME, fs.rename(&target, &new_name, hwnd))
                }
                FileOperationRequest::ChangeAttributes(target, attributes) => (
                    file_op::CHANGE_ATTRIBUTES,
                    fs.set_attributes(&target, attributes),
                ),
                FileOperationRequest::DeleteItems(paths, hwnd) => (
                    file_op::DELETE_ITEMS,
                    fs.delete_items(&paths, hwnd, Some(cb_ref), token_ref),
                ),
                FileOperationRequest::CopyItems(srcs, dest, hwnd) => (
                    file_op::COPY_ITEMS,
                    fs.copy_items(&srcs, &dest, hwnd, Some(cb_ref), token_ref),
                ),
                FileOperationRequest::MoveItems(srcs, dest, hwnd) => (
                    file_op::MOVE_ITEMS,
                    fs.move_items(&srcs, &dest, hwnd, Some(cb_ref), token_ref),
                ),
                FileOperationRequest::DuplicateItem(source, new_name, hwnd) => (
                    file_op::DUPLICATE_ITEM,
                    fs.duplicate_item(&source, &new_name, hwnd),
                ),
                FileOperationRequest::CompressItems(srcs, dest) => (
                    file_op::COMPRESS_ITEMS,
                    fs.compress_items(&srcs, &dest, None, Some(cb_ref), token_ref),
                ),
                FileOperationRequest::ExtractItems(src, dest) => (
                    file_op::EXTRACT_ITEMS,
                    fs.extract_items(&src, &dest, None, Some(cb_ref), token_ref),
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
#[cfg(test)]
#[path = "file_service_test.rs"]
mod tests;
