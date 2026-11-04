//! On-demand computation of folder sizes (#39).
//!
//! The `FileItem::size` that the list holds is only **the size of the folder itself** (0 on many
//! FSs). To answer "how many bytes is this folder", there is no way but to enumerate everything
//! below it and add it up, and that can take tens of seconds over a network. So it is never done on
//! the UI thread, and it is called from
//! [`FolderSizeJob`](crate::application::job_manager::FolderSizeJob) (the same rut as #1198, where
//! a single `Path::exists()` blocked SMB for 47 seconds).
//!
//! It only enumerates, so it works as it is on every FS that has `list_directory` (local / inside
//! an archive / cloud / connection).
//!
//! **A folder does not descend into a reparse point whose content cannot be read transparently**
//! (#2409. The judgment is [`crate::domain::file_system::FileItem::is_opaque_reparse_point`], the
//! same #2402 criterion as copy, sync and duplicate search). In addition to junctions / symbolic
//! links, it also skips folders that are not name surrogates, such as a DFS link (descending makes
//! the DFS client enumerate another share, and the content of another server or volume outside the
//! chosen tree would be counted), HSM, and ProjFS. A folder with a transparent tag (Cloud Files in
//! expose mode) is descended into. The root of a DFS namespace becomes 0 bytes plus a caveat (the
//! link target can be measured by the exception below if that DFS link itself is chosen as the
//! starting point).
//!
//! **A file skips only name surrogates**
//! ([`crate::domain::file_system::FileItem::is_link_reparse_point`], #1481). A file is only counted
//! and its content is not read (only the enumerated size and the occupancy probe by attribute
//! open), so AppExecLink may be counted as 0 bytes and an HSM file by its logical size. An FS that
//! has no tag (0) treats it as a link either way. Also, cloud placeholders such as OneDrive do not
//! look like reparse in this application's default mode, so they are counted regardless of this
//! distinction (the table of [`crate::domain::file_system::FileItem::is_reparse_point`], #2397).
//! `LocalFileSystem` returns junctions as ordinary `Directory` too, so following them would never
//! finish the scan because of a junction cycle (for example `C:\Users\...\Application Data`). It
//! would also count the real thing twice (the link target is also counted at its original place).
//! The skipped count is kept in [`FolderSizeTotals::skipped_links`] and not dropped silently.
//!
//! However, **only a starting point the user explicitly chose is descended into once even if it is
//! itself a reparse point**. Answering 0 to "how many bytes is the content of this junction" is not
//! an answer. Reparse points met inside the starting point are skipped by the rule above, so a
//! cycle is not entered.

use crate::application::roles_updater::RoleResolver;
use crate::application::subtree_mask::SubtreeMask;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, FileType, VecSink};
use crate::domain::virtual_path::VirtualPath;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

/// One target of aggregation (one selected item).
///
/// The display name is carried because some FS cannot derive it from the path (`gdrive://{id}` of
/// Google Drive. The same reason as #467). `size` is the value the list holds and has meaning only
/// for a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderSizeTarget {
    pub path: VirtualPath,
    pub name: String,
    /// The size the list holds. Meaningless for a folder (it is scanned and obtained again).
    pub size: u64,
    pub is_dir: bool,
    /// The key of the persistent cache (#1415). The canonical URL string made by
    /// `canonical_url_of`, and `Some` only for folders (files are not cached).
    pub cache_key: Option<String>,
    /// The last modification time of this folder itself. For matching the mtime when recording to
    /// the cache (see `FolderSizeCache::lookup`). At submission it is the value the list holds, but
    /// **for a local (`VirtualPath::Physical`) folder, `FolderSizeJob::execute` replaces it before
    /// the computation with the value stat-ed directly (`query::direct_modified`) and records
    /// that** (#2327). Because on a local NTFS the child's modification time when the parent is
    /// enumerated stays old indefinitely even if the content of a child folder changes, staleness
    /// cannot be detected by matching values of the list with each other. Cloud, archive and
    /// connection ones keep the list's value. `None` on an FS that cannot provide it.
    pub modified: Option<std::time::SystemTime>,
}

/// The measured disk allocation of one file (#1481).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileAllocation {
    /// The amount that actually occupies the disk (reflecting NTFS compression, sparse files, and
    /// cloud online-only).
    pub allocated: u64,
    /// Identity of a hard link (volume serial, FileId128). `Some` only when the link count is 2 or
    /// more. Names with the same value are the same entity, so the allocation is counted only once.
    pub link_id: Option<(u64, u128)>,
}

/// The instrument that measures disk allocation (#1481).
///
/// `seen` is for removing duplicates across targets, and the job makes one and reuses it for all
/// targets. `probe` opens a handle for one file, so it must not be called on the UI thread.
pub struct AllocationTally<'a> {
    pub probe: &'a dyn Fn(&std::path::Path) -> Result<FileAllocation, AppError>,
    pub seen: HashSet<(u64, u128)>,
}

impl<'a> AllocationTally<'a> {
    pub fn new(probe: &'a dyn Fn(&std::path::Path) -> Result<FileAllocation, AppError>) -> Self {
        Self {
            probe,
            seen: HashSet::new(),
        }
    }

    /// Adds the allocation of `path` to `totals`. If it cannot be obtained, the logical size is
    /// substituted and counted in `alloc_unknown`.
    fn add_file(&mut self, totals: &mut FolderSizeTotals, path: &std::path::Path, logical: u64) {
        match (self.probe)(path) {
            Ok(a) => match a.link_id {
                Some(id) if !self.seen.insert(id) => totals.deduped_links += 1,
                _ => totals.allocated = totals.allocated.saturating_add(a.allocated),
            },
            Err(_) => {
                totals.alloc_unknown += 1;
                totals.allocated = totals.allocated.saturating_add(logical);
            }
        }
    }
}

/// The aggregation result.
///
/// It holds things other than `bytes` so that it can say what the number includes and what it does
/// not. When it disagrees with Explorer's "Size", unless it is known whether a branch could not be
/// read or links were skipped, the user cannot judge which is right.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FolderSizeTotals {
    /// Total bytes (the sum of file sizes).
    pub bytes: u64,
    /// Number of files counted.
    pub files: usize,
    /// Number of folders counted (the starting point itself is not included).
    pub dirs: usize,
    /// Number of folders that could not be scanned because enumeration failed (access denied,
    /// communication loss, and so on). The bytes of that branch are not in `bytes`.
    pub unreadable: usize,
    /// Number of reparse points skipped without descending (see the module documentation).
    pub skipped_links: usize,
    /// Total disk allocation (#1481). Obtained only by a measurement that is given an
    /// `AllocationTally`. A hard link is counted only once, and a file whose allocation could not
    /// be obtained is substituted by the logical size. In a measurement without a tally,
    /// `allocated` / `deduped_links` / `alloc_unknown` are 0.
    pub allocated: u64,
    /// Number of items whose allocation was not added because they were already-seen hard links.
    pub deduped_links: usize,
    /// Number of items whose allocation could not be obtained and was substituted by the logical
    /// size.
    pub alloc_unknown: usize,
}

impl FolderSizeTotals {
    /// Adds in another aggregation result (for the grand total when there are several targets).
    pub fn add(&mut self, other: Self) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.files += other.files;
        self.dirs += other.dirs;
        self.unreadable += other.unreadable;
        self.skipped_links += other.skipped_links;
        self.allocated = self.allocated.saturating_add(other.allocated);
        self.deduped_links += other.deduped_links;
        self.alloc_unknown += other.alloc_unknown;
    }

    /// Whether the number needs a caveat (whether there was a branch that could not be read or a
    /// link that was skipped). The substitution of allocation (`alloc_unknown`) is not included
    /// (whether to cache is decided only by logical completeness).
    pub fn is_partial(&self) -> bool {
        self.unreadable > 0 || self.skipped_links > 0
    }
}

/// The result for one target.
///
/// **A failure of one item does not discard the batch** (the same decision as `FileHashEntry` of
/// #643). Even if an unreadable folder is mixed in, the results of the other targets are returned
/// and the failure is kept as a message. `AppError` cannot be `Clone`d, and handing it to the UI
/// thread needs conversion to a string anyway.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderSizeEntry {
    pub target: FolderSizeTarget,
    pub outcome: Result<FolderSizeTotals, crate::domain::error::ErrorDetail>,
}

/// In allocation mode (with a tally), the interval, in number of files, at which intermediate
/// progress is emitted even within one folder (#1481). A probe takes about 70µs per item, and in a
/// folder of 100,000 items `progress` would not be called for several seconds and it would look
/// stopped. Without a tally, as before, only at folder boundaries.
const ALLOC_PROGRESS_EVERY_FILES: usize = 256;

/// Recursively enumerates below `root` and obtains the total size.
///
/// - When `cancel` is set, it exits with [`AppError::OperationCancelled`]. The check is at every
///   folder boundary, and the token is also passed to `list_directory`, so it works at batch
///   boundaries too.
/// - **`Err` is returned only when the starting point itself cannot be enumerated.** "The size is
///   unknown" and "a part below could not be read" are different things, and the latter is counted
///   in [`FolderSizeTotals::unreadable`] and the scan continues (the total of what could be read is
///   worth returning).
/// - `progress` is given the cumulative total at that point every time one folder is finished. It
///   assumes the caller thins it out, and it is not thinned here.
/// - `mask` is the matching term of the held filter (#1347, #2229). If it is `Some` and tokens
///   remain, **only files** that match are narrowed to and added to `files` / `bytes`. Folders are
///   not narrowed and are always followed (the way `dirs` is counted does not change) — it is a
///   narrowing to answer "only the part that fits the mask" rather than "the total including even
///   non-matching files below", and it does not prune the shape of the tree itself. If `mask` is
///   `None` or `SubtreeMask::is_empty()`, it does not narrow. Metadata conditions (`width:` and so
///   on, #2577) are read and evaluated one item at a time with `metadata`, and with a mask that
///   reads, cancellation is also checked for each file.
///
/// - If `alloc` is `Some`, the disk allocation is also obtained (#1481). It probes for each file
///   counted, and **checks cancellation for each file** (without a tally, only at folder
///   boundaries). Progress is also emitted every `ALLOC_PROGRESS_EVERY_FILES` items.
///
/// The treatment of reparse points is as in the module documentation. A folder
/// [`FileItem::is_opaque_reparse_point`](crate::domain::file_system::FileItem::is_opaque_reparse_point)
/// decides whether to descend (#2409), and a file skips only name surrogates (#1481). An FS that
/// has no tag (0) treats it as a link either way.
///
/// It is held in an explicit stack rather than recursion so as not to overflow the native stack in
/// a deep hierarchy (paths in archives and the cloud are not bound by the Windows path length
/// limit).
pub fn measure_tree(
    fs: &dyn FileSystem,
    root: &VirtualPath,
    cancel: Option<&AtomicBool>,
    progress: &dyn Fn(FolderSizeTotals),
    mask: Option<&SubtreeMask>,
    metadata: &dyn RoleResolver,
    mut alloc: Option<&mut AllocationTally<'_>>,
) -> Result<FolderSizeTotals, AppError> {
    // Build once and reuse for the whole scan (building per item would repeat lowercasing and time
    // zone resolution as many times as there are items. The same reason as the documentation of
    // `ItemCondition::matcher`).
    let matcher = mask.filter(|m| !m.is_empty()).map(|m| m.matcher(metadata));
    // Reading metadata conditions (#2577) is I/O that starts a handler for each item, so
    // checking only at folder boundaries is slow to stop. Check for each file too.
    let reads_metadata = mask.is_some_and(SubtreeMask::reads_metadata);

    let mut totals = FolderSizeTotals::default();
    let mut pending = vec![root.clone()];
    // Only the starting point is handled differently (an enumeration failure is `Err`). The first
    // one taken out is that.
    let mut root_pending = true;

    while let Some(dir) = pending.pop() {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }
        let is_root = std::mem::replace(&mut root_pending, false);

        let mut sink = VecSink::default();
        match fs.list_directory(&dir.to_fs_path(), &mut sink, cancel) {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            Err(e) if is_root => return Err(e),
            Err(_) => {
                totals.unreadable += 1;
                continue;
            }
        }

        for item in sink.items {
            if item.file_type == FileType::ParentDir {
                continue;
            }
            // A folder stops at every reparse point whose content cannot be read transparently
            // (#2409. A DFS link counts another share, and descending into HSM / ProjFS ends in
            // 1920 or a recall), and a file skips only name surrogates (it is only counted and its
            // content is not read, so AppExecLink may be counted as 0 bytes. #1481).
            if item.is_link_reparse_point()
                || (item.file_type.is_dir() && item.is_opaque_reparse_point())
            {
                totals.skipped_links += 1;
                continue;
            }
            if item.file_type.is_dir() {
                totals.dirs += 1;
                // Child derivation is the same as double-click / navigate (a single source with
                // `ApplyViewPropsJob`).
                pending.push(dir.child_for_listing_item(&item.path.to_string_lossy(), &item.name));
            } else {
                if let Some(matcher) = &matcher {
                    if reads_metadata && cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        return Err(AppError::OperationCancelled);
                    }
                    if !matcher.matches(&item) {
                        // Files that do not match are skipped silently (it was not that they could
                        // not be read, so they are not counted in `unreadable`).
                        continue;
                    }
                }
                if let Some(tally) = alloc.as_deref_mut() {
                    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        return Err(AppError::OperationCancelled);
                    }
                    tally.add_file(&mut totals, &item.path, item.size);
                    totals.files += 1;
                    totals.bytes = totals.bytes.saturating_add(item.size);
                    if totals.files % ALLOC_PROGRESS_EVERY_FILES == 0 {
                        progress(totals);
                    }
                    continue;
                }
                totals.files += 1;
                totals.bytes = totals.bytes.saturating_add(item.size);
            }
        }
        progress(totals);
    }

    Ok(totals)
}

/// Measures one target. A folder is scanned with [`measure_tree`], and a file returns the size the
/// list holds.
///
/// Files can be mixed into the selection to answer "how many bytes is the total of what was
/// selected". `get_item` is not called again for a file because the list's value is enough, and on
/// the cloud it would be one round trip per item.
///
/// `mask` takes effect only below a folder target. **If the top-level target is a file, it is
/// always counted regardless of `mask`** — silently excluding the one item the user explicitly
/// pointed at by selection, with only the matching term of the held filter, does not make sense.
///
/// When `alloc` is `Some` and `target.path` is `Physical`, the allocation is obtained by probe. If
/// it is not `Physical` (cloud, archive, connection and so on; there is no corresponding entity and
/// the allocation cannot be obtained), the tally is not used and it is measured by the logical
/// size, and the file count is added to `alloc_unknown` and the byte count to `allocated`, and
/// returned (the rule of substitution is only here. The same for files and folders). If `None`, the
/// FS is not hit.
pub fn measure_target(
    fs: &dyn FileSystem,
    target: &FolderSizeTarget,
    cancel: Option<&AtomicBool>,
    progress: &dyn Fn(FolderSizeTotals),
    mask: Option<&SubtreeMask>,
    metadata: &dyn RoleResolver,
    alloc: Option<&mut AllocationTally<'_>>,
) -> Result<FolderSizeTotals, AppError> {
    let physical = matches!(target.path, VirtualPath::Physical(_));
    let substitute = alloc.is_some() && !physical;
    let alloc = if physical { alloc } else { None };

    let mut totals = if !target.is_dir {
        let mut totals = FolderSizeTotals {
            bytes: target.size,
            files: 1,
            ..Default::default()
        };
        if let (Some(tally), VirtualPath::Physical(p)) = (alloc, &target.path) {
            tally.add_file(&mut totals, p, target.size);
        }
        totals
    } else {
        measure_tree(fs, &target.path, cancel, progress, mask, metadata, alloc)?
    };
    if substitute {
        totals.alloc_unknown += totals.files;
        totals.allocated = totals.allocated.saturating_add(totals.bytes);
    }
    Ok(totals)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileItem;
    use crate::tests::mocks::MockFileSystem;
    use std::path::PathBuf;
    use std::sync::Mutex;

    /// Attribute bit of a reparse point (`FILE_ATTRIBUTE_REPARSE_POINT`).
    const REPARSE: u32 = 0x0000_0400;

    /// A resolver with no metadata (for tests that do not use metadata conditions).
    struct NoMetadata;

    impl RoleResolver for NoMetadata {
        fn resolve(
            &self,
            _item: &crate::application::roles_updater::RoleItem,
            _kind: crate::application::roles_updater::RoleKind,
        ) -> Result<crate::application::roles_updater::RoleValue, AppError> {
            Ok(crate::application::roles_updater::RoleValue::Metadata(None))
        }
    }

    /// A resolver that looks up a path -> width table (a path not in the table has no value).
    struct WidthTable(Vec<(PathBuf, u32)>);

    impl RoleResolver for WidthTable {
        fn resolve(
            &self,
            item: &crate::application::roles_updater::RoleItem,
            _kind: crate::application::roles_updater::RoleKind,
        ) -> Result<crate::application::roles_updater::RoleValue, AppError> {
            let meta = self.0.iter().find(|(p, _)| *p == item.path).map(|(_, w)| {
                std::sync::Arc::new(crate::domain::item_metadata::ItemMetadata {
                    width: Some(*w),
                    ..Default::default()
                })
            });
            Ok(crate::application::roles_updater::RoleValue::Metadata(meta))
        }
    }

    fn vpath(path: &str) -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(path))
    }

    fn file(name: &str, parent: &str, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(parent).join(name),
            FileType::File,
            size,
            None,
            0,
        )
    }

    fn dir_with(name: &str, parent: &str, attributes: u32) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(parent).join(name),
            FileType::Directory,
            0,
            None,
            attributes,
        )
    }

    fn dir_tagged(name: &str, parent: &str, tag: u32) -> FileItem {
        dir_with(name, parent, REPARSE).with_reparse_tag(tag)
    }

    fn dir(name: &str, parent: &str) -> FileItem {
        dir_with(name, parent, 0)
    }

    fn measure(fs: &MockFileSystem, root: &str) -> Result<FolderSizeTotals, AppError> {
        measure_tree(fs, &vpath(root), None, &|_| {}, None, &NoMetadata, None)
    }

    /// Adding up everything below recursively. It descends to depth 2, and the intermediate folders
    /// themselves stay at 0 (adding a folder's `size` would count twice).
    #[test]
    fn sums_file_sizes_recursively() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10), dir("sub", r"C:\root")],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\sub"),
            vec![
                file("b.txt", r"C:\root\sub", 20),
                dir("deep", r"C:\root\sub"),
            ],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\sub\deep"),
            vec![file("c.txt", r"C:\root\sub\deep", 30)],
        );

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(totals.bytes, 60, "the files of all levels should be added");
        assert_eq!(totals.files, 3);
        assert_eq!(totals.dirs, 2, "the starting point itself is not counted");
        assert!(!totals.is_partial());
    }

    /// `..` is not counted. If counted, the parent folder would be mixed in as a child, and the
    /// scan would spread to the parent side.
    #[test]
    fn parent_dir_entry_is_ignored() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                FileItem::new(
                    "..".to_string(),
                    PathBuf::from(r"C:\"),
                    FileType::ParentDir,
                    0,
                    None,
                    0,
                ),
                file("a.txt", r"C:\root", 10),
            ],
        );

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(totals.bytes, 10);
        assert_eq!(totals.dirs, 0, "`..` must not be counted as a folder");
    }

    /// Even if one branch below cannot be read, the total of what could be read is returned. The
    /// skipped branch is counted (dropping it silently would show a number smaller than the real
    /// one looking correct).
    #[test]
    fn unreadable_branch_is_counted_and_walk_continues() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                file("a.txt", r"C:\root", 10),
                dir("denied", r"C:\root"),
                dir("ok", r"C:\root"),
            ],
        );
        // `denied` is not registered = enumeration fails with `PathNotFound`.
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\ok"),
            vec![file("b.txt", r"C:\root\ok", 5)],
        );

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(
            totals.bytes, 15,
            "the total of the branches that could be read should be returned"
        );
        assert_eq!(totals.unreadable, 1);
        assert!(
            totals.is_partial(),
            "it should be a state that needs a caveat"
        );
    }

    /// That the starting point itself cannot be read is `Err`. It is different from a failure below
    /// (the test above), and returning 0 bytes could not be told apart from an "empty folder".
    #[test]
    fn unreadable_root_is_an_error() {
        let fs = MockFileSystem::new(vec![]);
        let err = measure(&fs, r"C:\missing").unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)), "actual: {err:?}");
    }

    /// A reparse point is counted without descending. Following it would never finish because of a
    /// junction cycle, and it would count the real thing at the link target twice.
    #[test]
    fn reparse_points_are_skipped_not_followed() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                file("a.txt", r"C:\root", 10),
                dir_with("junction", r"C:\root", REPARSE),
            ],
        );
        // Content that takes effect only if it was followed. Make it large enough that it is
        // noticeable by the count.
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\junction"),
            vec![file("huge.bin", r"C:\root\junction", 1_000_000)],
        );

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(totals.bytes, 10, "the link target must not be counted");
        assert_eq!(totals.skipped_links, 1);
        assert_eq!(totals.dirs, 0, "a folder not descended into is not counted");
        assert!(
            !fs.get_calls()
                .contains(&crate::tests::mocks::CallLog::ListDirectory(PathBuf::from(
                    r"C:\root\junction"
                ))),
            "a reparse point must not be enumerated"
        );
    }

    /// A cloud placeholder (tag 0x9000601A) folder is not a name surrogate, so it is descended into
    /// and its content is counted (#1481). In this application's default-mode enumeration it does
    /// not arrive in this form (with the reparse attribute) (#2397), and the route by which it
    /// arrives has not been confirmed. It is kept as a test that pins the handling of tags that are
    /// not name surrogates.
    #[test]
    fn cloud_placeholder_folder_is_descended() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![dir_tagged("OneDrive", r"C:\root", 0x9000_601A)],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\OneDrive"),
            vec![file("a.txt", r"C:\root\OneDrive", 70)],
        );

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(totals.bytes, 70);
        assert_eq!(totals.files, 1);
        assert_eq!(totals.dirs, 1);
        assert_eq!(totals.skipped_links, 0);
    }

    /// A cloud placeholder file is also counted (#1481).
    ///
    /// In the real local default mode Cloud Files does not look like reparse in the first place,
    /// and even when seen in expose mode it is a transparent tag, so `classify_file_type` makes it
    /// the `File` type (#2402). Here the side where the tag is visible is used as the material, and
    /// the kind is also made `File` as in reality.
    #[test]
    fn cloud_placeholder_file_is_counted() {
        let fs = MockFileSystem::new(vec![]);
        let placeholder = FileItem::new(
            "p.bin".to_string(),
            PathBuf::from(r"C:\root").join("p.bin"),
            FileType::File,
            500,
            None,
            REPARSE,
        )
        .with_reparse_tag(0x9000_601A);
        fs.set_directory_listing(PathBuf::from(r"C:\root"), vec![placeholder]);

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(totals.bytes, 500);
        assert_eq!(totals.files, 1);
        assert_eq!(totals.skipped_links, 0);
    }

    /// Name surrogates (junction 0xA0000003, symbolic link 0xA000000C) are not descended into
    /// (#1481).
    #[test]
    fn name_surrogate_reparse_is_skipped() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                dir_tagged("junc", r"C:\root", 0xA000_0003),
                dir_tagged("sym", r"C:\root", 0xA000_000C),
            ],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\junc"),
            vec![file("huge.bin", r"C:\root\junc", 1_000_000)],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\sym"),
            vec![file("huge.bin", r"C:\root\sym", 1_000_000)],
        );

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(totals.bytes, 0);
        assert_eq!(totals.skipped_links, 2);
        let calls = fs.get_calls();
        for d in [r"C:\root\junc", r"C:\root\sym"] {
            assert!(
                !calls.contains(&crate::tests::mocks::CallLog::ListDirectory(PathBuf::from(
                    d
                ))),
                "{d} must not be enumerated"
            );
        }
    }

    /// An opaque folder that is not a name surrogate (DFS link 0x8000000A, HSM 0x80000004, ProjFS
    /// 0x9000001C) is not descended into either (#2409). Descending into a DFS link makes the DFS
    /// client enumerate another share, and its content would be included in the total.
    ///
    /// Condition to fail: return the folder judgment to `is_link_reparse_point()` (the child's
    /// 1,000,000 bytes are added, and `dirs` counts it too).
    #[test]
    fn opaque_non_surrogate_folders_are_skipped() {
        let fs = MockFileSystem::new(vec![]);
        let tagged = [
            ("dfs", 0x8000_000A),
            ("hsm", 0x8000_0004),
            ("projfs", 0x9000_001C),
        ];
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            tagged
                .iter()
                .map(|(name, tag)| dir_tagged(name, r"C:\root", *tag))
                .collect(),
        );
        for (name, _) in tagged {
            let d = format!(r"C:\root\{name}");
            fs.set_directory_listing(PathBuf::from(&d), vec![file("huge.bin", &d, 1_000_000)]);
        }

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(
            totals.bytes, 0,
            "the content of another share or recall target must not be counted"
        );
        assert_eq!(totals.skipped_links, 3);
        assert_eq!(totals.dirs, 0, "a folder not descended into is not counted");
        assert_eq!(totals.unreadable, 0);
        let calls = fs.get_calls();
        for (name, _) in tagged {
            let d = format!(r"C:\root\{name}");
            assert!(
                !calls.contains(&crate::tests::mocks::CallLog::ListDirectory(PathBuf::from(
                    &d
                ))),
                "{d} must not be enumerated"
            );
        }
    }

    /// A file counts a reparse point that is not a name surrogate (the handling of #1481 is kept in
    /// #2409 too). AppExecLink (`Symlink` type, 0x8000001B) is 0 bytes, and dedup (0x80000013) is
    /// the logical size.
    ///
    /// Condition to fail: skip even files by `is_opaque_reparse_point()` (AppExecLink goes into
    /// `skipped_links` and `files` decreases).
    #[test]
    fn non_surrogate_reparse_files_are_still_counted() {
        let fs = MockFileSystem::new(vec![]);
        let tagged_file = |name: &str, file_type: FileType, size: u64, tag: u32| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(r"C:\root").join(name),
                file_type,
                size,
                None,
                REPARSE | 0x20,
            )
            .with_reparse_tag(tag)
        };
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                tagged_file("app.exe", FileType::Symlink, 0, 0x8000_001B),
                tagged_file("dedup.bin", FileType::File, 7, 0x8000_0013),
            ],
        );

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(
            totals.files, 2,
            "both AppExecLink and the dedup file are counted"
        );
        assert_eq!(totals.bytes, 7);
        assert_eq!(totals.skipped_links, 0);
    }

    /// Even for a file, a reparse point that is a name surrogate (symbolic link 0xA000000C) or has
    /// tag 0 (an FS that has no tag) is skipped without being counted (#1481. Kept even after the
    /// judgment split from folders in #2409).
    ///
    /// Condition to fail: make the judgment only `is_dir() && is_opaque_reparse_point()` (drop the
    /// file side's `is_link_reparse_point()`. A link goes into `files` / `bytes`).
    #[test]
    fn name_surrogate_and_untagged_reparse_files_are_skipped() {
        let fs = MockFileSystem::new(vec![]);
        let reparse_file = |name: &str, tag: u32| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(r"C:\root").join(name),
                FileType::Symlink,
                123,
                None,
                REPARSE | 0x20,
            )
            .with_reparse_tag(tag)
        };
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                reparse_file("link.txt", 0xA000_000C),
                reparse_file("untagged.txt", 0),
                file("a.txt", r"C:\root", 10),
            ],
        );

        let totals = measure(&fs, r"C:\root").unwrap();
        assert_eq!(totals.skipped_links, 2);
        assert_eq!(totals.files, 1, "a link must not be counted as a file");
        assert_eq!(totals.bytes, 10);
    }

    /// A starting point the user explicitly chose is descended into once even if it is itself a
    /// reparse point. Answering 0 to "how many bytes is the content of this junction" is not an
    /// answer.
    #[test]
    fn an_explicitly_chosen_reparse_point_root_is_measured() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\link"),
            vec![file("a.txt", r"C:\link", 42)],
        );

        let target = FolderSizeTarget {
            path: vpath(r"C:\link"),
            name: "link".to_string(),
            size: 0,
            is_dir: true,
            cache_key: None,
            modified: None,
        };
        let totals = measure_target(&fs, &target, None, &|_| {}, None, &NoMetadata, None).unwrap();
        assert_eq!(totals.bytes, 42);
    }

    /// A file is not scanned and the list's size is used as it is (so that the cloud does not make
    /// one round trip per item).
    #[test]
    fn a_file_target_uses_the_listed_size_without_listing() {
        let fs = MockFileSystem::new(vec![]);
        let target = FolderSizeTarget {
            path: vpath(r"C:\root\a.txt"),
            name: "a.txt".to_string(),
            size: 123,
            is_dir: false,
            cache_key: None,
            modified: None,
        };

        let totals = measure_target(&fs, &target, None, &|_| {}, None, &NoMetadata, None).unwrap();
        assert_eq!(totals.bytes, 123);
        assert_eq!(totals.files, 1);
        assert!(
            fs.get_calls().is_empty(),
            "the FS must not be hit for a file: {:?}",
            fs.get_calls()
        );
    }

    /// An already-set cancel exits without enumerating even one folder.
    #[test]
    fn cancellation_aborts_before_listing() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10)],
        );
        let cancel = AtomicBool::new(true);

        let err = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            Some(&cancel),
            &|_| {},
            None,
            &NoMetadata,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, AppError::OperationCancelled));
        assert!(
            fs.get_calls().is_empty(),
            "nothing is enumerated when canceled"
        );
    }

    /// A cancel set midway through the scan also takes effect at a folder boundary. It also checks
    /// that **the remaining branches are not read** (if cancel did not take effect, `sub` would be
    /// enumerated and appear in the call record).
    #[test]
    fn cancellation_aborts_midway() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![dir("sub", r"C:\root"), file("a.txt", r"C:\root", 10)],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\sub"),
            vec![file("b.txt", r"C:\root\sub", 20)],
        );
        let cancel = AtomicBool::new(false);

        let err = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            Some(&cancel),
            &|_| {
                cancel.store(true, Ordering::Relaxed);
            },
            None,
            &NoMetadata,
            None,
        )
        .unwrap_err();

        assert!(matches!(err, AppError::OperationCancelled));
        assert!(
            !fs.get_calls()
                .contains(&crate::tests::mocks::CallLog::ListDirectory(PathBuf::from(
                    r"C:\root\sub"
                ))),
            "the remaining branches must not be read after cancel"
        );
    }

    /// Progress arrives as the cumulative total at that point every time a folder is finished.
    #[test]
    fn progress_reports_running_totals_per_folder() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10), dir("sub", r"C:\root")],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\sub"),
            vec![file("b.txt", r"C:\root\sub", 20)],
        );

        let seen = Mutex::new(Vec::new());
        let totals = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|t| seen.lock().unwrap().push(t.bytes),
            None,
            &NoMetadata,
            None,
        )
        .unwrap();

        let seen = seen.into_inner().unwrap();
        assert_eq!(
            seen,
            vec![10, 30],
            "a cumulative total should arrive for each folder"
        );
        assert_eq!(seen.last().copied(), Some(totals.bytes));
    }

    /// The grand total of several targets is the sum of each result, and the grounds for a caveat
    /// are propagated too.
    #[test]
    fn totals_add_up_across_targets() {
        let mut sum = FolderSizeTotals::default();
        sum.add(FolderSizeTotals {
            bytes: 10,
            files: 1,
            ..Default::default()
        });
        sum.add(FolderSizeTotals {
            bytes: 20,
            files: 2,
            dirs: 1,
            unreadable: 1,
            skipped_links: 0,
            ..Default::default()
        });

        assert_eq!(sum.bytes, 30);
        assert_eq!(sum.files, 3);
        assert_eq!(sum.dirs, 1);
        assert_eq!(sum.unreadable, 1);
        assert!(
            sum.is_partial(),
            "if even one is incomplete, the grand total is incomplete"
        );
    }

    // ─── Mask of the held filter (#1347, #2229) ─────────────────────────────────

    /// Adds only files that match the mask. Folders are not narrowed and are always followed (the
    /// way `dirs` is counted is the same as without a mask).
    #[test]
    fn masked_measure_counts_matching_files_only() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                file("x.jpg", r"C:\root", 10),
                file("y.txt", r"C:\root", 20),
                dir("sub", r"C:\root"),
            ],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\sub"),
            vec![file("z.jpg", r"C:\root\sub", 5)],
        );

        let parsed = SubtreeMask::parse("*.jpg");
        let totals = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| {},
            Some(&parsed),
            &NoMetadata,
            None,
        )
        .unwrap();

        assert_eq!(
            totals.bytes, 15,
            "only the files matching *.jpg should be added"
        );
        assert_eq!(totals.files, 2);
        assert_eq!(
            totals.dirs, 1,
            "folders are always followed even with a mask"
        );

        // Contrast: removing the mask also adds the part of `y.txt`, giving 35.
        let unmasked = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| {},
            None,
            &NoMetadata,
            None,
        )
        .unwrap();
        assert_eq!(unmasked.bytes, 35);
    }

    /// A mask of metadata conditions (#2577) reads the value for each file and counts only those
    /// that match. Condition to fail: drop the metadata conditions (all jpg are counted), or treat
    /// no value as a match.
    #[test]
    fn masked_measure_reads_metadata() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                file("big.jpg", r"C:\root", 10),
                file("small.jpg", r"C:\root", 20),
                file("none.jpg", r"C:\root", 40),
                dir("sub", r"C:\root"),
            ],
        );
        fs.set_directory_listing(
            PathBuf::from(r"C:\root\sub"),
            vec![file("big2.jpg", r"C:\root\sub", 5)],
        );
        let resolver = WidthTable(vec![
            (PathBuf::from(r"C:\root\big.jpg"), 4000),
            (PathBuf::from(r"C:\root\small.jpg"), 800),
            (PathBuf::from(r"C:\root\sub\big2.jpg"), 2000),
        ]);
        let mask = SubtreeMask::parse("*.jpg width:>1000");

        let totals = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| {},
            Some(&mask),
            &resolver,
            None,
        )
        .unwrap();

        assert_eq!(
            totals.bytes, 15,
            "only the 2 items with width > 1000 should be added"
        );
        assert_eq!(totals.files, 2);
        assert_eq!(totals.dirs, 1);
    }

    /// A resolver that counts the calls on each read and sets an abort on the first one.
    struct CancelOnRead<'a> {
        cancel: &'a AtomicBool,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl RoleResolver for CancelOnRead<'_> {
        fn resolve(
            &self,
            _item: &crate::application::roles_updater::RoleItem,
            _kind: crate::application::roles_updater::RoleKind,
        ) -> Result<crate::application::roles_updater::RoleValue, AppError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.cancel.store(true, Ordering::Relaxed);
            Ok(crate::application::roles_updater::RoleValue::Metadata(None))
        }
    }

    /// With a mask of metadata conditions (#2577), abort is checked for each file even within the
    /// same folder.
    ///
    /// Condition to fail: the abort check is only at folder boundaries, and even if aborted during
    /// the read of the first item, the rest of the same folder keeps being read.
    #[test]
    fn masked_measure_stops_reading_metadata_at_cancellation() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![
                file("a.jpg", r"C:\root", 1),
                file("b.jpg", r"C:\root", 1),
                file("c.jpg", r"C:\root", 1),
            ],
        );
        let cancel = AtomicBool::new(false);
        let resolver = CancelOnRead {
            cancel: &cancel,
            calls: Default::default(),
        };
        let mask = SubtreeMask::parse("*.jpg width:>1000");

        let res = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            Some(&cancel),
            &|_| {},
            Some(&mask),
            &resolver,
            None,
        );

        assert!(matches!(res, Err(AppError::OperationCancelled)));
        assert_eq!(resolver.calls.load(Ordering::Relaxed), 1);
    }

    /// If the top-level target is a file, it is always counted regardless of the mask (silently
    /// excluding the one item the user explicitly selected, with only the matching term of the held
    /// filter, does not make sense).
    #[test]
    fn masked_measure_still_counts_a_selected_file() {
        let fs = MockFileSystem::new(vec![]);
        let target = FolderSizeTarget {
            path: vpath(r"C:\root\a.txt"),
            name: "a.txt".to_string(),
            size: 123,
            is_dir: false,
            cache_key: None,
            modified: None,
        };
        let parsed = SubtreeMask::parse("*.jpg");

        let totals = measure_target(
            &fs,
            &target,
            None,
            &|_| {},
            Some(&parsed),
            &NoMetadata,
            None,
        )
        .unwrap();

        assert_eq!(
            totals.bytes, 123,
            "even if the name does not match, the chosen file itself should be counted as before"
        );
        assert_eq!(totals.files, 1);
    }

    // ─── Disk allocation (#1481) ─────────────────────────────────────────────────

    /// One row of `MockProbe::new` (path, allocation, link_id).
    type ProbeRow<'a> = (&'a str, u64, Option<(u64, u128)>);

    /// The response table of the mock probe. A path not listed is `Err`. It records the paths that
    /// were called.
    struct MockProbe {
        table: std::collections::HashMap<PathBuf, FileAllocation>,
        calls: Mutex<Vec<PathBuf>>,
    }

    impl MockProbe {
        fn new(entries: &[ProbeRow<'_>]) -> Self {
            Self {
                table: entries
                    .iter()
                    .map(|(p, allocated, link_id)| {
                        (
                            PathBuf::from(p),
                            FileAllocation {
                                allocated: *allocated,
                                link_id: *link_id,
                            },
                        )
                    })
                    .collect(),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn probe(&self, path: &std::path::Path) -> Result<FileAllocation, AppError> {
            self.calls.lock().unwrap().push(path.to_path_buf());
            self.table
                .get(path)
                .copied()
                .ok_or_else(|| AppError::PathNotFound(path.display().to_string()))
        }

        fn call_count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
    }

    fn file_target(path: &str, size: u64) -> FolderSizeTarget {
        FolderSizeTarget {
            path: vpath(path),
            name: "f".to_string(),
            size,
            is_dir: false,
            cache_key: None,
            modified: None,
        }
    }

    fn dir_target(path: &str) -> FolderSizeTarget {
        FolderSizeTarget {
            path: vpath(path),
            name: "d".to_string(),
            size: 0,
            is_dir: true,
            cache_key: None,
            modified: None,
        }
    }

    /// The allocation is the sum of the values the probe returned (not the logical size).
    #[test]
    fn allocation_sums_probe_results() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10), file("b.txt", r"C:\root", 20)],
        );
        let mock = MockProbe::new(&[
            (r"C:\root\a.txt", 4096, None),
            (r"C:\root\b.txt", 8192, None),
        ]);
        let probe = |p: &std::path::Path| mock.probe(p);
        let mut tally = AllocationTally::new(&probe);

        let totals = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| {},
            None,
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap();

        assert_eq!(totals.allocated, 12288);
        assert_eq!(totals.bytes, 30, "the logical size is counted separately");
        assert_eq!(totals.alloc_unknown, 0);
        assert_eq!(totals.deduped_links, 0);
    }

    /// Two names of the same entity count the allocation only once. The logical size is added for
    /// each name.
    #[test]
    fn hardlink_counted_once_within_tree() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10), file("b.txt", r"C:\root", 10)],
        );
        let id = Some((1, 7));
        let mock = MockProbe::new(&[(r"C:\root\a.txt", 4096, id), (r"C:\root\b.txt", 4096, id)]);
        let probe = |p: &std::path::Path| mock.probe(p);
        let mut tally = AllocationTally::new(&probe);

        let totals = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| {},
            None,
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap();

        assert_eq!(totals.allocated, 4096, "the allocation only once");
        assert_eq!(totals.deduped_links, 1);
        assert_eq!(totals.bytes, 20, "the logical size is added both times");
        assert_eq!(totals.files, 2);
    }

    /// If the tally is shared, nothing is added twice even across targets.
    #[test]
    fn hardlink_counted_once_across_targets() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(PathBuf::from(r"C:\one"), vec![file("a.txt", r"C:\one", 10)]);
        fs.set_directory_listing(PathBuf::from(r"C:\two"), vec![file("b.txt", r"C:\two", 10)]);
        let id = Some((1, 7));
        let mock = MockProbe::new(&[(r"C:\one\a.txt", 4096, id), (r"C:\two\b.txt", 4096, id)]);
        let probe = |p: &std::path::Path| mock.probe(p);
        let mut tally = AllocationTally::new(&probe);

        let mut sum = FolderSizeTotals::default();
        for t in [dir_target(r"C:\one"), dir_target(r"C:\two")] {
            sum.add(
                measure_target(&fs, &t, None, &|_| {}, None, &NoMetadata, Some(&mut tally))
                    .unwrap(),
            );
        }

        assert_eq!(sum.allocated, 4096);
        assert_eq!(sum.deduped_links, 1);
    }

    /// If the allocation cannot be obtained, the logical size is substituted and counted. It does
    /// not harm logical completeness, so `is_partial` is not set (whether to cache is decided by
    /// the logical only).
    #[test]
    fn probe_failure_falls_back_to_logical_size() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10)],
        );
        let mock = MockProbe::new(&[]);
        let probe = |p: &std::path::Path| mock.probe(p);
        let mut tally = AllocationTally::new(&probe);

        let totals = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| {},
            None,
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap();

        assert_eq!(totals.alloc_unknown, 1);
        assert_eq!(totals.allocated, 10);
        assert!(!totals.is_partial());
    }

    /// Without a tally, the probe is never called and the allocation stays 0.
    #[test]
    fn no_tally_never_probes() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10)],
        );
        let mock = MockProbe::new(&[(r"C:\root\a.txt", 4096, None)]);

        let totals = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| {},
            None,
            &NoMetadata,
            None,
        )
        .unwrap();

        assert_eq!(mock.call_count(), 0);
        assert_eq!(totals.allocated, 0);
        assert_eq!(totals.alloc_unknown, 0);
    }

    /// A file target is also probed and its allocation added if Physical (the substitution for
    /// non-Physical is a separate test).
    #[test]
    fn file_target_is_probed_in_on_disk_mode() {
        let fs = MockFileSystem::new(vec![]);
        let mock = MockProbe::new(&[(r"C:\root\a.txt", 4096, None)]);
        let probe = |p: &std::path::Path| mock.probe(p);
        let mut tally = AllocationTally::new(&probe);

        let totals = measure_target(
            &fs,
            &file_target(r"C:\root\a.txt", 10),
            None,
            &|_| {},
            None,
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap();

        assert_eq!(mock.call_count(), 1);
        assert_eq!(totals.allocated, 4096);
        assert_eq!(totals.bytes, 10);
    }

    /// A file excluded by the mask is not probed (and not added to the allocation either).
    #[test]
    fn masked_out_files_are_not_probed() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("x.jpg", r"C:\root", 10), file("y.txt", r"C:\root", 20)],
        );
        let mock = MockProbe::new(&[
            (r"C:\root\x.jpg", 4096, None),
            (r"C:\root\y.txt", 4096, None),
        ]);
        let probe = |p: &std::path::Path| mock.probe(p);
        let mut tally = AllocationTally::new(&probe);
        let parsed = SubtreeMask::parse("*.jpg");

        let totals = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| {},
            Some(&parsed),
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap();

        assert_eq!(
            *mock.calls.lock().unwrap(),
            vec![PathBuf::from(r"C:\root\x.jpg")]
        );
        assert_eq!(totals.allocated, 4096);
    }

    /// When there is a tally, cancellation is checked for each file. If it is set inside a probe,
    /// the next file of the same folder is not probed.
    #[test]
    fn cancellation_checked_per_file_with_tally() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10), file("b.txt", r"C:\root", 10)],
        );
        let cancel = AtomicBool::new(false);
        let calls = Mutex::new(0usize);
        let probe = |_: &std::path::Path| {
            *calls.lock().unwrap() += 1;
            cancel.store(true, Ordering::Relaxed);
            Ok(FileAllocation {
                allocated: 4096,
                link_id: None,
            })
        };
        let mut tally = AllocationTally::new(&probe);

        let err = measure_tree(
            &fs,
            &vpath(r"C:\root"),
            Some(&cancel),
            &|_| {},
            None,
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap_err();

        assert!(matches!(err, AppError::OperationCancelled));
        assert_eq!(
            *calls.lock().unwrap(),
            1,
            "the second item must not be probed"
        );
    }

    /// A `VirtualPath` that is not Physical (a `Shell` whose `to_fs_path()` matches the mock's
    /// registered path).
    fn non_physical(path: &str) -> VirtualPath {
        VirtualPath::Shell(path.to_string())
    }

    /// A folder target that is not Physical does not use the tally (0 probes), substitutes the
    /// logical size, and counts the number of files in `alloc_unknown`.
    #[test]
    fn non_physical_folder_target_substitutes_logical_size() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from(r"C:\root"),
            vec![file("a.txt", r"C:\root", 10), file("b.txt", r"C:\root", 20)],
        );
        let mock = MockProbe::new(&[
            (r"C:\root\a.txt", 4096, None),
            (r"C:\root\b.txt", 4096, None),
        ]);
        let probe = |p: &std::path::Path| mock.probe(p);
        let mut tally = AllocationTally::new(&probe);
        let target = FolderSizeTarget {
            path: non_physical(r"C:\root"),
            ..dir_target(r"C:\root")
        };

        let totals = measure_target(
            &fs,
            &target,
            None,
            &|_| {},
            None,
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap();

        assert_eq!(mock.call_count(), 0);
        assert_eq!(totals.files, 2);
        assert_eq!(totals.bytes, 30);
        assert_eq!(totals.alloc_unknown, totals.files);
        assert_eq!(totals.allocated, totals.bytes);
    }

    /// A file target that is not Physical is also not probed, the logical size is substituted and 1
    /// item is counted.
    #[test]
    fn non_physical_file_target_substitutes_logical_size() {
        let fs = MockFileSystem::new(vec![]);
        let mock = MockProbe::new(&[(r"C:\root\a.txt", 4096, None)]);
        let probe = |p: &std::path::Path| mock.probe(p);
        let mut tally = AllocationTally::new(&probe);
        let target = FolderSizeTarget {
            path: non_physical(r"C:\root\a.txt"),
            ..file_target(r"C:\root\a.txt", 10)
        };

        let totals = measure_target(
            &fs,
            &target,
            None,
            &|_| {},
            None,
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap();

        assert_eq!(mock.call_count(), 0);
        assert_eq!(totals.alloc_unknown, 1);
        assert_eq!(totals.allocated, 10);
    }

    /// In allocation mode, intermediate progress is emitted even within one folder (with 600 items,
    /// 3 times: at 256, at 512, and at the end). Without a tally, only once at the folder boundary.
    #[test]
    fn progress_is_reported_within_a_folder_with_tally() {
        let fs = MockFileSystem::new(vec![]);
        let items: Vec<FileItem> = (0..600)
            .map(|i| file(&format!("f{i}.txt"), r"C:\root", 1))
            .collect();
        fs.set_directory_listing(PathBuf::from(r"C:\root"), items);
        let probe = |_: &std::path::Path| {
            Ok(FileAllocation {
                allocated: 4096,
                link_id: None,
            })
        };

        let count = std::cell::Cell::new(0usize);
        let mut tally = AllocationTally::new(&probe);
        measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| count.set(count.get() + 1),
            None,
            &NoMetadata,
            Some(&mut tally),
        )
        .unwrap();
        assert!(count.get() >= 3, "actual: {}", count.get());

        count.set(0);
        measure_tree(
            &fs,
            &vpath(r"C:\root"),
            None,
            &|_| count.set(count.get() + 1),
            None,
            &NoMetadata,
            None,
        )
        .unwrap();
        assert_eq!(count.get(), 1);
    }
}
