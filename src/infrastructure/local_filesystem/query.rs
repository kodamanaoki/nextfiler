use crate::domain::archive_provider::is_archive_extension;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileType, ListingSink};
use crate::infrastructure::filetime_utils::filetime_to_system_time;
use crate::infrastructure::local_filesystem::validation;
use crate::infrastructure::local_filesystem::win32_error_codes;
use crate::infrastructure::win32_path;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FindClose, FindFirstFileW, FindNextFileW, GetLogicalDrives,
    GetLongPathNameW, INVALID_FILE_ATTRIBUTES, WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

/// Win32 の GetLongPathNameW を使ってファイルシステム上の実際のパス表記に正規化する。
/// GetLongPathNameW はフォルダー名のケーシングを実際のファイルシステム情報で正規化するが、
/// ドライブレターのケーシングは変更しない仕様のため、別途大文字化する。
/// パスが存在しない場合など失敗時は入力をそのまま返す。
///
/// **戻り値から `\\?\` を剥がす**（#1327）。verbatim を渡すと `GetLongPathNameW` は verbatim の
/// まま返してくる（実測: 300 文字のディレクトリで戻り値 304 文字）。この関数の戻り値は
/// `FileItem.path` や表示パスとしてアプリの中を流れるので、そこに接頭辞を混ぜると
/// **同じフォルダーが経路によって別の文字列になる**。
pub fn get_long_path_name(path: &Path) -> PathBuf {
    // 相手は「アプリが手にしている実在の項目」なので `existing_item_wide`（#1719）。既定の
    // 変換だと `C:\dir\dotdir.` が隣の `dotdir` に解決され、**別のフォルダーの表記**を返す。
    let path_wide = win32_path::existing_item_wide(path);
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
        win32_path::strip_verbatim_prefix(&buf)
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

/// 1 回の `sink.push_batch` で渡すエントリ数。巨大ディレクトリでも全件スキャンの完了を
/// 待たずに逐次表示でき、かつバッチ境界でキャンセルを確認できる粒度。
const LISTING_BATCH_SIZE: usize = 256;

/// `FindFirstFileW` の失敗が「一致するものが無かった」を指すか。
///
/// **これは「パスが存在しない」とは別物**。`FindFirstFileW` は、ドライブのルート
/// （実測: `FindFirstFileW(r"C:\")` は `ERROR_FILE_NOT_FOUND`。#1620）や、実在するのに
/// パターンに 1 件も当たらない場合にも同じコードを返す。不在を名乗るには
/// [`Path::exists`] まで確かめる必要がある。
///
/// 比較を [`win32_error_codes::win32_code`] 経由にしているのが要点で、以前はここが
/// `e.code().0 as u32` を `2` / `3` と比べていた。`Error::code()` が返すのは HRESULT
/// （`0x80070002` / `0x80070003`）なので**この比較は永久に偽**であり、
/// [`AppError::PathNotFound`] の枝も「空ディレクトリ」の枝も丸ごと死んでいた（#1673）。
fn is_no_match(error: &windows::core::Error) -> bool {
    matches!(
        win32_error_codes::win32_code(error),
        Some(code) if code == ERROR_FILE_NOT_FOUND.0 || code == ERROR_PATH_NOT_FOUND.0
    )
}

/// 分類に当たらなかった失敗を [`AppError::Io`] へ写す。
///
/// Win32 コードが取れるときは**それで** [`std::io::Error`] を組む。`windows::core::Error`
/// をそのまま `into()` すると HRESULT が OS エラー番号として残り、利用者には
/// `os error -2147024891` のような値が出る（#1673 の症状はこの形だった）。
fn to_io_error(error: &windows::core::Error) -> AppError {
    match win32_error_codes::win32_code(error) {
        Some(code) => AppError::Io(std::io::Error::from_raw_os_error(code as i32)),
        None => AppError::Io(error.clone().into()),
    }
}

/// `FindFirstFileW` が失敗した列挙を締める。
///
/// `Err` と `INVALID_HANDLE_VALUE` の 2 経路から呼ぶ。**判定を 2 か所に割ると、片方だけ
/// 直しても検査が緑になる**ので 1 本にまとめてある（#1673）。
fn finish_failed_listing(
    error: &windows::core::Error,
    path: &Path,
    batch: Vec<FileItem>,
    sink: &mut dyn ListingSink,
) -> Result<(), AppError> {
    if is_no_match(error) {
        // 不在の判定は [`exists`] で行う。`Path::exists()` は通常名前空間で解決するので、
        // 列挙が「その名前のフォルダーは無い」と言っているのに**隣を見て「在る」と答える**
        // ——`C:\foo.\bar` が実在する `C:\foo\bar` に解決される形で、症状は
        // 「存在しないフォルダーが空フォルダーとして開く」になる（#1719）。
        if !exists(path) {
            return Err(AppError::PathNotFound(path.display().to_string()));
        }
        // 空ディレクトリ: 蓄積済みの ".." だけを渡して完了する
        sink.push_batch(batch);
        return Ok(());
    }
    // その他のエラー（アクセス拒否など）はエラーとして返す
    Err(to_io_error(error))
}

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

    // パスの各コンポーネントを検証（既に在る場所を開くので、名前の形では弾かない。#1706）
    for component in path.components() {
        if let std::path::Component::Normal(name) = component {
            validation::validate_existing_path_component(&name.to_string_lossy())?;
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

    // 列挙パターン（`<dir>\*`）は UTF-16 のまま組む。`String` を挟むと、フォルダー名側に
    // 未対サロゲートがあるときに存在しないディレクトリを列挙しにいく（#1563）。`\\?\` を
    // 付けるのは `MAX_PATH` 超のフォルダーで `FindFirstFileW` が `ERROR_PATH_NOT_FOUND` に
    // なるため（#1327）と、異常名のフォルダーで**隣の中身が返る**のを避けるため（#1719）。
    // **項目のパスは変換前の `path` から組む**ので、一覧に接頭辞は出ない。
    let pattern_wide = win32_path::existing_dir_enum_pattern(&path);
    let mut find_data = WIN32_FIND_DATAW::default();

    unsafe {
        let handle = match FindFirstFileW(PCWSTR(pattern_wide.as_ptr()), &mut find_data) {
            Ok(h) => h,
            Err(e) => return finish_failed_listing(&e, &path, batch, sink),
        };

        if handle == INVALID_HANDLE_VALUE {
            let e = windows::core::Error::from_thread();
            return finish_failed_listing(&e, &path, batch, sink);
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
                // 作成日時（#1500）は同じ `WIN32_FIND_DATAW` に既に載っているので、追加の
                // I/O もハンドルも要らない。FAT 等で未設定なら 0 が入り、
                // `filetime_to_system_time` が `None` を返す。
                let created = filetime_to_system_time(find_data.ftCreationTime);
                let full_path = path.join(OsString::from_wide(name_wide));

                batch.push(
                    FileItem::new(
                        name,
                        full_path,
                        file_type,
                        size,
                        last_modified,
                        find_data.dwFileAttributes,
                    )
                    .with_created(created),
                );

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

/// パスが実在するか。
///
/// パスとして成立しない成分（禁止文字・制御文字）を含むものは照会せず偽を返す——シグネチャが
/// `bool` なので、エラーを分けて伝えられない。**異常名（末尾ピリオド / スペース・予約デバイス名）
/// はここで弾かない**（#1706）。実在するのに「無い」と答えると、その項目に対する操作が
/// 上位で全部前提から崩れる。
pub fn exists(path: &Path) -> bool {
    let has_invalid_component = path.components().any(|component| {
        if let std::path::Component::Normal(name) = component {
            validation::validate_existing_path_component(&name.to_string_lossy()).is_err()
        } else {
            false
        }
    });

    if has_invalid_component {
        return false;
    }
    // `Path::exists()` は通常名前空間で解決するため、末尾ピリオド / スペースの名前には届かない。
    // 名前そのものを指す形で照会する（#1706）。
    if win32_path::has_shell_unaddressable_component(path) {
        return exact_attributes(path).is_some();
    }
    path.exists()
}

/// 名前そのものを指す形で属性を読む（#1706）。`None` は不在。
fn exact_attributes(path: &Path) -> Option<u32> {
    let wide = win32_path::exact_wide(path);
    let attrs =
        unsafe { windows::Win32::Storage::FileSystem::GetFileAttributesW(PCWSTR(wide.as_ptr())) };
    (attrs != INVALID_FILE_ATTRIBUTES).then_some(attrs)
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
            validation::validate_existing_path_component(&name.to_string_lossy())?;
        }
    }
    // 異常名は通常名前空間では別のものに解決される（`C:\dir\CON.` は実在する `CON` を指す）ので、
    // 名前そのものを指す形で照会する（#1706）。選び分けは `existing_item_wide` が持つ（#1719）。
    let path_wide = win32_path::existing_item_wide(path);
    let mut find_data = WIN32_FIND_DATAW::default();

    unsafe {
        // 不在は [`AppError::PathNotFound`] として分類する（#1673）。ただし
        // [`is_no_match`] のとおりコードだけでは不在と言い切れず、実在するドライブの
        // ルートもここへ来る（#1620）。`PathNotFound` は上位で「確かに無い」——表示中の
        // フォルダーから離れてよい——と読まれる（`presence_from_app_error` 経由で
        // `fs_path_presence` がこの `get_item` を叩く）ので、`exists()` が真なら
        // 名乗らずに [`AppError::Io`]（＝判定不能な「在る側」）のままにする。
        let handle = match FindFirstFileW(PCWSTR(path_wide.as_ptr()), &mut find_data) {
            Ok(h) => h,
            Err(e) => {
                if is_no_match(&e) && !exists(path) {
                    return Err(AppError::PathNotFound(path.display().to_string()));
                }
                return Err(to_io_error(&e));
            }
        };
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
        // 作成日時（#1500）。一覧と同じ `WIN32_FIND_DATAW` から追加 I/O 無しで取る。
        let created = filetime_to_system_time(find_data.ftCreationTime);

        Ok(FileItem::new(
            name,
            path.to_path_buf(),
            file_type,
            size,
            last_modified,
            find_data.dwFileAttributes,
        )
        .with_created(created))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::VecSink;
    use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows::core::HRESULT;

    /// `u32` の HRESULT からエラーを組む。実際に届く値（`0x80070003`）の見た目のまま書く。
    fn error_from(hresult: u32) -> windows::core::Error {
        windows::core::Error::from_hresult(HRESULT(hresult as i32))
    }

    /// 列挙と単一取得の双方が作成日時（#1500）を載せ、値が **`FindFirstFileW` とは別 API**
    /// （`std::fs::Metadata::created` = `GetFileInformationByHandle` 系）の答えと一致すること。
    ///
    /// 「`Some` である」だけを見ると `ftLastWriteTime` を読む取り違えが緑で通るので、
    /// 独立した経路の値と突き合わせる。**更新日時を 10 年前へ書き換えて両者を離す**のが要点で、
    /// 作って書くだけでは作成日時と更新日時が同じ 100ns 値になり、取り違えても一致してしまう。
    #[test]
    fn listing_and_get_item_supply_the_creation_time_from_find_data() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let file = temp.path().join("created.txt");
        std::fs::write(&file, b"x").expect("write");

        let long_ago =
            std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 365 * 24 * 60 * 60);
        crate::infrastructure::local_filesystem::crud::update_timestamps(
            &file,
            None,
            Some(long_ago),
            None,
            None,
        )
        .expect("更新日時の書き換え");

        let truth = std::fs::metadata(&file)
            .expect("metadata")
            .created()
            .expect("NTFS は作成日時を持つ");

        let mut sink = VecSink::default();
        list_directory(temp.path(), &mut sink, None).expect("list");
        let listed = sink
            .items
            .iter()
            .find(|i| i.name == "created.txt")
            .expect("列挙結果に対象が居る");
        assert_eq!(
            listed.created,
            Some(truth),
            "列挙の作成日時が別 API の答えと違う"
        );
        assert_ne!(
            listed.created, listed.last_modified,
            "作成日時が更新日時の写しになっている"
        );

        let single = get_item(&file).expect("get_item");
        assert_eq!(
            single.created,
            Some(truth),
            "単一取得の作成日時が別 API の答えと違う"
        );

        // `..` は合成項目なので日時を持たない。
        let parent = sink
            .items
            .iter()
            .find(|i| i.name == "..")
            .expect("`..` が居る");
        assert_eq!(parent.created, None);
    }

    /// 「一致無し」は **HRESULT でラップされた形**で届く。
    #[test]
    fn is_no_match_accepts_hresult_wrapped_codes() {
        assert!(is_no_match(&error_from(0x80070002))); // ERROR_FILE_NOT_FOUND
        assert!(is_no_match(&error_from(0x80070003))); // ERROR_PATH_NOT_FOUND
    }

    /// **生の Win32 コードは届かない**。`2` / `3` と比べていたのが #1673 の穴で、
    /// この向きを測っておかないと元の書き方へ戻す変異が緑で通る。
    #[test]
    fn is_no_match_rejects_bare_win32_codes_and_other_failures() {
        assert!(!is_no_match(&error_from(ERROR_FILE_NOT_FOUND.0)));
        assert!(!is_no_match(&error_from(ERROR_PATH_NOT_FOUND.0)));
        assert!(!is_no_match(&error_from(0x80070005))); // ERROR_ACCESS_DENIED
        assert!(!is_no_match(&error_from(0x80004005))); // E_FAIL
    }

    /// 分類外の失敗は Win32 コードで [`std::io::Error`] を組む。HRESULT のまま渡すと
    /// 利用者には `os error -2147024891` という値が出る（#1673）。
    #[test]
    fn to_io_error_uses_the_win32_code_not_the_raw_hresult() {
        let AppError::Io(io) = to_io_error(&error_from(0x80070005)) else {
            panic!("Io を期待");
        };
        assert_eq!(io.raw_os_error(), Some(ERROR_ACCESS_DENIED.0 as i32));
    }

    /// 「一致無し」でもパスが実在するなら**空ディレクトリ**として正常終了し、蓄積済みの
    /// `..` を渡す。実在するのに `ERROR_FILE_NOT_FOUND` が返る経路（空のドライブルート）は
    /// 単体テストからは作れないので、失敗の分類だけをここで固定する。
    #[test]
    fn a_no_match_failure_on_an_existing_path_finishes_as_an_empty_directory() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let mut sink = VecSink::default();
        let batch = vec![FileItem::new(
            "..".to_string(),
            temp.path().to_path_buf(),
            FileType::ParentDir,
            0,
            None,
            FILE_ATTRIBUTE_DIRECTORY.0,
        )];

        let res = finish_failed_listing(&error_from(0x80070003), temp.path(), batch, &mut sink);

        assert!(res.is_ok(), "空ディレクトリは失敗にしない: {res:?}");
        assert_eq!(sink.items.len(), 1, "蓄積済みの `..` は渡される");
    }

    /// 同じコードでもパスが実在しなければ [`AppError::PathNotFound`]。
    #[test]
    fn a_no_match_failure_on_a_missing_path_is_path_not_found() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let missing = temp.path().join("no_such_dir_lkjasdf_123456789");
        let mut sink = VecSink::default();

        let res = finish_failed_listing(&error_from(0x80070003), &missing, Vec::new(), &mut sink);

        assert!(
            matches!(res, Err(AppError::PathNotFound(_))),
            "expected PathNotFound, got {res:?}"
        );
        assert!(sink.items.is_empty(), "失敗した列挙は何も渡さない");
    }

    /// 分類に当たらない失敗は、パスが実在しなくても [`AppError::Io`] のまま。
    /// アクセス拒否を「無い」と読むと、上位が表示中のフォルダーから離れてよいと判断する。
    #[test]
    fn other_failures_stay_io_even_when_the_path_is_missing() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let missing = temp.path().join("no_such_dir_lkjasdf_123456789");
        let mut sink = VecSink::default();

        let res = finish_failed_listing(&error_from(0x80070005), &missing, Vec::new(), &mut sink);

        assert!(matches!(res, Err(AppError::Io(_))), "got {res:?}");
    }
}
