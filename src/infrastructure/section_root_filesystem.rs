//! セクション疑似ルート（`drives://` / `cloud://` / `pinned://`）共通の読み取り専用疑似 FS。
//!
//! 3 セクションは `FileSystem` 実装が完全同一で、差は「自ルートパス」「見出しの
//! ローカライズ名」「自ルート直下の子項目を供給するロジック」の 3 点だけ。この 3 点を
//! パラメータ化した単一実装へ統合する（#664）。子供給は各セクションの `build_*_children`
//! （`drives_root_filesystem` / `cloud_root_filesystem` / `pinned_root_filesystem`）を
//! クロージャで注入する。ルート解決・ツリー展開との配線は
//! [`section_spec`](crate::application::navigator) のレジストリが担う。
//!
//! 読み取り専用（`as_writable` / `as_compressible` は既定の `None`）。

use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink};
use std::path::Path;
use std::sync::atomic::AtomicBool;

pub struct SectionRootFileSystem {
    /// 自ルートの疑似パス（"drives://" 等）。列挙・存在判定の唯一のガード。
    root_path: &'static str,
    /// 見出しのローカライズ表示名を返す（タブ名・`get_item` で使う）。
    display_name: fn() -> String,
    /// 自ルート直下の項目を構築する。列挙ソース（ドライブ/有効サービス/ピン）は
    /// セクション固有のため、依存をキャプチャしたクロージャで受け取る。
    children: Box<dyn Fn() -> Vec<FileItem> + Send + Sync>,
}

impl SectionRootFileSystem {
    pub fn new(
        root_path: &'static str,
        display_name: fn() -> String,
        children: Box<dyn Fn() -> Vec<FileItem> + Send + Sync>,
    ) -> Self {
        Self {
            root_path,
            display_name,
            children,
        }
    }
}

impl FileSystem for SectionRootFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        // 自ルート以外は列挙不可。再帰列挙する消費側（転送・外部ドラッグ）が誤って
        // 本 FS で子（実体パス）を辿った場合、同じ一覧を返し続けると無限再帰で
        // スタックオーバーフローするため、エラーで確実に止める（#656 / #657 / #660）。
        if path.to_string_lossy() != self.root_path {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        }
        sink.push_batch((self.children)());
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        path.to_string_lossy() == self.root_path
    }

    /// セクションの固定配置（ドライブ文字順 / サービス配置 / ピン挿入順）を表示にも保つ。
    /// 名前ソートすると意図した並びが崩れるため（#656 / #657）。
    fn preserves_listing_order(&self) -> bool {
        true
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// タブ名・各種表示で使う名前。アドレスバー表示と揃えてローカライズ名を返す。
    fn get_display_name(&self, _path: &Path) -> Option<String> {
        Some((self.display_name)())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        // 自ルート以外は本 FS の管轄外（list_directory と同じガード）。
        if path.to_string_lossy() != self.root_path {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        }
        Ok(FileItem::new(
            (self.display_name)(),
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

    fn fs() -> SectionRootFileSystem {
        SectionRootFileSystem::new(
            "drives://",
            || "ドライブ".to_string(),
            Box::new(|| {
                vec![FileItem::new(
                    "C:".to_string(),
                    std::path::PathBuf::from("C:\\"),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )]
            }),
        )
    }

    #[test]
    fn test_lists_children_at_root() {
        let fs = fs();
        let items = collect_directory(&fs, Path::new("drives://")).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, std::path::PathBuf::from("C:\\"));
    }

    #[test]
    fn test_non_root_path_is_error() {
        // 無限再帰ガード: 自ルート以外の列挙・存在判定・get_item はすべて弾く。
        let fs = fs();
        assert!(collect_directory(&fs, Path::new("C:\\")).is_err());
        assert!(!fs.exists(Path::new("C:\\")));
        assert!(fs.get_item(Path::new("C:\\")).is_err());
        assert!(fs.exists(Path::new("drives://")));
        assert!(fs.get_item(Path::new("drives://")).is_ok());
    }

    #[test]
    fn test_display_name_is_localized() {
        let fs = fs();
        assert_eq!(
            fs.get_display_name(Path::new("drives://")).as_deref(),
            Some("ドライブ")
        );
        assert_eq!(
            fs.get_item(Path::new("drives://")).unwrap().name,
            "ドライブ"
        );
    }
}
