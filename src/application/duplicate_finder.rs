//! Staged comparison for the duplicate file search (#879).
//!
//! Finding "files with the same content" does not require reading every file to the end. Candidates
//! are cut down in the order **size -> hash of the first block -> hash of the whole**, and only the
//! sets that matched at the previous stage go on to the next one. The further the stages go, the
//! more is read, but the number of files that reach there drops sharply.
//!
//! The hash computation itself uses [`hash_stream`] of [`file_hash`](crate::application::file_hash)
//! as it is (#643). That `limit` can stop at the first N bytes and that whether it stopped is shown
//! in [`HashOutcome::truncated`] is for this staged comparison, and **not mixing up a first-part
//! match with a whole match** is the key to correctness here.
//!
//! ## No false positives, but misses are possible
//!
//! The judgment at the last stage is a match of the whole hash (SHA-256), so the content of a set
//! reported as duplicates is the same. On the other hand, the size at the first stage is **the
//! value the list holds** ([`FileItem::size`]), and if it changed after the list was taken, or the
//! cloud FS returned an estimate, it differs from the real thing. A file with a wrong size falls
//! into a different size group, cannot meet its partner, and its duplicate is **missed**. A miss
//! and a false detection are not equivalent — the exit of this feature is deletion, so the safe
//! side is the miss.
//!
//! ## The premise the hash cache places (#2565)
//!
//! When the scan is repeated in the same window, [`DuplicateHashCache`] reuses the previous hash.
//! It is used only when **the FS instance, the path, the list's size and the list's modification
//! time all match, and the modification time is known**, and it is not used on an FS that has no
//! time. This is the same as the comparison of folder sync (#940) in its premise: **a file whose
//! content alone changed while keeping its size and modification time is judged by its previous
//! content** — the above "the content of a reported set is the same" holds only under this premise.
//! Considering that the exit is deletion, the premise is also stated explicitly in the
//! specification (`commands.md`, "Search for duplicate files").
//!
//! ## 0-byte files
//!
//! They have the same content, so they are reported as duplicates. The amount read is zero, so the
//! computation cost does not increase either. Placeholders (`.gitkeep` and so on) can make one
//! large group in an environment that has many of them, but silently dropping a fact that meets the
//! condition leaves what is "not shown" unexplained.
//!
//! [`hash_stream`]: crate::application::file_hash::hash_stream
//! [`HashOutcome::truncated`]: crate::application::file_hash::HashOutcome::truncated
//! [`FileItem::size`]: crate::domain::file_system::FileItem::size

use crate::application::file_hash::HashAlgorithm;
use crate::domain::file_system::FileSystem;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::SystemTime;

/// How to search for duplicates (#1466).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DuplicateMode {
    /// Search for all duplicates under the starting point.
    #[default]
    All,
    /// Search only for files with the same content as the chosen reference file.
    Reference,
}

/// The algorithm used for the staged comparison.
///
/// SHA-256 alone, and the user is not made to choose (the same decision as the matching in #643 —
/// even if they chose, the answer would not change and the meaning of the choices could not be
/// explained). MD5 / SHA-1 can have collisions made deliberately, so they are not used as the basis
/// for "safe to delete". Speed is not a problem — nearly the whole of this processing is waiting
/// for I/O.
pub const DUPLICATE_HASH: HashAlgorithm = HashAlgorithm::Sha256;

/// Number of leading bytes read for the hash at the first stage.
///
/// If too large, the meaning of the first stage, "cut candidates cheaply", disappears; if too
/// small, different files that merely have the same beginning (images with the same header,
/// documents made from the same template) flow in large numbers to the second stage. 64 KiB is also
/// a size that fits in one read of [`CHUNK_SIZE`](crate::application::file_hash).
pub const PARTIAL_HASH_BYTES: u64 = 64 * 1024;

/// One file found by the scan.
///
/// `name` is held separately because some FS cannot derive a display name from the path
/// (`gdrive://{id}` of Google Drive. The same reason as [`HashTarget`] of #467 / #643).
///
/// [`HashTarget`]: crate::application::file_hash::HashTarget
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateCandidate {
    pub path: PathBuf,
    pub name: String,
    /// The size the list holds. Used for grouping at the first stage and for the total of the
    /// progress.
    pub size: u64,
    /// The modification time the list holds. `None` for an FS that has none. Used only for matching
    /// the hash cache ([`DuplicateHashCache`]), and the cache is not used when it is `None`.
    pub modified: Option<SystemTime>,
    /// Relative path of the containing folder as seen from the starting point of the scan. An empty
    /// string if directly under the starting point (the same convention as the "Location" column of
    /// search results, #653).
    ///
    /// **Do not derive it from `path.parent()`.** The path of an ID-based cloud FS (Google Drive /
    /// Box) is `gdrive://{id}`, taking its parent does not give a human-readable location, all rows
    /// become the same string, and the column's job of "telling apart files with the same name"
    /// disappears (the same trap as #1164, of a decision leaning on the form of the path). The scan
    /// knows the folder **name** while descending, so it is assembled there.
    pub location: String,
    /// Index into the FS table in the job (the FSs used by the scan targets and the reference,
    /// lined up without duplicates). Zero-based. `hash_file` opens with this FS (the reference can
    /// be on an FS different from the search target, #1466).
    pub source: usize,
    /// Whether it is a reference file. Used in reference mode for the judgment "keep only groups
    /// that contain a reference".
    pub is_reference: bool,
}

/// A set of files whose content matched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateGroup {
    /// Files belonging to the group. Kept in scan order (= discovery order). Sorting is the display
    /// side's decision.
    pub files: Vec<DuplicateCandidate>,
    /// Size of the matched content (common to everyone in the group).
    pub size: u64,
    /// The whole hash (lowercase hexadecimal) that backed the match.
    pub hex: String,
}

impl DuplicateGroup {
    /// Number of bytes freed when everything in this group that can be deleted is deleted.
    ///
    /// A group that contains a reference **keeps all the references** (the rows of references can
    /// be neither selected nor deleted, #1466), so what is freed is the number of non-references. A
    /// group that contains no reference keeps only 1. If counted uniformly as `len() - 1`, a group
    /// with 2 independent references would show as "freed" even the part of the references that
    /// cannot be reclaimed.
    pub fn reclaimable_bytes(&self) -> u64 {
        let references = self.files.iter().filter(|c| c.is_reference).count();
        let removable = if references > 0 {
            self.files.len() - references
        } else {
            self.files.len().saturating_sub(1)
        };
        self.size * removable as u64
    }
}

/// The result of a scan.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DuplicateScan {
    /// The sets of duplicates found. Sets with only 1 item are not included.
    pub groups: Vec<DuplicateGroup>,
    /// Number of folders skipped because enumeration failed.
    ///
    /// They are counted rather than swallowed because the result is incomplete by the amount of
    /// that branch. Declaring "there are no duplicates" when there are 0 would tell the user that
    /// duplicates in the places that could not be read "do not exist".
    pub unreadable_dirs: usize,
    /// Number of files dropped from the candidates because the hash could not be computed
    /// (permissions, lock, network loss).
    ///
    /// Same as above. **It has not been confirmed that this file is not a duplicate.**
    pub unreadable_files: usize,
    /// Number of reparse points (symbolic links / junctions) excluded from the target.
    ///
    /// The same rule as folder sync (#940): neither files nor folders are followed. Folders are not
    /// followed because a junction cycle would keep the scan from ending. Files are excluded
    /// because the exit of this feature is deletion, and **a link is not an independent copy** —
    /// deleting it does not free space, and if the entity side is thought to be the "copy" and
    /// deleted, the referent breaks.
    ///
    /// It was not that they could not be read (handled separately from [`Self::unreadable_dirs`]),
    /// so it does not affect the judgment of whether the result can declare "there are no
    /// duplicates". Only the count is presented — silently excluding them would leave unexplained
    /// why things that should be under a link do not appear.
    pub skipped_links: usize,
}

impl DuplicateScan {
    /// Whether there are no duplicates and also nothing that could not be read (= whether "there
    /// are no duplicates" can be declared).
    ///
    /// It does not look at [`Self::skipped_links`]. Excluding links is a rule and not a failure,
    /// and the entity side is in the scan target (the same as folder sync #940 handling
    /// `skipped_links` and `unreadable` separately).
    pub fn is_conclusively_empty(&self) -> bool {
        self.groups.is_empty() && self.unreadable_dirs == 0 && self.unreadable_files == 0
    }

    /// Total number of bytes freed when 1 is kept in every group and the others are deleted.
    pub fn total_reclaimable_bytes(&self) -> u64 {
        self.groups.iter().map(|g| g.reclaimable_bytes()).sum()
    }
}

/// Groups by size and returns **only groups of 2 or more**. A size that stands alone is settled at
/// this point as not a duplicate, so it can be dropped without reading even 1 byte. This is the
/// part of the staged comparison that works best.
///
/// The order of groups and the order within a group both keep the input order (scan order). If the
/// order of the result changed with every scan, investigating the same folder twice would not give
/// the same screen, and it could not be followed by eye.
pub fn group_by_size(candidates: Vec<DuplicateCandidate>) -> Vec<(u64, Vec<DuplicateCandidate>)> {
    group_preserving_order(candidates, |c| c.size)
}

/// Groups by hash value and returns **only groups of 2 or more**.
///
/// The key is the pair `(hexadecimal value, whether it stopped)`. A first-part hash that stopped
/// and a whole hash that was read to the end **must not be made the same key** — the former says
/// only "the beginning is the same", and treating it as identical to the latter would report a
/// first-part match as a content match.
pub fn group_by_hash(
    hashed: Vec<(DuplicateCandidate, HashKey)>,
) -> Vec<(HashKey, Vec<DuplicateCandidate>)> {
    let keyed: Vec<(HashKey, DuplicateCandidate)> =
        hashed.into_iter().map(|(c, k)| (k, c)).collect();
    group_preserving_order(keyed, |(k, _)| k.clone())
        .into_iter()
        .map(|(key, pairs)| (key, pairs.into_iter().map(|(_, c)| c).collect()))
        .collect()
}

/// Whether to keep a group. All-duplicates mode keeps 2 or more; reference mode keeps a group with
/// at least 1 reference and at least 1 non-reference.
///
/// Keeping a group of only references in reference mode would report duplicates among references,
/// and keeping a group of only non-references would report duplicates unrelated to the reference.
/// The latter does not even need to be read (it can be dropped early in the stages).
pub fn keep_group(reference_mode: bool, files: &[DuplicateCandidate]) -> bool {
    if reference_mode {
        let references = files.iter().filter(|c| c.is_reference).count();
        references >= 1 && files.len() > references
    } else {
        files.len() > 1
    }
}

/// Reduces candidates with an equal path to 1, first one wins (keeping the input order).
///
/// With nested starting points (when both a parent and a child are chosen), the same file is found
/// twice, and as it is it would be paired with itself.
pub fn dedup_by_path(candidates: Vec<DuplicateCandidate>) -> Vec<DuplicateCandidate> {
    let mut seen: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    candidates
        .into_iter()
        .filter(|c| seen.insert(c.path.clone()))
        .collect()
}

/// Identifier of one hash.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HashKey {
    /// Lowercase hexadecimal digest.
    pub hex: String,
    /// Whether it stopped at the beginning. If `false`, the value is the **whole hash**, and the
    /// content match is settled at this point.
    pub truncated: bool,
}

/// Upper limit of the number of entries [`DuplicateHashCache`] holds.
///
/// One entry is about a path, 2 hexadecimal values and times (hundreds of bytes), so even at the
/// limit it fits in a few tens of MB. When exceeded, first the entries whose FS is gone are
/// dropped, and if that still does not fit, everything is dropped (rebuilding costs only the cost
/// of re-reading and does not affect correctness).
const HASH_CACHE_CAPACITY: usize = 100_000;

/// A cache that reuses duplicate-search hashes within a session (#2565).
///
/// `JobManager` holds one, and scans repeated in the same window share it.
///
/// ## When it is used
///
/// It is used only **when the FS instance, the path, the list's size and the list's modification
/// time all match**. If the modification time is `None` (an FS that has none), it neither reads nor
/// writes. A file whose content alone changed while keeping the size and time is judged by its
/// previous content — the same premise as the comparison of folder sync (#940), and it is stated
/// explicitly in the specification.
///
/// ## Why the FS is included in the key
///
/// The path alone is not an identity. A path inside an archive is relative to the archive, and
/// another archive can have the same `a/b.txt`. The key is the address of the FS's `Arc`, and the
/// entry holds a [`Weak`] to the same allocation — while the `Weak` is alive the allocation is not
/// freed, so **the address is never reused for another FS**. An entry whose FS is gone (strong
/// references are 0) is not used. Delegating wrappers (search results) are not peeled off because a
/// miss costs only a re-read.
///
/// ## Not used for reference files
///
/// A reference (`is_reference`) neither reads nor writes. The size and time of a reference are a
/// copy of **the pane's list at the moment the dialog was opened**, and the job does not enumerate
/// again. If the pane is left stale on an FS with no watch or because of editing on another
/// machine, the time has really changed but it hits on the old list's value, and a file with the
/// same content as the old content of the reference would be put out as a deletion candidate as a
/// "duplicate of the reference". Candidates found by the scan are values that `walk` enumerated on
/// the spot, so this problem does not exist. on the spot, so this problem does not exist.
///
/// ## Do not mix the first part and the whole
///
/// The first-part hash is held as [`HashKey`] (including `truncated`), and the whole hash is held
/// in a separate field. Returning a first-part hash that stopped as the whole would report a
/// first-part match as a content match. A value whose first part was read to the end (`truncated ==
/// false`) is already the whole hash, so it is put in the whole field too.
pub struct DuplicateHashCache {
    entries: Mutex<HashMap<(usize, PathBuf), HashCacheEntry>>,
    /// Upper limit of the number of entries. In production it is [`HASH_CACHE_CAPACITY`].
    capacity: usize,
}

struct HashCacheEntry {
    fs: Weak<dyn FileSystem>,
    size: u64,
    modified: SystemTime,
    head: Option<HashKey>,
    whole: Option<String>,
}

impl HashCacheEntry {
    fn is_live(&self) -> bool {
        self.fs.strong_count() > 0
    }

    fn matches(&self, size: u64, modified: SystemTime) -> bool {
        self.is_live() && self.size == size && self.modified == modified
    }
}

impl Default for DuplicateHashCache {
    fn default() -> Self {
        Self::new()
    }
}

impl DuplicateHashCache {
    pub fn new() -> Self {
        Self::with_capacity(HASH_CACHE_CAPACITY)
    }

    fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            capacity,
        }
    }

    /// Address of the FS instance. Takes only the data part of `Arc::as_ptr` (the vtable is not
    /// compared).
    fn fs_addr(fs: &Arc<dyn FileSystem>) -> usize {
        Arc::as_ptr(fs) as *const () as usize
    }

    /// Reads, with `read`, the entry usable for `c`. `None` if the time is unknown, mismatched, or
    /// the FS is gone.
    fn lookup<T>(
        &self,
        fs: &Arc<dyn FileSystem>,
        c: &DuplicateCandidate,
        read: impl FnOnce(&HashCacheEntry) -> Option<T>,
    ) -> Option<T> {
        if c.is_reference {
            return None;
        }
        let modified = c.modified?;
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries
            .get(&(Self::fs_addr(fs), c.path.clone()))
            .filter(|e| e.matches(c.size, modified))
            .and_then(read)
    }

    /// Writes, with `write`, the entry of `c` (rebuilt if missing or stale). Does nothing if the
    /// time is unknown.
    fn store(
        &self,
        fs: &Arc<dyn FileSystem>,
        c: &DuplicateCandidate,
        write: impl FnOnce(&mut HashCacheEntry),
    ) {
        let Some(modified) = c.modified.filter(|_| !c.is_reference) else {
            return;
        };
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let key = (Self::fs_addr(fs), c.path.clone());
        if !entries.contains_key(&key) && entries.len() >= self.capacity {
            entries.retain(|_, e| e.is_live());
            if entries.len() >= self.capacity {
                entries.clear();
            }
        }
        match entries.get_mut(&key) {
            // For a file of the same version, add the field (add the whole to an entry that has the
            // first part, and so on).
            Some(entry) if entry.matches(c.size, modified) => write(entry),
            // Missing, or of an old version. Leaving old fields would mix them with the new
            // version, so rebuild.
            _ => {
                let mut entry = HashCacheEntry {
                    fs: Arc::downgrade(fs),
                    size: c.size,
                    modified,
                    head: None,
                    whole: None,
                };
                write(&mut entry);
                entries.insert(key, entry);
            }
        }
    }

    /// Looks up the first-part hash (including `truncated`).
    pub fn lookup_head(&self, fs: &Arc<dyn FileSystem>, c: &DuplicateCandidate) -> Option<HashKey> {
        self.lookup(fs, c, |e| e.head.clone())
    }

    /// Looks up the whole hash (lowercase hexadecimal). A first-part hash that stopped is not
    /// returned.
    pub fn lookup_whole(&self, fs: &Arc<dyn FileSystem>, c: &DuplicateCandidate) -> Option<String> {
        self.lookup(fs, c, |e| e.whole.clone())
    }

    /// Writes the first-part hash. A value read to the end (`truncated == false`) is put in the
    /// whole field too.
    pub fn store_head(&self, fs: &Arc<dyn FileSystem>, c: &DuplicateCandidate, key: &HashKey) {
        self.store(fs, c, |e| {
            if !key.truncated {
                e.whole = Some(key.hex.clone());
            }
            e.head = Some(key.clone());
        });
    }

    /// Writes the whole hash.
    pub fn store_whole(&self, fs: &Arc<dyn FileSystem>, c: &DuplicateCandidate, hex: &str) {
        self.store(fs, c, |e| e.whole = Some(hex.to_string()));
    }
}

/// Groups by a key function and returns only groups of 2 or more, in input order.
fn group_preserving_order<T, K, F>(items: Vec<T>, key_of: F) -> Vec<(K, Vec<T>)>
where
    K: std::hash::Hash + Eq + Clone,
    F: Fn(&T) -> K,
{
    // key -> position in `buckets`. The order is kept on the `buckets` side, and the `HashMap` is
    // used only for lookup (the iteration order of `HashMap` is undefined, so the order must not be
    // made from it).
    let mut index: HashMap<K, usize> = HashMap::new();
    let mut buckets: Vec<(K, Vec<T>)> = Vec::new();
    for item in items {
        let key = key_of(&item);
        match index.get(&key) {
            Some(&at) => buckets[at].1.push(item),
            None => {
                index.insert(key.clone(), buckets.len());
                buckets.push((key, vec![item]));
            }
        }
    }
    buckets.retain(|(_, items)| items.len() > 1);
    buckets
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(name: &str, size: u64) -> DuplicateCandidate {
        DuplicateCandidate {
            path: PathBuf::from(format!(r"C:\work\{name}")),
            name: name.to_string(),
            size,
            modified: None,
            location: String::new(),
            source: 0,
            is_reference: false,
        }
    }

    fn names(items: &[DuplicateCandidate]) -> Vec<&str> {
        items.iter().map(|c| c.name.as_str()).collect()
    }

    /// A size that stands alone drops without reading even 1 byte. The part of the staged
    /// comparison that works best.
    #[test]
    fn size_groups_drop_singletons() {
        let groups = group_by_size(vec![
            candidate("a.txt", 10),
            candidate("b.txt", 20),
            candidate("c.txt", 10),
        ]);
        assert_eq!(groups.len(), 1, "the lone size 20 should drop: {groups:?}");
        assert_eq!(groups[0].0, 10);
        assert_eq!(names(&groups[0].1), ["a.txt", "c.txt"]);
    }

    /// 0-byte files are also treated as duplicates of each other (the amount read is zero).
    #[test]
    fn zero_byte_files_are_grouped() {
        let groups = group_by_size(vec![candidate("x", 0), candidate("y", 0)]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, 0);
    }

    /// The order of groups and the order within a group are both the input order. It guarantees
    /// that **investigating the same folder twice gives the same screen**, and it breaks if the
    /// iteration order of `HashMap` is made the result as it is.
    #[test]
    fn grouping_preserves_input_order() {
        let groups = group_by_size(vec![
            candidate("first", 30),
            candidate("second", 10),
            candidate("third", 30),
            candidate("fourth", 10),
        ]);
        assert_eq!(
            groups.iter().map(|(size, _)| *size).collect::<Vec<_>>(),
            vec![30, 10],
            "the group of the size that appeared first should come first"
        );
        assert_eq!(names(&groups[0].1), ["first", "third"]);
        assert_eq!(names(&groups[1].1), ["second", "fourth"]);
    }

    /// A first-part hash that stopped and a whole hash read to the end become different groups even
    /// if the value is the same.
    ///
    /// Treating them as the same would report "the first 64 KiB are the same" as "the content is
    /// the same". It can really happen that the two have the same value — when the size is stale
    /// and long and short files are mixed in the same size group.
    #[test]
    fn truncated_and_complete_hashes_are_never_the_same_group() {
        let hex = "abc123";
        let groups = group_by_hash(vec![
            (
                candidate("head-only", 1_000_000),
                HashKey {
                    hex: hex.into(),
                    truncated: true,
                },
            ),
            (
                candidate("read-whole", 100),
                HashKey {
                    hex: hex.into(),
                    truncated: false,
                },
            ),
        ]);
        assert!(
            groups.is_empty(),
            "the difference in stopping should split the groups (after splitting, both are alone): {groups:?}"
        );
    }

    /// If the values match in the same stopping state, they are the same group.
    #[test]
    fn hash_groups_collect_equal_digests() {
        let key = |hex: &str| HashKey {
            hex: hex.into(),
            truncated: false,
        };
        let groups = group_by_hash(vec![
            (candidate("a", 1), key("aa")),
            (candidate("b", 1), key("bb")),
            (candidate("c", 1), key("aa")),
        ]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, key("aa"));
        assert_eq!(names(&groups[0].1), ["a", "c"]);
    }

    /// The amount freed when only 1 is kept and the rest deleted is "size x (count - 1)".
    #[test]
    fn reclaimable_bytes_keeps_one_copy() {
        let group = DuplicateGroup {
            files: vec![
                candidate("a", 100),
                candidate("b", 100),
                candidate("c", 100),
            ],
            size: 100,
            hex: "x".into(),
        };
        assert_eq!(group.reclaimable_bytes(), 200);

        let scan = DuplicateScan {
            groups: vec![group],
            ..Default::default()
        };
        assert_eq!(scan.total_reclaimable_bytes(), 200);
    }

    /// A group that contains a reference keeps all the references, so what is freed is the number
    /// of non-references (PR#2566 review P3). With 2 independent references + 1 copy, what can be
    /// reclaimed is only the 1 copy.
    #[test]
    fn reclaimable_bytes_keeps_every_reference() {
        let reference = |name: &str| DuplicateCandidate {
            is_reference: true,
            ..candidate(name, 100)
        };
        let group = DuplicateGroup {
            files: vec![reference("r1"), reference("r2"), candidate("copy", 100)],
            size: 100,
            hex: "x".into(),
        };
        assert_eq!(group.reclaimable_bytes(), 100);
    }

    /// "There are no duplicates" can be declared only when nothing could not be read.
    ///
    /// A target that could not be read has **not been confirmed as not a duplicate**, so declaring
    /// it would be misinformation (the same decision as "do not count unverified as mismatch" in
    /// #643).
    #[test]
    fn empty_result_is_conclusive_only_without_unreadable() {
        assert!(DuplicateScan::default().is_conclusively_empty());
        assert!(
            !DuplicateScan {
                unreadable_dirs: 1,
                ..Default::default()
            }
            .is_conclusively_empty()
        );
        assert!(
            !DuplicateScan {
                unreadable_files: 1,
                ..Default::default()
            }
            .is_conclusively_empty()
        );
    }

    /// In reference mode only groups containing both a reference and a non-reference are kept
    /// (all-duplicates mode keeps 2 or more).
    #[test]
    fn keep_group_in_reference_mode_needs_reference_and_copy() {
        let reference = |name: &str| DuplicateCandidate {
            is_reference: true,
            ..candidate(name, 1)
        };
        let plain = |name: &str| candidate(name, 1);

        assert!(keep_group(false, &[plain("a"), plain("b")]));
        assert!(!keep_group(false, &[plain("a")]));
        assert!(keep_group(true, &[reference("r"), plain("a")]));
        assert!(
            !keep_group(true, &[reference("r1"), reference("r2")]),
            "a group of only references is not kept"
        );
        assert!(
            !keep_group(true, &[plain("a"), plain("b")]),
            "a group containing no reference is not kept"
        );
        assert!(!keep_group(true, &[reference("r")]));
    }

    /// Even if the same path appears twice with nested starting points, it is folded into 1 and the
    /// first is kept.
    #[test]
    fn dedup_by_path_removes_nested_root_overlap() {
        let mut first = candidate("a", 1);
        first.location = "X/sub".into();
        let mut second = candidate("a", 1);
        second.location = "X/sub".into();
        second.source = 1;
        let out = dedup_by_path(vec![first.clone(), candidate("b", 1), second]);
        assert_eq!(names(&out), ["a", "b"]);
        assert_eq!(
            out[0], first,
            "the first one wins and the input order is kept"
        );
    }

    // ---- Hash cache (#2565) ----

    fn mock_fs() -> Arc<dyn FileSystem> {
        Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]))
    }

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs)
    }

    /// A candidate whose time is known (a target of the cache).
    fn dated(name: &str, size: u64, secs: u64) -> DuplicateCandidate {
        DuplicateCandidate {
            modified: Some(at(secs)),
            ..candidate(name, size)
        }
    }

    fn head(hex: &str, truncated: bool) -> HashKey {
        HashKey {
            hex: hex.into(),
            truncated,
        }
    }

    /// A candidate on an FS that has no time neither writes nor reads (even if the same value is
    /// written, it does not hit).
    #[test]
    fn cache_misses_when_modified_is_unknown() {
        let cache = DuplicateHashCache::new();
        let fs = mock_fs();
        let c = candidate("a", 10);
        cache.store_head(&fs, &c, &head("h", false));
        cache.store_whole(&fs, &c, "w");
        assert_eq!(cache.lookup_head(&fs, &c), None);
        assert_eq!(cache.lookup_whole(&fs, &c), None);
        assert!(
            cache.entries.lock().unwrap().is_empty(),
            "no write happens at all"
        );
    }

    /// If either the size or the time changes, it is not used. Writing again drops the old fields.
    #[test]
    fn cache_misses_when_size_or_modified_changed() {
        let cache = DuplicateHashCache::new();
        let fs = mock_fs();
        let c = dated("a", 10, 100);
        cache.store_whole(&fs, &c, "w");
        assert_eq!(cache.lookup_whole(&fs, &c).as_deref(), Some("w"));
        assert_eq!(
            cache.lookup_whole(&fs, &dated("a", 11, 100)),
            None,
            "different size"
        );
        assert_eq!(
            cache.lookup_whole(&fs, &dated("a", 10, 101)),
            None,
            "different time"
        );

        // Writing the first part of the new version leaves no whole of the old version (versions
        // are not mixed).
        let newer = dated("a", 10, 200);
        cache.store_head(&fs, &newer, &head("h2", true));
        assert_eq!(cache.lookup_whole(&fs, &newer), None);
        assert_eq!(
            cache.lookup_whole(&fs, &c),
            None,
            "the old version can no longer be looked up"
        );
    }

    /// A first-part hash that stopped is not returned as the whole. A first part read to the end is
    /// also returned as the whole.
    #[test]
    fn cache_keeps_head_and_whole_apart() {
        let cache = DuplicateHashCache::new();
        let fs = mock_fs();
        let big = dated("big", 1 << 20, 1);
        cache.store_head(&fs, &big, &head("h", true));
        assert_eq!(cache.lookup_head(&fs, &big), Some(head("h", true)));
        assert_eq!(
            cache.lookup_whole(&fs, &big),
            None,
            "a first-part match is not made a content match"
        );

        // Adding the whole to the same version leaves the first part.
        cache.store_whole(&fs, &big, "w");
        assert_eq!(cache.lookup_head(&fs, &big), Some(head("h", true)));
        assert_eq!(cache.lookup_whole(&fs, &big).as_deref(), Some("w"));

        let small = dated("small", 10, 1);
        cache.store_head(&fs, &small, &head("s", false));
        assert_eq!(cache.lookup_whole(&fs, &small).as_deref(), Some("s"));
    }

    /// Even for the same path, it does not hit on a different FS instance. It does not hit once the
    /// FS is gone.
    #[test]
    fn cache_is_per_filesystem_instance() {
        let cache = DuplicateHashCache::new();
        let fs = mock_fs();
        let other = mock_fs();
        let c = dated("a", 10, 1);
        cache.store_whole(&fs, &c, "w");
        assert_eq!(
            cache.lookup_whole(&other, &c),
            None,
            "the same relative path in another archive, etc."
        );

        // Once the FS is gone, that entry cannot be used (the `Weak` holds the allocation, so the
        // address is not reused).
        let gone = mock_fs();
        let key = (DuplicateHashCache::fs_addr(&gone), c.path.clone());
        cache.store_whole(&gone, &c, "x");
        let live =
            |cache: &DuplicateHashCache| cache.entries.lock().unwrap()[&key].matches(10, at(1));
        assert!(live(&cache));
        drop(gone);
        assert!(!live(&cache), "the entry of a gone FS cannot be used");
    }

    /// A reference file neither reads nor writes (because it would hit even if the list stays
    /// stale).
    #[test]
    fn cache_ignores_references() {
        let cache = DuplicateHashCache::new();
        let fs = mock_fs();
        let plain = dated("a", 10, 1);
        let reference = DuplicateCandidate {
            is_reference: true,
            ..plain.clone()
        };
        cache.store_whole(&fs, &reference, "r");
        assert!(
            cache.entries.lock().unwrap().is_empty(),
            "references are not written"
        );

        cache.store_whole(&fs, &plain, "w");
        assert_eq!(
            cache.lookup_whole(&fs, &reference),
            None,
            "references are not looked up"
        );
        assert_eq!(cache.lookup_whole(&fs, &plain).as_deref(), Some("w"));
    }

    /// On reaching the limit, first the entries whose FS is gone are dropped. If it is full with
    /// only living ones, everything is dropped. Either way, the 1 newly written entry remains.
    #[test]
    fn cache_evicts_dead_entries_first_then_clears_when_full() {
        let cache = DuplicateHashCache::with_capacity(2);
        let live = mock_fs();
        let gone = mock_fs();
        cache.store_whole(&live, &dated("a", 1, 1), "a");
        cache.store_whole(&gone, &dated("b", 1, 1), "b");
        drop(gone);

        cache.store_whole(&live, &dated("c", 1, 1), "c");
        assert_eq!(
            cache.lookup_whole(&live, &dated("a", 1, 1)).as_deref(),
            Some("a"),
            "living entries remain"
        );
        assert_eq!(cache.entries.lock().unwrap().len(), 2);

        cache.store_whole(&live, &dated("d", 1, 1), "d");
        assert_eq!(
            cache.lookup_whole(&live, &dated("a", 1, 1)),
            None,
            "everything is dropped if full"
        );
        assert_eq!(
            cache.lookup_whole(&live, &dated("d", 1, 1)).as_deref(),
            Some("d")
        );
        assert_eq!(cache.entries.lock().unwrap().len(), 1);

        // Overwriting an existing key does not count toward the limit (it is rewritten without
        // dropping).
        cache.store_whole(&live, &dated("e", 1, 1), "e");
        cache.store_whole(&live, &dated("e", 1, 1), "e2");
        assert_eq!(
            cache.lookup_whole(&live, &dated("d", 1, 1)).as_deref(),
            Some("d")
        );
    }
}
