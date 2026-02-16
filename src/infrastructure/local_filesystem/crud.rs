use crate::infrastructure::filetime_utils::system_time_to_filetime;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_RENAMEONCOLLISION, FileOperation, IFileOperation,
    IShellItem, SHCreateItemFromParsingName,
};
use windows::core::PCWSTR;

pub fn set_attributes(path: &Path, attributes: u32) -> Result<(), Box<dyn std::error::Error>> {
    let path_str = path.to_string_lossy().to_string();
    let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        if SetFileAttributesW(
            PCWSTR(path_wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(attributes),
        )
        .is_ok()
        {
            Ok(())
        } else {
            Err("Failed to set file attributes".into())
        }
    }
}

pub fn create_dir(path: &Path, owner: Option<isize>) -> Result<(), Box<dyn std::error::Error>> {
    let owner_hwnd = owner
        .map(|h| HWND(h as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));

    // IFileOperation を使用して「指定された名前」で作成する場合、
    // 親ディレクトリの IShellItem と、作成したい名前を指定する必要がある。
    let parent = path.parent().ok_or("Invalid path: no parent")?;
    let folder_name = path
        .file_name()
        .ok_or("Invalid path: no file name")?
        .to_string_lossy();
    let folder_name_wide: Vec<u16> = folder_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let file_op: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL)? };

    unsafe {
        file_op.SetOperationFlags(FOF_ALLOWUNDO | FOF_NOCONFIRMATION)?;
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
        )?;

        file_op.NewItem(
            &psi_parent,
            FILE_ATTRIBUTE_DIRECTORY.0,
            PCWSTR(folder_name_wide.as_ptr()),
            None,
            None,
        )?;
        let op_res = file_op.PerformOperations();
        if let Err(e) = op_res {
            let code = e.code().0 as u32;
            if code == 0x80270000 || code == 0x800704C7 {
                return Ok(());
            }
            return Err(e.into());
        }
    }
    Ok(())
}

pub fn create_file(
    parent_path: &Path,
    base_name: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let target_path = parent_path.join(base_name);
    match std::fs::File::create(&target_path) {
        Ok(_) => Ok(target_path),
        Err(e) => Err(Box::new(e)),
    }
}

pub fn rename(
    target: &Path,
    new_name: &str,
    owner: Option<isize>,
) -> Result<(), Box<dyn std::error::Error>> {
    let owner_hwnd = owner
        .map(|h| HWND(h as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));
    let file_op: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL)? };

    unsafe {
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }
        file_op.SetOperationFlags(FOF_ALLOWUNDO | FOF_RENAMEONCOLLISION)?;

        let path_str = target.to_string_lossy();
        let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
        let new_name_wide: Vec<u16> = new_name.encode_utf16().chain(std::iter::once(0)).collect();

        let shell_item: IShellItem = SHCreateItemFromParsingName(PCWSTR(path_wide.as_ptr()), None)?;

        file_op.RenameItem(&shell_item, PCWSTR(new_name_wide.as_ptr()), None)?;
        let op_res = file_op.PerformOperations();
        if let Err(e) = op_res {
            let code = e.code().0 as u32;
            if code == 0x80270000 || code == 0x800704C7 {
                return Ok(());
            }
            return Err(e.into());
        }
    }
    Ok(())
}

pub fn delete_items(
    paths: &[PathBuf],
    owner: Option<isize>,
    _progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    _cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), Box<dyn std::error::Error>> {
    let owner_hwnd = owner
        .map(|h| HWND(h as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));
    let file_op: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL)? };

    unsafe {
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }
        file_op.SetOperationFlags(FOF_ALLOWUNDO)?;
    }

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
        if let Err(e) = op_res {
            let code = e.code().0 as u32;
            if code == 0x80270000 || code == 0x800704C7 {
                return Ok(());
            }
            return Err(e.into());
        }
    }
    Ok(())
}

pub fn update_last_modified(
    path: &Path,
    time: SystemTime,
) -> Result<(), Box<dyn std::error::Error>> {
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FILE_WRITE_ATTRIBUTES, OPEN_EXISTING, SetFileTime,
    };

    let ft = system_time_to_filetime(time)?;
    let path_str = path.to_string_lossy();
    let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        let handle = CreateFileW(
            PCWSTR(path_wide.as_ptr()),
            FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )?;

        if handle == INVALID_HANDLE_VALUE {
            return Err(format!("Failed to open file: {}", path_str).into());
        }

        let result = SetFileTime(handle, None, None, Some(&ft));
        let _ = windows::Win32::Foundation::CloseHandle(handle);

        if result.is_err() {
            return Err(format!("Failed to set file time: {}", path_str).into());
        }
    }

    Ok(())
}
