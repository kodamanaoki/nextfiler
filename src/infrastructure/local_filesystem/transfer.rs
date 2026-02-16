use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FileOperation, IFileOperation, IShellItem, SHCreateItemFromParsingName,
};
use windows::core::PCWSTR;

pub fn copy_items(
    srcs: &[PathBuf],
    dest: &Path,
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

        if !dest.exists()
            && let Err(e) = std::fs::create_dir_all(dest)
        {
            log::error!("Failed to create destination directory {:?}: {:?}", dest, e);
            return Err(Box::new(e));
        }

        let dst_str = dest.to_string_lossy();
        let dst_wide: Vec<u16> = dst_str.encode_utf16().chain(std::iter::once(0)).collect();
        let dst_item: IShellItem = SHCreateItemFromParsingName(PCWSTR(dst_wide.as_ptr()), None)?;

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
        if let Err(e) = op_result {
            let code = e.code().0 as u32;
            if code == 0x80270000 || code == 0x800704C7 {
                return Ok(());
            }
            return Err(format!("File operation failed with HRESULT: {:?}", e.code()).into());
        }
    }
    Ok(())
}

pub fn move_items(
    srcs: &[PathBuf],
    dest: &Path,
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

        if !dest.exists()
            && let Err(e) = std::fs::create_dir_all(dest)
        {
            log::error!("Failed to create destination directory {:?}: {:?}", dest, e);
            return Err(Box::new(e));
        }

        let dst_str = dest.to_string_lossy();
        let dst_wide: Vec<u16> = dst_str.encode_utf16().chain(std::iter::once(0)).collect();
        let dst_item: IShellItem = SHCreateItemFromParsingName(PCWSTR(dst_wide.as_ptr()), None)?;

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

pub fn duplicate_item(
    src: &Path,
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
        file_op.SetOperationFlags(FOF_ALLOWUNDO)?;

        let src_str = src.to_string_lossy();
        let src_wide: Vec<u16> = src_str.encode_utf16().chain(std::iter::once(0)).collect();
        let src_item: IShellItem = SHCreateItemFromParsingName(PCWSTR(src_wide.as_ptr()), None)?;

        let new_name_wide: Vec<u16> = new_name.encode_utf16().chain(std::iter::once(0)).collect();

        if let Some(parent_path) = src.parent() {
            let parent_str = parent_path.to_string_lossy();
            let parent_wide: Vec<u16> = parent_str
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let parent_item: IShellItem =
                SHCreateItemFromParsingName(PCWSTR(parent_wide.as_ptr()), None)?;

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
                    return Ok(());
                }
                return Err(e.into());
            }
        } else {
            return Err("Source has no parent".into());
        }
    }
    Ok(())
}
