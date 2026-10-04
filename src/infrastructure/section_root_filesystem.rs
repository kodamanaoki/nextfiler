//! セクション疑似ルート（`pinned://` / `tag://` / `drives://` / `cloud://` / `wsl://` /
//! `sync://`）共通の読み取り専用疑似 FS。
//!
//! 各セクションは `FileSystem` 実装が完全同一で、差は「自ルートパス」「見出しの
//! ローカライズ名」「自ルート直下の子項目を供給するロジック」の 3 点だけ。この 3 点を
//! パラメーター化した単一実装へ統合する（#664）。子供給は各セクションの `build_*_children`
//! （`drives_root_filesystem` / `cloud_root_filesystem` / `pinned_root_filesystem` など）を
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
    use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
    use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;
    use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
    use crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH;
    use crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH;
    use crate::infrastructure::wsl_root_filesystem::WSL_ROOT_PATH;

    /// 本 FS を使う実セクションの疑似ルート（表示順）。実装は完全に共通なので、ガードは
    /// **実際に配線される定数**を差し替えて同じ検査を回す（リテラル手打ち 1 本だと、
    /// `drives://` に固有の綴りへ依存した実装へ退行しても気づけない）。
    const SECTION_ROOTS: [&str; 6] = [
        PINNED_ROOT_PATH,
        TAG_ROOT_PATH,
        DRIVES_ROOT_PATH,
        CLOUD_ROOT_PATH,
        WSL_ROOT_PATH,
        SYNCED_ROOT_PATH,
    ];

    /// 見出しの表示名。`display_name` は関数ポインタでキャプチャできないため定義で渡す。
    fn section_display_name() -> String {
        "セクション".to_string()
    }

    fn fs_for(root: &'static str) -> SectionRootFileSystem {
        SectionRootFileSystem::new(
            root,
            section_display_name,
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

    fn fs() -> SectionRootFileSystem {
        fs_for(DRIVES_ROOT_PATH)
    }

    #[test]
    fn test_lists_children_at_root() {
        let fs = fs();
        let items = collect_directory(&fs, Path::new(DRIVES_ROOT_PATH)).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, std::path::PathBuf::from("C:\\"));
    }

    /// 無限再帰ガード（#660）を**全セクションの実ルート定数**で検査する。
    ///
    /// 自ルート以外は列挙・存在判定・`get_item` の 3 経路すべてを弾くこと。ここが緩むと、
    /// 再帰列挙する消費側（転送・外部ドラッグ）が子（実体パス）を本 FS で辿った際に同じ
    /// 一覧を返し続け、スタックオーバーフロー＝ハング相当の障害になる。
    #[test]
    fn test_non_root_path_is_error() {
        for root in SECTION_ROOTS {
            let fs = fs_for(root);

            // 自ルートだけが通る。
            assert!(
                collect_directory(&fs, Path::new(root)).is_ok(),
                "root={root}"
            );
            assert!(fs.exists(Path::new(root)), "root={root}");
            assert!(fs.get_item(Path::new(root)).is_ok(), "root={root}");

            let mut non_roots = vec![
                // 子として返す実体パス（再帰列挙が辿ってくる典型）。
                "C:\\".to_string(),
                r"\\wsl.localhost\Ubuntu".to_string(),
                "gdrive://root".to_string(),
                // 自ルートを接頭辞に持つパス。判定を前方一致へ緩めると通ってしまう。
                format!("{root}sub"),
                format!("{root}\\sub"),
                // 「タグ」見出しの子は `tag://{id}` という**別の合成ビュー**（#1318）。
                // 見出しの疑似 FS が引き受けると、集約の中身を見出しの一覧として返す。
                format!("{TAG_ROOT_PATH}t1"),
                // 空パス（判定を「ルートで始まる」等にした場合の抜け道）。
                String::new(),
            ];
            // 他セクションの見出し。管轄はあくまで自ルート 1 点だけ。
            non_roots.extend(
                SECTION_ROOTS
                    .iter()
                    .filter(|r| **r != root)
                    .map(|r| r.to_string()),
            );

            for p in non_roots {
                let path = Path::new(&p);
                assert!(
                    collect_directory(&fs, path).is_err(),
                    "root={root} path={p:?}"
                );
                assert!(!fs.exists(path), "root={root} path={p:?}");
                assert!(fs.get_item(path).is_err(), "root={root} path={p:?}");
            }
        }
    }

    #[test]
    fn test_display_name_is_localized() {
        let fs = fs();
        assert_eq!(
            fs.get_display_name(Path::new(DRIVES_ROOT_PATH)).as_deref(),
            Some("セクション")
        );
        assert_eq!(
            fs.get_item(Path::new(DRIVES_ROOT_PATH)).unwrap().name,
            "セクション"
        );
    }
}
