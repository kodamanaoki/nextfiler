use crate::domain::error::AppError;
use crate::infrastructure::filetime_utils::system_time_to_filetime;
use crate::infrastructure::local_filesystem::progress_sink::ProgressSink;
use crate::infrastructure::local_filesystem::validation;
use crate::infrastructure::local_filesystem::win32_error_codes;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_RENAMEONCOLLISION, FOF_SILENT,
    FileOperation, IFileOperation, IFileOperationProgressSink, IShellItem,
    SHCreateItemFromParsingName,
};
use windows::core::PCWSTR;

pub fn set_attributes(path: &Path, attributes: u32) -> Result<(), AppError> {
    let path_str = path.to_string_lossy().to_string();
    let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        SetFileAttributesW(
            PCWSTR(path_wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(attributes),
        )
        .map_err(|e| AppError::Io(e.into()))?;
        Ok(())
    }
}

pub fn create_dir(path: &Path, owner: Option<isize>) -> Result<(), AppError> {
    let owner_hwnd = owner
        .map(|h| HWND(h as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));

    let path_str = path.to_string_lossy();
    validation::validate_dir_path(&path_str)?;

    let path = crate::domain::virtual_path::normalize_path_buf(path);

    let parent = path
        .parent()
        .ok_or_else(|| AppError::InvalidPath("Invalid path: no parent".to_string()))?;
    let folder_name = path
        .file_name()
        .ok_or_else(|| AppError::InvalidPath("Invalid path: no file name".to_string()))?
        .to_string_lossy();

    // 中間ディレクトリを std::fs::create_dir_all で作成する
    if !parent.exists() {
        std::fs::create_dir_all(parent).map_err(AppError::Io)?;
    }

    let folder_name_wide: Vec<u16> = folder_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let file_op: IFileOperation = unsafe {
        CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| AppError::Io(e.into()))?
    };

    unsafe {
        file_op
            .SetOperationFlags(FOF_ALLOWUNDO | FOF_NOCONFIRMATION)
            .map_err(|e| AppError::Io(e.into()))?;
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }

        let parent_wide: Vec<u16> = parent
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let psi_parent: IShellItem = SHCreateItemFromParsingName(
            PCWSTR(parent_wide.as_ptr()),
            None::<&windows::Win32::System::Com::IBindCtx>,
        )
        .map_err(|e| AppError::Io(e.into()))?;

        file_op
            .NewItem(
                &psi_parent,
                FILE_ATTRIBUTE_DIRECTORY.0,
                PCWSTR(folder_name_wide.as_ptr()),
                None,
                None,
            )
            .map_err(|e| AppError::Io(e.into()))?;

        let op_res = file_op.PerformOperations();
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

pub fn create_file(parent_path: &Path, base_name: &str) -> Result<PathBuf, AppError> {
    validation::validate_file_name(base_name)?;
    let target_path = parent_path.join(base_name);
    std::fs::File::create(&target_path).map_err(AppError::Io)?;
    Ok(target_path)
}

pub fn rename(target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
    validation::validate_file_name(new_name)?;
    let target = crate::domain::virtual_path::normalize_path_buf(target);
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
            .SetOperationFlags(FOF_ALLOWUNDO | FOF_RENAMEONCOLLISION)
            .map_err(|e| AppError::Io(e.into()))?;

        let path_str = target.to_string_lossy();
        let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
        let new_name_wide: Vec<u16> = new_name.encode_utf16().chain(std::iter::once(0)).collect();

        let shell_item: IShellItem = SHCreateItemFromParsingName(PCWSTR(path_wide.as_ptr()), None)
            .map_err(|e| AppError::Io(e.into()))?;

        file_op
            .RenameItem(&shell_item, PCWSTR(new_name_wide.as_ptr()), None)
            .map_err(|e| AppError::Io(e.into()))?;
        let op_res = file_op.PerformOperations();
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

pub fn delete_items(
    paths: &[PathBuf],
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    let paths: Vec<PathBuf> = paths
        .iter()
        .map(|p| crate::domain::virtual_path::normalize_path_buf(p))
        .collect();
    let owner_hwnd = owner
        .map(|h| HWND(h as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));
    let file_op: IFileOperation = unsafe {
        CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| AppError::Io(e.into()))?
    };

    let cookie = unsafe {
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }
        file_op
            .SetOperationFlags(FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT)
            .map_err(|e| AppError::Io(e.into()))?;

        let cancel_ptr = cancellation_token.map(|t| t as *const _);
        let cb_ptr = progress_callback.map(|cb| {
            let p: *const (dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) = cb;
            std::mem::transmute(p)
        });
        let sink: IFileOperationProgressSink = ProgressSink::new(cancel_ptr, cb_ptr).into();
        file_op.Advise(&sink).unwrap_or(0)
    };

    for path in paths {
        let path_str = path.to_string_lossy();
        let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            if let Ok(shell_item) = SHCreateItemFromParsingName::<
                PCWSTR,
                Option<&windows::Win32::System::Com::IBindCtx>,
                IShellItem,
            >(PCWSTR(path_wide.as_ptr()), None)
            {
                let _ = file_op.DeleteItem(&shell_item, None);
            }
        }
    }
    unsafe {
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

pub fn update_timestamps(
    path: &Path,
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
    accessed: Option<SystemTime>,
    _owner: Option<isize>,
) -> Result<(), AppError> {
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FILE_WRITE_ATTRIBUTES, OPEN_EXISTING, SetFileTime,
    };

    let path = crate::domain::virtual_path::normalize_path_buf(path);
    let path_str = path.to_string_lossy();
    let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();

    let created_ft = created.and_then(|t| system_time_to_filetime(t).ok());
    let modified_ft = modified.and_then(|t| system_time_to_filetime(t).ok());
    let accessed_ft = accessed.and_then(|t| system_time_to_filetime(t).ok());

    unsafe {
        let handle = CreateFileW(
            PCWSTR(path_wide.as_ptr()),
            FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .map_err(|e| AppError::Io(e.into()))?;

        if handle == INVALID_HANDLE_VALUE {
            return Err(AppError::PathNotFound(path_str.to_string()));
        }

        let result = SetFileTime(
            handle,
            created_ft.as_ref().map(|f| f as *const _),
            accessed_ft.as_ref().map(|f| f as *const _),
            modified_ft.as_ref().map(|f| f as *const _),
        );
        let _ = windows::Win32::Foundation::CloseHandle(handle);

        result.map_err(|e| AppError::Io(e.into()))?;
    }

    Ok(())
}
