use crossbeam_channel::{Receiver, Sender, unbounded};
use std::path::PathBuf;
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
    Delete(PathBuf),
    CreateDir(PathBuf),
    Copy(PathBuf, PathBuf),         // Source, DestFolder
    Move(PathBuf, PathBuf),         // Source, DestFolder
    Rename(PathBuf, String),        // Target, NewName
    ChangeAttributes(PathBuf, u32), // Target, Attributes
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

    pub fn request_delete(&self, path: PathBuf) {
        let _ = self.sender.send(FileOperationRequest::Delete(path));
    }

    pub fn request_create_dir(&self, parent_path: PathBuf) {
        let _ = self
            .sender
            .send(FileOperationRequest::CreateDir(parent_path));
    }

    pub fn request_copy(&self, src: PathBuf, dst: PathBuf) {
        let _ = self.sender.send(FileOperationRequest::Copy(src, dst));
    }

    pub fn request_move(&self, src: PathBuf, dst: PathBuf) {
        let _ = self.sender.send(FileOperationRequest::Move(src, dst));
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

    fn worker_loop(receiver: Receiver<FileOperationRequest>, hwnd_val: isize) {
        unsafe {
            // Must initialize COM for STA (Single Threaded Apartment) for Shell API
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }

        while let Ok(req) = receiver.recv() {
            let op_type = match req {
                FileOperationRequest::Delete(path) => {
                    unsafe {
                        Self::perform_delete(&path, HWND(hwnd_val));
                    }
                    0 // Delete
                }
                FileOperationRequest::CreateDir(parent_path) => {
                    unsafe {
                        Self::perform_create_dir(&parent_path, HWND(hwnd_val));
                    }
                    1 // Create
                }
                FileOperationRequest::Copy(src, dst) => {
                    unsafe {
                        Self::perform_copy(&src, &dst, HWND(hwnd_val));
                    }
                    2 // Copy
                }
                FileOperationRequest::Move(src, dst) => {
                    unsafe {
                        Self::perform_move(&src, &dst, HWND(hwnd_val));
                    }
                    3 // Move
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

    unsafe fn perform_create_dir(parent_path: &PathBuf, owner: HWND) {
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

    unsafe fn perform_copy(src: &PathBuf, dst: &PathBuf, owner: HWND) {
        unsafe {
            let pfo_res: Result<windows::Win32::UI::Shell::IFileOperation, _> =
                windows::Win32::System::Com::CoCreateInstance(
                    &windows::Win32::UI::Shell::FileOperation,
                    None,
                    windows::Win32::System::Com::CLSCTX_ALL,
                );

            if let Ok(pfo) = pfo_res {
                let _ = pfo.SetOwnerWindow(owner);
                pfo.SetOperationFlags(windows::Win32::UI::Shell::FOF_RENAMEONCOLLISION)
                    .ok();

                let src_wide: Vec<u16> = src
                    .to_string_lossy()
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let dst_wide: Vec<u16> = dst
                    .to_string_lossy()
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();

                let src_psi: Result<windows::Win32::UI::Shell::IShellItem, _> =
                    SHCreateItemFromParsingName(
                        windows::core::PCWSTR(src_wide.as_ptr()),
                        None::<&windows::Win32::System::Com::IBindCtx>,
                    );
                let dst_psi: Result<windows::Win32::UI::Shell::IShellItem, _> =
                    SHCreateItemFromParsingName(
                        windows::core::PCWSTR(dst_wide.as_ptr()),
                        None::<&windows::Win32::System::Com::IBindCtx>,
                    );

                if let (Ok(s), Ok(d)) = (src_psi, dst_psi) {
                    let _ = pfo.CopyItem(&s, &d, None, None);
                    let _ = pfo.PerformOperations();
                }
            }
        }
    }

    unsafe fn perform_move(src: &PathBuf, dst: &PathBuf, owner: HWND) {
        unsafe {
            let pfo_res: Result<windows::Win32::UI::Shell::IFileOperation, _> =
                windows::Win32::System::Com::CoCreateInstance(
                    &windows::Win32::UI::Shell::FileOperation,
                    None,
                    windows::Win32::System::Com::CLSCTX_ALL,
                );

            if let Ok(pfo) = pfo_res {
                let _ = pfo.SetOwnerWindow(owner);
                pfo.SetOperationFlags(windows::Win32::UI::Shell::FOF_ALLOWUNDO)
                    .ok();

                let src_wide: Vec<u16> = src
                    .to_string_lossy()
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let dst_wide: Vec<u16> = dst
                    .to_string_lossy()
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();

                let src_psi: Result<windows::Win32::UI::Shell::IShellItem, _> =
                    SHCreateItemFromParsingName(
                        windows::core::PCWSTR(src_wide.as_ptr()),
                        None::<&windows::Win32::System::Com::IBindCtx>,
                    );
                let dst_psi: Result<windows::Win32::UI::Shell::IShellItem, _> =
                    SHCreateItemFromParsingName(
                        windows::core::PCWSTR(dst_wide.as_ptr()),
                        None::<&windows::Win32::System::Com::IBindCtx>,
                    );

                if let (Ok(s), Ok(d)) = (src_psi, dst_psi) {
                    let _ = pfo.MoveItem(&s, &d, None, None);
                    let _ = pfo.PerformOperations();
                }
            }
        }
    }

    unsafe fn perform_delete(path: &PathBuf, owner: HWND) {
        // Create IFileOperation instance
        let file_op: Result<IFileOperation, _> =
            unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) };

        if let Ok(file_op) = file_op {
            // Set operation flags if needed (e.g. FOF_ALLOWUNDO is default for IFileOperation usually, but explicit flags can be set via SetOperationFlags)
            // For now, default behavior (Prompt, Undoable) is good.
            // But we should ensure we set the owner window for modal dialogs
            unsafe {
                let _ = file_op.SetOwnerWindow(owner);
            }

            let path_str = path.to_string_lossy();
            let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();

            // Create IShellItem for the target path
            // Note: SHCreateItemFromParsingName requires absolute path
            // In windows 0.52, SHCreateItemFromParsingName takes (pszpath, pbc) and returns Result<T>
            let item_result: windows::core::Result<IShellItem> = unsafe {
                SHCreateItemFromParsingName(windows::core::PCWSTR(path_wide.as_ptr()), None)
            };

            if let Ok(shell_item) = item_result {
                // Queue the delete operation
                if unsafe { file_op.DeleteItems(&shell_item).is_ok() } {
                    // Perform the operation
                    unsafe {
                        let _ = file_op.PerformOperations();
                    }
                }
            }
        }
    }

    unsafe fn perform_rename(target: &PathBuf, new_name: &str, owner: HWND) {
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

    unsafe fn perform_change_attributes(target: &PathBuf, attributes: u32) {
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
}
