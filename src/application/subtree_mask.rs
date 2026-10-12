//! ジョブ側のマスク照合（#2577）。保持スコープ（#2229）・条件付きコピー / 移動（#1451）・
//! 条件付き削除（#2240）・フォルダーサイズの「配下を絞る照合語」を、メタデータ条件
//! （`width:` / `height:` / `pages:` / `taken:` / `title:` / `artist:` / `album:`, #2572）も含めて
//! 評価する。
//!
//! [`ItemCondition::parse`] はメタデータ条件を落とす（値の読み取りに 1 件ごとの I/O が要る）ので、
//! ジョブ側で名前・サイズ・日付だけの照合をすると条件が黙って消える。ここではジョブ（COM 初期化済みの
//! ワーカースレッド）が 1 件ずつ [`RoleResolver`] で値を読んで評価する。
//!
//! # 安い条件を先に通す
//!
//! メタデータの読み取りは項目ごとにプロパティハンドラーが本文を開く I/O。名前・サイズ・日付・
//! 種類など読まずに判定できる条件（[`SubtreeMask::parse`] の `cheap`）を先に当て、落ちた項目では
//! リゾルバを呼ばない。
//!
//! # 読まない項目
//!
//! フォルダー・`..`・絶対パスでない項目・シェルで指せない異常名の項目は値を読まず、メタデータ条件
//! には不一致とする（検索 FS の `metadata_matches` と同じ規則）。相対パス（クラウドのフラット ID・
//! 書庫・SFTP の境界パス）を Win32 に渡すとカレントディレクトリ基準で別物を読み、末尾ピリオド等の
//! 異常名は正規化で別物（`a.jpg.` → `a.jpg`）を読むため。ローカル実体の無い起点ではメタデータ条件は
//! 0 件になる（一覧の即時フィルター・検索と同じ）。

use crate::application::item_condition::{ItemCondition, ItemConditionMatcher};
use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue};
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::item_metadata::MetadataSortValues;

/// マスクの解釈結果。メタデータを読まない部分（`cheap`）と、読む部分を含む完全な条件（`full`）を持つ。
pub struct SubtreeMask {
    /// メタデータ条件を落とした条件。読まずに判定できる。
    cheap: ItemCondition,
    /// メタデータ条件を含む完全な条件。メタデータ条件が無ければ `None`。
    full: Option<ItemCondition>,
}

impl SubtreeMask {
    pub fn parse(mask: &str) -> Self {
        let cheap = ItemCondition::parse(mask).condition;
        let full = Some(ItemCondition::parse_for_listing(mask).condition)
            .filter(ItemCondition::reads_metadata);
        Self { cheap, full }
    }

    /// 何も絞らないか（全ファイル一致）。
    pub fn is_empty(&self) -> bool {
        self.cheap.is_empty() && self.full.is_none()
    }

    /// 照合にメタデータの読み取りが要るか。
    pub fn reads_metadata(&self) -> bool {
        self.full.is_some()
    }

    /// 1 回の走査で使い回す照合器を組む（[`ItemCondition::matcher`] と同じ理由）。
    pub fn matcher<'a>(&'a self, resolver: &'a dyn RoleResolver) -> SubtreeMaskMatcher<'a> {
        SubtreeMaskMatcher {
            cheap: self.cheap.matcher(),
            full: self.full.as_ref().map(ItemCondition::matcher),
            resolver,
        }
    }
}

/// [`SubtreeMask::matcher`] で作る照合器。
pub struct SubtreeMaskMatcher<'a> {
    cheap: ItemConditionMatcher<'a>,
    full: Option<ItemConditionMatcher<'a>>,
    resolver: &'a dyn RoleResolver,
}

impl SubtreeMaskMatcher<'_> {
    /// 項目がマスクを満たすか。安い条件で落ちる項目ではリゾルバを呼ばない。
    pub fn matches(&self, item: &FileItem) -> bool {
        let name_lower = item.name.to_lowercase();
        if !self.cheap.matches(item, &name_lower) {
            return false;
        }
        let Some(full) = &self.full else {
            return true;
        };
        let values = self.read_metadata(item);
        full.matches_with_metadata(item, &name_lower, values.as_ref())
    }

    /// 読めない項目（上の「読まない項目」）と読み取りに失敗した項目は `None`。
    fn read_metadata(&self, item: &FileItem) -> Option<MetadataSortValues> {
        if item.is_dir()
            || item.file_type == FileType::ParentDir
            || !item.path.is_absolute()
            || crate::infrastructure::win32_path::has_shell_unaddressable_component(&item.path)
        {
            return None;
        }
        let role_item = RoleItem {
            index: 0,
            path: item.path.clone(),
            file_type: item.file_type,
            name: item.name.clone(),
            is_virtual: false,
            thumb_size: 0,
            entry_fs: None,
        };
        match self.resolver.resolve(&role_item, RoleKind::Metadata) {
            Ok(RoleValue::Metadata(Some(meta))) => Some(MetadataSortValues::from(meta)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::error::AppError;
    use crate::domain::item_metadata::ItemMetadata;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    /// パス → 幅の表を引く偽リゾルバ。呼ばれたパスを記録する。
    #[derive(Default)]
    struct FakeResolver {
        widths: HashMap<PathBuf, u32>,
        asked: Mutex<Vec<PathBuf>>,
    }

    impl RoleResolver for FakeResolver {
        fn resolve(&self, item: &RoleItem, _kind: RoleKind) -> Result<RoleValue, AppError> {
            self.asked.lock().unwrap().push(item.path.clone());
            let meta = self.widths.get(&item.path).map(|w| {
                Arc::new(ItemMetadata {
                    width: Some(*w),
                    ..Default::default()
                })
            });
            Ok(RoleValue::Metadata(meta))
        }
    }

    impl FakeResolver {
        fn calls(&self) -> usize {
            self.asked.lock().unwrap().len()
        }
    }

    fn file(path: &str) -> FileItem {
        let p = PathBuf::from(path);
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        FileItem::new(name, p, FileType::File, 1, None, 0)
    }

    #[test]
    fn cheap_conditions_short_circuit_before_reading() {
        let mut resolver = FakeResolver::default();
        resolver.widths.insert(PathBuf::from(r"C:\w\a.txt"), 4000);
        let mask = SubtreeMask::parse("*.jpg width:>1000");
        assert!(mask.reads_metadata());
        let matcher = mask.matcher(&resolver);
        assert!(!matcher.matches(&file(r"C:\w\a.txt")));
        assert_eq!(resolver.calls(), 0, "名前で落ちる項目では読まない");
    }

    #[test]
    fn unaddressable_or_relative_paths_never_read() {
        let mut resolver = FakeResolver::default();
        for p in ["folder/a.jpg", "https://example.com/a.jpg", r"C:\w\a.jpg."] {
            resolver.widths.insert(PathBuf::from(p), 4000);
        }
        let mask = SubtreeMask::parse("*.jpg* width:>1000");
        let matcher = mask.matcher(&resolver);
        assert!(!matcher.matches(&file("folder/a.jpg")));
        assert!(!matcher.matches(&file("https://example.com/a.jpg")));
        assert!(!matcher.matches(&file(r"C:\w\a.jpg.")));
        let mut dir = file(r"C:\w\d.jpg");
        dir.file_type = FileType::Directory;
        assert!(!matcher.matches(&dir));
        assert_eq!(resolver.calls(), 0);
    }

    #[test]
    fn metadata_values_decide_the_match() {
        let mut resolver = FakeResolver::default();
        resolver.widths.insert(PathBuf::from(r"C:\w\big.jpg"), 4000);
        resolver
            .widths
            .insert(PathBuf::from(r"C:\w\small.jpg"), 800);
        let mask = SubtreeMask::parse("*.jpg width:>1000");
        let matcher = mask.matcher(&resolver);
        assert!(matcher.matches(&file(r"C:\w\big.jpg")), "値あり一致");
        assert!(!matcher.matches(&file(r"C:\w\small.jpg")), "値あり不一致");
        assert!(!matcher.matches(&file(r"C:\w\none.jpg")), "値なしは不一致");

        // メタデータ条件の無いマスクは読まない。
        let before = resolver.calls();
        let plain = SubtreeMask::parse("*.jpg");
        assert!(!plain.reads_metadata());
        assert!(!plain.is_empty());
        let plain_matcher = plain.matcher(&resolver);
        assert!(plain_matcher.matches(&file(r"C:\w\none.jpg")));
        assert!(!plain_matcher.matches(&file(r"C:\w\none.png")));
        assert_eq!(resolver.calls(), before);
        assert!(SubtreeMask::parse("").is_empty());
    }
}
