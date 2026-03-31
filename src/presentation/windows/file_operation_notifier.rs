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
                log::debug!(
                    "[NOTIFIER] throttled: total={}, processed={}",
                    info.total_items,
                    info.processed_items
                );
                return;
            }
            *last_time = Some(now);
        }
        log::debug!(
            "[NOTIFIER] posting: total={}, processed={}",
            info.total_items,
            info.processed_items
        );

        let info_box = Box::new(info);
        let ptr = Box::into_raw(info_box);
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        unsafe {
            if hwnd_val != 0 {
                let _ = PostMessageW(
                    Some(HWND(hwnd_val as *mut _)),
                    WM_APP_FILE_OP_PROGRESS,
                    WPARAM(0),
                    LPARAM(ptr as isize),
                );
            }
        }
    }

    fn notify_complete(&self, op_type: usize, result: Result<(), AppError>) {
        let lparam_val = match result {
            Ok(()) => 0isize,
            Err(e) => {
                if matches!(e, AppError::OperationCancelled) {
                    0isize
                } else {
                    let error_box = Box::new(e);
                    Box::into_raw(error_box) as isize
                }
            }
        };

        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
        unsafe {
            if hwnd_val != 0 {
                let _ = PostMessageW(
                    Some(HWND(hwnd_val as *mut _)),
                    WM_APP_FILE_OP_COMPLETE,
                    WPARAM(op_type),
                    LPARAM(lparam_val),
                );
            }
        }
    }
}
