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

    /// `source_id` のサムネイルを格納し、容量超過で退避したキー（LRU の最古）を返す。既存キーは
    /// 置き換え（旧ハンドルは drop で解放）、最新として扱う。退避されたキーは呼び出し側で解決層の
    /// `resolved` から外し、再可視化時に再投入できるようにする（#534 PR レビュー指摘）。
    #[must_use]
    pub fn insert(&mut self, source_id: usize, thumb: Box<dyn ThumbBitmap>) -> Vec<usize> {
        // 既存キーなら旧ハンドルは戻り値（無視）の drop で解放される。
        self.entries.insert(source_id, thumb);
        self.touch(source_id);
        self.evict_to_capacity()
    }

    /// `source_id` の生の `HBITMAP` ハンドル値（描画時に presentation 層で `HBITMAP` へ復元）。
    /// 参照したキーを最新（MRU）へ移し、退避順を真の LRU にする（直前まで表示に使っていた画像を
    /// 先に退避しないため, #534）。
    pub fn get_raw(&mut self, source_id: usize) -> Option<isize> {
        let raw = self.entries.get(&source_id).map(|t| t.hbitmap())?;
        self.touch(source_id);
        Some(raw)
    }

    /// `source_id` の生の `HBITMAP` ハンドル値を **LRU 順を変えずに** 参照する（#535）。描画は
    /// 可視範囲を毎フレーム引くため、描画のたびに touch すると使用順が描画順に支配され真の LRU で
    /// なくなる。描画（`WM_PAINT`）からはこちらを使い、実利用点（生成直後の格納等）でのみ
    /// [`Self::get_raw`] で touch する。
    pub fn peek_raw(&self, source_id: usize) -> Option<isize> {
        self.entries.get(&source_id).map(|t| t.hbitmap())
    }

    /// 参照済みキーを使用順の末尾（最新）へ移動する。
    fn touch(&mut self, source_id: usize) {
        self.order.retain(|&k| k != source_id);
        self.order.push(source_id);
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

    /// 全件退避し（各 `Box` の drop で解放）、退避したキーを返す。一覧差し替え・ビュー破棄・
    /// アイコンサイズ変更（#883）時に呼ぶ。
    ///
    /// 戻り値が要るのはアイコンサイズ変更の経路だけ（解決層で未解決へ戻し、新しい要求サイズで
    /// 再投入する）。一覧差し替えとビュー破棄は解決層側も作り直す/捨てるため無視してよい。
    pub fn clear(&mut self) -> Vec<usize> {
        self.order.clear();
        self.entries.drain().map(|(k, _)| k).collect()
    }

    /// 容量まで退避し、退避したキー（最古から順）を返す。
    fn evict_to_capacity(&mut self) -> Vec<usize> {
        let mut evicted = Vec::new();
        while self.entries.len() > self.capacity {
            // 最古（order 先頭）から退避する。
            let Some(oldest) = self.pop_oldest_present() else {
                break;
            };
            self.entries.remove(&oldest); // drop で解放
            evicted.push(oldest);
        }
        evicted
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
    fn eviction_frees_oldest_and_reports_evicted_key() {
        let freed = Arc::new(AtomicUsize::new(0));
        let mut cache = ThumbnailCache::new(2);
        assert!(cache.insert(1, mock(101, &freed)).is_empty());
        assert!(cache.insert(2, mock(102, &freed)).is_empty());
        assert_eq!(freed.load(Ordering::SeqCst), 0);
        // 3 件目で最古（source_id=1）が退避され解放され、退避キーが返る。
        let evicted = cache.insert(3, mock(103, &freed));
        assert_eq!(evicted, vec![1], "insert must report the evicted key");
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

    /// `clear` は全ハンドルを解放したうえで、**解放したキーを返す**（#883）。
    ///
    /// アイコンサイズ変更はこの戻り値で解決層の `resolved` を巻き戻す。ここが空のままだと、
    /// 旧サイズのサムネイルを捨てたのに解決層は「解決済み」と思い続け、新サイズの生成が二度と
    /// 投入されず、プレースホルダーのアイコンのまま残る。
    #[test]
    fn clear_frees_everything_and_reports_the_dropped_keys() {
        let freed = Arc::new(AtomicUsize::new(0));
        let mut cache = ThumbnailCache::new(8);
        let _ = cache.insert(1, mock(101, &freed));
        let _ = cache.insert(5, mock(105, &freed));
        let _ = cache.insert(9, mock(109, &freed));

        let mut dropped = cache.clear();
        dropped.sort_unstable();
        assert_eq!(
            dropped,
            vec![1, 5, 9],
            "clear must report every dropped key"
        );
        assert_eq!(freed.load(Ordering::SeqCst), 3, "all handles must be freed");
        assert!(cache.is_empty());
        // 空のキャッシュを clear しても壊れず、返すキーも無い。
        assert!(cache.clear().is_empty());
    }

    #[test]
    fn reinsert_same_key_frees_previous_and_keeps_it_newest() {
        let freed = Arc::new(AtomicUsize::new(0));
        let mut cache = ThumbnailCache::new(2);
        let _ = cache.insert(1, mock(101, &freed));
        let _ = cache.insert(2, mock(102, &freed));
        // 同一キー 1 を上書き: 旧ハンドルが解放され、1 が最新になる。上書きは退避を生まない。
        assert!(cache.insert(1, mock(111, &freed)).is_empty());
        assert_eq!(
            freed.load(Ordering::SeqCst),
            1,
            "previous handle freed on replace"
        );
        assert_eq!(cache.get_raw(1), Some(111));
        // 3 件目 3 を入れると、最新化された 1 ではなく最古の 2 が退避される。
        assert_eq!(cache.insert(3, mock(103, &freed)), vec![2]);
        assert!(cache.contains(1));
        assert!(
            !cache.contains(2),
            "2 is now the oldest and must be evicted"
        );
        assert!(cache.contains(3));
    }

    #[test]
    fn get_raw_touch_makes_it_true_lru() {
        // get_raw で参照したキーは最新化され、次の退避対象から外れる（FIFO ではなく LRU）。
        let freed = Arc::new(AtomicUsize::new(0));
        let mut cache = ThumbnailCache::new(2);
        let _ = cache.insert(1, mock(101, &freed));
        let _ = cache.insert(2, mock(102, &freed));
        // 最古の 1 を参照して最新化する。
        assert_eq!(cache.get_raw(1), Some(101));
        // 3 を入れると、FIFO なら 1 が退避されるが、LRU touch 後は最古の 2 が退避される。
        let evicted = cache.insert(3, mock(103, &freed));
        assert_eq!(evicted, vec![2], "touched key must survive eviction");
        assert!(cache.contains(1));
        assert!(!cache.contains(2));
        assert!(cache.contains(3));
    }

    #[test]
    fn clear_frees_all_entries() {
        let freed = Arc::new(AtomicUsize::new(0));
        let mut cache = ThumbnailCache::new(8);
        let _ = cache.insert(1, mock(101, &freed));
        let _ = cache.insert(2, mock(102, &freed));
        let _ = cache.insert(3, mock(103, &freed));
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
        let _ = cache.insert(1, mock(101, &freed));
        let _ = cache.insert(2, mock(102, &freed));
        cache.remove(1);
        assert_eq!(freed.load(Ordering::SeqCst), 1);
        assert!(!cache.contains(1));
        assert!(cache.contains(2));
    }

    #[test]
    fn get_raw_returns_stored_handle() {
        let freed = Arc::new(AtomicUsize::new(0));
        let mut cache = ThumbnailCache::new(8);
        let _ = cache.insert(42, mock(0xABCD, &freed));
        assert_eq!(cache.get_raw(42), Some(0xABCD));
        assert_eq!(cache.get_raw(99), None);
    }
}
