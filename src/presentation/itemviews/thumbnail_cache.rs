//! View-side thumbnail LRU cache (#534 Phase 3).
//!
//! Holds stable ID (source index) → owned thumbnail handle (`Box<dyn ThumbBitmap>`) in an LRU, and
//! evicts on capacity overflow, `set_model` (list replacement) and `clear` (view destruction).
//! Eviction is left to the drop of the `Box`, and the `Drop` of the concrete type
//! (`GdiThumbBitmap`) calls `DeleteObject`. The cache itself is GDI-independent, and freeing is
//! concentrated in the `Drop` of the `ThumbBitmap` implementation (tests verify eviction with the
//! drop counter of a mock implementation).
//!
//! It is the view-side slot paired with `icon_overrides` (stable ID → iIcon) of icon resolution;
//! because the key is the stable ID, it is not misapplied even when the display index shifts in a
//! differential update. The actual drawing (grid / large icons) is #535.

use crate::application::roles_updater::ThumbBitmap;
use std::collections::HashMap;

/// Default retention limit (number of thumbnails). It corresponds to a memory cap of holding a few
/// hundred HBITMAPs of around 96px.
pub const DEFAULT_THUMBNAIL_CACHE_CAPACITY: usize = 256;

/// Thumbnail LRU cache keyed by stable ID.
pub struct ThumbnailCache {
    capacity: usize,
    entries: HashMap<usize, Box<dyn ThumbBitmap>>,
    /// Use order (front = oldest / back = newest). The capacity is a few hundred, so it is
    /// managed in O(n) with a plain `Vec`.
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

    /// Number of thumbnails held.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Stores the thumbnail of `source_id` and returns the keys evicted on capacity overflow (the
    /// oldest in the LRU). An existing key is replaced (the old handle is freed by drop) and
    /// treated as the newest. The caller removes the evicted keys from `resolved` of the
    /// resolution layer so they can be re-posted when they become visible again (#534 PR review
    /// finding).
    #[must_use]
    pub fn insert(&mut self, source_id: usize, thumb: Box<dyn ThumbBitmap>) -> Vec<usize> {
        // For an existing key, the old handle is freed by the drop of the (ignored) return value.
        self.entries.insert(source_id, thumb);
        self.touch(source_id);
        self.evict_to_capacity()
    }

    /// The raw `HBITMAP` handle value of `source_id` (restored to an `HBITMAP` in the presentation
    /// layer at draw time). Moves the referenced key to the newest (MRU) so that the eviction order
    /// is a true LRU (so that an image that was used for display until just now is not evicted
    /// first, #534).
    pub fn get_raw(&mut self, source_id: usize) -> Option<isize> {
        let raw = self.entries.get(&source_id).map(|t| t.hbitmap())?;
        self.touch(source_id);
        Some(raw)
    }

    /// Looks up the raw `HBITMAP` handle value of `source_id` **without changing the LRU order**
    /// (#535). Drawing looks up the visible range every frame, so touching at every draw would let
    /// the draw order dominate the use order and it would no longer be a true LRU. Drawing
    /// (`WM_PAINT`) uses this one, and touches with [`Self::get_raw`] only at points of real use
    /// (such as storing right after creation).
    pub fn peek_raw(&self, source_id: usize) -> Option<isize> {
        self.entries.get(&source_id).map(|t| t.hbitmap())
    }

    /// Moves a referenced key to the back of the use order (newest).
    fn touch(&mut self, source_id: usize) {
        self.order.retain(|&k| k != source_id);
        self.order.push(source_id);
    }

    pub fn contains(&self, source_id: usize) -> bool {
        self.entries.contains_key(&source_id)
    }

    /// Evicts one entry (freed by drop). Does nothing if it does not exist.
    pub fn remove(&mut self, source_id: usize) {
        if self.entries.remove(&source_id).is_some() {
            self.order.retain(|&k| k != source_id);
        }
    }

    /// Evicts all entries (freed by the drop of each `Box`) and returns the evicted keys. Called on
    /// list replacement, view destruction and icon size change (#883).
    ///
    /// Only the icon size change route needs the return value (the resolution layer sets them back
    /// to unresolved and re-posts them with the new requested size). List replacement and view
    /// destruction may ignore it because the resolution layer is also rebuilt / discarded.
    pub fn clear(&mut self) -> Vec<usize> {
        self.order.clear();
        self.entries.drain().map(|(k, _)| k).collect()
    }

    /// Evicts down to the capacity and returns the evicted keys (oldest first).
    fn evict_to_capacity(&mut self) -> Vec<usize> {
        let mut evicted = Vec::new();
        while self.entries.len() > self.capacity {
            // Evict from the oldest (the front of order).
            let Some(oldest) = self.pop_oldest_present() else {
                break;
            };
            self.entries.remove(&oldest); // freed by drop
            evicted.push(oldest);
        }
        evicted
    }

    /// Takes one oldest key that actually exists in `entries`, from the front of `order`.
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

    /// A GDI-independent thumbnail for tests. The number of drops is observed with a shared
    /// counter to verify that eviction = freeing.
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
        // On the third entry, the oldest (source_id=1) is evicted and freed, and the evicted key is
        // returned.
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

    /// `clear` frees all handles and then **returns the freed keys** (#883).
    ///
    /// An icon size change rolls back `resolved` of the resolution layer with this return value. If
    /// it stayed empty, the old-size thumbnails would be discarded but the resolution layer would
    /// keep thinking they are "resolved", so creation at the new size would never be posted and the
    /// placeholder icon would remain.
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
        // Clearing an empty cache does not break, and there are no keys to return either.
        assert!(cache.clear().is_empty());
    }

    #[test]
    fn reinsert_same_key_frees_previous_and_keeps_it_newest() {
        let freed = Arc::new(AtomicUsize::new(0));
        let mut cache = ThumbnailCache::new(2);
        let _ = cache.insert(1, mock(101, &freed));
        let _ = cache.insert(2, mock(102, &freed));
        // Overwrite the same key 1: the old handle is freed and 1 becomes the newest. Overwriting
        // produces no eviction.
        assert!(cache.insert(1, mock(111, &freed)).is_empty());
        assert_eq!(
            freed.load(Ordering::SeqCst),
            1,
            "previous handle freed on replace"
        );
        assert_eq!(cache.get_raw(1), Some(111));
        // Adding a third entry 3 evicts the oldest 2, not the refreshed 1.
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
        // A key referenced by get_raw is refreshed and leaves the next eviction target (LRU, not
        // FIFO).
        let freed = Arc::new(AtomicUsize::new(0));
        let mut cache = ThumbnailCache::new(2);
        let _ = cache.insert(1, mock(101, &freed));
        let _ = cache.insert(2, mock(102, &freed));
        // Reference the oldest, 1, to refresh it.
        assert_eq!(cache.get_raw(1), Some(101));
        // Adding 3 would evict 1 under FIFO, but after the LRU touch the oldest, 2, is evicted.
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
