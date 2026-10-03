//! リパースポイント（ジャンクション / シンボリックリンク）をテストから作る補助（#1402 / #1516）。
//!
//! リンクを辿ってしまう実装は**リンク先の実データを壊す**か、**junction cycle で終わらなくなる**。
//! どちらも「本物のリンク」でしか再現できない——ローカル FS はジャンクションを
//! `FileType::Directory` + `FILE_ATTRIBUTE_REPARSE_POINT` として返すので、モックで属性ビットだけ
//! 立てても「列挙が本当にそう返すか」は確かめられないためである。
//!
//! リンクの作り方で 2 段構えになっている点に注意：
//!
//! - **ジャンクション** は特権を必要としないため CI でも必ず作れる。作成失敗は環境不備なので
//!   panic させる（スキップにすると、テストが 1 つも実体を検証しないまま緑になる）。
//! - **シンボリックリンク** は `SeCreateSymbolicLinkPrivilege`（管理者権限か開発者モード）が要る。
//!   作成できない環境ではスキップする。ジャンクション側が必ず走るので、スキップだけで
//!   全体が緑になることはない。
//!
//! 破壊的操作の安全性検証（`infrastructure::local_filesystem::reparse_point_tests`）と、クロス FS
//! コピーの走査ガード（`application::job_manager_test::cross_fs_reparse_tests`）が同じリンクを
//! 材料にできるよう、`zip_fixtures` と同じくここへ置いている。

use std::path::Path;
use std::process::Command;

/// ディレクトリジャンクションを作る。特権不要なので、作れない場合は環境不備として panic する。
pub fn make_junction(link: &Path, target: &Path) {
    let out = Command::new("cmd")
        .args([
            "/c",
            "mklink",
            "/J",
            &link.to_string_lossy(),
            &target.to_string_lossy(),
        ])
        .output()
        .expect("mklink /J の起動に失敗");
    assert!(
        is_reparse_point(link),
        "ジャンクションを作成できなかった（特権不要のはずなので環境不備）: {} status={} stdout={} stderr={}",
        link.display(),
        out.status,
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
}

/// ディレクトリシンボリックリンクを作る。特権が無ければ `false`（スキップ）。
pub fn try_dir_symlink(link: &Path, target: &Path) -> bool {
    match std::os::windows::fs::symlink_dir(target, link) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("skip: ディレクトリシンボリックリンクを作成できない環境 ({e})");
            false
        }
    }
}

/// ファイルシンボリックリンクを作る。特権が無ければ `false`（スキップ）。
pub fn try_file_symlink(link: &Path, target: &Path) -> bool {
    match std::os::windows::fs::symlink_file(target, link) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("skip: ファイルシンボリックリンクを作成できない環境 ({e})");
            false
        }
    }
}

/// パス自身がリパースポイントか（辿らずに判定する）。
pub fn is_reparse_point(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
            m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        })
        .unwrap_or(false)
}

/// リンク自体が消えたか（`exists()` はリンクを辿るので、辿らない `symlink_metadata` で見る）。
pub fn link_is_gone(link: &Path) -> bool {
    std::fs::symlink_metadata(link).is_err()
}

/// ファイル、または**空の**フォルダーへ、指定の reparse tag を持つ**合成の** reparse point を
/// 張る（#2402）。
///
/// フォルダーへ張るときは空でなければならない（`FSCTL_SET_REPARSE_POINT` は中身のある
/// フォルダーを `ERROR_DIR_NOT_EMPTY`（145）で拒む）。張った後に中身を作ることもできない
/// （担当フィルターが無いので列挙も作成も 1920 になる。いずれも 2026-10-04 に DFS tag で
/// 実測）。フォルダーへの実例は #2409 の
/// `folder_size_job_skips_synthetic_opaque_reparse_folders`（DFS link・HSM のフォルダー）。
///
/// 重複除去（`0x8000_0013`）や AF_UNIX（`0x8000_0023`）など、Microsoft tag の見え方を
/// `list_directory` / `get_item` で測るための材料。バッファは tag・データ長・予約・データ 16 バイト
/// （Microsoft tag は GUID 無しの形式）。非管理者で張れる。失敗は環境不備として panic する。
///
/// **合成 tag のファイルは担当フィルターが無いので、中身を読むと `ERROR_REPARSE_TAG_MISMATCH`
/// 等（1920）で失敗する。読まないこと。** 後始末は置き場の temp の削除で足りる（非 cloud tag は消せる）。
///
/// **Cloud Files の tag（`0x9000xxxA` 系）は張らない。** sync root 外でも cldflt が開くこと
/// 自体を 363 で拒み、非管理者では消せず `%TEMP%` に残骸が残る（実測）。
pub fn set_reparse_tag(path: &Path, tag: u32) {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{CloseHandle, GENERIC_WRITE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
    use windows::core::PCWSTR;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let data = [0u8; 16];
    let mut buf = Vec::with_capacity(8 + data.len());
    buf.extend_from_slice(&tag.to_le_bytes());
    buf.extend_from_slice(&(data.len() as u16).to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&data);

    unsafe {
        let handle = CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
        .unwrap_or_else(|e| panic!("reparse tag を張る対象を開けない: {} ({e})", path.display()));
        let result = DeviceIoControl(
            handle,
            FSCTL_SET_REPARSE_POINT,
            Some(buf.as_ptr().cast()),
            buf.len() as u32,
            None,
            0,
            None,
            None,
        );
        let _ = CloseHandle(handle);
        result.unwrap_or_else(|e| {
            panic!(
                "FSCTL_SET_REPARSE_POINT({tag:#x}) に失敗: {} ({e})",
                path.display()
            )
        });
    }
}
