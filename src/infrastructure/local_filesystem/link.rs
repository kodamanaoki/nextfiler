//! ローカル FS でのリンク作成（シンボリックリンク / ハードリンク / ジャンクション。#1342）。
//!
//! ハードリンクとシンボリックリンクは `std::fs` / `std::os::windows::fs` に素直な API がある。
//! ジャンクションには標準ライブラリの API が無いため、`REPARSE_DATA_BUFFER`（MountPoint 形）を
//! 手組みして `FSCTL_SET_REPARSE_POINT` で書き込む。

use crate::domain::error::AppError;
use crate::domain::link::LinkKind;
use crate::infrastructure::local_filesystem::validation;
use crate::infrastructure::win32_path;
use std::path::{Component, Path, PathBuf, Prefix};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_WRITE,
    FILE_SHARE_MODE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
use windows::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;
use windows::core::PCWSTR;

/// `dest_dir` 直下に `name` という名前で `target` を指すリンクを作り、実際に作った場所を返す。
pub fn create_link(
    dest_dir: &Path,
    name: &str,
    target: &Path,
    kind: LinkKind,
) -> Result<PathBuf, AppError> {
    validation::validate_new_file_name(name)?;
    // 他の crud 操作と同じく入口で正規化する（`crud::create_file` 参照）。
    let dest_dir = crate::domain::virtual_path::normalize_path_buf(dest_dir);
    let link_path = dest_dir.join(name);

    match kind {
        LinkKind::Hard => {
            std::fs::hard_link(target, &link_path).map_err(classify_link_error)?;
            Ok(link_path)
        }
        LinkKind::Symbolic { relative } => {
            // dangling（実体が無い）ターゲットは `metadata` が失敗する。その場合はエラーに
            // せず、ファイル用のシンボリックリンクとして作る。
            let is_dir = std::fs::metadata(target)
                .map(|m| m.is_dir())
                .unwrap_or(false);
            let spelling = if relative {
                crate::domain::link::relative_link_target(&dest_dir, target)
                    .unwrap_or_else(|| target.to_path_buf())
            } else {
                target.to_path_buf()
            };
            let result = if is_dir {
                std::os::windows::fs::symlink_dir(&spelling, &link_path)
            } else {
                std::os::windows::fs::symlink_file(&spelling, &link_path)
            };
            result.map_err(classify_link_error)?;
            Ok(link_path)
        }
        LinkKind::Junction => {
            create_junction(&link_path, target)?;
            Ok(link_path)
        }
    }
}

/// `std::io::Error` を、原因が分かるものだけ専用の [`AppError`] へ分類する。それ以外は
/// [`AppError::Io`] のまま返す。
pub(crate) fn classify_link_error(e: std::io::Error) -> AppError {
    match e.raw_os_error() {
        // ERROR_PRIVILEGE_NOT_HELD: シンボリックリンクの作成権限が無い。
        Some(1314) => AppError::LinkPrivilegeRequired,
        // ERROR_NOT_SAME_DEVICE: ハードリンクの出所と宛先が別ボリューム。
        Some(17) => AppError::HardLinkAcrossVolumes,
        _ => AppError::Io(e),
    }
}

/// `target` が UNC パス（`\\server\share\...` / `\\?\UNC\server\share\...`）かどうか。
/// ジャンクションはネットワークパスを指せないため、作成前にここで弾く。
fn is_unc(target: &Path) -> bool {
    matches!(
        target.components().next(),
        Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    )
}

/// ディレクトリジャンクションを作る。
///
/// 手順: (1) 器となる空フォルダーを作る、(2) `FILE_FLAG_OPEN_REPARSE_POINT` で開く、
/// (3) `REPARSE_DATA_BUFFER`（MountPoint 形）を組み立てる、(4) `FSCTL_SET_REPARSE_POINT` で
/// 書き込む。(2)〜(4) のどこかで失敗したら (1) で作った器を消してからエラーを返す
/// （空フォルダーだけが残るのを防ぐ）。
///
/// 器を消すのも失敗しうる（器に DELETE を与えない継承 ACE・他プロセスが器のハンドルを掴んで
/// いる等）。そのときは空フォルダーが `link_path` に残り、呼び出し側が「上書き」の巻き戻しで
/// 既存を戻す先を塞ぐ（#2359。呼び出し側は戻せなかったことを `LinkReplaceKeptAside` で
/// 知らせる）。返すのは元の失敗のままで、残したことはログに出す。
fn create_junction(link_path: &Path, target: &Path) -> Result<(), AppError> {
    if is_unc(target) {
        return Err(AppError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Junctions cannot point at a network path",
        )));
    }

    std::fs::create_dir(link_path).map_err(AppError::Io)?;

    let result = write_mount_point(link_path, target);
    if let Err(e) = result {
        if let Err(cleanup) = std::fs::remove_dir(link_path) {
            log::warn!(
                "ジャンクションの器を消せず空フォルダーが残った: {}: {cleanup}（作成の失敗: {e}）",
                link_path.display()
            );
        }
        return Err(e);
    }
    Ok(())
}

/// 既に空フォルダーとして存在する `link_path` へ、`target` を指す MountPoint reparse point を
/// 書き込む。
fn write_mount_point(link_path: &Path, target: &Path) -> Result<(), AppError> {
    let buf = build_mount_point_reparse_buffer(target);
    let path_wide = win32_path::file_api_wide(link_path);

    let handle = unsafe {
        CreateFileW(
            PCWSTR(path_wide.as_ptr()),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .map_err(|e| classify_link_error(e.into()))?;

    let outcome = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_REPARSE_POINT,
            Some(buf.as_ptr() as *const core::ffi::c_void),
            buf.len() as u32,
            None,
            0,
            None,
            None,
        )
    };
    // SAFETY: `handle` は直前の `CreateFileW` が返した有効なハンドルで、以後どの経路でも
    // 使わないためここで必ず閉じる。
    let _ = unsafe { CloseHandle(handle) };

    outcome.map_err(|e| classify_link_error(e.into()))
}

/// `target` の UTF-16 表現から `\\?\` 接頭辞を剥がした形（NUL 終端なし）を返す。
fn target_wide_units(target: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let units: Vec<u16> = target.as_os_str().encode_wide().collect();
    win32_path::strip_verbatim_prefix(&units)
}

/// `IO_REPARSE_TAG_MOUNT_POINT` 形の `REPARSE_DATA_BUFFER` をバイト列として組み立てる。
///
/// レイアウト（すべてリトルエンディアン）:
/// `ReparseTag: u32` / `ReparseDataLength: u16` / `Reserved: u16` /
/// `SubstituteNameOffset: u16` / `SubstituteNameLength: u16` /
/// `PrintNameOffset: u16` / `PrintNameLength: u16` / `PathBuffer`。
///
/// `PathBuffer` は `SubstituteName`（`\??\` + 絶対 target + NUL）に続けて
/// `PrintName`（絶対 target + NUL）を並べたもの。オフセット/長さは NUL を含まない文字列長を
/// バイト単位で指す（`PrintNameOffset` は `SubstituteName` の NUL の直後）。
fn build_mount_point_reparse_buffer(target: &Path) -> Vec<u8> {
    let target_units = target_wide_units(target);

    let mut substitute: Vec<u16> = vec![b'\\' as u16, b'?' as u16, b'?' as u16, b'\\' as u16];
    substitute.extend_from_slice(&target_units);
    let substitute_name_length = (substitute.len() * 2) as u16;

    let print_name = target_units;
    let print_name_length = (print_name.len() * 2) as u16;

    let mut path_buffer: Vec<u8> =
        Vec::with_capacity((substitute.len() + print_name.len() + 2) * 2);
    for unit in &substitute {
        path_buffer.extend_from_slice(&unit.to_le_bytes());
    }
    path_buffer.extend_from_slice(&0u16.to_le_bytes()); // SubstituteName の NUL
    for unit in &print_name {
        path_buffer.extend_from_slice(&unit.to_le_bytes());
    }
    path_buffer.extend_from_slice(&0u16.to_le_bytes()); // PrintName の NUL

    let substitute_name_offset: u16 = 0;
    let print_name_offset: u16 = substitute_name_length + 2; // NUL 分を挟む

    // `ReparseDataLength` はヘッダー（ReparseTag/ReparseDataLength/Reserved の 8 バイト）を
    // 含まない、MountPointReparseBuffer 自身のサイズ: 4 つの u16 フィールド（8 バイト）+
    // PathBuffer のバイト数。
    let reparse_data_length: u16 = 8 + path_buffer.len() as u16;

    let mut buf = Vec::with_capacity(16 + path_buffer.len());
    buf.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    buf.extend_from_slice(&reparse_data_length.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // Reserved
    buf.extend_from_slice(&substitute_name_offset.to_le_bytes());
    buf.extend_from_slice(&substitute_name_length.to_le_bytes());
    buf.extend_from_slice(&print_name_offset.to_le_bytes());
    buf.extend_from_slice(&print_name_length.to_le_bytes());
    buf.extend_from_slice(&path_buffer);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_junction_points_at_the_target_and_is_a_reparse_point() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("target");
        std::fs::create_dir(&target).expect("target dir");
        std::fs::write(target.join("inner.txt"), b"hi").expect("inner file");

        let link =
            create_link(dir.path(), "j", &target, LinkKind::Junction).expect("create junction");

        assert!(
            crate::tests::links::is_reparse_point(&link),
            "作った項目がリパースポイントになっていない: {}",
            link.display()
        );
        let names: Vec<_> = std::fs::read_dir(&link)
            .expect("read_dir を通してリンク先を列挙できる")
            .map(|e| e.expect("dir entry").file_name())
            .collect();
        assert!(
            names.iter().any(|n| n == "inner.txt"),
            "リンク先の中身が列挙に出てこない: {names:?}"
        );

        std::fs::remove_dir(&link).expect("ジャンクション自体の削除");
        assert!(target.is_dir(), "リンクを消したらリンク先ごと消えている");
        assert!(
            target.join("inner.txt").exists(),
            "リンクを消したらリンク先の中身が消えている"
        );
    }

    #[test]
    fn a_hard_link_shares_the_content() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("a.txt");
        std::fs::write(&target, b"hello").expect("write target");

        let link =
            create_link(dir.path(), "b.txt", &target, LinkKind::Hard).expect("create hard link");

        assert_eq!(std::fs::read(&link).expect("read via link"), b"hello");
        std::fs::write(&link, b"world").expect("write via link");
        assert_eq!(
            std::fs::read(&target).expect("read via original"),
            b"world",
            "ハードリンク経由の書き込みが元ファイルに見えない"
        );
    }

    #[test]
    fn a_relative_symlink_stores_the_relative_spelling() {
        let dir = tempfile::tempdir().expect("temp dir");
        let src_dir = dir.path().join("src");
        let dst_dir = dir.path().join("dst");
        std::fs::create_dir(&src_dir).expect("src dir");
        std::fs::create_dir(&dst_dir).expect("dst dir");
        let target = src_dir.join("a.txt");
        std::fs::write(&target, b"hi").expect("write target");

        match create_link(
            &dst_dir,
            "a.txt",
            &target,
            LinkKind::Symbolic { relative: true },
        ) {
            Ok(link) => {
                let spelling = std::fs::read_link(&link).expect("read_link");
                assert_eq!(spelling, Path::new("..").join("src").join("a.txt"));
            }
            Err(AppError::LinkPrivilegeRequired) => {
                eprintln!("skip: シンボリックリンクを作成できない環境");
            }
            Err(e) => panic!("unexpected error: {e}"),
        }
    }

    #[test]
    fn an_absolute_symlink_stores_the_absolute_spelling() {
        let dir = tempfile::tempdir().expect("temp dir");
        let src_dir = dir.path().join("src");
        let dst_dir = dir.path().join("dst");
        std::fs::create_dir(&src_dir).expect("src dir");
        std::fs::create_dir(&dst_dir).expect("dst dir");
        let target = src_dir.join("a.txt");
        std::fs::write(&target, b"hi").expect("write target");

        match create_link(
            &dst_dir,
            "a.txt",
            &target,
            LinkKind::Symbolic { relative: false },
        ) {
            Ok(link) => {
                let spelling = std::fs::read_link(&link).expect("read_link");
                assert_eq!(spelling, target);
            }
            Err(AppError::LinkPrivilegeRequired) => {
                eprintln!("skip: シンボリックリンクを作成できない環境");
            }
            Err(e) => panic!("unexpected error: {e}"),
        }
    }

    #[test]
    fn a_symbolic_link_to_a_directory_is_a_directory_link() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("target_dir");
        std::fs::create_dir(&target).expect("target dir");

        match create_link(
            dir.path(),
            "link_dir",
            &target,
            LinkKind::Symbolic { relative: false },
        ) {
            Ok(link) => {
                assert!(std::fs::read_link(&link).is_ok());
                assert!(
                    std::fs::symlink_metadata(&link)
                        .expect("symlink_metadata")
                        .file_type()
                        .is_symlink(),
                    "作った項目がシンボリックリンクになっていない"
                );
                assert!(
                    std::fs::metadata(&link).expect("metadata（辿る）").is_dir(),
                    "ディレクトリシンボリックリンクとして辿れない"
                );
            }
            Err(AppError::LinkPrivilegeRequired) => {
                eprintln!("skip: ディレクトリシンボリックリンクを作成できない環境");
            }
            Err(e) => panic!("unexpected error: {e}"),
        }
    }

    #[test]
    fn link_errors_are_classified_by_os_code() {
        assert!(matches!(
            classify_link_error(std::io::Error::from_raw_os_error(1314)),
            AppError::LinkPrivilegeRequired
        ));
        assert!(matches!(
            classify_link_error(std::io::Error::from_raw_os_error(17)),
            AppError::HardLinkAcrossVolumes
        ));
        assert!(matches!(
            classify_link_error(std::io::Error::from_raw_os_error(2)),
            AppError::Io(_)
        ));
    }

    #[test]
    fn create_link_refuses_an_invalid_name() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("a.txt");
        std::fs::write(&target, b"hi").expect("write target");

        let result = create_link(dir.path(), "a?b", &target, LinkKind::Hard);
        assert!(result.is_err(), "無効な名前がエラーにならなかった");
        assert_eq!(
            std::fs::read_dir(dir.path()).expect("read_dir").count(),
            1,
            "無効な名前の検証を通ったのにディスクへ何か作られている"
        );
    }

    #[test]
    fn a_failed_junction_leaves_no_empty_container() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = Path::new(r"\\server\share\x");

        let result = create_link(dir.path(), "j", target, LinkKind::Junction);
        assert!(
            result.is_err(),
            "UNC 先へのジャンクションがエラーにならなかった"
        );
        assert!(
            !dir.path().join("j").exists(),
            "失敗したのに空フォルダーが残っている"
        );
    }
}
