use crate::domain::error::AppError;
use crate::domain::file_system::TransferDest;
use crate::infrastructure::local_filesystem::progress_sink::{ProgressSink, TransferCapture};
use crate::infrastructure::local_filesystem::validation;
use crate::infrastructure::local_filesystem::win32_error_codes;
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FileOperation, IFileOperation, IFileOperationProgressSink, IShellItem,
    SHCreateItemFromParsingName,
};
use windows::core::PCWSTR;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransferMode {
    Copy,
    Move,
}

pub fn copy_items(
    srcs: &[PathBuf],
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    transfer_items(
        srcs,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        TransferMode::Copy,
        false,
    )
    .map(|_| ())
}

pub fn move_items(
    srcs: &[PathBuf],
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    transfer_items(
        srcs,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        TransferMode::Move,
        false,
    )
    .map(|_| ())
}

/// Undo 基盤（#560）向け: copy しつつトップレベル項目の実宛先と上書き有無を返す。
pub fn copy_items_tracked(
    srcs: &[PathBuf],
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Vec<TransferDest>, AppError> {
    transfer_items(
        srcs,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        TransferMode::Copy,
        true,
    )
}

/// Undo 基盤（#560）向け: move しつつトップレベル項目の実宛先と上書き有無を返す。
pub fn move_items_tracked(
    srcs: &[PathBuf],
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Vec<TransferDest>, AppError> {
    transfer_items(
        srcs,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        TransferMode::Move,
        true,
    )
}

/// copy/move の共通実装。`capture` が true のとき、ProgressSink でトップレベル項目の
/// 実宛先を捕捉し、事前存在スナップショットと突き合わせて `Vec<TransferDest>` を返す。
fn transfer_items(
    srcs: &[PathBuf],
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    mode: TransferMode,
    capture: bool,
) -> Result<Vec<TransferDest>, AppError> {
    let srcs: Vec<PathBuf> = srcs
        .iter()
        .map(|p| crate::domain::virtual_path::normalize_path_buf(p))
        .collect();
    let dest = crate::domain::virtual_path::normalize_path_buf(dest);

    // capture 時のみ: トップレベル項目の想定宛先と事前存在を実行前にスナップショットする。
    // 上書き判定（実宛先 == 想定宛先 かつ 事前存在）に使う。
    let intended: Vec<(PathBuf, PathBuf, bool)> = if capture {
        srcs.iter()
            .map(|src| {
                let intended_dest = match src.file_name() {
                    Some(name) => dest.join(name),
                    None => dest.clone(),
                };
                let pre_existed = intended_dest.exists();
                (src.clone(), intended_dest, pre_existed)
            })
            .collect()
    } else {
        Vec::new()
    };

    let captured: Rc<RefCell<Vec<(PathBuf, PathBuf)>>> = Rc::new(RefCell::new(Vec::new()));
    let transfer_capture = if capture {
        let top_level: HashSet<String> = srcs
            .iter()
            .map(|p| p.to_string_lossy().to_lowercase())
            .collect();
        Some(TransferCapture {
            top_level,
            captured: captured.clone(),
        })
    } else {
        None
    };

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
        let sink: IFileOperationProgressSink =
            ProgressSink::with_capture(cancel_ptr, cb_ptr, transfer_capture).into();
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

        for src in &srcs {
            let src_str = src.to_string_lossy();
            let src_wide: Vec<u16> = src_str.encode_utf16().chain(std::iter::once(0)).collect();
            if let Ok(src_item) = SHCreateItemFromParsingName::<
                PCWSTR,
                Option<&windows::Win32::System::Com::IBindCtx>,
                IShellItem,
            >(PCWSTR(src_wide.as_ptr()), None)
            {
                match mode {
                    TransferMode::Copy => {
                        let _ = file_op.CopyItem(&src_item, &dst_item, None, None);
                    }
                    TransferMode::Move => {
                        let _ = file_op.MoveItem(&src_item, &dst_item, None, None);
                    }
                }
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

    if !capture {
        return Ok(Vec::new());
    }

    // 捕捉した実宛先と事前存在スナップショットを突き合わせて TransferDest を組み立てる。
    let captured = captured.borrow();
    Ok(build_outcomes(intended, &captured))
}

/// `intended`（src・想定宛先・事前存在）と `captured`（src・実宛先）から `TransferDest` を組む。
///
/// 上書き判定 = 事前存在あり かつ 実宛先が想定宛先と一致（競合で自動リネームされた場合は
/// 別パスになるため上書きではない）。捕捉漏れは安全側で上書き扱いにして可逆判定から外す。
/// Win32 を介さない純粋ロジック（パス照合は Windows に倣い大文字小文字を無視）。
fn build_outcomes(
    intended: Vec<(PathBuf, PathBuf, bool)>,
    captured: &[(PathBuf, PathBuf)],
) -> Vec<TransferDest> {
    let eq_ignore_case = |a: &Path, b: &Path| {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    };
    intended
        .into_iter()
        .map(|(src, intended_dest, pre_existed)| {
            match captured.iter().find(|(csrc, _)| eq_ignore_case(csrc, &src)) {
                Some((_, actual_dest)) => {
                    let overwrote = pre_existed && eq_ignore_case(actual_dest, &intended_dest);
                    TransferDest {
                        src,
                        dest: actual_dest.clone(),
                        overwrote,
                    }
                }
                None => TransferDest {
                    src,
                    dest: intended_dest,
                    overwrote: true,
                },
            }
        })
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_outcomes_no_conflict_is_not_overwrite() {
        // 事前存在なし＆実宛先が想定どおり → overwrote=false。
        let intended = vec![(
            PathBuf::from("C:\\s\\a.txt"),
            PathBuf::from("C:\\d\\a.txt"),
            false,
        )];
        let captured = vec![(PathBuf::from("C:\\s\\a.txt"), PathBuf::from("C:\\d\\a.txt"))];
        let out = build_outcomes(intended, &captured);
        assert_eq!(out.len(), 1);
        assert!(!out[0].overwrote);
        assert_eq!(out[0].dest, PathBuf::from("C:\\d\\a.txt"));
    }

    #[test]
    fn build_outcomes_existing_dest_is_overwrite() {
        // 事前存在あり＆実宛先＝想定宛先 → overwrote=true（OS が置換した）。
        let intended = vec![(
            PathBuf::from("C:\\s\\a.txt"),
            PathBuf::from("C:\\d\\a.txt"),
            true,
        )];
        let captured = vec![(
            PathBuf::from("c:\\s\\a.txt"), // 大文字小文字差を無視して照合
            PathBuf::from("C:\\d\\a.txt"),
        )];
        let out = build_outcomes(intended, &captured);
        assert!(out[0].overwrote);
    }

    #[test]
    fn build_outcomes_auto_renamed_is_not_overwrite() {
        // 事前存在ありでも、OS が自動リネーム（別パス）したなら既存は失われていない → overwrote=false。
        let intended = vec![(
            PathBuf::from("C:\\s\\a.txt"),
            PathBuf::from("C:\\d\\a.txt"),
            true,
        )];
        let captured = vec![(
            PathBuf::from("C:\\s\\a.txt"),
            PathBuf::from("C:\\d\\a (2).txt"),
        )];
        let out = build_outcomes(intended, &captured);
        assert!(!out[0].overwrote);
        assert_eq!(out[0].dest, PathBuf::from("C:\\d\\a (2).txt"));
    }

    #[test]
    fn build_outcomes_missing_capture_is_unclean() {
        // 捕捉漏れ（成功したが Post コールバック未到達）は安全側で overwrote=true。
        let intended = vec![(
            PathBuf::from("C:\\s\\a.txt"),
            PathBuf::from("C:\\d\\a.txt"),
            false,
        )];
        let out = build_outcomes(intended, &[]);
        assert!(out[0].overwrote);
    }
}
