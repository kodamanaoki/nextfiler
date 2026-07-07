//! セクション疑似ルート（`drives://` / `cloud://` / `pinned://`）の配線を集約する
//! レジストリ（#664）。
//!
//! これらのセクション見出しは実 FS を持たない合成ビューで、以前は「ルート解決」
//! 「ツリー展開」「見出し表示名」の分岐が各所へ文字列比較のコピーで散在していた
//! （#657 のレビューで実際に適用漏れが発生）。[`cloud_services`] と同型の単一ソース
//! [`section_specs`] を設け、それらの分岐をテーブル参照へ置き換える。セクション追加は
//! ここに 1 定義を足すだけで、ルート解決・ツリー展開・表示名が揃う。
//!
//! [`cloud_services`]: crate::infrastructure::cloud_root_filesystem::cloud_services

use super::CloudFileSystems;
use crate::domain::FileSystem;
use crate::infrastructure::cloud_root_filesystem::{CLOUD_ROOT_PATH, build_cloud_children};
use crate::infrastructure::drives_root_filesystem::{DRIVES_ROOT_PATH, build_drives_children};
use crate::infrastructure::pinned_root_filesystem::{PINNED_ROOT_PATH, build_pinned_children};
use crate::infrastructure::section_root_filesystem::SectionRootFileSystem;
use std::sync::Arc;

/// ローカル FS とクラウド FS 保管庫から、セクションの読み取り専用疑似 FS を構築する
/// ファクトリ。ルート解決（`FileSystemRouter`）とツリー展開（`tree_controller`）が
/// 同じ依存から呼ぶ。
type MakeSectionFs = fn(&Arc<dyn FileSystem>, &Arc<CloudFileSystems>) -> Arc<dyn FileSystem>;

/// セクション疑似ルート 1 件の定義。
pub struct SectionSpec {
    /// 自ルートの疑似パス（"drives://" 等）。判定・生成の照合キー。
    pub root_path: &'static str,
    /// 見出しのローカライズ表示名（ツリー見出し・タブ名・履歴表示の単一ソース）。
    pub display_name: fn() -> String,
    /// 疑似 FS を構築する。構成（ドライブ/有効サービス/ピン）は随時変わり得るため、
    /// 解決のたびに毎回構築する。
    pub make_fs: MakeSectionFs,
}

/// セクション見出しの定義列（ツリーでの表示順: ピン留め→ドライブ→クラウドドライブ）。
pub fn section_specs() -> [SectionSpec; 3] {
    [
        SectionSpec {
            root_path: PINNED_ROOT_PATH,
            display_name: || crate::fl!("tree-section-pinned"),
            make_fs: |_local_fs, cloud_fs| {
                let manager = cloud_fs.pinned_folder_manager();
                Arc::new(SectionRootFileSystem::new(
                    PINNED_ROOT_PATH,
                    || crate::fl!("tree-section-pinned"),
                    Box::new(move || build_pinned_children(&manager)),
                ))
            },
        },
        SectionSpec {
            root_path: DRIVES_ROOT_PATH,
            display_name: || crate::fl!("tree-section-drives"),
            make_fs: |local_fs, _cloud_fs| {
                let local_fs = local_fs.clone();
                Arc::new(SectionRootFileSystem::new(
                    DRIVES_ROOT_PATH,
                    || crate::fl!("tree-section-drives"),
                    Box::new(move || build_drives_children(&local_fs)),
                ))
            },
        },
        SectionSpec {
            root_path: CLOUD_ROOT_PATH,
            display_name: || crate::fl!("tree-section-cloud"),
            make_fs: |_local_fs, cloud_fs| {
                let config_store = cloud_fs.config_store();
                Arc::new(SectionRootFileSystem::new(
                    CLOUD_ROOT_PATH,
                    || crate::fl!("tree-section-cloud"),
                    Box::new(move || build_cloud_children(&config_store)),
                ))
            },
        },
    ]
}

/// パス文字列に対応するセクション定義を返す（該当なしは `None`）。
pub fn section_spec_for(path: &str) -> Option<SectionSpec> {
    section_specs().into_iter().find(|s| s.root_path == path)
}

/// パス文字列がいずれかのセクション見出しか。
pub fn is_section_root(path: &str) -> bool {
    section_specs().iter().any(|s| s.root_path == path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lookup_matches_known_roots() {
        assert!(is_section_root("pinned://"));
        assert!(is_section_root("drives://"));
        assert!(is_section_root("cloud://"));
        assert!(!is_section_root("C:\\"));
        assert!(!is_section_root("gdrive://root"));
    }

    #[test]
    fn test_spec_for_returns_matching_display_name() {
        let spec = section_spec_for("drives://").expect("drives is a section root");
        assert_eq!(spec.root_path, "drives://");
        // 表示名はローカライズ済み（空でないこと）を確認。
        assert!(!(spec.display_name)().is_empty());
        assert!(section_spec_for("C:\\").is_none());
    }
}
