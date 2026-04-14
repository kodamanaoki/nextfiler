use crate::application::file_service::FileOperationNotifier;
use crate::domain::error::AppError;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub const WM_APP_FILE_OP_COMPLETE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP
    + crate::presentation::constants::msg::WM_APP_OFFSET_FILE_OP_COMPLETE;
pub const WM_APP_FILE_OP_PROGRESS: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP
    + crate::presentation::constants::msg::WM_APP_OFFSET_FILE_OP_PROGRESS;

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
        let is_complete = info.total_items > 0 && info.processed_items >= info.total_items;

        if !is_complete && let Ok(mut last_time) = self.last_update_time.lock() {
            let now = std::time::Instant::now();
            if let Some(time) = *last_time
                && now.duration_since(time) < std::time::Duration::from_millis(100)
            {
                return;
            }
            *last_time = Some(now);
        }

        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            return;
        }

        // Box::into_raw で所有権を LPARAM に転送する。
        // 受信側（handle_file_op_progress）が Box::from_raw で回収する責任を持つ。
        // PostMessageW が失敗した場合はここで所有権を回収して解放する。
        let ptr = Box::into_raw(Box::new(info));
        // SAFETY: hwnd_val は非ゼロであることが保証されており、ptr は直前の
        // Box::into_raw で生成した有効な非ヌルポインタである。
        unsafe {
            if PostMessageW(
                Some(HWND(hwnd_val as *mut _)),
                WM_APP_FILE_OP_PROGRESS,
                WPARAM(0),
                LPARAM(ptr as isize),
            )
            .is_err()
            {
                // SAFETY: ptr は直前の Box::into_raw から取得したもので、PostMessageW が
                // 失敗したためメッセージキューへの転送は行われていない。
                // ここで所有権を回収してリークを防ぐ。
                drop(Box::from_raw(ptr));
            }
        }
    }

    fn notify_complete(&self, op_type: usize, result: Result<(), AppError>) {
        // エラーポインタは HWND が有効で PostMessageW が成功した場合のみ転送する。
        // 送信不可時は Box を解放してリークを防ぐ。
        let error_ptr: Option<*mut AppError> = match result {
            Ok(()) => None,
            Err(e) => {
                if matches!(e, AppError::OperationCancelled) {
                    None
                } else {
                    Some(Box::into_raw(Box::new(e)))
                }
            }
        };

        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        if hwnd_val == 0 {
            // SAFETY: error_ptr は直前の Box::into_raw から取得したもので、
            // まだ転送されていないためここで回収する。
            if let Some(ptr) = error_ptr {
                unsafe { drop(Box::from_raw(ptr)) };
            }
            return;
        }

        let lparam_val = error_ptr.map_or(0isize, |p| p as isize);
        // SAFETY: hwnd_val は非ゼロであることが保証されており、error_ptr（非 None の場合）は
        // Box::into_raw で生成した有効な非ヌルポインタである。
        unsafe {
            if PostMessageW(
                Some(HWND(hwnd_val as *mut _)),
                WM_APP_FILE_OP_COMPLETE,
                WPARAM(op_type),
                LPARAM(lparam_val),
            )
            .is_err()
            {
                // SAFETY: error_ptr は直前の Box::into_raw から取得したもので、PostMessageW が
                // 失敗したためメッセージキューへの転送は行われていない。
                // ここで所有権を回収してリークを防ぐ。
                if let Some(ptr) = error_ptr {
                    drop(Box::from_raw(ptr));
                }
            }
        }
    }
}
