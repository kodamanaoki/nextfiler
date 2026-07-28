//! 生成物の一意名解決（#541 / #774 / #1079）。
//!
//! 「同名があれば `New File (2)`, `New File (3)` … と送る」という規則と、その判定に要る
//! 「フォルダー直下に名前が既にあるか」を持つ。
//!
//! **UI スレッドから呼んではいけない**（#1079）。[`name_exists`] は最終的に
//! [`FileSystem::exists`] / [`WritableFileSystem::resolve_existing`] を叩き、クラウド FS では
//! `block_on_async` で同期化された HTTP になる。SharePoint は site/drive 解決込みで 1 回の
//! 判定が複数往復、同名が増えるほどループするので、UI スレッドで回すと数百 ms〜数秒固まる。
//! そのため新規ファイル作成（[`CreateFileJob`]）はワーカースレッド上でこれを解決し、
//! **実際に作られたパスを完了通知で UI へ返す**（Undo レコードはそれを見て確定する）。
//!
//! ローカル物理パス専用の経路（`.lnk` 作成 #882 / テンプレート作成 #884）は `exists` が
//! ローカルの syscall なので、投入前に UI スレッドで解決したままでよい。
//!
//! [`CreateFileJob`]: crate::application::job_manager::CreateFileJob
//! [`FileSystem::exists`]: crate::domain::file_system::FileSystem::exists
//! [`WritableFileSystem::resolve_existing`]: crate::domain::file_system::WritableFileSystem::resolve_existing

use crate::domain::file_system::FileSystem;
use crate::domain::fs_boundary_path::join_child;
use std::path::Path;

/// 新規ファイルの基底名。衝突時は `New File (2)`, `New File (3)` … と送る。
pub const NEW_FILE_BASE_NAME: &str = "New File";

/// `base` を基に、`exists` が偽になる最初の名前を `base`, `base (2)`, `base (3)` … の順で返す。
///
/// `exists(name)` は当該フォルダー直下にその名前が既に存在すれば `true` を返すこと
/// （FS 能力に応じた判定は [`name_exists`]）。
pub fn resolve_unique_name<F>(base: &str, exists: F) -> String
where
    F: Fn(&str) -> bool,
{
    let mut name = base.to_string();
    let mut counter = 2;
    while exists(&name) {
        name = format!("{} ({})", base, counter);
        counter += 1;
    }
    name
}

/// フォルダー `dir` 直下に名前 `name` が既に存在するかを、FS 能力に応じて判定する。
///
/// フラットID系クラウド(Box/GD)は合成パスが有効な id にならず `exists` が常に false を返すため、
/// 既存同名を検知できず新規作成が 409 になる（#774）。書き込み能力があれば `resolve_existing`
/// （フラットIDは子を列挙して名前一致で実 id を解決）で判定し、未対応（`None` かつ書き込み前
/// create 不要＝階層パス系）や能力なしの FS は `exists` へフォールバックする。
///
/// フォールバックのパス組み立てに [`join_child`] を使うのが要点。`dir.join(name)` は Windows で
/// `\` を挿すため、URL / サーバー絶対パス / ID チェーンに対して FS 境界の規約を破る（#1079）。
pub fn name_exists(fs: &dyn FileSystem, dir: &Path, name: &str) -> bool {
    if let Some(w) = fs.as_writable() {
        match w.resolve_existing(dir, name) {
            Ok(Some(_)) => return true,
            Ok(None) if w.requires_create_before_write() => return false,
            _ => {}
        }
    }
    fs.exists(&join_child(dir, name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::MockFileSystem;
    use std::path::PathBuf;

    #[test]
    fn resolve_unique_name_returns_base_when_free() {
        assert_eq!(
            resolve_unique_name(NEW_FILE_BASE_NAME, |_n| false),
            "New File"
        );
    }

    #[test]
    fn resolve_unique_name_skips_taken_names() {
        // "New File" と "New File (2)" が既存 → "New File (3)"
        let existing: std::collections::HashSet<&str> =
            ["New File", "New File (2)"].into_iter().collect();
        let name = resolve_unique_name(NEW_FILE_BASE_NAME, |n| existing.contains(n));
        assert_eq!(name, "New File (3)");
    }

    #[test]
    fn name_exists_flat_id_cloud_detects_existing() {
        // #774: フラットID系(Box/GD)は `exists` が合成パスを引けず常に false になるが、
        // `resolve_existing` で既存同名を検知できること（旧実装は検知漏れ→409）。
        let fs = MockFileSystem::new(vec![]).with_flat_id_children("box://0", vec!["New File"]);
        let dir = Path::new("box://0");
        assert!(name_exists(&fs, dir, "New File"));
        assert!(!name_exists(&fs, dir, "New File (2)"));
    }

    #[test]
    fn resolve_unique_name_numbers_flat_id_cloud() {
        // #774: フラットID系で既存 "New File" があれば "New File (2)" へ採番されること。
        let fs = MockFileSystem::new(vec![]).with_flat_id_children("box://0", vec!["New File"]);
        let dir = PathBuf::from("box://0");
        let name = resolve_unique_name(NEW_FILE_BASE_NAME, |n| name_exists(&fs, &dir, n));
        assert_eq!(name, "New File (2)");
    }

    #[test]
    fn name_exists_hierarchical_fallback_to_exists() {
        // 階層系(ローカル/Dropbox/SMB): `resolve_existing` はデフォルト None・書き込み前 create 不要
        // のため、従来どおり `exists` へフォールバックすること。
        let fs = MockFileSystem::new(vec!["C:/dir/New File"]);
        let dir = Path::new("C:/dir");
        assert!(name_exists(&fs, dir, "New File"));
        assert!(!name_exists(&fs, dir, "Other"));
    }

    /// #1079: フォールバックの `exists` へ渡すパスは FS 境界の規約どおり `/` 区切りであること。
    /// `dir.join(name)` だと `.../Folder1\New File` になり、区切りを均さない FS で壊れる。
    #[test]
    fn name_exists_builds_url_paths_with_slash() {
        let url = "https://example.sharepoint.com/Shared%20Documents/Folder1";
        let existing = format!("{url}/New File");
        let fs = MockFileSystem::new(vec![existing.as_str()]);
        assert!(name_exists(&fs, Path::new(url), "New File"));
    }
}
