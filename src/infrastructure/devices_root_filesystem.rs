//! 「デバイス」セクション（`devices://`）の中身を供給する読み取り専用の疑似 FS 用の子一覧（#1401）。
//!
//! ツリーの「デバイス」見出しを ListView で開いたとき、いまつながっている WPD
//! （MTP/PTP）デバイスを項目として列挙する。実 FS を持たない合成ビューで、ツリーのセクション
//! 子構築（`build_tree_roots`）と同一ソース（[`connected_devices`]）から列挙する。
//!
//! 各項目の `FileItem.path` は `wpd://<デバイス名>/` の**正規 URL** で、見出しの一覧から
//! 開くと [`VirtualPath::child_for_listing_item`](crate::domain::virtual_path::VirtualPath::child_for_listing_item)
//! がこれをそのままロケーションとして復元する（`pinned://` / `tag://` と同じく、行の値が完全な
//! ロケーション）。
//!
//! 列挙はデバイスと通信しない（OS が持つ PnP の一覧を読むだけ）ので、UI スレッドから呼んでよい。

use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::{DEVICES_URL_PREFIX, VirtualPath};
use crate::infrastructure::wpd_filesystem::connected_devices;
use std::path::PathBuf;

/// `devices://` 疑似パス本体。
pub const DEVICES_ROOT_PATH: &str = DEVICES_URL_PREFIX;

/// デバイス 1 台の入口（`wpd://<名前>/`）の正規 URL。
pub fn device_root_url(name: &str) -> String {
    VirtualPath::Wpd {
        device: name.to_string(),
        path: "/".to_string(),
    }
    .to_canonical_url()
}

/// 「デバイス」セクション（`devices://`）直下の項目を構築する（#1401）。
///
/// 統合疑似 FS [`SectionRootFileSystem`](crate::infrastructure::section_root_filesystem) へ
/// クロージャで注入される。WSL と違い 0 台でも見出しは出す（デバイスは起動後に抜き差しされ、
/// 見出しが入口になる）ので、空のときも空 Vec を返すだけ。
pub fn build_devices_children() -> Vec<FileItem> {
    connected_devices()
        .into_iter()
        .map(|d| {
            FileItem::new(
                d.name.clone(),
                PathBuf::from(device_root_url(&d.name)),
                FileType::Directory,
                0,
                None,
                0,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 項目の `path` が `wpd://` の正規 URL で、復元するとそのデバイスのルートになること。
    /// 名前に空白・括弧・日本語を含んでも往復する。
    #[test]
    fn device_root_url_round_trips_to_the_device_root() {
        for name in ["Pixel 8", "Pixel 8 (2)", "私のスマホ", "A%B"] {
            let url = device_root_url(name);
            assert!(url.starts_with("wpd://"), "{url}");
            assert_eq!(
                VirtualPath::from_string(&url),
                VirtualPath::Wpd {
                    device: name.to_string(),
                    path: "/".to_string()
                },
                "{name:?} -> {url}"
            );
        }
    }

    /// 見出しの子は見出しの階層に収まる: 子のロケーションの親は `devices://`。
    #[test]
    fn device_root_parent_is_the_section() {
        let root = VirtualPath::from_string(&device_root_url("Pixel 8"));
        assert_eq!(
            root.parent(),
            Some(VirtualPath::Physical(PathBuf::from(DEVICES_ROOT_PATH)))
        );
    }

    /// 実列挙の子が不変条件を満たすこと（件数は環境依存なので主張しない）。
    #[test]
    fn enumerated_children_are_device_roots() {
        for item in build_devices_children() {
            assert_eq!(item.file_type, FileType::Directory);
            assert_eq!(item.path, PathBuf::from(device_root_url(&item.name)));
        }
    }
}
