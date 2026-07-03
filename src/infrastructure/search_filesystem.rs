//! 検索結果（`search://`）を供給する読み取り専用の疑似 FS（#482）。
//!
//! `search://{base}?q={term}` へのナビゲートで `FileSystemRouter` から解決され、
//! base フォルダー配下を再帰走査して名前が term に部分一致（大文字小文字を区別しない）
//! する項目を列挙する。結果の `FileItem.path` は実体の絶対パスを保持するため、
//! ダブルクリックで実体へ遷移でき、アイコン解決も通常のローカル項目と同様に働く。
//!
//! 検索結果は通常のロケーションとしてタブ/履歴/登録フォルダーに乗る（Dolphin の
//! `baloosearch://` / DolphinQuery 相当）。走査は `sink.push_batch` で逐次供給し、
//! `cancel` で中途キャンセルできる（#533 のストリーミング列挙と同じ契約）。
//!
//! 読み取り専用（`as_writable` / `as_compressible` は `None`）。MVP はローカル
//! フォルダー基底の名前検索のみ。バックエンド差し替え（Everything 等）や詳細
//! フィルタ（種類/更新日時）は将来の拡張。

use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink, VecSink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct SearchFileSystem {
    /// 走査に使う基底 FS（ローカル FS）
    base_fs: Arc<dyn FileSystem>,
    /// 検索対象のルートフォルダー（実体の絶対パス）
    base_path: PathBuf,
    /// 検索語（小文字化済み）
    term_lower: String,
    /// 表示用の元の検索語
    term: String,
}

impl SearchFileSystem {
    pub fn new(base_fs: Arc<dyn FileSystem>, base_path: PathBuf, term: String) -> Self {
        Self {
            base_fs,
            base_path,
            term_lower: term.to_lowercase(),
            term,
        }
    }

    /// `dir` 配下を深さ優先で走査し、名前が term に部分一致する項目を sink へ流す。
    fn walk(
        &self,
        dir: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }

        let mut dir_sink = VecSink::default();
        // アクセス拒否等で読めないフォルダーは黙ってスキップして走査を続ける
        // （キャンセルは走査全体の中断として伝播する）
        match self.base_fs.list_directory(dir, &mut dir_sink, cancel) {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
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
            if !self.term_lower.is_empty() && item.name.to_lowercase().contains(&self.term_lower) {
                matches.push(item);
            }
        }
        if !matches.is_empty() {
            sink.push_batch(matches);
        }
        for subdir in subdirs {
            self.walk(&subdir, sink, cancel)?;
        }
        Ok(())
    }
}

impl FileSystem for SearchFileSystem {
    fn list_directory(
        &self,
        _path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        if !self.base_fs.exists(&self.base_path) {
            return Err(AppError::PathNotFound(self.base_path.display().to_string()));
        }
        self.walk(&self.base_path, sink, cancel)
    }

    fn exists(&self, _path: &Path) -> bool {
        self.base_fs.exists(&self.base_path)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// タブ名・各種表示で使う名前（例: 「検索: report」）。
    fn get_display_name(&self, _path: &Path) -> Option<String> {
        Some(crate::fl!("search-result-name", term = self.term.as_str()))
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        let name = self
            .get_display_name(path)
            .unwrap_or_else(|| self.term.clone());
        Ok(FileItem::new(
            name,
            path.to_path_buf(),
            FileType::Directory,
            0,
            None,
            0,
        ))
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
        let items = collect_directory(&search_fs, Path::new("search://ignored")).unwrap();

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
        let items = collect_directory(&search_fs, Path::new("")).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "README.md");
    }

    #[test]
    fn test_search_empty_term_returns_nothing() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.txt"), b"x").unwrap();

        let search_fs = make_search_fs(temp.path(), "");
        let items = collect_directory(&search_fs, Path::new("")).unwrap();
        assert!(items.is_empty());
    }

    #[test]
    fn test_search_nonexistent_base_returns_error() {
        let search_fs = make_search_fs(Path::new(r"C:\__nextfiler_no_such_dir__"), "a");
        let result = collect_directory(&search_fs, Path::new(""));
        assert!(matches!(result, Err(AppError::PathNotFound(_))));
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
        let items = collect_directory(&search_fs, Path::new("")).unwrap();
        // junction 配下は走査されず、real\target.txt の1件のみ
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, base.join("real").join("target.txt"));
    }

    #[test]
    fn test_search_cancel_aborts() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.txt"), b"x").unwrap();

        let search_fs = make_search_fs(temp.path(), "a");
        let cancel = AtomicBool::new(true);
        let mut sink = VecSink::default();
        let result = search_fs.list_directory(Path::new(""), &mut sink, Some(&cancel));
        assert!(matches!(result, Err(AppError::OperationCancelled)));
    }
}
