//! 列挙時の可視性の規則（#835 隠し属性 + #1457 常時非表示パターン）。
//!
//! domain に置くのは、再帰する列挙（検索・平坦化、#2338）が [`ListingSink`](crate::domain::file_system::ListingSink)
//! 経由で同じ規則を受け取るため——行を表示から落とすだけでは、規則を知らない FS が
//! 隠しフォルダーの配下へ降りて中身を一覧に出してしまう。適用口・解決材料
//! （[`VisibilitySource`](crate::application::visibility_filter::VisibilitySource)）は
//! application 層に残す。

use crate::domain::FileItem;
use crate::domain::file_system::FileType;
use crate::domain::name_matcher::NameMatcher;
use std::sync::Arc;

/// 列挙フィルタ一式。
#[derive(Clone, Default)]
pub struct VisibilityFilter {
    /// 隠し属性（`FILE_ATTRIBUTE_HIDDEN`）の項目を表示するか（#835）。
    pub show_hidden: bool,
    /// 常時非表示パターン（#1457）。`None` は「パターン無し／一時解除中」。
    pub hide: Option<Arc<NameMatcher>>,
}

impl VisibilityFilter {
    /// `item` を一覧に含めるか。
    pub fn admits(&self, item: &FileItem) -> bool {
        if item.file_type == FileType::ParentDir {
            // `..` は移動導線なので消さない。
            return true;
        }
        if !self.show_hidden && item.is_hidden() {
            return false;
        }
        if let Some(m) = &self.hide {
            let lower = item.name.to_lowercase();
            if m.matches(&item.name, &lower) {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const HIDDEN: u32 = 0x2;

    fn mk(name: &str, file_type: FileType, attrs: u32) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\dir\\{name}")),
            file_type,
            0,
            None,
            attrs,
        )
    }

    #[test]
    fn parent_dir_is_always_admitted() {
        let filter = VisibilityFilter {
            show_hidden: false,
            hide: NameMatcher::parse_masks("*").map(Arc::new),
        };
        assert!(filter.admits(&mk("..", FileType::ParentDir, 0)));
    }

    #[test]
    fn hidden_attribute_and_patterns_are_independent() {
        let hide = NameMatcher::parse_masks("thumbs.db").map(Arc::new);

        // show_hidden = true でも hide パターン一致は落ちる。
        let filter = VisibilityFilter {
            show_hidden: true,
            hide: hide.clone(),
        };
        assert!(
            !filter.admits(&mk("Thumbs.db", FileType::File, 0)),
            "大小文字を無視して一致するはず"
        );
        assert!(filter.admits(&mk("secret.txt", FileType::File, HIDDEN)));

        // hide = None かつ show_hidden = false なら隠し属性だけ落ちる。
        let filter = VisibilityFilter {
            show_hidden: false,
            hide: None,
        };
        assert!(!filter.admits(&mk("secret.txt", FileType::File, HIDDEN)));
        assert!(filter.admits(&mk("visible.txt", FileType::File, 0)));
    }
}
