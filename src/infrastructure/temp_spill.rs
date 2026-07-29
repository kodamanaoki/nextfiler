//! 仮想 FS（クラウド／アーカイブ／リモート）の実体を一時ファイルへ書き出す共通処理
//! （#849 / #1062）。
//!
//! Win32 のシェル API には**実ファイルパスしか受け付けない**ものがある
//! （`IPreviewHandler` の `IInitializeWithFile`、`.lnk` を読む `IPersistFile::Load` 等）。
//! これらを仮想 FS の項目に適用するには、いったんローカルへ落とすほかない。
//!
//! 書き出し先を一時ディレクトリ直下に閉じ込めるのがこのモジュールの役目で、呼び出し側は
//! 返された `TempDir` を**使い終わるまで保持する**（drop でディレクトリごと消える）。

use crate::domain::error::AppError;
use std::path::PathBuf;

/// バイト列を一時ディレクトリ内へ `<stem>.<ext_bare>` の固定名で書き出し、
/// `(ディレクトリ guard, 書き出したパス)` を返す。
///
/// 拡張子を保つために `tempfile::NamedTempFile`（ランダム名で拡張子が付かない）ではなく
/// 一時ディレクトリを作る。拡張子から対象を判定するシェル API が多く、失うと解釈されない。
///
/// **`stem` / `ext_bare` に仮想 FS 由来の名前を渡してはいけない。** アーカイブのエントリ名等に
/// `..\\..\\target` のようなパス成分が含まれると一時ディレクトリの外へ書き出せてしまう。呼び出し
/// 側が検証済みの固定値（リテラルや `LinkKind::extension()`）だけを渡すこと。
pub fn spill_to_temp(
    bytes: &[u8],
    stem: &str,
    ext_bare: &str,
) -> Result<(tempfile::TempDir, PathBuf), AppError> {
    let dir = tempfile::tempdir().map_err(AppError::Io)?;
    let file_path = dir.path().join(format!("{stem}.{ext_bare}"));
    std::fs::write(&file_path, bytes).map_err(AppError::Io)?;
    Ok((dir, file_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 書き出し先は必ず一時ディレクトリ直下の `<stem>.<ext>` に閉じ込められる。
    #[test]
    fn spill_to_temp_uses_fixed_safe_basename_in_tempdir() {
        let (dir, path) = spill_to_temp(b"data", "preview", "pdf").expect("spill ok");
        assert_eq!(
            path.file_name().unwrap(),
            std::ffi::OsStr::new("preview.pdf")
        );
        assert_eq!(path.parent().unwrap(), dir.path());
        assert!(path.starts_with(dir.path()));
        assert_eq!(std::fs::read(&path).unwrap(), b"data");
    }

    /// guard を drop すると一時ディレクトリごと消える（呼び出し側は使用中は保持する）。
    #[test]
    fn dropping_guard_removes_the_directory() {
        let (dir, path) = spill_to_temp(b"data", "link", "lnk").expect("spill ok");
        let dir_path = dir.path().to_path_buf();
        drop(dir);
        assert!(!path.exists());
        assert!(!dir_path.exists());
    }
}
