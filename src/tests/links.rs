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
