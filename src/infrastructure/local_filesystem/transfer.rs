use crate::domain::error::AppError;
use crate::infrastructure::local_filesystem::progress_sink::ProgressSink;
use crate::infrastructure::local_filesystem::validation;
use crate::infrastructure::local_filesystem::win32_error_codes;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FileOperation, IFileOperation, IFileOperationProgressSink, IShellItem,
    SHCreateItemFromParsingName,
};
use windows::core::PCWSTR;

pub fn copy_items(
    srcs: &[PathBuf],
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    let srcs: Vec<PathBuf> = srcs
        .iter()
        .map(|p| crate::domain::virtual_path::normalize_path_buf(p))
        .collect();
    let dest = crate::domain::virtual_path::normalize_path_buf(dest);
    let owner_hwnd = owner
        .map(|h| HWND(h as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));
    let file_op: IFileOperation = unsafe {
        CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| AppError::Io(e.into()))?
    };

    unsafe {
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }
        file_op
            .SetOperationFlags(FOF_ALLOWUNDO)
            .map_err(|e| AppError::Io(e.into()))?;

        let cancel_ptr = cancellation_token.map(|t| t as *const _);
        let cb_ptr = progress_callback.map(|cb| {
            let p: *const (dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) = cb;
            std::mem::transmute(p)
        });
        let sink: IFileOperationProgressSink = ProgressSink::new(cancel_ptr, cb_ptr).into();
        let cookie = file_op.Advise(&sink).unwrap_or(0);

        // 宛先ディレクトリのバリデーション
        if let Some(name) = dest.file_name() {
            validation::validate_file_name(&name.to_string_lossy())?;
        }

        if !dest.exists()
            && let Err(e) = std::fs::create_dir_all(&dest)
        {
            log::error!("Failed to create destination directory {:?}: {:?}", dest, e);
            return Err(AppError::Io(e));
        }

        let dst_str = dest.to_string_lossy();
        let dst_wide: Vec<u16> = dst_str.encode_utf16().chain(std::iter::once(0)).collect();
        let dst_item: IShellItem = SHCreateItemFromParsingName(PCWSTR(dst_wide.as_ptr()), None)
            .map_err(|e| AppError::Io(e.into()))?;

        for src in srcs {
            let src_str = src.to_string_lossy();
            let src_wide: Vec<u16> = src_str.encode_utf16().chain(std::iter::once(0)).collect();
            if let Ok(src_item) = SHCreateItemFromParsingName::<
                PCWSTR,
                Option<&windows::Win32::System::Com::IBindCtx>,
                IShellItem,
            >(PCWSTR(src_wide.as_ptr()), None)
            {
                let _ = file_op.CopyItem(&src_item, &dst_item, None, None);
            }
        }

        let op_result = file_op.PerformOperations();
        if cookie != 0 {
            let _ = file_op.Unadvise(cookie);
        }
        if let Err(e) = op_result {
            let code = e.code().0 as u32;
            if win32_error_codes::is_cancelled(code) {
                return Err(AppError::OperationCancelled);
            }
            return Err(AppError::Io(e.into()));
        }
    }
    Ok(())
}

pub fn move_items(
    srcs: &[PathBuf],
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    let srcs: Vec<PathBuf> = srcs
        .iter()
        .map(|p| crate::domain::virtual_path::normalize_path_buf(p))
        .collect();
    let dest = crate::domain::virtual_path::normalize_path_buf(dest);
    let owner_hwnd = owner
        .map(|h| HWND(h as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));
    let file_op: IFileOperation = unsafe {
        CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| AppError::Io(e.into()))?
    };

    unsafe {
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }
        file_op
            .SetOperationFlags(FOF_ALLOWUNDO)
            .map_err(|e| AppError::Io(e.into()))?;

        let cancel_ptr = cancellation_token.map(|t| t as *const _);
        let cb_ptr = progress_callback.map(|cb| {
            let p: *const (dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) = cb;
            std::mem::transmute(p)
        });
        let sink: IFileOperationProgressSink = ProgressSink::new(cancel_ptr, cb_ptr).into();
        let cookie = file_op.Advise(&sink).unwrap_or(0);

        // 宛先ディレクトリのバリデーション
        if let Some(name) = dest.file_name() {
            validation::validate_file_name(&name.to_string_lossy())?;
        }

        if !dest.exists()
            && let Err(e) = std::fs::create_dir_all(&dest)
        {
            log::error!("Failed to create destination directory {:?}: {:?}", dest, e);
            return Err(AppError::Io(e));
        }

        let dst_str = dest.to_string_lossy();
        let dst_wide: Vec<u16> = dst_str.encode_utf16().chain(std::iter::once(0)).collect();
        let dst_item: IShellItem = SHCreateItemFromParsingName(PCWSTR(dst_wide.as_ptr()), None)
            .map_err(|e| AppError::Io(e.into()))?;

        for src in srcs {
            let src_str = src.to_string_lossy();
            let src_wide: Vec<u16> = src_str.encode_utf16().chain(std::iter::once(0)).collect();
            if let Ok(src_item) = SHCreateItemFromParsingName::<
                PCWSTR,
                Option<&windows::Win32::System::Com::IBindCtx>,
                IShellItem,
            >(PCWSTR(src_wide.as_ptr()), None)
            {
                let _ = file_op.MoveItem(&src_item, &dst_item, None, None);
            }
        }
        let op_res = file_op.PerformOperations();
        if cookie != 0 {
            let _ = file_op.Unadvise(cookie);
        }
        if let Err(e) = op_res {
            let code = e.code().0 as u32;
            if win32_error_codes::is_cancelled(code) {
                return Err(AppError::OperationCancelled);
            }
            return Err(AppError::Io(e.into()));
        }
    }
    Ok(())
}

pub fn duplicate_item(src: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
    validation::validate_file_name(new_name)?;
    let src = crate::domain::virtual_path::normalize_path_buf(src);
    let owner_hwnd = owner
        .map(|h| HWND(h as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));
    let file_op: IFileOperation = unsafe {
        CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| AppError::Io(e.into()))?
    };

    unsafe {
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }
        file_op
            .SetOperationFlags(FOF_ALLOWUNDO)
            .map_err(|e| AppError::Io(e.into()))?;

        let src_str = src.to_string_lossy();
        let src_wide: Vec<u16> = src_str.encode_utf16().chain(std::iter::once(0)).collect();
        let src_item: IShellItem = SHCreateItemFromParsingName(PCWSTR(src_wide.as_ptr()), None)
            .map_err(|e| AppError::Io(e.into()))?;

        let new_name_wide: Vec<u16> = new_name.encode_utf16().chain(std::iter::once(0)).collect();

        if let Some(parent_path) = src.parent() {
            let parent_str = parent_path.to_string_lossy();
            let parent_wide: Vec<u16> = parent_str
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let parent_item: IShellItem =
                SHCreateItemFromParsingName(PCWSTR(parent_wide.as_ptr()), None)
                    .map_err(|e| AppError::Io(e.into()))?;

            let _ = file_op.CopyItem(
                &src_item,
                &parent_item,
                PCWSTR(new_name_wide.as_ptr()),
                None,
            );
            let op_res = file_op.PerformOperations();
            if let Err(e) = op_res {
                let code = e.code().0 as u32;
                if code == 0x80270000 || code == 0x800704C7 {
                    return Err(AppError::OperationCancelled);
                }
                return Err(AppError::Io(e.into()));
            }
        } else {
            return Err(AppError::InvalidPath("Source has no parent".to_string()));
        }
    }
    Ok(())
}
