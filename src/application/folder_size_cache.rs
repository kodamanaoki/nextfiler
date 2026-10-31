//! Persistent cache of folder sizes (#1415).
//!
//! [`folder_size::measure_tree`](super::folder_size::measure_tree) enumerates the items below again
//! every time. Repeating a computation that can take tens of seconds over a network on every
//! startup and every time the same folder is reopened is very wasteful. Here the computed results
//! are held as an in-memory table **shared by all windows in the process**, and together with
//! saving the settings (`save_config`, which is called at exit and also at the turning points of
//! operations that write the settings back) they are written to disk through
//! `infrastructure::folder_size_cache_repository` only when there was a change (in a file separate
//! from `config.toml`, like `tags.toml` / `tab_sets.toml`).
//!
//! # Key
//!
//! A location is held as the string of the canonical URL made by
//! [`crate::application::navigator::item_location::canonical_url_of`] (the same representation as
//! tab decorations and cursor memory). **Matching** folds differences in letter case with
//! [`crate::domain::virtual_path::location_match_key`] (#2302) — local paths do not distinguish
//! case, so a result computed for `C:\Work` should be retrievable from `c:\work` too, and
//! conversely comparing the keys as they are would make separate entries for the same place. The
//! stored `url` field keeps the original spelling (for display and export).
//!
//! # Three layers against staleness
//!
//! A folder size is a number that can become stale from the moment it is computed, and it keeps
//! being used with no guarantee of correctness. The means of detection are limited, and **the main
//! player is the display of 3**:
//!
//! 1. **mtime matching** ([`FolderSizeCache::lookup`]). The folder's own `last_modified` at the
//!    time of computation is stored with it, and when looking up, if it differs from the current
//!    value the list holds, the entry is discarded and `None` is returned. If either is `None` (an
//!    FS that cannot provide it), no matching is done. **It is almost ineffective on a local NTFS**
//!    (measured in the in-app verification of #1415): even if something is written inside a child
//!    folder, the modification time of the child that appears when the parent is enumerated
//!    (`FindFirstFileW`) stays old, and a new value is returned only when the folder is stat-ed
//!    directly. This matching, which compares values of the list with each other, works only on an
//!    FS where the list value itself moves. It does no harm, so it is kept. **For local
//!    (`Physical`) the stored mtime is not the value of the list but the value that `FolderSizeJob`
//!    stat-ed directly before the computation** (#2327.
//!    [`crate::application::folder_size::FolderSizeTarget::modified`]). **What actually detects
//!    staleness locally is the direct stat in the background** (#2327, the caller
//!    `FolderSizeController::begin_stale_check`): only the rows that hit are stat-ed directly
//!    outside the UI thread, and if they differ from the record they are removed with
//!    [`FolderSizeCache::invalidate_if_unchanged`] and the `≈` of the display is removed too. What
//!    it can tell is changes up to directly under the folder (changes in grandchildren and below do
//!    not move the folder's own mtime).
//! 2. **Invalidation by watching** ([`FolderSizeCache::invalidate_with_ancestors`] /
//!    [`FolderSizeCache::invalidate_subtree`]). When the watch on the displayed folder sees a
//!    change, it invalidates that folder, its ancestors, and the changed child (with everything
//!    below it). The watch is non-recursive, so **only changes directly under the displayed folder
//!    arrive** (a write to a grandchild or below is not notified even as a change of the child
//!    folder. Measured).
//! 3. **Showing the value as "the value at computation time" in the display** (the caller). Changes
//!    that slip through 1 and 2 happen normally, so a value restored from the cache is always shown
//!    in a form that can be told apart from "a value measured on the spot" (a dimmed color in the
//!    size column and `≈`).
//!
//! # What is not stored
//!
//! A result for which [`FolderSizeTotals::is_partial`] is true (there is a branch that could not be
//! read, or a reparse point was skipped) is not recorded. If a partial total were persisted as a
//! "settled value", the next time the same place is opened the number alone would be restored while
//! the information of the caveat (what could not be read) is lost. In addition to the caller
//! excluding computations with a mask, `record` itself rejects it here (the last line of defense
//! against a caller's leak in narrowing).
//!
//! # Limit
//!
//! When [`MAX_ENTRIES`] is exceeded, entries are discarded from the one whose `measured_at` is
//! oldest (LRU-like. But a lookup does not rejuvenate an entry — it is "the time of the last
//! computation" and not "the time of last use", so a folder that is opened often but not recomputed
//! is not preferentially kept).

use crate::application::folder_size::FolderSizeTotals;
use crate::domain::virtual_path::{VirtualPath, location_match_key};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// Upper limit of the number of entries held. When exceeded, they are discarded in order of oldest
/// `measured_at`.
pub const MAX_ENTRIES: usize = 4096;

/// One cache entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderSizeCacheEntry {
    /// Canonical URL (original spelling). Used for display and export.
    pub url: String,
    pub bytes: u64,
    pub files: usize,
    pub dirs: usize,
    /// Time of computation (UNIX seconds).
    pub measured_at: u64,
    /// The folder's own `last_modified` at the time of computation (UNIX seconds). `None` on an FS
    /// that cannot provide it.
    pub modified: Option<u64>,
}

/// The folder size cache shared by all windows in the process. It holds a [`Mutex`] inside so that
/// it can be operated with `&self` (it can be touched from several windows and several jobs at the
/// same time).
pub struct FolderSizeCache {
    /// The key is [`location_match_key`].
    inner: Mutex<HashMap<String, FolderSizeCacheEntry>>,
    /// Whether there was a change after the previous save. A mark for limiting the save at exit to
    /// "only when there was a change".
    dirty: AtomicBool,
}

impl Default for FolderSizeCache {
    fn default() -> Self {
        Self::new()
    }
}

impl FolderSizeCache {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            dirty: AtomicBool::new(false),
        }
    }

    /// Poison recovery of the lock. Even if another thread panics while holding the lock, it suits
    /// the "can be rebuilt" nature of the cache for it not to disappear (better than failing every
    /// time because it can be neither read nor written).
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, FolderSizeCacheEntry>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// At startup, replaces everything with the content loaded from the repository. If it exceeds
    /// the limit, it is thinned down to [`MAX_ENTRIES`] (in order of newest `measured_at`). Since
    /// it is right after loading, `dirty` is not set.
    pub fn load(&self, entries: Vec<FolderSizeCacheEntry>) {
        let mut map: HashMap<String, FolderSizeCacheEntry> = HashMap::new();
        for entry in entries {
            let key = location_match_key(&entry.url);
            map.insert(key, entry);
        }
        evict_to(&mut map, MAX_ENTRIES);
        *self.lock() = map;
        self.dirty.store(false, Ordering::Relaxed);
    }

    /// Takes out all entries for saving. In descending order of `measured_at` (newest first) — ties
    /// are made stable by ascending key string (so that the order does not fluctuate at each save
    /// and produce a meaningless diff).
    pub fn snapshot(&self) -> Vec<FolderSizeCacheEntry> {
        let map = self.lock();
        let mut entries: Vec<(&String, &FolderSizeCacheEntry)> = map.iter().collect();
        entries
            .sort_by(|(ka, a), (kb, b)| b.measured_at.cmp(&a.measured_at).then_with(|| ka.cmp(kb)));
        entries.into_iter().map(|(_, v)| v.clone()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// Returns `true` if there was a change since the previous call, and lowers the mark. For
    /// deciding whether the save at exit is needed.
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::Relaxed)
    }

    /// Sets `dirty` again when a save fails. So that
    /// it can be retried at the next chance to save (the next exit or the next change).
    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// Records a computation result. If `totals` is partial ([`FolderSizeTotals::is_partial`]) it
    /// does nothing and returns `false` (the module doc "What is not stored"). If another entry
    /// already exists with a spelling that differs in case, it is removed and replaced with this
    /// spelling (to prevent the same place from becoming 2 entries).
    pub fn record(
        &self,
        url: &str,
        totals: FolderSizeTotals,
        modified: Option<SystemTime>,
        now: SystemTime,
    ) -> bool {
        if totals.is_partial() {
            return false;
        }
        let key = location_match_key(url);
        let entry = FolderSizeCacheEntry {
            url: url.to_string(),
            bytes: totals.bytes,
            files: totals.files,
            dirs: totals.dirs,
            measured_at: to_unix_secs(now),
            modified: modified.map(to_unix_secs),
        };
        let mut map = self.lock();
        // Thin out and then insert. If inserted and then thinned, among entries recorded in the
        // same second (the multiple targets measured in one computation have the same `now`), the
        // one just inserted can be discarded.
        map.remove(&key);
        evict_to(&mut map, MAX_ENTRIES - 1);
        map.insert(key, entry);
        drop(map);
        self.dirty.store(true, Ordering::Relaxed);
        true
    }

    /// Looks up a record. `row_modified` is the `last_modified` of that folder itself that the
    /// current list holds.
    ///
    /// If the stored `modified` and `row_modified` are **both** `Some` and differ, that entry is
    /// deleted and `None` is returned (it must be measured again). If either is `None` (an FS that
    /// cannot provide the mtime, some cloud ones, etc.), matching is impossible, so the cached
    /// value is returned as it is.
    pub fn lookup(
        &self,
        url: &str,
        row_modified: Option<SystemTime>,
    ) -> Option<FolderSizeCacheEntry> {
        let key = location_match_key(url);
        let mut map = self.lock();
        let entry = map.get(&key)?;
        if let (Some(saved), Some(row)) = (entry.modified, row_modified)
            && saved != to_unix_secs(row)
        {
            map.remove(&key);
            drop(map);
            self.dirty.store(true, Ordering::Relaxed);
            return None;
        }
        Some(entry.clone())
    }

    /// Deletes the entries of `path` itself and all its ancestors. Because a change below also
    /// affects the totals of the ancestors.
    pub fn invalidate_with_ancestors(&self, path: &VirtualPath) {
        let mut map = self.lock();
        let removed_any = remove_with_ancestors(&mut map, path);
        drop(map);
        if removed_any {
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    /// Used when staleness is found by the background stat (#2327). Only when an entry for `url`
    /// exists and its `modified` and `measured_at` **both** match `checked` (the record looked up
    /// for the check), it deletes that entry and its ancestors and returns `true`. If they do not
    /// match (another job measured again during the check and replaced it with a new record) or it
    /// does not exist, it does nothing and returns `false` — a conditional deletion so that a new
    /// record measured again after the check is not erased by an old check result.
    pub fn invalidate_if_unchanged(&self, url: &str, checked: &FolderSizeCacheEntry) -> bool {
        let key = location_match_key(url);
        let mut map = self.lock();
        let still_unchanged = match map.get(&key) {
            Some(entry) => {
                entry.modified == checked.modified && entry.measured_at == checked.measured_at
            }
            None => false,
        };
        if !still_unchanged {
            return false;
        }
        let path = VirtualPath::from_string(url);
        let removed_any = remove_with_ancestors(&mut map, &path);
        drop(map);
        if removed_any {
            self.dirty.store(true, Ordering::Relaxed);
        }
        true
    }

    /// Deletes the entries of `path` itself and everything below it (the ancestors are not touched.
    /// Invalidating the ancestors is called in combination with
    /// [`invalidate_with_ancestors`](Self::invalidate_with_ancestors)).
    ///
    /// "Below" is decided by the delimiter unit of the canonical URL. With a plain string prefix
    /// match, `C:/a` would treat even `C:/ab` as below it, so only entries that start with `<key>/`
    /// are regarded as below.
    pub fn invalidate_subtree(&self, path: &VirtualPath) {
        let key = location_match_key(&path.to_canonical_url());
        // The canonical URL of a drive root ends with a delimiter, `file:///C:/`. Adding one more
        // there gives `file:///c://`, and nothing below matches by prefix.
        let prefix = if key.ends_with('/') {
            key.clone()
        } else {
            format!("{key}/")
        };
        let mut removed_any = false;
        let mut map = self.lock();
        if map.remove(&key).is_some() {
            removed_any = true;
        }
        let before = map.len();
        map.retain(|k, _| !k.starts_with(&prefix));
        if map.len() != before {
            removed_any = true;
        }
        drop(map);
        if removed_any {
            self.dirty.store(true, Ordering::Relaxed);
        }
    }
}

/// Deletes the entries of `path` itself and all its ancestors from `map`. Returns `true` if even
/// one was removed. Shared by [`FolderSizeCache::invalidate_with_ancestors`] and
/// [`FolderSizeCache::invalidate_if_unchanged`].
fn remove_with_ancestors(
    map: &mut HashMap<String, FolderSizeCacheEntry>,
    path: &VirtualPath,
) -> bool {
    let mut removed_any = false;
    let mut current = Some(path.clone());
    while let Some(p) = current {
        let key = location_match_key(&p.to_canonical_url());
        if map.remove(&key).is_some() {
            removed_any = true;
        }
        current = p.parent();
    }
    removed_any
}

/// Keeps only the `limit` entries with the newest `measured_at`. Ties in time are decided by key
/// order (leaving it to the iteration order of `HashMap` would change which ones remain from run to
/// run).
fn evict_to(map: &mut HashMap<String, FolderSizeCacheEntry>, limit: usize) {
    if map.len() <= limit {
        return;
    }
    let mut keys: Vec<(String, u64)> = map
        .iter()
        .map(|(k, v)| (k.clone(), v.measured_at))
        .collect();
    // Sort in ascending (oldest first) order and cut the excess from the front.
    keys.sort_by(|(ka, a), (kb, b)| a.cmp(b).then_with(|| ka.cmp(kb)));
    let excess = keys.len() - limit;
    for (key, _) in keys.into_iter().take(excess) {
        map.remove(&key);
    }
}

/// Rounding to the same second as the records (`measured_at` / `modified`). The comparison of the
/// background check (#2327) uses the same rounding too (changing only one side would disagree with
/// the matching of `lookup`).
pub(crate) fn to_unix_secs(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    fn totals(bytes: u64) -> FolderSizeTotals {
        FolderSizeTotals {
            bytes,
            files: 1,
            dirs: 0,
            unreadable: 0,
            skipped_links: 0,
            ..Default::default()
        }
    }

    fn partial_totals(bytes: u64) -> FolderSizeTotals {
        FolderSizeTotals {
            bytes,
            files: 1,
            dirs: 0,
            unreadable: 1,
            skipped_links: 0,
            ..Default::default()
        }
    }

    fn vpath(path: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(path))
    }

    fn secs(n: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(n)
    }

    /// Differences in letter case can be looked up as the same place.
    #[test]
    fn lookup_is_case_insensitive_for_file_urls() {
        let cache = FolderSizeCache::new();
        let recorded = vpath(r"C:\Work").to_canonical_url();
        assert!(cache.record(&recorded, totals(100), None, secs(1000)));

        let queried = vpath(r"C:\work").to_canonical_url();
        let found = cache
            .lookup(&queried, None)
            .expect("it should be retrievable even with a different case");
        assert_eq!(found.bytes, 100);
    }

    /// Recording again with a spelling that differs in case does not grow to 2 entries but is
    /// replaced with this spelling.
    #[test]
    fn record_replaces_a_differently_cased_key() {
        let cache = FolderSizeCache::new();
        let upper = vpath(r"C:\Work").to_canonical_url();
        let lower = vpath(r"C:\work").to_canonical_url();

        assert!(cache.record(&upper, totals(100), None, secs(1000)));
        assert!(cache.record(&lower, totals(200), None, secs(2000)));

        let snapshot = cache.snapshot();
        assert_eq!(
            snapshot.len(),
            1,
            "the same place stays one entry: {snapshot:?}"
        );
        assert_eq!(
            snapshot[0].url, lower,
            "the spelling should be updated to the latest record"
        );
        assert_eq!(snapshot[0].bytes, 200);
    }

    /// If the mtime at save and the mtime the list currently holds differ, that entry is discarded
    /// and `None` is returned.
    #[test]
    fn mtime_mismatch_drops_the_entry() {
        let cache = FolderSizeCache::new();
        let url = vpath(r"C:\Work").to_canonical_url();
        cache.record(&url, totals(100), Some(secs(500)), secs(1000));

        assert_eq!(
            cache.lookup(&url, Some(secs(600))),
            None,
            "it should be discarded because the mtime differs"
        );
        assert_eq!(
            cache.lookup(&url, Some(secs(600))),
            None,
            "it is already gone, so None even if looked up again"
        );
        assert!(
            cache.is_empty(),
            "the mismatching entry should have been deleted"
        );
    }

    /// When either mtime cannot be obtained (`None`), no matching is done and it is returned as it
    /// is.
    #[test]
    fn missing_mtime_on_either_side_is_not_compared() {
        let cache = FolderSizeCache::new();
        let url = vpath(r"C:\Work").to_canonical_url();

        // There is no mtime at save.
        cache.record(&url, totals(100), None, secs(1000));
        assert_eq!(
            cache.lookup(&url, Some(secs(9999))).map(|e| e.bytes),
            Some(100),
            "if the saved side has no mtime, it should be returned without matching"
        );

        // There is an mtime at save, but the side that looks up does not pass one.
        let url2 = vpath(r"C:\Other").to_canonical_url();
        cache.record(&url2, totals(200), Some(secs(500)), secs(1000));
        assert_eq!(
            cache.lookup(&url2, None).map(|e| e.bytes),
            Some(200),
            "if the looking-up side has no mtime, it should be returned without matching"
        );
    }

    /// A partial result (there is a branch that could not be read, etc.) is not recorded.
    #[test]
    fn partial_totals_are_not_recorded() {
        let cache = FolderSizeCache::new();
        let url = vpath(r"C:\Work").to_canonical_url();

        assert!(!cache.record(&url, partial_totals(100), None, secs(1000)));
        assert!(cache.is_empty());
        assert!(!cache.take_dirty(), "nothing changed, so dirty is not set");
    }

    /// When the limit is exceeded, entries are discarded from the one with the oldest
    /// `measured_at`.
    #[test]
    fn eviction_drops_the_oldest() {
        let cache = FolderSizeCache::new();
        for i in 0..MAX_ENTRIES {
            let url = vpath(&format!(r"C:\dir{i}")).to_canonical_url();
            cache.record(&url, totals(1), None, secs(1000 + i as u64));
        }
        assert_eq!(cache.snapshot().len(), MAX_ENTRIES);

        // Adding one entry newer than the oldest (dir0, measured_at=1000) removes the oldest, and
        // the count stays at the limit.
        let newest_url = vpath(r"C:\newest").to_canonical_url();
        cache.record(
            &newest_url,
            totals(1),
            None,
            secs(1000 + MAX_ENTRIES as u64),
        );

        let snapshot = cache.snapshot();
        assert_eq!(
            snapshot.len(),
            MAX_ENTRIES,
            "it should not exceed the limit"
        );
        let oldest_key = vpath(r"C:\dir0").to_canonical_url();
        assert!(
            cache.lookup(&oldest_key, None).is_none(),
            "the oldest entry should have been discarded"
        );
        assert!(
            cache.lookup(&newest_url, None).is_some(),
            "the newly added entry should remain"
        );
    }

    /// Even if all entries have the same time, the entry just recorded is not discarded (the
    /// multiple targets measured in one computation have the same `now`). If inserted and then
    /// thinned, one entry among those with the same time drops in `HashMap` order, and it can be
    /// the one just inserted.
    #[test]
    fn a_just_recorded_entry_survives_eviction_among_equal_times() {
        let cache = FolderSizeCache::new();
        for i in 0..MAX_ENTRIES {
            let url = vpath(&format!(r"C:\dir{i}")).to_canonical_url();
            cache.record(&url, totals(1), None, secs(1000));
        }
        // Entries of the same time are discarded from the head of key order, so use a name that
        // comes first (if inserted and then thinned, this would be the first to drop).
        let url = vpath(r"C:\aaa").to_canonical_url();
        cache.record(&url, totals(1), None, secs(1000));

        assert_eq!(cache.snapshot().len(), MAX_ENTRIES);
        assert!(
            cache.lookup(&url, None).is_some(),
            "the entry just recorded was discarded"
        );
    }

    /// The items below a drive root can also be invalidated. The canonical URL of the root ends
    /// with a delimiter, so simply adding `/` would match nothing by prefix.
    #[test]
    fn invalidate_subtree_of_a_drive_root_removes_its_descendants() {
        let cache = FolderSizeCache::new();
        let root = vpath(r"C:\");
        let child = vpath(r"C:\sub");
        let other_drive = vpath(r"D:\sub");
        for p in [&root, &child, &other_drive] {
            cache.record(&p.to_canonical_url(), totals(1), None, secs(1000));
        }

        cache.invalidate_subtree(&root);

        assert!(cache.lookup(&root.to_canonical_url(), None).is_none());
        assert!(
            cache.lookup(&child.to_canonical_url(), None).is_none(),
            "the items below the root remain"
        );
        assert!(
            cache
                .lookup(&other_drive.to_canonical_url(), None)
                .is_some(),
            "other drives must not be erased"
        );
    }

    /// Invalidating `C:\a\b` removes `C:\a\b` itself and all its ancestors (`C:\a` and `C:\`), and
    /// the sibling (`C:\a\c`) remains.
    #[test]
    fn invalidate_with_ancestors_keeps_siblings() {
        let cache = FolderSizeCache::new();
        let target = vpath(r"C:\a\b");
        let ancestor = vpath(r"C:\a");
        let root = vpath(r"C:\");
        let sibling = vpath(r"C:\a\c");

        for p in [&target, &ancestor, &root, &sibling] {
            cache.record(&p.to_canonical_url(), totals(1), None, secs(1000));
        }

        cache.invalidate_with_ancestors(&target);

        assert!(cache.lookup(&target.to_canonical_url(), None).is_none());
        assert!(cache.lookup(&ancestor.to_canonical_url(), None).is_none());
        assert!(cache.lookup(&root.to_canonical_url(), None).is_none());
        assert!(
            cache.lookup(&sibling.to_canonical_url(), None).is_some(),
            "the sibling folder should remain"
        );
    }

    /// Invalidating below `C:\a` removes `C:\a\b`, but `C:\ab` (a different name that only matches
    /// by prefix) remains.
    #[test]
    fn invalidate_subtree_removes_descendants_but_not_prefix_siblings() {
        let cache = FolderSizeCache::new();
        let target = vpath(r"C:\a");
        let descendant = vpath(r"C:\a\b");
        let lookalike = vpath(r"C:\ab");

        for p in [&target, &descendant, &lookalike] {
            cache.record(&p.to_canonical_url(), totals(1), None, secs(1000));
        }

        cache.invalidate_subtree(&target);

        assert!(cache.lookup(&target.to_canonical_url(), None).is_none());
        assert!(cache.lookup(&descendant.to_canonical_url(), None).is_none());
        assert!(
            cache.lookup(&lookalike.to_canonical_url(), None).is_some(),
            "a different name that only matches by prefix should not be below"
        );
    }

    /// dirty is set only when there was a change, and goes down when read with `take_dirty`.
    #[test]
    fn dirty_is_set_on_changes_and_cleared_by_take_dirty() {
        let cache = FolderSizeCache::new();
        assert!(!cache.take_dirty(), "it is not dirty in the initial state");

        let url = vpath(r"C:\Work").to_canonical_url();
        cache.record(&url, totals(100), None, secs(1000));
        assert!(cache.take_dirty(), "record should set dirty");
        assert!(!cache.take_dirty(), "take_dirty should have lowered it");

        cache.invalidate_with_ancestors(&vpath(r"C:\Work"));
        assert!(cache.take_dirty(), "invalidate should set dirty too");

        // Invalidating something that does not exist does not set dirty.
        cache.invalidate_subtree(&vpath(r"C:\Nowhere"));
        assert!(
            !cache.take_dirty(),
            "dirty should not be set if nothing is deleted"
        );
    }

    /// `invalidate_if_unchanged` removes the entry if the checked record is still as it was, and
    /// removes the ancestors together. Unrelated places remain.
    #[test]
    fn invalidate_if_unchanged_removes_the_entry_and_ancestors() {
        let cache = FolderSizeCache::new();
        let parent = vpath(r"C:\P");
        let child = vpath(r"C:\P\A");
        let other = vpath(r"C:\Q");
        for p in [&parent, &child, &other] {
            cache.record(
                &p.to_canonical_url(),
                totals(1),
                Some(secs(500)),
                secs(1000),
            );
        }
        cache.take_dirty();

        let child_url = child.to_canonical_url();
        let checked = cache
            .lookup(&child_url, Some(secs(500)))
            .expect("the record should be retrievable");

        assert!(cache.invalidate_if_unchanged(&child_url, &checked));
        assert!(cache.take_dirty(), "invalidation should set dirty");

        assert!(
            cache.lookup(&child_url, None).is_none(),
            "the child should be gone"
        );
        assert!(
            cache.lookup(&parent.to_canonical_url(), None).is_none(),
            "the parent (ancestor) should be gone too"
        );
        assert!(
            cache.lookup(&other.to_canonical_url(), None).is_some(),
            "an unrelated place should remain"
        );
    }

    /// If it was measured again after the check and replaced with a new record, it is not removed
    /// and `false` is returned.
    #[test]
    fn invalidate_if_unchanged_keeps_a_rerecorded_entry() {
        let cache = FolderSizeCache::new();
        let url = vpath(r"C:\Work").to_canonical_url();
        cache.record(&url, totals(100), Some(secs(500)), secs(1000));

        let checked = cache
            .lookup(&url, Some(secs(500)))
            .expect("the record should be retrievable");

        // After the check, another job measured again and recorded again with a new measured_at.
        cache.record(&url, totals(200), Some(secs(500)), secs(2000));
        cache.take_dirty();

        assert!(!cache.invalidate_if_unchanged(&url, &checked));
        assert!(
            !cache.take_dirty(),
            "dirty should not be set if nothing is deleted"
        );
        assert_eq!(
            cache.lookup(&url, Some(secs(500))).map(|e| e.bytes),
            Some(200),
            "the new record that was measured again should remain"
        );
    }

    /// `load` replaces the existing content and does not set dirty (loading at startup is not a
    /// "change").
    #[test]
    fn load_replaces_and_does_not_mark_dirty() {
        let cache = FolderSizeCache::new();
        let url = vpath(r"C:\Work").to_canonical_url();
        cache.record(&url, totals(100), None, secs(1000));
        cache.take_dirty();

        let loaded_url = vpath(r"C:\Loaded").to_canonical_url();
        cache.load(vec![FolderSizeCacheEntry {
            url: loaded_url.clone(),
            bytes: 42,
            files: 1,
            dirs: 0,
            measured_at: 5,
            modified: None,
        }]);

        assert!(!cache.take_dirty(), "load should not set dirty");
        assert!(
            cache.lookup(&url, None).is_none(),
            "load should replace the existing content"
        );
        assert_eq!(cache.lookup(&loaded_url, None).map(|e| e.bytes), Some(42));
    }
}
