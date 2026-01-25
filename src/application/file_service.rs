use crossbeam_channel::{Receiver, Sender, unbounded};
use std::path::{Path, PathBuf};
use std::thread;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IShellItem, SHCreateItemFromParsingName,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::w;

pub enum FileOperationRequest {
    CreateDir(PathBuf),
    CreateFile(PathBuf),
    Rename(PathBuf, String),        // Target, NewName
    ChangeAttributes(PathBuf, u32), // Target, Attributes
    // Batch operations
    DeleteItems(Vec<PathBuf>),
    CopyItems(Vec<PathBuf>, PathBuf), // Sources, DestFolder
    MoveItems(Vec<PathBuf>, PathBuf), // Sources, DestFolder
}

pub struct FileService {
    sender: Sender<FileOperationRequest>,
    #[allow(dead_code)]
    worker_thread: Option<thread::JoinHandle<()>>,
}

// Custom message to notify main window
pub const WM_APP_FILE_OP_COMPLETE: u32 = WM_APP + 2;

impl FileService {
    pub fn new(notify_hwnd: HWND) -> Self {
        let (sender, receiver) = unbounded();

        // Pass HWND as isize to be Send safe
        let hwnd_val = notify_hwnd.0;

        let thread_handle = thread::spawn(move || {
            Self::worker_loop(receiver, hwnd_val);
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

    fn worker_loop(receiver: Receiver<FileOperationRequest>, hwnd_val: isize) {
        unsafe {
            // Must initialize COM for STA (Single Threaded Apartment) for Shell API
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }

        while let Ok(req) = receiver.recv() {
            let op_type = match req {
                FileOperationRequest::CreateDir(parent_path) => {
                    unsafe {
                        Self::perform_create_dir(&parent_path, HWND(hwnd_val));
                    }
                    1 // Create Dir
                }
                FileOperationRequest::CreateFile(parent_path) => {
                    unsafe {
                        Self::perform_create_file(&parent_path, HWND(hwnd_val));
                    }
                    2 // Create File
                }
                FileOperationRequest::Rename(target, new_name) => {
                    unsafe {
                        Self::perform_rename(&target, &new_name, HWND(hwnd_val));
                    }
                    4 // Rename
                }
                FileOperationRequest::ChangeAttributes(target, attributes) => {
                    unsafe {
                        Self::perform_change_attributes(&target, attributes);
                    }
                    5 // Attributes
                }
                FileOperationRequest::DeleteItems(paths) => {
                    unsafe {
                        Self::perform_batch_delete(&paths, HWND(hwnd_val));
                    }
                    6 // Batch Delete
                }
                FileOperationRequest::CopyItems(srcs, dst) => {
                    unsafe {
                        Self::perform_batch_copy(&srcs, &dst, HWND(hwnd_val));
                    }
                    7 // Batch Copy
                }
                FileOperationRequest::MoveItems(srcs, dst) => {
                    unsafe {
                        Self::perform_batch_move(&srcs, &dst, HWND(hwnd_val));
                    }
                    8 // Batch Move
                }
            };

            // Notify main window of completion
            unsafe {
                let _ = PostMessageW(
                    HWND(hwnd_val),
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

    unsafe fn perform_create_dir(parent_path: &Path, owner: HWND) {
        let file_op: Result<IFileOperation, _> =
            unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) };

        if let Ok(file_op) = file_op {
            unsafe {
                file_op
                    .SetOperationFlags(
                        windows::Win32::UI::Shell::FOF_ALLOWUNDO
                            | windows::Win32::UI::Shell::FOF_NOCONFIRMATION,
                    )
                    .ok();
                let _ = file_op.SetOwnerWindow(owner);
            }

            let name_wide: Vec<u16> = parent_path
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let psi_res: Result<windows::Win32::UI::Shell::IShellItem, _> = unsafe {
                SHCreateItemFromParsingName(
                    windows::core::PCWSTR(name_wide.as_ptr()),
                    None::<&windows::Win32::System::Com::IBindCtx>,
                )
            };

            if let Ok(psi) = psi_res {
                let folder_name = w!("New Folder");
                unsafe {
                    let _ = file_op.NewItem(
                        &psi,
                        windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY.0,
                        folder_name,
                        None,
                        None,
                    );
                    let _ = file_op.PerformOperations();
                }
            }
        }
    }

    unsafe fn perform_create_file(parent_path: &Path, owner: HWND) {
        let file_op: Result<IFileOperation, _> =
            unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) };

        if let Ok(file_op) = file_op {
            unsafe {
                file_op
                    .SetOperationFlags(
                        windows::Win32::UI::Shell::FOF_ALLOWUNDO
                            | windows::Win32::UI::Shell::FOF_NOCONFIRMATION,
                    )
                    .ok();
                let _ = file_op.SetOwnerWindow(owner);
            }

            let name_wide: Vec<u16> = parent_path
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let psi_res: Result<windows::Win32::UI::Shell::IShellItem, _> = unsafe {
                SHCreateItemFromParsingName(
                    windows::core::PCWSTR(name_wide.as_ptr()),
                    None::<&windows::Win32::System::Com::IBindCtx>,
                )
            };

            if let Ok(psi) = psi_res {
                let file_name = w!("New File");
                unsafe {
                    let _ = file_op.NewItem(
                        &psi,
                        windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL.0,
                        file_name,
                        None,
                        None,
                    );
                    let _ = file_op.PerformOperations();
                }
            }
        }
    }

    unsafe fn perform_rename(target: &Path, new_name: &str, owner: HWND) {
        let file_op: Result<IFileOperation, _> =
            unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) };

        if let Ok(file_op) = file_op {
            unsafe {
                let _ = file_op.SetOwnerWindow(owner);
                file_op
                    .SetOperationFlags(
                        windows::Win32::UI::Shell::FOF_ALLOWUNDO
                            | windows::Win32::UI::Shell::FOF_RENAMEONCOLLISION,
                    )
                    .ok();
            }

            let path_str = target.to_string_lossy();
            let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
            let new_name_wide: Vec<u16> =
                new_name.encode_utf16().chain(std::iter::once(0)).collect();

            let item_result: windows::core::Result<IShellItem> = unsafe {
                SHCreateItemFromParsingName(windows::core::PCWSTR(path_wide.as_ptr()), None)
            };

            if let Ok(shell_item) = item_result {
                // Queue the rename operation
                unsafe {
                    let _ = file_op.RenameItem(
                        &shell_item,
                        windows::core::PCWSTR(new_name_wide.as_ptr()),
                        None,
                    );
                    let _ = file_op.PerformOperations();
                }
            }
        }
    }

    unsafe fn perform_change_attributes(target: &Path, attributes: u32) {
        use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};
        use windows::core::PCWSTR;

        let path_str = target.to_string_lossy();
        let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetFileAttributesW(
                PCWSTR(path_wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(attributes),
            );
        }
    }

    unsafe fn perform_batch_delete(paths: &[PathBuf], owner: HWND) {
        let file_op: Result<IFileOperation, _> =
            unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) };

        if let Ok(file_op) = file_op {
            unsafe {
                let _ = file_op.SetOwnerWindow(owner);
                // Allow undo, show progress, etc.
            }

            for path in paths {
                let path_str = path.to_string_lossy();
                let path_wide: Vec<u16> =
                    path_str.encode_utf16().chain(std::iter::once(0)).collect();
                let item_result: windows::core::Result<IShellItem> = unsafe {
                    SHCreateItemFromParsingName(windows::core::PCWSTR(path_wide.as_ptr()), None)
                };

                if let Ok(shell_item) = item_result {
                    unsafe {
                        let _ = file_op.DeleteItem(&shell_item, None);
                    }
                }
            }
            unsafe {
                let _ = file_op.PerformOperations();
            }
        }
    }

    unsafe fn perform_batch_copy(srcs: &[PathBuf], dst: &Path, owner: HWND) {
        let file_op: Result<IFileOperation, _> =
            unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) };

        if let Ok(file_op) = file_op {
            unsafe {
                let _ = file_op.SetOwnerWindow(owner);
                file_op
                    .SetOperationFlags(windows::Win32::UI::Shell::FOF_RENAMEONCOLLISION)
                    .ok();
            }

            let dst_str = dst.to_string_lossy();
            let dst_wide: Vec<u16> = dst_str.encode_utf16().chain(std::iter::once(0)).collect();
            let dst_item_result: windows::core::Result<IShellItem> = unsafe {
                SHCreateItemFromParsingName(windows::core::PCWSTR(dst_wide.as_ptr()), None)
            };

            if let Ok(dst_item) = dst_item_result {
                for src in srcs {
                    let src_str = src.to_string_lossy();
                    let src_wide: Vec<u16> =
                        src_str.encode_utf16().chain(std::iter::once(0)).collect();
                    let src_item_result: windows::core::Result<IShellItem> = unsafe {
                        SHCreateItemFromParsingName(windows::core::PCWSTR(src_wide.as_ptr()), None)
                    };

                    if let Ok(src_item) = src_item_result {
                        unsafe {
                            let _ = file_op.CopyItem(&src_item, &dst_item, None, None);
                        }
                    }
                }
                unsafe {
                    let _ = file_op.PerformOperations();
                }
            }
        }
    }

    unsafe fn perform_batch_move(srcs: &[PathBuf], dst: &Path, owner: HWND) {
        let file_op: Result<IFileOperation, _> =
            unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) };

        if let Ok(file_op) = file_op {
            unsafe {
                let _ = file_op.SetOwnerWindow(owner);
                file_op
                    .SetOperationFlags(windows::Win32::UI::Shell::FOF_ALLOWUNDO)
                    .ok();
            }

            let dst_str = dst.to_string_lossy();
            let dst_wide: Vec<u16> = dst_str.encode_utf16().chain(std::iter::once(0)).collect();
            let dst_item_result: windows::core::Result<IShellItem> = unsafe {
                SHCreateItemFromParsingName(windows::core::PCWSTR(dst_wide.as_ptr()), None)
            };

            if let Ok(dst_item) = dst_item_result {
                for src in srcs {
                    let src_str = src.to_string_lossy();
                    let src_wide: Vec<u16> =
                        src_str.encode_utf16().chain(std::iter::once(0)).collect();
                    let src_item_result: windows::core::Result<IShellItem> = unsafe {
                        SHCreateItemFromParsingName(windows::core::PCWSTR(src_wide.as_ptr()), None)
                    };

                    if let Ok(src_item) = src_item_result {
                        unsafe {
                            let _ = file_op.MoveItem(&src_item, &dst_item, None, None);
                        }
                    }
                }
                unsafe {
                    let _ = file_op.PerformOperations();
                }
            }
        }
    }
}
