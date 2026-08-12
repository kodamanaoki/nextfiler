use crate::domain::archive_provider::is_archive_extension;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileType, ListingSink};
use crate::infrastructure::filetime_utils::filetime_to_system_time;
use crate::infrastructure::local_filesystem::validation;
use crate::infrastructure::process_launch::to_wide;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FindClose, FindFirstFileW, FindNextFileW, GetLogicalDrives,
    GetLongPathNameW, WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

/// Win32 の GetLongPathNameW を使ってファイルシステム上の実際のパス表記に正規化する。
/// GetLongPathNameW はフォルダー名のケーシングを実際のファイルシステム情報で正規化するが、
/// ドライブレターのケーシングは変更しない仕様のため、別途大文字化する。
/// パスが存在しない場合など失敗時は入力をそのまま返す。
pub fn get_long_path_name(path: &Path) -> PathBuf {
    let path_wide = to_wide(path.as_os_str());
    let mut result = unsafe {
        // None を渡すと必要なバッファサイズ（null 終端含む）を返す
        let needed = GetLongPathNameW(PCWSTR(path_wide.as_ptr()), None);
        if needed == 0 {
            return path.to_path_buf();
        }
        let mut buf = vec![0u16; needed as usize];
        let written = GetLongPathNameW(PCWSTR(path_wide.as_ptr()), Some(&mut buf));
        if written == 0 || written >= needed {
            return path.to_path_buf();
        }
        buf.truncate(written as usize);
        buf
    };
    // GetLongPathNameW はドライブレターのケーシングを変更しないため、
    // "X:\" 形式のパス先頭を大文字に正規化する。
    uppercase_drive_letter(&mut result);
    PathBuf::from(OsString::from_wide(&result))
}

/// `X:\…` 形式のドライブレターを大文字へ揃える（UTF-16 のまま先頭 1 要素だけ触る）。
///
/// `String` を経由しないのは、未対サロゲートを含む名前がここで U+FFFD へ落ちないようにする
/// ため（#1563）。ドライブレターと `:` はどちらも ASCII なので、UTF-16 の先頭 2 要素を
/// 見れば判定できる（サロゲートペアの片割れと衝突しない）。
fn uppercase_drive_letter(path: &mut [u16]) {
    if path.len() >= 2
        && path[1] == u16::from(b':')
        && let Ok(letter) = u8::try_from(path[0])
        && letter.is_ascii_alphabetic()
    {
        path[0] = u16::from(letter.to_ascii_uppercase());
    }
}

/// パス区切り `\` の UTF-16 コードユニット。
const BACKSLASH: u16 = b'\\' as u16;

/// 1 回の `sink.push_batch` で渡すエントリ数。巨大ディレクトリでも全件スキャンの完了を
/// 待たずに逐次表示でき、かつバッチ境界でキャンセルを確認できる粒度。
const LISTING_BATCH_SIZE: usize = 256;

pub fn list_directory(
    path: &Path,
    sink: &mut dyn ListingSink,
    cancel: Option<&AtomicBool>,
) -> Result<(), AppError> {
    // ドライブ相対パス（`X:`）で呼ばれると、列挙パターンは `X:\*`（ルート絶対）なのに
    // 項目パスは `X:name`（ドライブ相対）になり、一覧の中で解釈が食い違う。プレフィックス
    // （ドライブレター / UNC）を持つパスだけ正規化して解釈を単一化する（#958）。
    //
    // プレフィックスの無い相対パス（`.` / `..` / `..\foo`）はプロセスのカレント
    // ディレクトリ基準という意味を持ち、`normalize_path_buf` の `.` / `..` 解決は
    // その基準を失わせる（`..\foo` → `foo`）。触らずにそのまま通す。
    let path = match path.components().next() {
        Some(std::path::Component::Prefix(_)) => {
            crate::domain::virtual_path::normalize_path_buf(path)
        }
        _ => path.to_path_buf(),
    };

    // パスの各コンポーネントを検証
    for component in path.components() {
        if let std::path::Component::Normal(name) = component {
            validation::validate_file_name(&name.to_string_lossy())?;
        }
    }

    let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));

    let mut batch: Vec<FileItem> = Vec::with_capacity(LISTING_BATCH_SIZE);

    if let Some(parent) = path.parent() {
        batch.push(FileItem::new(
            "..".to_string(),
            parent.to_path_buf(),
            FileType::ParentDir,
            0,
            None,
            FILE_ATTRIBUTE_DIRECTORY.0,
        ));
    }

    // 列挙パターン（`<dir>\*`）も UTF-16 のまま組む。`String` を挟むと、フォルダー名側に
    // 未対サロゲートがあるときに存在しないディレクトリを列挙しにいく（#1563）。
    let mut pattern_wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if pattern_wide.last() != Some(&BACKSLASH) {
        pattern_wide.push(BACKSLASH);
    }
    pattern_wide.push(u16::from(b'*'));
    pattern_wide.push(0);
    let mut find_data = WIN32_FIND_DATAW::default();

    unsafe {
        let handle = match FindFirstFileW(PCWSTR(pattern_wide.as_ptr()), &mut find_data) {
            Ok(h) => h,
            Err(e) => {
                let err_code = e.code().0 as u32;
                // 2: ERROR_FILE_NOT_FOUND, 3: ERROR_PATH_NOT_FOUND
                if err_code == 2 || err_code == 3 {
                    if !path.exists() {
                        return Err(AppError::PathNotFound(path.display().to_string()));
                    }
                    // 空ディレクトリ: 蓄積済みの ".." だけを渡して完了する
                    sink.push_batch(batch);
                    return Ok(());
                }
                // その他のエラー（アクセス拒否など）はエラーとして返す
                return Err(AppError::Io(e.into()));
            }
        };

        if handle == INVALID_HANDLE_VALUE {
            let e = windows::core::Error::from_thread();
            let err_code = e.code().0 as u32;
            if err_code == 2 || err_code == 3 {
                if !path.exists() {
                    return Err(AppError::PathNotFound(path.display().to_string()));
                }
                sink.push_batch(batch);
                return Ok(());
            }
            return Err(AppError::Io(e.into()));
        }

        loop {
            let len = find_data
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(find_data.cFileName.len());
            let name_wide = &find_data.cFileName[0..len];
            // 表示名は `String`（妥当な UTF-16 でない名前は U+FFFD になる）だが、パスは
            // **表示名からではなく元の UTF-16 から**組む。`String` 経由のパスは実在しない
            // ものになり、その項目に対する操作が全滅する（#1563）。
            let name = String::from_utf16_lossy(name_wide);

            if name != "." && name != ".." {
                let is_directory = (find_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                let is_reparse_point = (find_data.dwFileAttributes
                    & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0)
                    != 0;

                let file_type = if is_directory {
                    FileType::Directory
                } else if is_archive_extension(&name) {
                    FileType::Archive
                } else if is_reparse_point {
                    FileType::Symlink
                } else {
                    FileType::File
                };

                let size =
                    ((find_data.nFileSizeHigh as u64) << 32) | (find_data.nFileSizeLow as u64);
                let last_modified = filetime_to_system_time(find_data.ftLastWriteTime);
                let full_path = path.join(OsString::from_wide(name_wide));

                batch.push(FileItem::new(
                    name,
                    full_path,
                    file_type,
                    size,
                    last_modified,
                    find_data.dwFileAttributes,
                ));

                // バッチが満ちたら逐次配信する。境界でキャンセルを確認し、
                // セットされていれば FindClose 後に中断する。
                if batch.len() >= LISTING_BATCH_SIZE {
                    if is_cancelled() {
                        let _ = FindClose(handle);
                        return Err(AppError::OperationCancelled);
                    }
                    sink.push_batch(std::mem::take(&mut batch));
                    batch.reserve(LISTING_BATCH_SIZE);
                }
            }

            if FindNextFileW(handle, &mut find_data).is_err() {
                break;
            }
        }
        let _ = FindClose(handle);
    }

    if is_cancelled() {
        return Err(AppError::OperationCancelled);
    }
    sink.push_batch(batch);
    Ok(())
}

pub fn exists(path: &Path) -> bool {
    // 予約名などが含まれるパスの場合は、存在しないものとして扱う（あるいはバリデーションエラーにするべきだが、
    // シグネチャが bool なので false を返すのが安全）
    let has_invalid_component = path.components().any(|component| {
        if let std::path::Component::Normal(name) = component {
            validation::validate_file_name(&name.to_string_lossy()).is_err()
        } else {
            false
        }
    });

    if has_invalid_component {
        return false;
    }
    path.exists()
}

pub fn list_drives() -> Result<Vec<String>, AppError> {
    let mut drives = Vec::new();
    unsafe {
        let bitmask = GetLogicalDrives();
        if bitmask != 0 {
            for i in 0..26 {
                if (bitmask >> i) & 1 == 1 {
                    let drive_letter = (b'A' + i) as char;
                    drives.push(format!("{}:\\", drive_letter));
                }
            }
        }
    }
    Ok(drives)
}

pub fn get_item(path: &Path) -> Result<FileItem, AppError> {
    for component in path.components() {
        if let std::path::Component::Normal(name) = component {
            validation::validate_file_name(&name.to_string_lossy())?;
        }
    }
    let path_wide = to_wide(path.as_os_str());
    let mut find_data = WIN32_FIND_DATAW::default();

    unsafe {
        let handle = FindFirstFileW(PCWSTR(path_wide.as_ptr()), &mut find_data)
            .map_err(|e| AppError::Io(e.into()))?;
        if handle == INVALID_HANDLE_VALUE {
            return Err(AppError::PathNotFound(path.display().to_string()));
        }
        let _ = FindClose(handle);

        let len = find_data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(find_data.cFileName.len());
        let name = String::from_utf16_lossy(&find_data.cFileName[0..len]);

        let is_directory = (find_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        let is_reparse_point = (find_data.dwFileAttributes
            & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0)
            != 0;

        let file_type = if is_directory {
            FileType::Directory
        } else if is_archive_extension(&name) {
            FileType::Archive
        } else if is_reparse_point {
            FileType::Symlink
        } else {
            FileType::File
        };

        let size = ((find_data.nFileSizeHigh as u64) << 32) | (find_data.nFileSizeLow as u64);
        let last_modified = filetime_to_system_time(find_data.ftLastWriteTime);

        Ok(FileItem::new(
            name,
            path.to_path_buf(),
            file_type,
            size,
            last_modified,
            find_data.dwFileAttributes,
        ))
    }
}
