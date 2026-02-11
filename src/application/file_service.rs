use crate::domain::FileSystem;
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

pub struct FileService {
    sender: Sender<FileOperationRequest>,
    #[allow(dead_code)]
    worker_thread: Option<thread::JoinHandle<()>>,
}

// Custom message to notify main window
pub const WM_APP_FILE_OP_COMPLETE: u32 =
    WM_APP + crate::presentation::constants::msg::WM_APP_OFFSET_FILE_OP_COMPLETE;

impl FileService {
    pub fn new(notify_hwnd: HWND, fs: Arc<dyn FileSystem>) -> Self {
        let (sender, receiver) = unbounded();

        // Pass HWND as isize to be Send safe
        let hwnd_val = notify_hwnd.0 as isize;

        let thread_handle = thread::spawn(move || {
            Self::worker_loop(receiver, hwnd_val, fs);
        });

        Self {
            sender,
            worker_thread: Some(thread_handle),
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
        if !paths.is_empty() {
            let _ = self.sender.send(FileOperationRequest::DeleteItems(paths));
        }
    }

    pub fn request_copy_items(&self, srcs: Vec<PathBuf>, dst: PathBuf) {
        if !srcs.is_empty() {
            let _ = self.sender.send(FileOperationRequest::CopyItems(srcs, dst));
        }
    }

    pub fn request_move_items(&self, srcs: Vec<PathBuf>, dst: PathBuf) {
        if !srcs.is_empty() {
            let _ = self.sender.send(FileOperationRequest::MoveItems(srcs, dst));
        }
    }

    pub fn request_duplicate_item(&self, source: PathBuf, new_name: String) {
        let _ = self
            .sender
            .send(FileOperationRequest::DuplicateItem(source, new_name));
    }

    pub fn request_compress_items(&self, srcs: Vec<PathBuf>, dst: PathBuf) {
        if !srcs.is_empty() {
            let _ = self
                .sender
                .send(FileOperationRequest::CompressItems(srcs, dst));
        }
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
    ) {
        unsafe {
            // Must initialize COM for STA (Single Threaded Apartment) for Shell API (used by LocalFileSystem)
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }

        while let Ok(req) = receiver.recv() {
            let op_type = match req {
                FileOperationRequest::CreateDir(parent_path) => {
                    if let Err(e) = fs.create_dir(&parent_path, Some(hwnd_val)) {
                        log::error!("CreateDir failed: {:?}", e);
                    }
                    1 // Create Dir
                }
                FileOperationRequest::CreateFile(parent_path) => {
                    // Logic to find unique name
                    let mut base_name = "New File".to_string();
                    let mut counter = 2;
                    let mut target_path = parent_path.join(&base_name);

                    while fs.exists(&target_path) {
                        base_name = format!("New File ({})", counter);
                        target_path = parent_path.join(&base_name);
                        counter += 1;
                    }

                    if let Err(e) = fs.create_file(&parent_path, &base_name) {
                        log::error!("CreateFile failed: {:?}", e);
                    }
                    2 // Create File
                }
                FileOperationRequest::Rename(target, new_name) => {
                    if let Err(e) = fs.rename(&target, &new_name, Some(hwnd_val)) {
                        log::error!("Rename failed: {:?}", e);
                    }
                    4 // Rename
                }
                FileOperationRequest::ChangeAttributes(target, attributes) => {
                    if let Err(e) = fs.set_attributes(&target, attributes) {
                        log::error!("ChangeAttributes failed: {:?}", e);
                    }
                    5 // Attributes
                }
                FileOperationRequest::DeleteItems(paths) => {
                    if let Err(e) = fs.delete_items(&paths, Some(hwnd_val)) {
                        log::error!("DeleteItems failed: {:?}", e);
                    }
                    6 // Batch Delete
                }
                FileOperationRequest::CopyItems(srcs, dst) => {
                    if let Err(e) = fs.copy_items(&srcs, &dst, Some(hwnd_val)) {
                        log::error!("CopyItems failed: {:?}", e);
                    }
                    7 // Batch Copy
                }
                FileOperationRequest::MoveItems(srcs, dst) => {
                    if let Err(e) = fs.move_items(&srcs, &dst, Some(hwnd_val)) {
                        log::error!("MoveItems failed: {:?}", e);
                    }
                    8 // Batch Move
                }
                FileOperationRequest::DuplicateItem(source, new_name) => {
                    if let Err(e) = fs.duplicate_item(&source, &new_name, Some(hwnd_val)) {
                        log::error!("DuplicateItem failed: {:?}", e);
                    }
                    9 // Duplicate
                }
                FileOperationRequest::CompressItems(srcs, dst) => {
                    if let Err(e) = fs.compress_items(&srcs, &dst, Some(hwnd_val)) {
                        log::error!("CompressItems failed: {:?}", e);
                    }
                    10 // Compress
                }
                FileOperationRequest::ExtractItems(src, dst) => {
                    if let Err(e) = fs.extract_items(&src, &dst, Some(hwnd_val)) {
                        log::error!("ExtractItems failed: {:?}", e);
                    }
                    11 // Extract
                }
            };

            // Notify main window of completion
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_val as *mut _)),
                    WM_APP_FILE_OP_COMPLETE,
                    windows::Win32::Foundation::WPARAM(op_type),
                    windows::Win32::Foundation::LPARAM(0),
                );
            }
        }

        unsafe {
            CoUninitialize();
        }
    }
}
