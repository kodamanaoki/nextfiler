//! 既存ファイルを、同じフォルダーに書いた一時ファイルの中身へ原子的に置き換える。
//!
//! 書庫への書き込み（#1477）と画像の回転（#2016）が使う。どちらも「新しい中身を最後まで
//! 書き上げてから、`ReplaceFileW` で 1 回だけ差し替える」形で、途中で失敗しても元のファイルは
//! 1 バイトも変わらない。`ReplaceFileW` は置き換え先の属性・ACL・作成日時・代替データストリームを
//! 新しい中身へ引き継ぐ（`open_overwrite_existing` での上書きと違い、書き込み途中の失敗で元が
//! 壊れることもない）。
//!
//! 失敗時の後始末（バックアップ名からの戻し）はここだけが持つ。利用者へ見せる「置き換えに
//! 失敗した」の文言は呼び出し側の領分なので、[`replace_file_with`] へエラーの作り方を渡す。

use crate::domain::error::AppError;
use crate::infrastructure::local_filesystem::write_denied::admin_required_or;
use crate::infrastructure::win32_path;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// `ReplaceFileW` / `MoveFileExW` の呼び出し口。失敗は Win32 エラーコード（取れなければ 0）。
/// 失敗時の後始末を試験するために差し替えられるようにしてある。
pub(crate) trait ReplaceOps {
    fn replace(&self, target: &Path, replacement: &Path, backup: &Path) -> Result<(), u32>;
    fn move_file(&self, from: &Path, to: &Path, replace_existing: bool) -> Result<(), u32>;
}

/// 本番の実装（Win32 を呼ぶ）。
pub(crate) struct Win32ReplaceOps;

/// `HRESULT_FROM_WIN32` (0x8007xxxx) から Win32 エラーを取り出す。
fn win32_code(e: &windows::core::Error) -> u32 {
    let hr = e.code().0 as u32;
    if hr >> 16 == 0x8007 { hr & 0xFFFF } else { 0 }
}

impl ReplaceOps for Win32ReplaceOps {
    fn replace(&self, target: &Path, replacement: &Path, backup: &Path) -> Result<(), u32> {
        use windows::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW};
        use windows::core::PCWSTR;

        let target = win32_path::file_api_wide(target);
        let source = win32_path::file_api_wide(replacement);
        let backup = win32_path::file_api_wide(backup);
        // SAFETY: いずれも NUL 終端の UTF-16 で、呼び出しの間 `target` / `source` / `backup` が生きている。
        unsafe {
            ReplaceFileW(
                PCWSTR(target.as_ptr()),
                PCWSTR(source.as_ptr()),
                PCWSTR(backup.as_ptr()),
                REPLACEFILE_IGNORE_MERGE_ERRORS,
                None,
                None,
            )
        }
        .map_err(|e| win32_code(&e))
    }

    fn move_file(&self, from: &Path, to: &Path, replace_existing: bool) -> Result<(), u32> {
        use windows::Win32::Storage::FileSystem::{
            MOVE_FILE_FLAGS, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        use windows::core::PCWSTR;

        let from = win32_path::file_api_wide(from);
        let to = win32_path::file_api_wide(to);
        let flags = if replace_existing {
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH
        } else {
            MOVE_FILE_FLAGS(0)
        };
        // SAFETY: どちらも NUL 終端の UTF-16 で、呼び出しの間 `from` / `to` が生きている。
        unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), flags) }
            .map_err(|e| win32_code(&e))
    }
}

pub(crate) const ERROR_UNABLE_TO_MOVE_REPLACEMENT: u32 = 1176;
pub(crate) const ERROR_UNABLE_TO_MOVE_REPLACEMENT_2: u32 = 1177;

/// 同じフォルダーの、まだ存在しないバックアップ名（名前を決めるだけで作らない）。
fn backup_path(target: &Path) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".~nfbak{}-{nanos}", std::process::id()));
    target.with_file_name(name)
}

fn remove_backup(backup: &Path) {
    if let Err(e) = std::fs::remove_file(backup)
        && e.kind() != io::ErrorKind::NotFound
    {
        log::warn!("置き換えのバックアップを消せませんでした: {backup:?}: {e}");
    }
}

/// `target` を `replacement` の中身に置き換える。
///
/// バックアップ名を渡して `ReplaceFileW` を呼ぶ。渡さないと 1176 で元のファイルが既に消えており、
/// 直後の一時ファイルの Drop で新旧どちらも失う。成功したら `replacement` は消えている。
///
/// `failed` は「置き換えられなかった（元は無傷）」を利用者へ伝えるエラー。使用中（32）や
/// 1175/1176、戻しまで失敗した 1177 で返す。アクセス拒否（5）はローカルなら
/// `WriteAccessDenied`（`target` を名指す）へ写し、ネットワークの場所は `failed` のまま。
pub(crate) fn replace_file_with(
    target: &Path,
    replacement: tempfile::TempPath,
    ops: &dyn ReplaceOps,
    failed: &dyn Fn() -> AppError,
) -> Result<(), AppError> {
    let backup = backup_path(target);
    match ops.replace(target, &replacement, &backup) {
        Ok(()) => {
            let _ = replacement.keep();
            remove_backup(&backup);
            Ok(())
        }
        // 元のファイルはバックアップ名、新しい中身は一時名のまま残っている。
        Err(ERROR_UNABLE_TO_MOVE_REPLACEMENT_2) => {
            if ops.move_file(&replacement, target, true).is_ok() {
                let _ = replacement.keep();
                remove_backup(&backup);
                return Ok(());
            }
            if ops.move_file(&backup, target, false).is_err() {
                log::error!(
                    "ファイルを置き換えられず、元に戻せませんでした。元の中身はバックアップとして残っています: {backup:?}"
                );
            }
            Err(failed())
        }
        // バックアップ指定時は両ファイルとも元の名前のまま（元は無傷）。
        Err(ERROR_UNABLE_TO_MOVE_REPLACEMENT) => Err(failed()),
        Err(code) => {
            // 両ファイルとも変わっていない。バックアップ名ができていたら（元が在るときだけ）消す。
            if target.exists() {
                remove_backup(&backup);
            }
            match code {
                // ERROR_ACCESS_DENIED。読み取り専用属性のファイルで返る（使用中は 32。#2710 で実測）。
                // ローカルなら書き込みの拒否として写し、ネットワークの場所は従来の文言のまま。
                5 => match admin_required_or(AppError::Io(io::Error::from_raw_os_error(5)), target)
                {
                    denied @ AppError::WriteAccessDenied(_) => Err(denied),
                    _ => Err(failed()),
                },
                // ERROR_SHARING_VIOLATION / ERROR_UNABLE_TO_REMOVE_REPLACED
                32 | 1175 => Err(failed()),
                0 => Err(AppError::Io(io::Error::other("ReplaceFileW failed"))),
                code => Err(AppError::Io(io::Error::from_raw_os_error(code as i32))),
            }
        }
    }
}
