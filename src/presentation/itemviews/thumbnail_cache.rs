//! ビュー側サムネイル LRU キャッシュ（#534 Phase 3）。
//!
//! 安定 ID（source index）→ 所有サムネイルハンドル（`Box<dyn ThumbBitmap>`）を LRU で保持し、
//! 容量超過・`set_model`（一覧差し替え）・`clear`（ビュー破棄）時に退避する。退避は `Box` の
//! drop に委ね、具体型（`GdiThumbBitmap`）の `Drop` が `DeleteObject` する。本キャッシュ自体は
//! GDI 非依存で、解放は `ThumbBitmap` 実装の `Drop` に集約される（テストはモック実装の drop
//! カウンタで退避を検証する）。
//!
//! アイコン解決の `icon_overrides`（安定 ID → iIcon）と対をなすビュー側スロットで、差分で表示
//! index がずれても安定 ID キーなので誤適用しない。実描画（グリッド/大アイコン）は #535。

use crate::application::roles_updater::ThumbBitmap;
use std::collections::HashMap;

/// 既定の保持上限（枚数）。96px 前後の HBITMAP を数百枚保持する程度のメモリ上限に相当する。
pub const DEFAULT_THUMBNAIL_CACHE_CAPACITY: usize = 256;

/// 安定 ID キーのサムネイル LRU キャッシュ。
pub struct ThumbnailCache {
    capacity: usize,
    entries: HashMap<usize, Box<dyn ThumbBitmap>>,
    /// 使用順（先頭＝最古 / 末尾＝最新）。容量は数百程度のため単純な `Vec` で O(n) 管理する。
    order: Vec<usize>,
}

impl ThumbnailCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: HashMap::new(),
            order: Vec::new(),
        }
    }

    /// 保持枚数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// `source_id` のサムネイルを格納する。既存キーは置き換え（旧ハンドルは drop で解放）、最新
    /// として扱う。容量超過時は最古のエントリを退避（drop で解放）する。
    pub fn insert(&mut self, source_id: usize, thumb: Box<dyn ThumbBitmap>) {
        if self.entries.insert(source_id, thumb).is_some() {
            // 既存キーの置き換え: 使用順から一旦外して末尾へ付け直す。
            self.order.retain(|&k| k != source_id);
        }
        self.order.push(source_id);
        self.evict_to_capacity();
    }

    /// `source_id` の生の `HBITMAP` ハンドル値（描画時に presentation 層で `HBITMAP` へ復元）。
    /// 読み取り専用で LRU 順序は変えない（実描画配線は #535 で touch を追加する余地を残す）。
    pub fn get_raw(&self, source_id: usize) -> Option<isize> {
        self.entries.get(&source_id).map(|t| t.hbitmap())
    }

    pub fn contains(&self, source_id: usize) -> bool {
        self.entries.contains_key(&source_id)
    }

    /// 1 件を退避する（drop で解放）。存在しなければ何もしない。
    pub fn remove(&mut self, source_id: usize) {
        if self.entries.remove(&source_id).is_some() {
            self.order.retain(|&k| k != source_id);
        }
    }

    /// 全件退避する（各 `Box` の drop で解放）。一覧差し替え・ビュー破棄時に呼ぶ。
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    fn evict_to_capacity(&mut self) {
        while self.entries.len() > self.capacity {
            // 最古（order 先頭）から退避する。
            let Some(oldest) = self.pop_oldest_present() else {
                break;
            };
            self.entries.remove(&oldest); // drop で解放
        }
    }

    /// `order` の先頭から、`entries` に実在する最古キーを 1 つ取り出す。
    fn pop_oldest_present(&mut self) -> Option<usize> {
        while !self.order.is_empty() {
            let k = self.order.remove(0);
            if self.entries.contains_key(&k) {
                return Some(k);
            }
        }
        None
    }
}

impl Default for ThumbnailCache {
    fn default() -> Self {
        Self::new(DEFAULT_THUMBNAIL_CACHE_CAPACITY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// GDI 非依存のテスト用サムネイル。drop 回数を共有カウンタで観測し、退避＝解放を検証する。
    #[derive(Debug)]
    struct MockThumb {
        id: isize,
        freed: Arc<AtomicUsize>,
    }

    impl ThumbBitmap for MockThumb {
        fn hbitmap(&self) -> isize {
            self.id
        }
    }

    impl Drop for MockThumb {
        fn drop(&mut self) {
            self.freed.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn mock(id: isize, freed: &Arc<AtomicUsize>) -> Box<dyn ThumbBitmap> {
        Box::new(MockThumb {
            id,
            freed: freed.clone(),
        })
    }

    #[test]
    fn eviction_frees_oldest_when_over_capacity() {
        let freed = Arc::new(AtomicUsize::new(0));
        let mut cache = ThumbnailCache::new(2);
        cache.insert(1, mock(101, &freed));
        cache.insert(2, mock(102, &freed));
        assert_eq!(freed.load(Ordering::SeqCst), 0);
        // 3 件目で最古（source_id=1）が退避され解放される。
        cache.insert(3, mock(103, &freed));
        assert_eq!(
            freed.load(Ordering::SeqCst),
            1,
            "one thumbnail must be freed"
        );
        assert!(!cache.contains(1), "oldest entry must be evicted");
        assert!(cache.contains(2));
        assert!(cache.contains(3));
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn reinsert_same_key_frees_previous_and_keeps_it_newest() {
        let freed = Arc::new(AtomicUsize::new(0));
        let mut cache = ThumbnailCache::new(2);
        cache.insert(1, mock(101, &freed));
        cache.insert(2, mock(102, &freed));
        // 同一キー 1 を上書き: 旧ハンドルが解放され、1 が最新になる。
        cache.insert(1, mock(111, &freed));
        assert_eq!(
            freed.load(Ordering::SeqCst),
            1,
            "previous handle freed on replace"
        );
        assert_eq!(cache.get_raw(1), Some(111));
        // 3 件目 3 を入れると、最新化された 1 ではなく最古の 2 が退避される。
        cache.insert(3, mock(103, &freed));
        assert!(cache.contains(1));
        assert!(
            !cache.contains(2),
            "2 is now the oldest and must be evicted"
        );
        assert!(cache.contains(3));
    }

    #[test]
    fn clear_frees_all_entries() {
        let freed = Arc::new(AtomicUsize::new(0));
        let mut cache = ThumbnailCache::new(8);
        cache.insert(1, mock(101, &freed));
        cache.insert(2, mock(102, &freed));
        cache.insert(3, mock(103, &freed));
        cache.clear();
        assert_eq!(
            freed.load(Ordering::SeqCst),
            3,
            "clear must free all handles"
        );
        assert!(cache.is_empty());
        assert_eq!(cache.get_raw(1), None);
    }

    #[test]
    fn remove_frees_single_entry() {
        let freed = Arc::new(AtomicUsize::new(0));
        let mut cache = ThumbnailCache::new(8);
        cache.insert(1, mock(101, &freed));
        cache.insert(2, mock(102, &freed));
        cache.remove(1);
        assert_eq!(freed.load(Ordering::SeqCst), 1);
        assert!(!cache.contains(1));
        assert!(cache.contains(2));
    }

    #[test]
    fn get_raw_returns_stored_handle() {
        let freed = Arc::new(AtomicUsize::new(0));
        let mut cache = ThumbnailCache::new(8);
        cache.insert(42, mock(0xABCD, &freed));
        assert_eq!(cache.get_raw(42), Some(0xABCD));
        assert_eq!(cache.get_raw(99), None);
    }
}
