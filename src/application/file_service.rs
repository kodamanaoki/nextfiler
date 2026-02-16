use crate::domain::FileSystem;
use crate::presentation::constants::file_op;
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub enum FileOperationRequest {
    CreateDir(PathBuf),
    CreateFile(PathBuf),
    Rename(PathBuf, String),        // Target, NewName
    ChangeAttributes(PathBuf, u32), // Target, Attributes
    // Batch operations
    DeleteItems(Vec<PathBuf>),
    CopyItems(Vec<PathBuf>, PathBuf),     // Sources, DestFolder
    MoveItems(Vec<PathBuf>, PathBuf),     // Sources, DestFolder
    DuplicateItem(PathBuf, String),       // Source, NewName
    CompressItems(Vec<PathBuf>, PathBuf), // Sources, DestZip
    ExtractItems(PathBuf, PathBuf),       // SourceZip, DestFolder
}

// Custom message to notify main window
pub const WM_APP_FILE_OP_COMPLETE: u32 =
    WM_APP + crate::presentation::constants::msg::WM_APP_OFFSET_FILE_OP_COMPLETE;
pub const WM_APP_FILE_OP_PROGRESS: u32 =
    WM_APP + crate::presentation::constants::msg::WM_APP_OFFSET_FILE_OP_PROGRESS;

pub struct FileService {
    sender: Sender<FileOperationRequest>,
    #[allow(dead_code)]
    worker_thread: Option<thread::JoinHandle<()>>,
    cancellation_token_store: Arc<std::sync::Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>>,
}

impl FileService {
    pub fn new(notify_hwnd: HWND, fs: Arc<dyn FileSystem>) -> Self {
        let (sender, receiver) = unbounded();
        let cancellation_token_store = Arc::new(std::sync::Mutex::new(None));
        let store_clone = cancellation_token_store.clone();

        // Pass HWND as isize to be Send safe
        let hwnd_val = notify_hwnd.0 as isize;

        let thread_handle = thread::spawn(move || {
            Self::worker_loop(receiver, hwnd_val, fs, store_clone);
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

    pub fn request_create_dir(&self, parent_path: PathBuf) {
        let _ = self
            .sender
            .send(FileOperationRequest::CreateDir(parent_path));
    }

    pub fn request_create_file(&self, parent_path: PathBuf) {
        let _ = self
            .sender
            .send(FileOperationRequest::CreateFile(parent_path));
    }

    pub fn request_rename(&self, target: PathBuf, new_name: String) {
        let _ = self
            .sender
            .send(FileOperationRequest::Rename(target, new_name));
    }

    pub fn request_change_attributes(&self, target: PathBuf, attributes: u32) {
        let _ = self
            .sender
            .send(FileOperationRequest::ChangeAttributes(target, attributes));
    }

    pub fn request_delete_items(&self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let _ = self.sender.send(FileOperationRequest::DeleteItems(paths));
    }

    pub fn request_copy_items(&self, srcs: Vec<PathBuf>, dst: PathBuf) {
        if srcs.is_empty() {
            return;
        }
        let _ = self.sender.send(FileOperationRequest::CopyItems(srcs, dst));
    }

    pub fn request_move_items(&self, srcs: Vec<PathBuf>, dst: PathBuf) {
        if srcs.is_empty() {
            return;
        }
        let _ = self.sender.send(FileOperationRequest::MoveItems(srcs, dst));
    }

    pub fn request_duplicate_item(&self, source: PathBuf, new_name: String) {
        let _ = self
            .sender
            .send(FileOperationRequest::DuplicateItem(source, new_name));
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
        hwnd_val: isize,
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
            // Capture hwnd_val (isize) which is Send/Sync, instead of HWND which might not be
            let progress_callback = move |info: crate::domain::file_system::ProgressInfo| {
                let info_box = Box::new(info);
                let ptr = Box::into_raw(info_box);
                let hwnd = HWND(hwnd_val as _);
                unsafe {
                    let _ = PostMessageW(
                        Some(hwnd),
                        WM_APP_FILE_OP_PROGRESS,
                        windows::Win32::Foundation::WPARAM(0),
                        windows::Win32::Foundation::LPARAM(ptr as isize),
                    );
                }
            };
            let cb_ref = &progress_callback;
            let token_ref = Some(&*token);

            let (op_type, result) = match request {
                FileOperationRequest::CreateDir(path) => {
                    (file_op::CREATE_DIR, fs.create_dir(&path, Some(hwnd_val)))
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
                FileOperationRequest::Rename(target, new_name) => (
                    file_op::RENAME,
                    fs.rename(&target, &new_name, Some(hwnd_val)),
                ),
                FileOperationRequest::ChangeAttributes(target, attributes) => (
                    file_op::CHANGE_ATTRIBUTES,
                    fs.set_attributes(&target, attributes),
                ),
                FileOperationRequest::DeleteItems(paths) => (
                    file_op::DELETE_ITEMS,
                    fs.delete_items(&paths, Some(hwnd_val), Some(cb_ref), token_ref),
                ),
                FileOperationRequest::CopyItems(srcs, dest) => (
                    file_op::COPY_ITEMS,
                    fs.copy_items(&srcs, &dest, Some(hwnd_val), Some(cb_ref), token_ref),
                ),
                FileOperationRequest::MoveItems(srcs, dest) => (
                    file_op::MOVE_ITEMS,
                    fs.move_items(&srcs, &dest, Some(hwnd_val), Some(cb_ref), token_ref),
                ),
                FileOperationRequest::DuplicateItem(source, new_name) => (
                    file_op::DUPLICATE_ITEM,
                    fs.duplicate_item(&source, &new_name, Some(hwnd_val)),
                ),
                FileOperationRequest::CompressItems(srcs, dest) => (
                    file_op::COMPRESS_ITEMS,
                    fs.compress_items(&srcs, &dest, Some(hwnd_val), Some(cb_ref), token_ref),
                ),
                FileOperationRequest::ExtractItems(src, dest) => (
                    file_op::EXTRACT_ITEMS,
                    fs.extract_items(&src, &dest, Some(hwnd_val), Some(cb_ref), token_ref),
                ),
            };

            // Clear cancellation token
            {
                if let Ok(mut guard) = cancellation_token_store.lock() {
                    *guard = None;
                }
            }

            // Notify main window of completion
            let lparam_val = match result {
                Ok(()) => 0isize,
                Err(e) => {
                    log::error!("File operation failed (op_type={}): {:?}", op_type, e);
                    let error_msg = Box::new(format!("{}", e));
                    Box::into_raw(error_msg) as isize
                }
            };

            // メインウィンドウに完了を通知
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_val as *mut _)),
                    WM_APP_FILE_OP_COMPLETE,
                    windows::Win32::Foundation::WPARAM(op_type),
                    windows::Win32::Foundation::LPARAM(lparam_val),
                );
            }
        }

        unsafe {
            CoUninitialize();
        }
    }
}
#[cfg(test)]
#[path = "file_service_test.rs"]
mod tests;
