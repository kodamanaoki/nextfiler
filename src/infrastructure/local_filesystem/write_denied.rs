//! 書き込み箇所で出たアクセス拒否を、専用の [`AppError::WriteAccessDenied`] へ写す（#2343）。
//!
//! 合流点が「書き込み箇所」なのは、`message_key` / `handle_error` / `FailureDetail` のような
//! 下流で一律に写すと、読み取り（一覧・`open_read`・ハッシュ）の `Io(5)` にも昇格の案内
//! が出てしまい、読み取りの拒否と区別できないから。また下流では宛先がローカルかも分からない
//! （ネットワークの場所は昇格しても直らないので専用の文言の対象外）。

use crate::domain::error::AppError;
use std::path::Path;

/// `AppError::Io` がアクセス拒否（Win32 の 5、または HRESULT 化した `0x80070005`）か。
pub(crate) fn is_access_denied(e: &AppError) -> bool {
    const ERROR_ACCESS_DENIED: u32 = 5;
    const E_ACCESSDENIED: u32 = 0x8007_0005;
    matches!(
        e,
        AppError::Io(io) if io
            .raw_os_error()
            .is_some_and(|c| c as u32 == ERROR_ACCESS_DENIED || c as u32 == E_ACCESSDENIED)
    )
}

/// `tempfile` で一時ファイルを `path` の隣に作れなかった失敗 `e` を、[`admin_required_or`] と
/// 同じ規則で写す（#2710）。
///
/// `tempfile` は os error を自前の `PathError` で包んで返し、外側の `raw_os_error()` は `None`、
/// 中身も外から辿れない（`PathError::source` は中の `io::Error` ではなくその source を返す。
/// tempfile 3.27 `error.rs`）。残るのは種別だけなので種別で判定する。Windows の std が
/// `PermissionDenied` に落とす os error は `ERROR_ACCESS_DENIED` と `WSAEACCES` だけで、
/// ファイルの作成で返るのは前者に限られる。
pub(crate) fn temp_file_denied_or(e: std::io::Error, path: &Path) -> AppError {
    temp_file_classify(
        e,
        path,
        crate::infrastructure::network_path::is_network_path,
    )
}

/// [`temp_file_denied_or`] の判定本体（ネットワーク判定を引数にする理由は [`classify`] と同じ）。
fn temp_file_classify(
    e: std::io::Error,
    path: &Path,
    is_network: impl Fn(&Path) -> bool,
) -> AppError {
    if e.raw_os_error().is_none() && e.kind() == std::io::ErrorKind::PermissionDenied {
        if is_network(path) {
            AppError::Io(e)
        } else {
            AppError::WriteAccessDenied(path.display().to_string())
        }
    } else {
        classify(AppError::Io(e), path, is_network)
    }
}

/// 書き込みで出た `e` が、ローカルの `path` でのアクセス拒否なら [`AppError::WriteAccessDenied`] にする。
/// それ以外（他のエラー、ネットワークの場所）はそのまま返す。書き込み箇所でだけ呼ぶこと。
pub(crate) fn admin_required_or(e: AppError, path: &Path) -> AppError {
    classify(
        e,
        path,
        crate::infrastructure::network_path::is_network_path,
    )
}

/// [`admin_required_or`] の判定本体。ネットワーク判定を引数にするのは、CI にネットワークドライブが
/// 無く、実判定のままではガード（`!is_network`）を外してもテストが緑のままになるため
/// （`network_path::classify` と同じ形）。`is_network` は拒否のときだけ呼ぶ（短絡）。
fn classify(e: AppError, path: &Path, is_network: impl Fn(&Path) -> bool) -> AppError {
    if is_access_denied(&e) && !is_network(path) {
        AppError::WriteAccessDenied(path.display().to_string())
    } else {
        e
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn io(code: i32) -> AppError {
        AppError::Io(std::io::Error::from_raw_os_error(code))
    }

    fn never_called(_: &Path) -> bool {
        panic!("is_network must not be called");
    }

    /// 複製の仕上げをシェルでやり直すのは**アクセス拒否だけ**（#1450、`transfer.rs` の利用側）。
    /// `AlreadyExists` まで回すと、シェルの改名が上書き確認を出して既存を置き換えうる。
    #[test]
    fn is_access_denied_matches_only_access_denied() {
        assert!(is_access_denied(&io(5)));
        assert!(is_access_denied(&io(0x8007_0005_u32 as i32)));
        assert!(!is_access_denied(&AppError::AlreadyExists("a".into())));
        assert!(!is_access_denied(&io(32))); // ERROR_SHARING_VIOLATION
    }

    /// 実物の `NamedTempFile::new_in` の失敗は外側に os error を持たない（前提の固定。#2710）。
    /// 持つようになったら `temp_file_denied_or` の種別判定は要らなくなる。
    #[test]
    fn a_real_tempfile_error_hides_its_os_error() {
        let dir = tempfile::tempdir().unwrap();
        let e = tempfile::NamedTempFile::new_in(dir.path().join("missing")).unwrap_err();
        assert_eq!(e.raw_os_error(), None);
        assert!(!is_access_denied(&AppError::Io(e)), "外側だけでは写らない");
    }

    /// 包まれて os error を失った `PermissionDenied` は、ローカルなら写しネットワークなら写さない。
    #[test]
    fn a_wrapped_permission_denied_from_tempfile_is_converted() {
        let wrapped = || {
            std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                std::io::Error::other("PathError の代役"),
            )
        };
        let r = temp_file_classify(wrapped(), Path::new(r"C:\x"), |_| false);
        assert!(matches!(r, AppError::WriteAccessDenied(p) if p == r"C:\x"));
        let r = temp_file_classify(wrapped(), Path::new(r"\\nas\share\x"), |_| true);
        assert!(matches!(r, AppError::Io(e) if e.kind() == std::io::ErrorKind::PermissionDenied));
    }

    /// 他の種別、および os error を持つ失敗は従来の規則（コードで判定）。
    #[test]
    fn temp_file_classify_keeps_the_code_rule_for_other_errors() {
        let not_found = std::io::Error::new(std::io::ErrorKind::NotFound, "x");
        let r = temp_file_classify(not_found, Path::new(r"C:\x"), never_called);
        assert!(matches!(r, AppError::Io(_)));
        let r = temp_file_classify(
            std::io::Error::from_raw_os_error(5),
            Path::new(r"C:\x"),
            |_| false,
        );
        assert!(matches!(r, AppError::WriteAccessDenied(_)));
        let r = temp_file_classify(
            std::io::Error::from_raw_os_error(32),
            Path::new(r"C:\x"),
            never_called,
        );
        assert!(matches!(r, AppError::Io(e) if e.raw_os_error() == Some(32)));
    }

    #[test]
    fn win32_access_denied_is_converted() {
        let r = classify(io(5), Path::new(r"C:\x"), |_| false);
        assert!(matches!(r, AppError::WriteAccessDenied(p) if p == r"C:\x"));
    }

    #[test]
    fn hresult_access_denied_is_converted() {
        let r = classify(io(0x8007_0005_u32 as i32), Path::new(r"C:\x"), |_| false);
        assert!(matches!(r, AppError::WriteAccessDenied(_)));
    }

    #[test]
    fn other_io_codes_pass_through() {
        let r = classify(io(2), Path::new(r"C:\x"), |_| false);
        assert!(matches!(r, AppError::Io(e) if e.raw_os_error() == Some(2)));
    }

    #[test]
    fn network_location_passes_through() {
        let r = classify(io(5), Path::new(r"\\nas\share\x"), |_| true);
        assert!(matches!(r, AppError::Io(e) if e.raw_os_error() == Some(5)));
    }

    #[test]
    fn non_io_errors_pass_through() {
        let r = classify(
            AppError::PathNotFound("a".into()),
            Path::new(r"C:\x"),
            |_| false,
        );
        assert!(matches!(r, AppError::PathNotFound(_)));
    }

    #[test]
    fn network_check_is_skipped_when_not_denied() {
        let r = classify(io(2), Path::new(r"C:\x"), never_called);
        assert!(matches!(r, AppError::Io(_)));
        let r = classify(
            AppError::PathNotFound("a".into()),
            Path::new(r"C:\x"),
            never_called,
        );
        assert!(matches!(r, AppError::PathNotFound(_)));
    }
}
