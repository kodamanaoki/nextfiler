use std::path::PathBuf;
use std::thread;
use crossbeam_channel::{unbounded, Sender, Receiver};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, CoCreateInstance, CLSCTX_ALL, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{FileOperation, IFileOperation, SHCreateItemFromParsingName, IShellItem};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::w;

pub enum FileOperationRequest {
    Delete(PathBuf),
    CreateDir(PathBuf), // Placeholder for now
}

pub struct FileService {
    sender: Sender<FileOperationRequest>,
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
        let _ = self.sender.send(FileOperationRequest::CreateDir(parent_path));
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
                },
                FileOperationRequest::CreateDir(parent_path) => {
                    unsafe {
                        Self::perform_create_dir(&parent_path, HWND(hwnd_val));
                    }
                    1 // Create
                }
            };
            
            // Notify main window of completion
            unsafe {
                PostMessageW(HWND(hwnd_val), WM_APP_FILE_OP_COMPLETE, windows::Win32::Foundation::WPARAM(op_type), windows::Win32::Foundation::LPARAM(0));
            }
        }

        unsafe {
            CoUninitialize();
        }
    }

    unsafe fn perform_create_dir(parent_path: &PathBuf, owner: HWND) {
        let file_op: Result<IFileOperation, _> = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) };
        
        if let Ok(file_op) = file_op {
            unsafe { let _ = file_op.SetOwnerWindow(owner); }

            let path_str = parent_path.to_string_lossy();
            let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
            
            let item_result: windows::core::Result<IShellItem> = unsafe { SHCreateItemFromParsingName(
                windows::core::PCWSTR(path_wide.as_ptr()),
                None,
            ) };

            if let Ok(parent_item) = item_result {
                // FILE_ATTRIBUTE_DIRECTORY = 16
                let attr = 16u32; 
                let name = w!("New Folder");
                
                // NewItem(psiDestinationFolder, dwFileAttributes, pszName, pszTemplateName, ppsiItem)
                if unsafe { file_op.NewItem(&parent_item, attr, name, None, None).is_ok() } {
                     unsafe { let _ = file_op.PerformOperations(); }
                }
            }
        }
    }

    unsafe fn perform_delete(path: &PathBuf, owner: HWND) {
        // Create IFileOperation instance
        let file_op: Result<IFileOperation, _> = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) };
        
        if let Ok(file_op) = file_op {
            // Set operation flags if needed (e.g. FOF_ALLOWUNDO is default for IFileOperation usually, but explicit flags can be set via SetOperationFlags)
            // For now, default behavior (Prompt, Undoable) is good.
            // But we should ensure we set the owner window for modal dialogs
            unsafe { let _ = file_op.SetOwnerWindow(owner); }

            let path_str = path.to_string_lossy();
            let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
            
            // Create IShellItem for the target path
            // Note: SHCreateItemFromParsingName requires absolute path
            // In windows 0.52, SHCreateItemFromParsingName takes (pszpath, pbc) and returns Result<T>
            let item_result: windows::core::Result<IShellItem> = unsafe { SHCreateItemFromParsingName(
                windows::core::PCWSTR(path_wide.as_ptr()),
                None,
            ) };

            if let Ok(shell_item) = item_result {
                // Queue the delete operation
                if unsafe { file_op.DeleteItems(&shell_item).is_ok() } {
                    // Perform the operation
                    unsafe { let _ = file_op.PerformOperations(); }
                }
            }
        }
    }
}
