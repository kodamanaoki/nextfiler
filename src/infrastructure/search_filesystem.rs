//! 検索結果（`search://`）を供給する疑似 FS（#482）。
//!
//! `search://{base}?q={term}` へのナビゲートで `FileSystemRouter` から解決され、
//! base フォルダー配下を再帰走査して名前が term に部分一致（大文字小文字を区別しない）
//! する項目を列挙する。結果の `FileItem.path` は実体の絶対パスを保持する。
//!
//! **path 引数のディスパッチ規約**: `FileSystem` の各メソッドは、渡されたパスが
//! `search://` の検索ロケーション自身なら合成応答（検索の実行・合成 Directory 項目）、
//! それ以外（検索結果項目の実体パス）なら `base_fs` へ委譲する。委譲しないと
//! 「任意のパスに検索全体を返す」ことになり、クロス FS コピーやドラッグの
//! 再帰列挙（`collect_directory(fs, item_path)`）が無限再帰する。
//!
//! 書き込み系能力（`as_writable` 等）も `base_fs` へ委譲する。検索結果は実体の
//! ローカルパスを持つため、削除・リネーム・コピー元としての操作は Explorer の
//! 検索結果と同様にそのまま機能する。検索ロケーション自身は実体を持たないため、
//! 検索結果「への」書き込み（貼り付け先にする等）は presentation 層で事前拒否する。
//! `as_compressible` は宛先既定が検索 URL になり不定なため委譲しない。
//!
//! 検索結果は通常のロケーションとしてタブ/履歴/登録フォルダーに乗る（Dolphin の
//! `baloosearch://` / DolphinQuery 相当）。走査は `sink.push_batch` で逐次供給し、
//! `cancel` で中途キャンセルできる（#533 のストリーミング列挙と同じ契約）。
//! MVP はローカルフォルダー基底の名前検索のみ。バックエンド差し替え（Everything 等）
//! や詳細フィルタ（種類/更新日時）は将来の拡張。

use crate::domain::error::AppError;
use crate::domain::file_system::{
    CompressibleFileSystem, FileItem, FileSystem, FileType, ListingSink, NativeTrackedDelete,
    NativeTrackedTransfer, ShellActionFileSystem, VecSink, WritableFileSystem,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// `search://` 検索ロケーション URL の接頭辞。
pub const SEARCH_URL_PREFIX: &str = "search://";

/// 渡されたパスが検索ロケーション自身（`search://...`）かどうか。
/// false なら検索結果項目の実体パスであり、base_fs へ委譲する。
fn is_search_location(path: &Path) -> bool {
    path.to_string_lossy().starts_with(SEARCH_URL_PREFIX)
}

pub struct SearchFileSystem {
    /// 走査・委譲先の基底 FS（ローカル FS）
    base_fs: Arc<dyn FileSystem>,
    /// 検索対象のルートフォルダー（実体の絶対パス）
    base_path: PathBuf,
    /// 検索語
    term: String,
}

impl SearchFileSystem {
    pub fn new(base_fs: Arc<dyn FileSystem>, base_path: PathBuf, term: String) -> Self {
        Self {
            base_fs,
            base_path,
            term,
        }
    }

    /// `dir` 配下を深さ優先で走査し、名前が term に部分一致する項目を sink へ流す。
    /// `is_root` のとき（検索起点 base 自身）の列挙エラーは呼び出し元へ伝播し、
    /// 配下のエラー（アクセス拒否等）は黙ってスキップして走査を続ける。
    fn walk(
        &self,
        dir: &Path,
        term_lower: &str,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
        is_root: bool,
    ) -> Result<(), AppError> {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }

        let mut dir_sink = VecSink::default();
        match self.base_fs.list_directory(dir, &mut dir_sink, cancel) {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            // 検索起点自身が読めない場合は「0件」と区別するためエラーを返す
            Err(e) if is_root => return Err(e),
            Err(_) => return Ok(()),
        }

        let mut matches: Vec<FileItem> = Vec::new();
        let mut subdirs: Vec<PathBuf> = Vec::new();
        for item in dir_sink.items {
            if item.file_type == FileType::ParentDir {
                continue;
            }
            // reparse point（directory junction / symlink / mount point）は再帰しない。
            // LocalFileSystem は junction も FileType::Directory として返すため、属性で
            // 判定しないと junction cycle（例: C:\Users\...\Application Data）や volume
            // mount point へ入り、同じ実体の重複列挙や終了しない検索になる。
            // 名前が一致すれば項目自体は結果に含める。
            let is_reparse = item.attributes
                & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0
                != 0;
            if item.file_type == FileType::Directory && !is_reparse {
                subdirs.push(item.path.clone());
            }
            if item.name.to_lowercase().contains(term_lower) {
                matches.push(item);
            }
        }
        if !matches.is_empty() {
            sink.push_batch(matches);
        }
        for subdir in subdirs {
            self.walk(&subdir, term_lower, sink, cancel, false)?;
        }
        Ok(())
    }
}

impl FileSystem for SearchFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        if !is_search_location(path) {
            // 検索結果項目（実体パス）の列挙は基底 FS へ委譲する
            return self.base_fs.list_directory(path, sink, cancel);
        }
        // 空の検索語は何にも一致しない。base 全体の無駄な走査を避けて即終了する
        if self.term.is_empty() {
            return Ok(());
        }
        let term_lower = self.term.to_lowercase();
        self.walk(&self.base_path, &term_lower, sink, cancel, true)
    }

    fn exists(&self, path: &Path) -> bool {
        if is_search_location(path) {
            self.base_fs.exists(&self.base_path)
        } else {
            self.base_fs.exists(path)
        }
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// タブ名・各種表示で使う名前（例: 「検索: report」）。
    fn get_display_name(&self, path: &Path) -> Option<String> {
        if is_search_location(path) {
            Some(crate::fl!("search-result-name", term = self.term.as_str()))
        } else {
            self.base_fs.get_display_name(path)
        }
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        if is_search_location(path) {
            let name = crate::fl!("search-result-name", term = self.term.as_str());
            Ok(FileItem::new(
                name,
                path.to_path_buf(),
                FileType::Directory,
                0,
                None,
                0,
            ))
        } else {
            self.base_fs.get_item(path)
        }
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.base_fs.open_read(path)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        self.base_fs.as_writable()
    }

    fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> {
        self.base_fs.as_shell_actionable()
    }

    fn as_native_tracked_transfer(&self) -> Option<&dyn NativeTrackedTransfer> {
        self.base_fs.as_native_tracked_transfer()
    }

    fn as_native_tracked_delete(&self) -> Option<&dyn NativeTrackedDelete> {
        self.base_fs.as_native_tracked_delete()
    }

    fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
        // 圧縮は宛先既定パスが検索ロケーション URL になり実体を持たないため非対応
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::collect_directory;
    use crate::infrastructure::local_filesystem::LocalFileSystem;
    use std::fs;

    fn make_search_fs(base: &Path, term: &str) -> SearchFileSystem {
        SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            base.to_path_buf(),
            term.to_string(),
        )
    }

    /// 検索ロケーション自身を表すパス（list_directory 等に渡す形）
    fn search_url() -> PathBuf {
        PathBuf::from("search://file:///C:/ignored?q=x")
    }

    #[test]
    fn test_search_finds_matching_names_recursively() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("report.txt"), b"x").unwrap();
        fs::write(base.join("other.txt"), b"x").unwrap();
        fs::create_dir(base.join("sub")).unwrap();
        fs::write(base.join("sub").join("Annual_Report.docx"), b"x").unwrap();
        fs::create_dir(base.join("reports")).unwrap();

        let search_fs = make_search_fs(base, "report");
        let items = collect_directory(&search_fs, &search_url()).unwrap();

        let mut names: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        names.sort();
        assert_eq!(names, vec!["Annual_Report.docx", "report.txt", "reports"]);
        // 結果は実体の絶対パスを持つ
        for item in &items {
            assert!(item.path.is_absolute());
            assert!(item.path.exists());
        }
    }

    #[test]
    fn test_search_case_insensitive() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("README.md"), b"x").unwrap();

        let search_fs = make_search_fs(temp.path(), "readme");
        let items = collect_directory(&search_fs, &search_url()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "README.md");
    }

    #[test]
    fn test_search_empty_term_returns_nothing_without_walk() {
        // 空の検索語は base が存在しなくても走査せず即 0 件を返す
        let search_fs = make_search_fs(Path::new(r"C:\__nextfiler_no_such_dir__"), "");
        let items = collect_directory(&search_fs, &search_url()).unwrap();
        assert!(items.is_empty());
    }

    #[test]
    fn test_search_nonexistent_base_returns_error() {
        // 検索起点が存在しない/読めない場合は「0件」でなくエラーになる
        // （基底 FS のエラー種別は環境依存のため is_err のみ検証する）
        let search_fs = make_search_fs(Path::new(r"C:\__nextfiler_no_such_dir__"), "a");
        let result = collect_directory(&search_fs, &search_url());
        assert!(result.is_err());
    }

    #[test]
    fn test_search_cancel_aborts() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.txt"), b"x").unwrap();

        let search_fs = make_search_fs(temp.path(), "a");
        let cancel = AtomicBool::new(true);
        let mut sink = VecSink::default();
        let result = search_fs.list_directory(&search_url(), &mut sink, Some(&cancel));
        assert!(matches!(result, Err(AppError::OperationCancelled)));
    }

    #[test]
    fn test_search_does_not_recurse_into_reparse_points() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("real")).unwrap();
        fs::write(base.join("real").join("target.txt"), b"x").unwrap();
        // base\real への directory junction（reparse point）。再帰すると同じ実体を
        // 二重に列挙してしまう。junction は mklink /J で作成する（管理者権限不要）。
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(base.join("junction"))
            .arg(base.join("real"))
            .status()
            .unwrap();
        if !status.success() {
            // junction を作成できない環境ではテストをスキップする
            return;
        }

        let search_fs = make_search_fs(base, "target");
        let items = collect_directory(&search_fs, &search_url()).unwrap();
        // junction 配下は走査されず、real\target.txt の1件のみ
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, base.join("real").join("target.txt"));
    }

    // ─── path 引数ディスパッチ（実体パスは base_fs へ委譲）───────────────

    #[test]
    fn test_get_item_delegates_real_paths_to_base_fs() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("report.txt");
        fs::write(&file, b"hello").unwrap();

        let search_fs = make_search_fs(temp.path(), "report");
        // 検索結果項目の実体パス → 実体のファイル情報（Directory ではない）
        let item = search_fs.get_item(&file).unwrap();
        assert_eq!(item.file_type, FileType::File);
        assert_eq!(item.name, "report.txt");
        // 検索ロケーション自身 → 合成 Directory
        let loc = search_fs.get_item(&search_url()).unwrap();
        assert_eq!(loc.file_type, FileType::Directory);
    }

    #[test]
    fn test_exists_delegates_real_paths_to_base_fs() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("a.txt");
        fs::write(&file, b"x").unwrap();

        let search_fs = make_search_fs(temp.path(), "a");
        assert!(search_fs.exists(&file));
        // 実在しない実体パスは false（base の存在で答えない）
        assert!(!search_fs.exists(&temp.path().join("no_such_file.txt")));
        // 検索ロケーション自身は base の存在で答える
        assert!(search_fs.exists(&search_url()));
    }

    #[test]
    fn test_list_directory_delegates_real_dir_to_base_fs() {
        let temp = tempfile::tempdir().unwrap();
        let sub = temp.path().join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("child.txt"), b"x").unwrap();

        let search_fs = make_search_fs(temp.path(), "sub");
        // 実体ディレクトリの列挙は base_fs へ委譲され、検索は再実行されない
        let items = collect_directory(&search_fs, &sub).unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert!(names.contains(&"child.txt"));
    }

    #[test]
    fn test_writable_capabilities_delegate_to_base_fs() {
        let temp = tempfile::tempdir().unwrap();
        let search_fs = make_search_fs(temp.path(), "a");
        // 実体パスへの削除/リネーム等が動くよう base（ローカル）の能力を委譲する
        assert!(search_fs.as_writable().is_some());
        assert!(search_fs.as_native_tracked_delete().is_some());
        // 圧縮は宛先が検索 URL になるため非対応のまま
        assert!(search_fs.as_compressible().is_none());
    }
}
