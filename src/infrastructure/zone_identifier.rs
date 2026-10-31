//! `Zone.Identifier`（Mark of the Web）ストリームの読み取り・書き込み・削除（#1373）。
//!
//! 書き込みは、リモートから取得した「開く用の一時コピー」にマークを付けるために使う（#2896）。
//!
//! ゾーンの意味づけ（`ZoneId=<n>` の解釈）は [`crate::domain::zone_identifier`] 側。ここは
//! OS のファイル API を直に叩く層で、ドメインは `windows` クレートに触れない規約
//! （`docs/dev/development/guide.md`）のためインフラに置く。
//!
//! # 実測（2026-09-20, Windows 11 26200, NTFS）
//!
//! - `\\?\<path>:Zone.Identifier` を `GetFileAttributesW` / `CreateFileW`（読み）/
//!   `DeleteFileW` にそのまま渡せる。存在しないストリームは `ERROR_FILE_NOT_FOUND`。
//! - **読み取り専用ファイル**のストリームを `DeleteFileW` すると `ERROR_ACCESS_DENIED`。
//!   `FILE_ATTRIBUTE_READONLY` を外すと消せる。
//! - ストリーム削除後もファイル本文と `LastWriteTime` は変わらない。
//! - ディレクトリにも `Zone.Identifier` は付けられ、同じ `DeleteFileW` で消せる。
//! - 非 NTFS（FAT 等）では `path:stream` の形自体が `ERROR_INVALID_NAME` になる（本機に FAT
//!   ボリュームが無いため未実測。「無い」扱いにする）。
//! - **Cloud Files のプレースホルダーはハイドレートしない**（OneDrive の未ハイドレート項目
//!   `attrs=0x501620` に対して ADS の `CreateFileW`（読み）と `DeleteFileW` を行っても
//!   `RECALL_ON_DATA_ACCESS` は立ったまま、本文はダウンロードされない）。「ゾーン」列は可視範囲
//!   の全項目でストリームを開くので、ここが要点——OneDrive フォルダーで列を出しても可視分が
//!   落ちてくることは無い。

use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue};
use crate::domain::error::AppError;
use crate::domain::file_system::FileType;
use crate::domain::zone_identifier::ZoneId;
use crate::infrastructure::local_filesystem::win32_error_codes;
use crate::infrastructure::win32_path;
use std::path::Path;
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_NAME, ERROR_PATH_NOT_FOUND,
    GENERIC_READ, GENERIC_WRITE,
};
use windows::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, DeleteFileW, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetFileAttributesW, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING, ReadFile,
    SetFileAttributesW, WriteFile,
};
use windows::core::{Owned, PCWSTR};

const STREAM_NAME: &str = "Zone.Identifier";

/// `path` の `Zone.Identifier` ストリームを指す、NUL 終端の UTF-16 を組み立てる。
///
/// **ストリームのパス組み立てはこの 1 か所だけ**（読み・削除・属性照会すべてがここを通る）。
/// 呼び出し側で既に `local_filesystem::crud::resolved_target` 相当を通した絶対パスを渡す前提で、
/// この関数自身は正規化しない（`.` / `..` を含む相対パスをそのまま渡すと verbatim 変換の結果が
/// 呼び出しごとに変わりうる）。
fn stream_wide(path: &Path) -> Vec<u16> {
    let mut wide = win32_path::existing_item_wide(path);
    wide.pop(); // 末尾 NUL を外す。
    wide.extend(format!(":{STREAM_NAME}").encode_utf16());
    wide.push(0);
    wide
}

/// `path` に `Zone.Identifier` があれば読んでゾーンを返す。
///
/// 開けなければ（無い・非 NTFS・アクセス拒否のいずれでも）`None` に倒す——列は「確かにある」
/// ものだけを出す。ハンドルが開けた後の失敗（`ReadFile`）も同様に `None`。
///
/// `path` は一覧（`RoleItem.path`）由来の絶対パスをそのまま受ける。[`remove`] と違って
/// `crud::resolved_target` を通さないのは、列挙結果のパスは既に FS 境界形の絶対パスで、
/// 利用者が打った相対パスや `.` / `..` を含む形がここへ来ないため。
pub fn read(path: &Path) -> Option<ZoneId> {
    read_stream(path).ok()
}

/// 取得コピーへ引き継ぐ出所のゾーンとして `path` のマークを読む（#2896、PR#2905 レビュー P2）。
///
/// [`read`] と違い、**`None` は「マークが無いと確かめられた」ときだけ**——ストリームが無く
/// （`FILE_NOT_FOUND`、非 NTFS の `INVALID_NAME`）、かつ `path` 自身は在る。それ以外の失敗
/// （`path` が消えた・アクセス拒否・共有違反・`ReadFile` の失敗）と解釈できない値は
/// [`ZoneId::Internet`] に倒す。読めなかったことを「マーク無し」と読むと、マーク付きの書庫を
/// 動かした後に中のプログラムが警告なしで起動する。
pub fn read_as_origin(path: &Path) -> Option<ZoneId> {
    match read_stream(path) {
        Ok(ZoneId::Unknown) => Some(ZoneId::Internet),
        Ok(zone) => Some(zone),
        Err(Some(code)) if is_stream_missing(code) && item_exists(path) => None,
        Err(_) => Some(ZoneId::Internet),
    }
}

/// マークのストリームが無いことを表す Win32 エラー（ストリームを開いたときのもの）。
fn is_stream_missing(code: u32) -> bool {
    code == ERROR_FILE_NOT_FOUND.0 || code == ERROR_INVALID_NAME.0
}

/// `path` 自身が在るか（ストリームの不在と、本体の不在を分けるため）。
fn item_exists(path: &Path) -> bool {
    let wide = win32_path::existing_item_wide(path);
    // SAFETY: `wide` は NUL 終端 UTF-16 として呼び出し中は生存する。
    unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) != INVALID_FILE_ATTRIBUTES }
}

/// ストリームを開いて読む。失敗は Win32 のコード（取れなければ `None`）で返す。
fn read_stream(path: &Path) -> Result<ZoneId, Option<u32>> {
    let wide = stream_wide(path);
    // SAFETY: `wide` は NUL 終端 UTF-16 として呼び出し中は生存する。
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(|e| win32_error_codes::win32_code(&e))?;
    // SAFETY: 直前の `CreateFileW` が返した自分だけが持つハンドル。包みに預けて、関数を抜ける
    // どの経路でも必ず閉じる（#2182）。
    let handle = unsafe { Owned::new(handle) };

    let mut buf = [0u8; 4096];
    let mut read_len: u32 = 0;
    // SAFETY: `handle` は直前に開いた有効なハンドル、`buf` は有効なバッファ。
    unsafe { ReadFile(*handle, Some(&mut buf), Some(&mut read_len), None) }
        .map_err(|e| win32_error_codes::win32_code(&e))?;
    let text = String::from_utf8_lossy(&buf[..read_len as usize]);
    Ok(ZoneId::parse(&text))
}

/// `path` の `Zone.Identifier` ストリームを `zone` で書く（#2896）。既にあれば置き換える。
///
/// 本文は `[ZoneTransfer]` と `ZoneId=<n>` だけ（`HostUrl` は書かない）。`path` は呼び出し側で
/// 解決済みの絶対パスを渡す（[`read`] と同じ前提）。
pub fn write(path: &Path, zone: ZoneId) -> Result<(), AppError> {
    let wide = stream_wide(path);
    // SAFETY: `wide` は NUL 終端 UTF-16 として呼び出し中は生存する。
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_READ,
            None,
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map_err(|e| AppError::Io(e.into()))?;
    // SAFETY: 直前の `CreateFileW` が返した自分だけが持つハンドル。包みに預けて閉じ忘れを防ぐ。
    let handle = unsafe { Owned::new(handle) };

    let body = format!("[ZoneTransfer]\r\nZoneId={}\r\n", zone.id());
    let mut written: u32 = 0;
    // SAFETY: `handle` は直前に開いた有効なハンドル、`body` は呼び出し中は生存するバッファ。
    unsafe { WriteFile(*handle, Some(body.as_bytes()), Some(&mut written), None) }
        .map_err(|e| AppError::Io(e.into()))?;
    // 途中で切れた本文（`ZoneId=` の数字が欠けたもの）を成功として残さない。
    if written as usize != body.len() {
        return Err(AppError::Io(std::io::Error::from(
            std::io::ErrorKind::WriteZero,
        )));
    }
    Ok(())
}

/// 「消すものが無い」を表す Win32 エラー。ストリームが無い（`FILE_NOT_FOUND`）、非 NTFS で
/// `path:stream` の形自体が受け付けられない（`INVALID_NAME`）、再帰走査の途中で親フォルダーごと
/// 消えた（`PATH_NOT_FOUND`）のどれも、ジョブにとっては「解除するものが無かった」で同じ。
fn is_absent(code: u32) -> bool {
    code == ERROR_FILE_NOT_FOUND.0 || code == ERROR_INVALID_NAME.0 || code == ERROR_PATH_NOT_FOUND.0
}

/// `path` の `Zone.Identifier` ストリームを削除する。消したら `Ok(true)`、元から無ければ
/// `Ok(false)`（[`is_absent`]）。読み取り専用ファイルは属性を一時的に外して再試行する（実測）。
pub fn remove(path: &Path) -> Result<bool, AppError> {
    // 直接の書き込みなので昇格できない。アクセス拒否は専用の文言へ（#2343）。読み取り専用を
    // 外しても消せなかった拒否もここで写る。
    remove_stream(path).map_err(|e| {
        crate::infrastructure::local_filesystem::write_denied::admin_required_or(e, path)
    })
}

fn remove_stream(path: &Path) -> Result<bool, AppError> {
    let stream = stream_wide(path);
    // SAFETY: `stream` は NUL 終端 UTF-16 として呼び出し中は生存する。
    match unsafe { DeleteFileW(PCWSTR(stream.as_ptr())) } {
        Ok(()) => Ok(true),
        Err(e) => match win32_error_codes::win32_code(&e) {
            Some(code) if is_absent(code) => Ok(false),
            Some(code) if code == ERROR_ACCESS_DENIED.0 => {
                remove_after_clearing_readonly(path, &stream)
            }
            _ => Err(AppError::Io(e.into())),
        },
    }
}

/// [`remove`] が `ERROR_ACCESS_DENIED` を受けたときの再試行。
///
/// 属性を照会し、`FILE_ATTRIBUTE_READONLY` が立っていなければ（＝別の理由での拒否）元の
/// エラーをそのまま返す。立っていれば外して再試行し、**削除の成否に関わらず**元の属性へ戻す。
/// 属性の復元自体が失敗したら、削除の結果よりそれを優先して知らせる（呼び出し元に「属性が
/// 変わったままかもしれない」ことを伝えるため）。
fn remove_after_clearing_readonly(path: &Path, stream: &[u16]) -> Result<bool, AppError> {
    let attr_wide = win32_path::existing_item_wide(path);
    // SAFETY: `attr_wide` は NUL 終端 UTF-16 として呼び出し中は生存する。
    let original = unsafe { GetFileAttributesW(PCWSTR(attr_wide.as_ptr())) };
    if original == INVALID_FILE_ATTRIBUTES || original & FILE_ATTRIBUTE_READONLY.0 == 0 {
        return Err(AppError::Io(std::io::Error::from_raw_os_error(
            ERROR_ACCESS_DENIED.0 as i32,
        )));
    }

    let cleared = FILE_FLAGS_AND_ATTRIBUTES(original & !FILE_ATTRIBUTE_READONLY.0);
    // SAFETY: 上と同じ `attr_wide` を使う。
    if let Err(e) = unsafe { SetFileAttributesW(PCWSTR(attr_wide.as_ptr()), cleared) } {
        return Err(AppError::Io(e.into()));
    }

    // SAFETY: `stream` は呼び出し元 (`remove`) が組んだ NUL 終端 UTF-16 で、呼び出し中は生存する。
    let delete_outcome = match unsafe { DeleteFileW(PCWSTR(stream.as_ptr())) } {
        Ok(()) => Ok(true),
        Err(e) => match win32_error_codes::win32_code(&e) {
            Some(code) if is_absent(code) => Ok(false),
            _ => Err(AppError::Io(e.into())),
        },
    };

    let original_flags = FILE_FLAGS_AND_ATTRIBUTES(original);
    // SAFETY: 同じ `attr_wide`。
    if let Err(e) = unsafe { SetFileAttributesW(PCWSTR(attr_wide.as_ptr()), original_flags) } {
        return Err(AppError::Io(e.into()));
    }

    delete_outcome
}

/// `RoleKind::ZoneId` の解決バックエンド（#1373）。
pub struct ZoneIdResolver;

impl RoleResolver for ZoneIdResolver {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError> {
        if kind != RoleKind::ZoneId {
            return Ok(RoleValue::ZoneId(None));
        }
        Ok(RoleValue::ZoneId(zone_id_for(item)))
    }
}

/// 1 アイテム分の Zone.Identifier ゾーン。`sync_status.rs` の `sync_status_for` と同じ理由で、
/// 仮想パス（実体がローカルに無いか触ると副作用がある）と `..`（[`FileType::ParentDir`]）は
/// 対象外。
pub fn zone_id_for(item: &RoleItem) -> Option<ZoneId> {
    if item.is_virtual || item.file_type == FileType::ParentDir {
        return None;
    }
    read(&item.path)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    fn write_zone_identifier(path: &Path, body: &str) {
        let stream_path = format!("{}:Zone.Identifier", path.display());
        let mut f = File::create(&stream_path).expect("create Zone.Identifier stream");
        f.write_all(body.as_bytes()).expect("write stream body");
    }

    fn role_item(path: std::path::PathBuf, file_type: FileType, is_virtual: bool) -> RoleItem {
        RoleItem {
            index: 0,
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path,
            file_type,
            is_virtual,
            thumb_size: 0,
            entry_fs: None,
        }
    }

    #[test]
    fn read_returns_none_without_a_stream() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain.txt");
        std::fs::write(&path, b"x").unwrap();
        assert_eq!(read(&path), None);
    }

    #[test]
    fn read_parses_an_existing_stream() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("downloaded.txt");
        std::fs::write(&path, b"x").unwrap();
        write_zone_identifier(&path, "[ZoneTransfer]\r\nZoneId=3\r\n");
        assert_eq!(read(&path), Some(ZoneId::Internet));
    }

    /// `read_as_origin` が `None`（マーク無し）を返すのは、本体が在りストリームが無いときだけ
    /// （PR#2905 レビュー P2）。本体の消失・共有違反・解釈できない値は Internet に倒す——
    /// 読めない失敗を `read` と同じく `None` に畳むと落ちる。
    #[test]
    fn read_as_origin_treats_anything_but_a_confirmed_absence_as_internet() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain.zip");
        std::fs::write(&plain, b"x").unwrap();
        assert_eq!(read_as_origin(&plain), None);

        assert_eq!(
            read_as_origin(&dir.path().join("moved-away.zip")),
            Some(ZoneId::Internet)
        );

        let marked = dir.path().join("marked.zip");
        std::fs::write(&marked, b"x").unwrap();
        write_zone_identifier(&marked, "[ZoneTransfer]\r\nZoneId=2\r\n");
        assert_eq!(read_as_origin(&marked), Some(ZoneId::Trusted));
        {
            // 共有なしで掴まれたストリーム（読めない）。
            let _held = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(format!("{}:Zone.Identifier", marked.display()))
                .unwrap();
            assert_eq!(read_as_origin(&marked), Some(ZoneId::Internet));
        }

        write_zone_identifier(&marked, "[ZoneTransfer]\r\nZoneId=abc\r\n");
        assert_eq!(read_as_origin(&marked), Some(ZoneId::Internet));
    }

    #[test]
    fn write_then_read_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fetched.txt");
        std::fs::write(&path, b"x").unwrap();
        write(&path, ZoneId::Internet).unwrap();
        assert_eq!(read(&path), Some(ZoneId::Internet));
        assert_eq!(std::fs::read(&path).unwrap(), b"x");
    }

    #[test]
    fn write_replaces_an_existing_stream() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fetched.txt");
        std::fs::write(&path, b"x").unwrap();
        write_zone_identifier(
            &path,
            "[ZoneTransfer]\r\nZoneId=2\r\nHostUrl=https://example.com/\r\n",
        );
        write(&path, ZoneId::Internet).unwrap();
        assert_eq!(read(&path), Some(ZoneId::Internet));
        let raw = std::fs::read(format!("{}:Zone.Identifier", path.display())).unwrap();
        assert_eq!(raw, b"[ZoneTransfer]\r\nZoneId=3\r\n");
    }

    #[test]
    fn remove_returns_false_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain.txt");
        std::fs::write(&path, b"x").unwrap();
        assert!(!remove(&path).unwrap());
    }

    #[test]
    fn remove_deletes_the_stream_and_keeps_the_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("downloaded.txt");
        std::fs::write(&path, b"hello").unwrap();
        write_zone_identifier(&path, "[ZoneTransfer]\r\nZoneId=3\r\n");
        let before_modified = std::fs::metadata(&path).unwrap().modified().unwrap();

        assert!(remove(&path).unwrap());

        assert_eq!(read(&path), None);
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
        let after_modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(before_modified, after_modified);
    }

    #[test]
    fn remove_clears_and_restores_readonly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("downloaded.txt");
        std::fs::write(&path, b"hello").unwrap();
        write_zone_identifier(&path, "[ZoneTransfer]\r\nZoneId=3\r\n");

        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms).unwrap();

        assert!(remove(&path).unwrap());
        assert_eq!(read(&path), None);
        assert!(
            std::fs::metadata(&path).unwrap().permissions().readonly(),
            "削除後も READONLY が立っていること"
        );

        // 後片付け: TempDir の Drop が読み取り専用ファイルを消せるようにしておく。
        #[allow(clippy::permissions_set_readonly_false)]
        {
            let mut perms = std::fs::metadata(&path).unwrap().permissions();
            perms.set_readonly(false);
            std::fs::set_permissions(&path, perms).unwrap();
        }
    }

    #[test]
    fn remove_works_on_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("subdir");
        std::fs::create_dir(&sub).unwrap();
        write_zone_identifier(&sub, "[ZoneTransfer]\r\nZoneId=3\r\n");

        assert_eq!(read(&sub), Some(ZoneId::Internet));
        assert!(remove(&sub).unwrap());
        assert_eq!(read(&sub), None);
    }

    #[test]
    fn zone_id_for_skips_virtual_and_parent_dir() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("downloaded.txt");
        std::fs::write(&path, b"x").unwrap();
        write_zone_identifier(&path, "[ZoneTransfer]\r\nZoneId=3\r\n");

        let virtual_item = role_item(path.clone(), FileType::File, true);
        assert_eq!(zone_id_for(&virtual_item), None);

        let parent_item = role_item(path.clone(), FileType::ParentDir, false);
        assert_eq!(zone_id_for(&parent_item), None);

        let normal_item = role_item(path, FileType::File, false);
        assert_eq!(zone_id_for(&normal_item), Some(ZoneId::Internet));
    }
}
