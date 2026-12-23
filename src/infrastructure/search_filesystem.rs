//! The pseudo file system that supplies search results (`search://`) (#482, #650).
//!
//! Navigating to `search://{base}?q={term}...` is resolved by `FileSystemRouter` to this file
//! system, which recursively walks the base folder and lists the items that satisfy every
//! condition of the `SearchQuery` (partial name match, type, modified time). The metadata
//! conditions (`width:` etc., #2572) are evaluated by [`ItemFilter::matches`], which reads the
//! actual file one item at a time (they are not sent to an index or a server).
//! The `FileItem.path` of a result keeps the absolute path of the actual item.
//!
//! Only the **empty-folder condition (`empty=folders`, #941)** changes the shape of the
//! enumeration. "Effectively empty" is not decided until everything below a folder has been
//! seen, so the walk is post-order and the result is **only the outermost empty folders** (if the
//! parent is effectively empty, the empty folders below it are not listed). The convention
//! avoids a failure when the listed results are deleted together: after the parent has been
//! moved to the Recycle Bin, the path of the child is gone.
//!
//! **Dispatch convention for the path argument**: each method of `FileSystem` answers with a
//! synthetic response (running the search, a synthetic Directory item) when the given path is
//! the `search://` search location itself, and delegates to `base_fs` otherwise (the actual path
//! of a search result item). Without the delegation the file system would return "the whole
//! search for any path", and a cross-FS copy or the recursive enumeration of a drag
//! (`collect_directory(fs, item_path)`) would recurse forever.
//!
//! The write capabilities (`as_writable` etc.) are delegated to `base_fs` as well. A search
//! result has the actual local path, so delete, rename and use as a copy source work as they
//! are, as in Explorer's search results. The search location itself has no actual item, so a
//! write "to" a search result (using it as a paste destination, etc.) is rejected in advance by
//! the presentation layer. `as_compressible` is not delegated because its default destination
//! would be the search URL, which is undefined.
//!
//! A search result rides on tabs, history and bookmarks as an ordinary location (equivalent to
//! Dolphin's `baloosearch://` / DolphinQuery). The walk supplies items incrementally through
//! `sink.push_batch` and can be canceled midway with `cancel` (the same contract as the
//! streaming enumeration of #533).
//!
//! **The base file system is not necessarily local (#652).** The walk is nothing but a recursion
//! of `list_directory` on `base_fs: Arc<dyn FileSystem>`, so passing a cloud file system makes
//! it a search under the cloud folder as it is. Which base is walked with which file system is
//! decided by the backend ([`RecursiveWalkSearchBackend`] / [`CloudSearchBackend`] /
//! [`ConnectionSearchBackend`]).

use crate::application::navigator::child_location_of;
use crate::domain::connection_provider::is_connection_lost;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::exclude_patterns::ExcludePatterns;
use crate::domain::file_system::{
    CompressibleFileSystem, FileItem, FileSystem, FileType, ListingSink, NameEquivalence,
    RelativeLocation, ShellActionFileSystem, VecSink, WritableFileSystem,
};
use crate::domain::fs_resolver::LocationFileSystemResolver;
use crate::domain::item_metadata::MetadataSortValues;
use crate::domain::search_backend::{SearchBackendProvider, SearchIndex, SearchIndexToggle};
use crate::domain::tag::{TagStore, TagStoreSource};
use crate::domain::virtual_path::{
    MetadataMatcher, RootError, SearchMatcher, SearchQuery, VirtualPath,
    is_recycle_bin_root_parsing_name,
};
use crate::domain::visibility_filter::VisibilityFilter;
use crate::domain::watcher::FsEvent;
use crate::infrastructure::everything_search::{EverythingIndex, EverythingSearchBackend};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The prefix of a `search://` search location URL.
pub const SEARCH_URL_PREFIX: &str = "search://";

/// The maximum number of bytes scanned per file by the content search (`content=`, #800). A file
/// over this is skipped — not opened (known size) or cut off midway (stale size) — so that a huge
/// file cannot run away. A practical limit assuming a content search of text/code.
const MAX_CONTENT_SCAN_BYTES: u64 = 8 * 1024 * 1024;

/// Whether the given path is the search location itself (`search://...`).
/// If false it is the actual path of a search result item, and it is delegated to base_fs.
fn is_search_location(path: &Path) -> bool {
    path.to_string_lossy().starts_with(SEARCH_URL_PREFIX)
}

/// The character that separates levels in the "Location" column of a local base (#653 / #1303) =
/// the Windows path separator.
pub const LOCAL_LOCATION_SEPARATOR: char = '\\';

/// The character that separates levels in the "Location" column of a cloud base = the URL
/// separator. The connection file systems (SFTP / FTP / WebDAV / S3) use the same character
/// because their address is also a `/`-separated path on the server.
pub const CLOUD_LOCATION_SEPARATOR: char = '/';

/// Decides the separator of the "Location" column from the kind of the base (#1303). **The single
/// source.**
///
/// It matches the notation in which the breadcrumbs and the address bar show that location —
/// `C:\Users\me\docs` for local, `https://.../Documents/docs` for cloud, `sftp://.../docs` for a
/// connection file system. If only the column used another style, the same hierarchy would show
/// a different face depending on the location on screen.
///
/// The base of one search result view is one, so **the two kinds never mix in the same column**
/// (they look mixed only when comparing tabs with different bases, and that is expected to
/// differ).
fn location_separator(base: &VirtualPath) -> char {
    if base.is_cloud() || base.is_connection() {
        CLOUD_LOCATION_SEPARATOR
    } else {
        LOCAL_LOCATION_SEPARATOR
    }
}

// Adding the name of the folder one level down to a location is [`RelativeLocation::child`]
// (#1303 / #1645 / #1947). This used to concatenate a string for display here, but **a
// concatenated string cannot be split back at the separator** — on a file system whose names can
// contain the separator (Google Drive) it mixed up the destination of a hierarchy-preserving
// copy, so the location is now carried as a list of segments and the display value is derived
// from it. For the flat-ID clouds, where even a list of segments is not enough (a pair of
// `id:name` is needed), the canonical location is carried along as well.

/// The means of collecting the matching items (#1301). The delegation (write, shell, external
/// open, read) is the same for both, so only the enumeration of the search location itself
/// differs.
#[derive(Clone)]
enum SearchStrategy {
    /// Recurse depth-first over `list_directory` of the base file system (the default).
    Walk,
    /// Leave the server-side search to the base file system's
    /// [`SearchableFileSystem`](crate::domain::file_system::SearchableFileSystem), and re-check the
    /// returned items against the metadata conditions. Besides the clouds
    /// ([`CloudSearchBackend`]), the Recycle Bin ([`RecycleBinSearchBackend`], a one-level
    /// enumeration through the shell with no server involved) is also collected with this
    /// strategy.
    Server,
    /// Leave it to an external index, and fall back to a walk if the index cannot answer for the
    /// origin (#651).
    ///
    /// `toggle` is the shared switch of the "use the index" setting. **It is checked at every
    /// enumeration** — a search file system stays alive in a tab and is re-enumerated (F5,
    /// redisplaying the tab), so if it were checked only at creation, a tab would keep using the
    /// index even after the setting is turned off after opening it (a review finding on
    /// PR#2096).
    Index {
        index: Arc<dyn SearchIndex>,
        toggle: SearchIndexToggle,
    },
}

/// A relay that filters the results of a server-side search by the metadata conditions (name,
/// type, modified time) before passing them to the real sink (#1301).
///
/// The filtering is placed on the sink side so that it is applied whenever a batch arrives —
/// without waiting for all the pages. It keeps the page-by-page incremental display while
/// preventing an item outside the conditions from appearing in the list even for a moment.
///
/// The results of an index or a server are obtained directly without walking the ancestors, so
/// what is under an ancestor that drops out of the view (#2338) is also dropped here
/// (`ancestors`).
struct FilteringSink<'a, 'm> {
    filter: &'a ItemFilter<'a, 'm>,
    ancestors: VisibleAncestors<'a>,
    sink: &'a mut dyn ListingSink,
}

impl ListingSink for FilteringSink<'_, '_> {
    fn push_batch(&mut self, items: Vec<FileItem>) {
        let kept: Vec<FileItem> = items
            .into_iter()
            .filter(|item| {
                // Put the cheap checks (type, exclusion, ancestors) first and `matches`, which may
                // do I/O (the metadata conditions read the actual file one item at a time,
                // #2572), last. The results of an index or a server have many items that are
                // going to be discarded, and reading first would open the property store for a
                // row that is dropped.
                item.file_type != FileType::ParentDir
                    && !self.filter.excluded_with_ancestors(item)
                    && !item
                        .relative_dir
                        .as_ref()
                        .is_some_and(|rel| self.ancestors.hides_any(rel.segments()))
                    && self.filter.matches(item)
            })
            .collect();
        if !kept.is_empty() {
            self.sink.push_batch(kept);
        }
    }
}

/// A relay that concatenates the prefix location of an origin ([`SearchRoot::prefix`], #1400) to
/// the walk results of that origin.
///
/// If the origin is `base` itself (`prefix` is `None`) it passes through — the current behavior
/// (a single origin) does not change. [`FilteringSink`] must judge the conditions and exclusion
/// by **the location seen from the origin** (before the prefix), so the concatenation is done
/// outside (after) it.
struct PrefixSink<'a> {
    prefix: Option<&'a RelativeLocation>,
    sink: &'a mut dyn ListingSink,
}

impl ListingSink for PrefixSink<'_> {
    fn push_batch(&mut self, items: Vec<FileItem>) {
        let Some(prefix) = self.prefix else {
            self.sink.push_batch(items);
            return;
        };
        let items: Vec<FileItem> = items
            .into_iter()
            .map(|item| {
                let rel = match item.relative_dir.as_ref() {
                    Some(rel) => rel.under(prefix),
                    None => prefix.clone(),
                };
                item.with_relative_dir(Some(rel))
            })
            .collect();
        self.sink.push_batch(items);
    }
}

/// Reads the metadata values from the actual file of `item`. It is shared by the metadata
/// conditions of the search (#2572) and the auto-assign rules with metadata conditions that
/// `tag:` looks up (#2578) — if the two read differently, "the badge is shown but it disappears
/// when filtering with `tag:`" happens.
///
/// For the reasons it returns `None` without reading (a folder and `..` have no values, an item
/// whose path is not absolute does no I/O, an abnormal name the shell cannot address, after
/// cancellation) see the doc of [`ItemFilter::metadata_matches`]. It reads only when called (the
/// caller narrows down with the cheap conditions first).
fn read_metadata_values(
    item: &FileItem,
    cancel: Option<&AtomicBool>,
) -> Option<MetadataSortValues> {
    if item.is_dir()
        || item.file_type == FileType::ParentDir
        || !item.path.is_absolute()
        || crate::infrastructure::win32_path::has_shell_unaddressable_component(&item.path)
        || cancel.is_some_and(|c| c.load(Ordering::Relaxed))
    {
        return None;
    }
    let _com = crate::infrastructure::com_scope::ComScope::new();
    crate::infrastructure::item_metadata::read_item_metadata(&item.path)
        .map(|meta| MetadataSortValues::from(Arc::new(meta)))
}

/// The check of the tag condition (`tag:`, #1319).
///
/// It cannot be put in `SearchMatcher` because the derivation item → identity key lives in the
/// application layer (the single source in `item_location`) and cannot be called from the
/// domain. The domain goes as far as passing the condition through
/// [`SearchMatcher::required_tags`] (the same division as `content`).
struct TagCondition {
    store: Arc<dyn TagStore>,
    /// The location of the list this row is in (`search://{base}?…`).
    ///
    /// Held so that the key is derived through **the same function as the badges of the list**
    /// (`item_identity_key`). The `path` of a row is a boundary path of the base file system, so
    /// it cannot be restored without knowing the origin (#1774).
    listing: VirtualPath,
    /// The tag names where each element of the AND is an OR (lowercased).
    groups: Vec<Vec<String>>,
}

impl TagCondition {
    /// Built only when the condition and the assignment table are both available. **When the tag
    /// feature is not wired, falling to the "never matches" side instead of `None`** is the job
    /// of the caller ([`ItemFilter::new`]) — if the condition were dropped silently, every item
    /// would line up in a list that was supposed to be narrowed.
    fn new(store: Arc<dyn TagStore>, groups: &[Vec<String>], listing: VirtualPath) -> Self {
        Self {
            store,
            listing,
            groups: groups
                .iter()
                .map(|g| g.iter().map(|n| n.to_lowercase()).collect())
                .collect(),
        }
    }

    /// `cancel` is the cancel mark ([`ItemFilter::with_cancel`]). It is what the actual-file read
    /// looks at when a rule with a metadata condition (#2578) needs the values.
    fn matches(&self, item: &FileItem, cancel: Option<&AtomicBool>) -> bool {
        let Some(key) = crate::application::navigator::item_identity_key(&self.listing, item)
        else {
            // At a location where no identity key can be made, it cannot be confirmed that
            // "that tag is attached". What cannot be confirmed is excluded (the same way of
            // falling as [`ItemFilter::unverifiable`]).
            return false;
        };
        // The limit to a rule's "location" is judged by **the ancestor witness** (#1455. The
        // identity key cannot walk the ancestors of Google Drive / Box, and in a search result
        // even the location loses the ancestors). This also goes through the same derivation as
        // the badges of the list.
        let scope = crate::application::navigator::scope_witness(&self.listing, item);
        // **The same entry** as the badges of the list (including those from rules, #1455).
        // Going through another entry causes the mismatch "the badge is shown but it disappears
        // when filtering with `tag:`".
        //
        // The values for a rule with a metadata condition (#2578) are read from the file on the
        // spot, because there are no scanned keys as there are in the list. The provider is
        // called only after the cheap conditions pass, at most once per item.
        let names: Vec<String> = self
            .store
            .tags_for_item(&key, scope.as_deref(), item, &|| {
                read_metadata_values(item, cancel)
            })
            .into_iter()
            .map(|t| t.name.to_lowercase())
            .collect();
        self.groups
            .iter()
            .all(|group| group.iter().any(|want| names.contains(want)))
    }
}

/// **Unifies** the decision whether one item goes into the results (#1319).
///
/// The metadata conditions ([`SearchMatcher::matches`]) and the tag condition are owned by
/// different layers, but calling them in separate places would create a route where only one of
/// them applies. Inside `SearchFileSystem`, `matcher.matches` is never called directly; always
/// go through this.
///
/// The metadata conditions (#2572) are also evaluated here by reading the actual file one item
/// at a time. They are not sent to Everything or a server search, and narrow down in a later
/// stage (the same as `tag:`).
struct ItemFilter<'a, 'm> {
    matcher: &'a SearchMatcher<'m>,
    tags: Option<TagCondition>,
    /// There is a tag condition but no assignment table (the tag feature is not wired). Makes
    /// **every item a mismatch**. If the condition were dropped silently, every item would line
    /// up in a list that was supposed to be narrowed — the same way of falling as the handling of
    /// the modified time, "what cannot be confirmed is excluded" (`matches`).
    unverifiable: bool,
    /// The exclusion patterns (`exclude:`, #1400). `None` if not specified.
    exclude: Option<ExcludePatterns>,
    /// The display rules of the list (hidden attribute, always-hidden patterns, #2338). They come
    /// from the receiver of the enumeration ([`ListingSink::visibility`]) or the caller of a
    /// diff. `None` means there are no rules = descent is not narrowed (the conventional behavior
    /// when enumerating to a receiver that has no rules).
    visibility: Option<VisibilityFilter>,
    /// The cancel mark ([`Self::with_cancel`]). Checked before the I/O of the metadata
    /// conditions.
    cancel: Option<&'a AtomicBool>,
}

impl<'a, 'm> ItemFilter<'a, 'm> {
    fn new(
        matcher: &'a SearchMatcher<'m>,
        store: Option<&Arc<dyn TagStore>>,
        listing: &VirtualPath,
        exclude: Option<ExcludePatterns>,
        visibility: Option<VisibilityFilter>,
    ) -> Self {
        let groups = matcher.required_tags();
        let (tags, unverifiable) = match (groups.is_empty(), store) {
            (true, _) => (None, false),
            (false, Some(store)) => (
                Some(TagCondition::new(store.clone(), groups, listing.clone())),
                false,
            ),
            (false, None) => (None, true),
        };
        Self {
            matcher,
            tags,
            unverifiable,
            exclude,
            visibility,
            cancel: None,
        }
    }

    /// Gives it a cancel mark. After it is set, [`Self::metadata_matches`] returns a **mismatch
    /// without reading**. The walk looks at cancellation only per directory, so it does not stop
    /// while one directory holds thousands of images — once reading stops here, the rest flows
    /// fast and stops (#2572).
    fn with_cancel(mut self, cancel: Option<&'a AtomicBool>) -> Self {
        self.cancel = cancel;
        self
    }

    /// Whether `item` drops out of the list by the display rules (#2338). It does not descend
    /// below a folder that drops out — dropping the row is the receiver's job, but only the
    /// walking side can stop the descent.
    fn hidden_from_view(&self, item: &FileItem) -> bool {
        self.visibility.as_ref().is_some_and(|v| !v.admits(item))
    }

    /// A checker that verifies the ancestor levels against the display rules (#2338). For the
    /// meaning of `stat` / `cancel` see [`VisibleAncestors`].
    fn ancestors<'s>(
        &'s self,
        stat: Option<(&'s dyn FileSystem, &'s Path)>,
        cancel: Option<&'s AtomicBool>,
    ) -> VisibleAncestors<'s> {
        VisibleAncestors {
            visibility: self.visibility.as_ref(),
            stat,
            cancel,
            memo: HashMap::new(),
        }
    }

    fn matches(&self, item: &FileItem) -> bool {
        !self.unverifiable
            && self.matcher.matches(item)
            && self
                .tags
                .as_ref()
                .is_none_or(|t| t.matches(item, self.cancel))
            && self
                .matcher
                .metadata()
                .is_none_or(|m| self.metadata_matches(item, m))
    }

    /// Evaluates the metadata conditions (`width:` / `taken:` / `artist:` etc., #2572) by reading
    /// the actual file of `item`. It is called only for an item that passed the cheap conditions
    /// (name, tag) — it opens the property store for every item, so narrow down first.
    ///
    /// - A folder and `..` have no values, so they are a mismatch.
    /// - An item whose `item.path` is not an absolute path (a cloud flat ID, a URL-shaped FS
    ///   boundary path) does no I/O and is a mismatch. As with `attr:`, "the metadata conditions
    ///   match 0 items for that origin". Passing a relative path to Win32 as it is would read a
    ///   different item relative to the current directory.
    ///
    /// **Why a [`ComScope`] is set up here**: the follow-up ([`SearchFileSystem::rematch`]) runs
    /// on `nf-search-rematch` (a bare `std::thread`, COM uninitialized). If uninitialized, the
    /// property store cannot be opened, and rows that should match vanish from the results at
    /// every watch diff. `ComScope` is harmless because on a thread that is already initialized
    /// (a job worker) it is balanced by `S_FALSE`.
    ///
    /// An abnormal name the shell cannot address (trailing period or space, #1706) also does no I/O
    /// and is a mismatch.
    /// [`read_item_metadata`](crate::infrastructure::item_metadata::read_item_metadata) assumes the
    /// caller has already excluded them; passing `a.jpg.` would read a different `a.jpg` through
    /// Win32 normalization. If cancellation is set ([`Self::with_cancel`]) this too is a mismatch
    /// without reading.
    fn metadata_matches(&self, item: &FileItem, m: &MetadataMatcher) -> bool {
        read_metadata_values(item, self.cancel).is_some_and(|values| m.matches(&values))
    }

    fn empty_folders_only(&self) -> bool {
        self.matcher.empty_folders_only()
    }

    fn content_needle(&self) -> Option<&str> {
        self.matcher.content_needle()
    }

    /// Whether `item` matches the exclusion patterns by its name alone (#1400). [`Self::walk`]
    /// uses it to stop the recursion by name — if the item itself is excluded, what is below it is
    /// not listed either.
    fn excluded_by_name(&self, item: &FileItem) -> bool {
        self.exclude
            .as_ref()
            .is_some_and(|e| e.excludes(&item.name, item.is_dir()))
    }

    /// The exclusion check of a **parent level** (#2250), used when the relative path of a watch
    /// event ([`SearchFileSystem::rematch`]) is verified level by level. Whether one level of a
    /// name known to be a folder hits the exclusion patterns — a parent is always a folder, so it
    /// is judged with `is_dir = true` fixed.
    fn excluded_ancestor_segment(&self, name: &str) -> bool {
        self.exclude
            .as_ref()
            .is_some_and(|e| e.excludes(name, true))
    }

    /// Whether the name of `item`, or its ancestors (each segment of
    /// [`FileItem::relative_dir`]), match the exclusion patterns (#1400). The results of a
    /// server-side search or an index are obtained directly without walking the ancestors, so with
    /// the name-only check ([`Self::excluded_by_name`]) what is under an excluded folder leaks out
    /// as it is — the ancestors are checked here to close that.
    fn excluded_with_ancestors(&self, item: &FileItem) -> bool {
        let Some(exclude) = self.exclude.as_ref() else {
            return false;
        };
        if exclude.excludes(&item.name, item.is_dir()) {
            return true;
        }
        item.relative_dir
            .as_ref()
            .is_some_and(|rel| rel.segments().iter().any(|seg| exclude.excludes(seg, true)))
    }
}

/// Whether any ancestor level of an item is a folder that drops out of the list by the display
/// rules (#2338).
///
/// The walk ([`SearchFileSystem::walk`]) does not descend into a folder that drops out, so it
/// need not ask about ancestors, but the results of an index or a server-side search and watch
/// events arrive without walking the ancestors. The always-hidden patterns can be judged by the
/// name of a level, so a level that drops out by name is decided without a lookup. The hidden
/// attribute does not appear in the name, so if there is a `stat` the remaining levels are
/// checked with `get_item` — an index returns the items of the same folder together, so the
/// answer is remembered by the path of the level. When the setting shows hidden items the
/// attribute does not matter, so no lookup is done.
///
/// **Cost**: in an index search with the default (hidden items not shown), as many stats as the
/// number of ancestor folders of the matched rows run serially on the enumeration worker (tens of
/// µs per item for a local attribute fetch; with tens of thousands of ancestors in a wide search
/// with `C:\` as the origin it comes to seconds). Even so, it is less than a walk (enumerating
/// every folder). Once the cancel (`cancel`) is set, the lookups stop — the results are discarded
/// anyway.
///
/// `stat` being `None` judges by name alone. It is passed for the server-side search route,
/// where only the clouds (which do not set a hidden attribute) return rows with location levels
/// — the Recycle Bin search also takes this route, but its rows are flat and have no location
/// levels, so there is no ancestor to judge. When an ancestor cannot be read it is not dropped
/// — dropping for being unable to confirm would make an item that a walk shows vanish only when
/// an index is used.
struct VisibleAncestors<'a> {
    visibility: Option<&'a VisibilityFilter>,
    /// The base that looks up the ancestors, and the origin that the levels are joined onto (the
    /// origin of `relative_dir` = the origin of the search).
    stat: Option<(&'a dyn FileSystem, &'a Path)>,
    /// If set, the ancestors are not looked up (falls to the side of not dropping).
    cancel: Option<&'a AtomicBool>,
    /// The path of a level → whether that level appears in the list.
    memo: HashMap<PathBuf, bool>,
}

impl VisibleAncestors<'_> {
    /// Whether any folder on the way down from the origin through `segments`, in that order,
    /// drops out of the list.
    fn hides_any(&mut self, segments: &[Arc<str>]) -> bool {
        if self.visibility.is_none() {
            return false;
        }
        let mut path = self
            .stat
            .map(|(_, root)| root.to_path_buf())
            .unwrap_or_default();
        for seg in segments {
            path.push(seg.as_ref());
            if !self.admits_dir(&path, seg) {
                return true;
            }
        }
        false
    }

    /// Whether the folder `path` named `name` appears in the list.
    fn admits_dir(&mut self, path: &Path, name: &str) -> bool {
        let Some(visibility) = self.visibility else {
            return true;
        };
        if let Some(&admitted) = self.memo.get(path) {
            return admitted;
        }
        // First judge by name alone (as an item without attributes). A level that drops out by
        // the always-hidden patterns drops out regardless of attributes, so no lookup is done.
        let by_name = FileItem::new(
            name.to_string(),
            path.to_path_buf(),
            FileType::Directory,
            0,
            None,
            0,
        );
        let cancelled = self.cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        let admitted = visibility.admits(&by_name)
            && match self.stat {
                Some((fs, _)) if !visibility.show_hidden && !cancelled => fs
                    .get_item(path)
                    .map_or(true, |item| visibility.admits(&item)),
                _ => true,
            };
        self.memo.insert(path.to_path_buf(), admitted);
        admitted
    }
}

/// One origin of a multi-folder-origin search (`in:`, #1400).
///
/// `path` is in a form `base_fs` can read as it is (for local, the absolute path of the actual
/// item). `prefix` is the location that is **concatenated before** the locations
/// ([`RelativeLocation`]) obtained by the walk under this origin — it expresses where this origin
/// is as seen from `base`. If the origin is the same as `base` itself it is `None` (= the same as
/// the current behavior, pass-through).
///
/// The construction is centralized in [`local_search_roots`].
#[derive(Clone)]
pub(crate) struct SearchRoot {
    path: PathBuf,
    prefix: Option<RelativeLocation>,
}

/// Resolves `query.roots` (`in:`) from the local base `base` and assembles them into a list of
/// [`SearchRoot`] (#1400). It is called from `create` of [`RecursiveWalkSearchBackend`] and
/// [`EverythingSearchBackend`] — both are limited to local bases, so a non-local origin (a cloud
/// URL) can be rejected here.
///
/// The `prefix` of each origin is built from the positional relation between `base` and the
/// absolute path returned by [`SearchQuery::resolve_local_roots`]:
/// - `None` if it is the same as `base` itself (per component, ignoring case).
/// - If it is under `base`, the remaining components as seen from `base` become the segments as
///   they are.
/// - If it is outside `base`, the leading component is replaced as "drive `D:` → `D`" and "UNC
///   `\\server\share` → `server`, `share`", followed by the ordinary components.
pub(crate) fn local_search_roots(
    base: &VirtualPath,
    query: &SearchQuery,
) -> Result<Vec<SearchRoot>, AppError> {
    let base_path = base.to_fs_path();
    let resolved = query
        .resolve_local_roots(&base_path)
        .map_err(|RootError::NotLocal(raw)| {
            AppError::SearchUnsupported(ErrorDetail::key_with(
                "search-unsupported-in-not-local",
                vec![("root", raw)],
            ))
        })?;
    Ok(resolved
        .into_iter()
        .map(|root| SearchRoot {
            prefix: local_root_prefix(&base_path, &root),
            path: root,
        })
        .collect())
}

/// The location that expresses where the origin `root` is as seen from the base `base`. The
/// substance of `local_search_roots`.
fn local_root_prefix(base_path: &Path, root: &Path) -> Option<RelativeLocation> {
    if path_components_equal(base_path, root) {
        return None;
    }
    let segments =
        strip_base_components(base_path, root).unwrap_or_else(|| outside_root_segments(root));
    RelativeLocation::new(segments, LOCAL_LOCATION_SEPARATOR)
        .map(|r| r.with_location(Some(VirtualPath::Physical(root.to_path_buf()))))
}

/// Whether `a` and `b` have the same sequence of components (ignoring case).
fn path_components_equal(a: &Path, b: &Path) -> bool {
    let ac: Vec<_> = a.components().collect();
    let bc: Vec<_> = b.components().collect();
    ac.len() == bc.len()
        && ac
            .iter()
            .zip(bc.iter())
            .all(|(x, y)| component_eq_ignore_case(x, y))
}

/// Components are compared by **the same rule** as the deduplication of origins
/// (`search_query::path_contains_or_equal`) — by Unicode lowercasing. Comparing by ASCII alone
/// would make this side treat `C:\Äbc` and `C:\äbc\x`, which the other side sees as the same, as
/// "outside the origin", and the "Location" column would become `C\äbc\x`.
fn component_eq_ignore_case(a: &std::path::Component<'_>, b: &std::path::Component<'_>) -> bool {
    a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase()
}

/// If `root` is under `base`, returns the component names below `base`. `None` if it is not
/// under it.
fn strip_base_components(base: &Path, root: &Path) -> Option<Vec<Arc<str>>> {
    let bc: Vec<_> = base.components().collect();
    let rc: Vec<_> = root.components().collect();
    if rc.len() <= bc.len() {
        return None;
    }
    if !bc
        .iter()
        .zip(rc.iter())
        .all(|(x, y)| component_eq_ignore_case(x, y))
    {
        return None;
    }
    Some(
        rc[bc.len()..]
            .iter()
            .map(|c| Arc::from(c.as_os_str().to_string_lossy().into_owned()))
            .collect(),
    )
}

/// Expresses an origin outside `base` by replacing its display-only head (drive letter, UNC
/// server / share) with ordinary segments (#1400). No segment containing `:` is made — it becomes
/// the name of a destination folder of a hierarchy-preserving copy (#1645).
fn outside_root_segments(root: &Path) -> Vec<Arc<str>> {
    use std::path::{Component, Prefix};
    let mut segments = Vec::new();
    for comp in root.components() {
        match comp {
            Component::Prefix(p) => match p.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                    segments.push(Arc::from((letter as char).to_string()));
                }
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    segments.push(Arc::from(server.to_string_lossy().into_owned()));
                    segments.push(Arc::from(share.to_string_lossy().into_owned()));
                }
                _ => {}
            },
            Component::RootDir | Component::CurDir | Component::ParentDir => {}
            Component::Normal(name) => {
                segments.push(Arc::from(name.to_string_lossy().into_owned()));
            }
        }
    }
    segments
}

pub struct SearchFileSystem {
    /// The base file system to walk and delegate to (the local file system or a cloud file
    /// system)
    base_fs: Arc<dyn FileSystem>,
    /// The origin location of the search.
    ///
    /// **`base_path` and `separator` are derived from this** — deriving them twice from the same
    /// material would let one be updated and the other forgotten (#1645). The restoration row →
    /// location (#1774) also goes through this value, so the boundary path alone is not enough.
    base: VirtualPath,
    /// The root folder to search, expressed in a form `base_fs` can read (for local, the absolute
    /// path of the actual item; for cloud, a URL or a bare id). A copy of [`base`](Self::base).
    base_path: PathBuf,
    /// The origins to walk of a multi-folder-origin search (`in:`, #1400). The default is the one
    /// element `base_path` itself (`prefix: None`) = the same behavior as the current one.
    /// Replaced with [`with_roots`](Self::with_roots).
    roots: Vec<SearchRoot>,
    /// The search conditions
    query: SearchQuery,
    /// The character that separates levels in the "Location" column (#1303). Decided by the kind
    /// of the base ([`location_separator`]).
    separator: char,
    /// How the matching items are collected
    strategy: SearchStrategy,
    /// The place to check the tag filter (`tag:`, #1319) against. `None` if the tag feature is
    /// not wired.
    tags: Option<Arc<dyn TagStore>>,
}

impl SearchFileSystem {
    /// A search file system that recursively walks the base file system.
    pub fn new(base_fs: Arc<dyn FileSystem>, base: VirtualPath, query: SearchQuery) -> Self {
        let base_path = base.to_fs_path();
        Self {
            roots: vec![SearchRoot {
                path: base_path.clone(),
                prefix: None,
            }],
            base_path,
            separator: location_separator(&base),
            base_fs,
            base,
            query,
            strategy: SearchStrategy::Walk,
            tags: None,
        }
    }

    /// A search file system that leaves the search to the server-side search API of the base file
    /// system (#1301).
    ///
    /// The caller ([`CloudSearchBackend`]) uses this only when `base_fs.as_searchable()` returns
    /// true for `supports_search(base_path, query)`.
    ///
    /// The value of the "Location" column (#1303) itself is **supplied by the `search`
    /// implementation of each cloud file system** (the contract of
    /// [`FileItem::relative_dir`](crate::domain::file_system::FileItem::relative_dir): the
    /// enumerating side decides the location), so `separator` is not used on this route.
    pub fn with_server_search(
        base_fs: Arc<dyn FileSystem>,
        base: VirtualPath,
        query: SearchQuery,
    ) -> Self {
        let base_path = base.to_fs_path();
        Self {
            roots: vec![SearchRoot {
                path: base_path.clone(),
                prefix: None,
            }],
            base_path,
            separator: location_separator(&base),
            base_fs,
            base,
            query,
            strategy: SearchStrategy::Server,
            tags: None,
        }
    }

    /// A search file system that leaves the search to an external index (Everything, #651).
    ///
    /// Whether the index can answer for the origin is checked at enumeration time
    /// (`list_directory`) with [`SearchIndex::covers`]. If it cannot answer, it falls back on the
    /// spot to the recursive walk this file system has of its own ([`Self::walk`]) — the absence
    /// of an index does not change the results, only the speed.
    ///
    /// If `toggle` is off, it walks without asking the index (the setting takes effect on existing
    /// tabs too, without a restart).
    pub fn with_index(
        base_fs: Arc<dyn FileSystem>,
        base: VirtualPath,
        query: SearchQuery,
        index: Arc<dyn SearchIndex>,
        toggle: SearchIndexToggle,
    ) -> Self {
        let base_path = base.to_fs_path();
        Self {
            roots: vec![SearchRoot {
                path: base_path.clone(),
                prefix: None,
            }],
            base_path,
            separator: location_separator(&base),
            base_fs,
            base,
            query,
            strategy: SearchStrategy::Index { index, toggle },
            tags: None,
        }
    }

    /// Attaches the place to check the tag filter (`tag:`, #1319) against.
    ///
    /// Passing `None` attaches nothing (when the tag feature is not wired). Then a search that
    /// contains `tag:` makes **every item a mismatch** — if the condition were dropped silently,
    /// every item would line up in a list that was supposed to be narrowed.
    pub fn with_tag_store(mut self, tags: Option<Arc<dyn TagStore>>) -> Self {
        self.tags = tags;
        self
    }

    /// Replaces the origins to walk of a multi-folder-origin search (`in:`, #1400).
    ///
    /// The caller ([`local_search_roots`]) passes the origins it resolved from `query.roots`. An
    /// empty `Vec` must not be passed (there would be nothing to enumerate) — when `in:` is not
    /// specified, the constructor default "the one element `base` itself" is used as it is.
    pub(crate) fn with_roots(mut self, roots: Vec<SearchRoot>) -> Self {
        self.roots = roots;
        self
    }

    /// Leaves the search to the server-side search API, re-checks the returned items against the
    /// conditions and flows them to the sink.
    ///
    /// **Do not trust the server's answer as it is.** The search syntax of each service does not
    /// match [`SearchQuery`] (the extension groups of `type:` cannot be expressed, the granularity
    /// of `after:` differs, the word segmentation differs), so the name, type and modified time
    /// are always re-judged by [`SearchMatcher`]. Without this, an item the server picked up
    /// loosely would appear as it is as "matched the conditions".
    ///
    /// Only the content condition (`content:`) is not re-judged. The check of the contents is
    /// answered by the server-side full-text index, and re-checking it here would end up
    /// "downloading every file" — the very reason to use a server-side search would be gone.
    fn search_via_server(
        &self,
        filter: &ItemFilter<'_, '_>,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let searchable = self.base_fs.as_searchable().ok_or_else(|| {
            AppError::InvalidPath(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!(
                    "server-side search requested for a base filesystem without the capability: {}",
                    self.base_path.display()
                ),
            ))
        })?;
        let mut filtered = FilteringSink {
            filter,
            ancestors: filter.ancestors(None, cancel),
            sink,
        };
        searchable.search(&self.base_path, &self.query, &mut filtered, cancel)
    }

    /// Walks under `dir` depth-first and flows the items that satisfy the conditions to the sink.
    /// An enumeration error when `is_root` (the search origin `base` itself) propagates to the
    /// caller, while an error below it (access denied, etc.) is silently skipped and the walk
    /// continues.
    ///
    /// `rel` is the location of `dir` as seen from the search origin (`None` for the origin
    /// itself). It is put as [`FileItem::relative_dir`] on every item flowed from this frame, and
    /// becomes the text of the "Location" column (#653 / #1303) and the destination subfolder of a
    /// hierarchy-preserving copy (#1645).
    /// **The location is built from the route taken down.** If it were restored from the `path`
    /// of the item, a flat-id cloud file system (`gdrive://{id}`) could not walk to the parent and
    /// could not produce the column.
    ///
    /// **Names are stacked as segments without concatenating** (#1645). Concatenating and then
    /// splitting again at the separator loses the boundary on a file system whose names can
    /// contain the separator (Google Drive).
    ///
    /// **The canonical location is put on the location as well** (#1947). The list of names alone
    /// cannot express the `id:name` pair that the canonical URL of Google Drive / Box requires,
    /// and the ancestors cannot be restored from a row — the location limit of an auto-assign rule
    /// (#1455) could then be judged only at the origin. One location is built per frame and shared
    /// by `Arc`, so the cost is proportional to the number of folders.
    ///
    /// The return value is "whether `dir` is **effectively empty**" (#941). Effectively empty =
    /// contains no file at all, and all the subfolders it contains are effectively empty. The
    /// value is returned when there is no empty-folder condition too, but it is not used. A folder
    /// containing anything whose contents cannot be confirmed (a reparse point, a subfolder whose
    /// enumeration failed) is treated as **non-empty**. It falls to the safe side so that what
    /// cannot be called "empty" is not offered as a deletion candidate.
    fn walk(
        &self,
        dir: &Path,
        rel: Option<&RelativeLocation>,
        filter: &ItemFilter<'_, '_>,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
        is_root: bool,
    ) -> Result<bool, AppError> {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }

        let mut dir_sink = VecSink::default();
        match self.base_fs.list_directory(dir, &mut dir_sink, cancel) {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            // If the search origin itself cannot be read, return the error to tell it apart from
            // "0 items"
            Err(e) if is_root => return Err(e),
            // If the connection itself is lost at a connection file system origin, cut off below it
            // too (#1388). Skipping and continuing would make the pool try to reconnect for each
            // remaining folder (up to the connection timeout each time), and after a long stall
            // **the missing results appear as if completed**.
            Err(e) if self.base.is_connection() && is_connection_lost(&e) => return Err(e),
            // A folder that cannot be read has contents that cannot be confirmed = cannot be called
            // empty, so return non-empty.
            Err(_) => return Ok(false),
        }

        let empty_only = filter.empty_folders_only();
        let content_needle = filter.content_needle();
        // The location shared by the items of this frame (#1303). Built once per folder; the items
        // found in the same folder point to it by duplicating the inner Arc. `None` directly under
        // the origin.
        let rel_arc: Option<RelativeLocation> = rel.cloned();
        let mut matches: Vec<FileItem> = Vec::new();
        let mut subdirs: Vec<FileItem> = Vec::new();
        // The factors that settle that this folder cannot be effectively empty (the presence of a
        // file or a reparse point).
        let mut has_blocker = false;
        for item in dir_sink.items {
            if item.file_type == FileType::ParentDir {
                continue;
            }
            // Put the location before the item goes to the results or the recursion. For an empty
            // folder emitted later via `subdirs` (#941) too, the one that emits it is this frame,
            // so the same location is right.
            let item = item.with_relative_dir(rel_arc.clone());
            // If the name matches the exclusion patterns (`exclude:`, #1400), it goes to neither
            // the results nor the recursion — nothing below it is walked, so the contents of an
            // excluded folder never become candidates from the start. For the empty-folder check
            // (#941), a folder that "has excluded contents" is not called empty, to stay on the
            // safe side, so it is counted as a non-empty blocker.
            if filter.excluded_by_name(&item) {
                has_blocker = true;
                continue;
            }
            // A reparse point (directory junction / symlink / mount point) is not recursed into.
            // LocalFileSystem returns a junction as FileType::Directory too, so without judging by
            // the attribute the walk would enter a junction cycle (e.g.
            // C:\Users\...\Application Data) or a volume mount point, causing duplicate
            // enumeration of the same entity or a search that never ends.
            // If it matches the conditions, the item itself is included in the results.
            let is_reparse = item.attributes
                & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0
                != 0;
            // It does not descend into a folder that drops out of the list by the display rules
            // (hidden attribute, always-hidden patterns, #2338) either. The receiver drops the row,
            // but it cannot drop the items below that do not have the hidden attribute, so
            // descending would put things like the contents of `AppData` into the list.
            let walkable = item.file_type == FileType::Directory
                && !is_reparse
                && !filter.hidden_from_view(&item);
            if !walkable {
                // A file, a reparse point whose contents are not walked, a folder that drops out of
                // the view. Each is grounds for "not empty" (what has not had its contents
                // confirmed is not called empty).
                has_blocker = true;
            }
            // When there is an empty-folder condition, the item check is not done here
            // (short-circuited by `empty_only`). The candidates are decided from the walk results
            // of the subfolders (post-order), and the condition check is applied at that point.
            let hit = !empty_only
                // First narrow down by the metadata conditions (name, type, modified time).
                && filter.matches(&item)
                // If there is a content condition (content), read the contents of the file and
                // check it as an additional AND. Reading is heavy, so confirm cancellation for
                // each file and respond immediately.
                && match content_needle {
                    Some(needle) => {
                        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                            return Err(AppError::OperationCancelled);
                        }
                        // A cancel that is set during the read comes up as `Err` (the check above,
                        // before the read, alone would miss a cancel set during the read of the
                        // last candidate).
                        self.content_matches(&item, needle, cancel)?
                    }
                    None => true,
                };
            // An item to recurse into hands its ownership to `subdirs`. It is duplicated only when
            // it also goes into the results (= a folder that matched the conditions).
            if walkable {
                if hit {
                    matches.push(item.clone());
                }
                subdirs.push(item);
            } else if hit {
                matches.push(item);
            }
        }
        if !matches.is_empty() {
            sink.push_batch(matches);
        }

        let mut all_children_empty = true;
        // The subfolders that were effectively empty. Once this folder is known to be non-empty,
        // these become the "outermost empty folders". If this folder is empty too, the decision is
        // left to the parent and nothing is listed here (the parent is deleted together).
        let mut empty_children: Vec<FileItem> = Vec::new();
        // The canonical location of the folder this frame represents (#1947). The frame of the
        // origin (`rel` is `None`) is the origin itself. **When there is a `rel` but `location()`
        // is `None`, do not fall back to the origin** — doing so would lie "directly under the
        // origin" and wrongly say that a deep item is inside the limit (over-assignment). The fact
        // that it could not be derived is passed on as `None`.
        let dir_location: Option<&VirtualPath> = match rel {
            None => Some(&self.base),
            Some(rel) => rel.location(),
        };
        for subdir in subdirs {
            // Build the location of the folder descended into, one level. For a base where
            // `child_location_of` returns `None`, everything below flows on without the location.
            //
            // **Every base that reaches `walk` now has the derivation**
            // (`RecursiveWalkSearchBackend` is limited to absolute `Physical`, `CloudSearchBackend`
            // to `is_cloud`, `ConnectionSearchBackend` to `is_connection`. The Recycle Bin is taken
            // over by `RecycleBinSearchBackend` with the server-side search only and does not fall
            // back to a walk). Passing `None` anyway is so that, when a base without the derivation
            // reaches `walk` in the future, it **does not make a false location** — falling to
            // `Some(&self.base)` would say "directly under the origin" and wrongly say that a deep
            // item is inside the limit (over-assignment).
            let child_location =
                dir_location.and_then(|dir| child_location_of(dir, &subdir.name, &subdir.path));
            let child_rel =
                RelativeLocation::child(rel, &subdir.name, self.separator, child_location);
            if self.walk(
                &subdir.path,
                child_rel.as_ref(),
                filter,
                sink,
                cancel,
                false,
            )? {
                empty_children.push(subdir);
            } else {
                all_children_empty = false;
            }
        }
        let self_empty = !has_blocker && all_children_empty;

        // The search origin itself is not included in the results (what is enumerated is below it).
        // Even if the origin is effectively empty, the empty folders below it must be emitted in
        // full here, so is_root is treated the same as non-empty.
        //
        // Combining with a content condition (content) gives 0 items. The candidates are folders
        // only, and folders are outside the content check (`content_matches` always treats a
        // directory as a mismatch). The condition is not dropped silently; it is made explicit that
        // it cannot hold as an AND.
        if empty_only && content_needle.is_none() && (!self_empty || is_root) {
            let batch: Vec<FileItem> = empty_children
                .into_iter()
                .filter(|item| filter.matches(item))
                .collect();
            if !batch.is_empty() {
                sink.push_batch(batch);
            }
        }
        Ok(self_empty)
    }

    /// The check of the content condition (`content=`, #800). Whether `needle_lower` (already
    /// lowercased) partially matches the contents of the item's file (a case-insensitive literal).
    ///
    /// To prevent the walk from running away, the following are treated as a mismatch (skipped):
    /// - A directory (it has no contents)
    /// - A file whose size exceeds [`MAX_CONTENT_SCAN_BYTES`] (skipped without opening for a known
    ///   size / cut off midway through the read and skipped for a stale size)
    /// - A binary containing a NUL byte
    /// - A file whose read failed (access denied, etc.)
    ///
    /// `cancel` is passed to the reader (it takes effect at the NAS-resume wait of an archive and
    /// at the entry boundary of a tar, #2108). Only when the reader returns
    /// [`AppError::OperationCancelled`] is it conveyed as `Err` **rather than collapsed into a
    /// mismatch**. Returning `false` here would turn a cancel set during the read of the last
    /// candidate into an `Ok` of `list_directory`, because `walk` looks at the token only
    /// **before** a read (a form that looks at the boundary of sequential processing leaves a hole
    /// at the end, the same shape as #2109).
    fn content_matches(
        &self,
        item: &FileItem,
        needle_lower: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        if item.file_type == FileType::Directory {
            return Ok(false);
        }
        // If the known size exceeds the limit, skip without opening (the fast route).
        if item.size > MAX_CONTENT_SCAN_BYTES {
            return Ok(false);
        }
        // Even if the size is unknown or stale, always cut off at the limit (+1 detects the
        // excess). The cut-off is applied with `open_read_bounded()`, not with `take()` on the
        // reading side. `open_read()` of an archive returns after extracting the whole entry, so
        // the reading side is too late (#1091).
        let mut reader =
            match self
                .base_fs
                .open_read_bounded(&item.path, MAX_CONTENT_SCAN_BYTES + 1, cancel)
            {
                Ok(reader) => reader,
                Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
                // If the connection itself is lost at a connection file system origin, cut off
                // (#1388, the same rule as the enumeration of `walk`). Collapsing it into a
                // mismatch would end with `Ok` and the results still missing, unless an enumeration
                // follows later.
                Err(e) if self.base.is_connection() && is_connection_lost(&e) => return Err(e),
                Err(_) => return Ok(false),
            };
        let mut buf = Vec::new();
        if let Err(e) = reader.read_to_end(&mut buf) {
            // A disconnection midway through the read is the same (the reader is a stream, so the
            // disconnection is first seen here).
            let e = AppError::Io(e);
            if self.base.is_connection() && is_connection_lost(&e) {
                return Err(e);
            }
            return Ok(false);
        }
        // If the actual size exceeded the limit (it got here with a stale size), skip.
        if buf.len() as u64 > MAX_CONTENT_SCAN_BYTES {
            return Ok(false);
        }
        // If it contains a NUL, regard it as binary and skip.
        if buf.contains(&0) {
            return Ok(false);
        }
        // A case-insensitive literal partial match. Non-UTF-8 is approximated by lossy decoding.
        Ok(String::from_utf8_lossy(&buf)
            .to_lowercase()
            .contains(needle_lower))
    }

    /// Re-checks one watch event (`Added` / `Modified` / the new_name of `Renamed`) against the
    /// search conditions and stacks the result onto `changes` (#2250, the core of
    /// [`LiveSearchFileSystem::rematch`]).
    ///
    /// `rel` is the relative path from the origin `root` (`\`-separated). The location
    /// ([`RelativeLocation`]) is built by **the same derivation** as [`Self::walk`] — starting
    /// from the `root.prefix` of the origin and stacking `child_location_of` →
    /// `RelativeLocation::child` for each parent level.
    ///
    /// Only when `descend_into_added_folder` is true (`Added`) does it walk below a matched folder
    /// with [`Self::walk`] and stack additional `Upsert`s. It does not descend for `Modified`.
    // The material for the check (`filter`) and the memory of the ancestors' answers (`ancestors`)
    // are separate things shared by the whole batch, and even if a type bundling them were made,
    // the callers would be only the 3 places in `rematch`.
    #[allow(clippy::too_many_arguments)]
    fn rematch_added_or_modified(
        &self,
        root: &SearchRoot,
        rel: &str,
        filter: &ItemFilter<'_, '_>,
        ancestors: &mut VisibleAncestors<'_>,
        descend_into_added_folder: bool,
        changes: &mut Vec<crate::domain::live_search::LiveSearchChange>,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        use crate::domain::live_search::LiveSearchChange;

        let segments: Vec<&str> = rel
            .split(self.separator)
            .filter(|s| !s.is_empty())
            .collect();
        let Some((&last, parents)) = segments.split_last() else {
            return Ok(());
        };
        let path = root.path.join(rel);

        // Starting from the prefix location of the origin, build the location one level at a time
        // for each parent level, by the same procedure as [`Self::walk`].
        let mut cur_rel: Option<RelativeLocation> = root.prefix.clone();
        let mut cur_location: Option<VirtualPath> = match &root.prefix {
            Some(p) => p.location().cloned(),
            None => Some(self.base.clone()),
        };
        let mut cur_path = root.path.clone();
        for seg in parents {
            if filter.excluded_ancestor_segment(seg) {
                changes.push(LiveSearchChange::Remove {
                    path,
                    subtree: true,
                });
                return Ok(());
            }
            cur_path.push(seg);
            // What is below an ancestor that drops out of the view (#2338) is not listed either,
            // just like below an excluded ancestor.
            if !ancestors.admits_dir(&cur_path, seg) {
                changes.push(LiveSearchChange::Remove {
                    path,
                    subtree: true,
                });
                return Ok(());
            }
            let child_location = cur_location
                .as_ref()
                .and_then(|dir| child_location_of(dir, seg, &cur_path));
            cur_rel = RelativeLocation::child(
                cur_rel.as_ref(),
                seg,
                self.separator,
                child_location.clone(),
            );
            cur_location = child_location;
        }

        match self.base_fs.get_item(&path) {
            Err(AppError::OperationCancelled) => Err(AppError::OperationCancelled),
            Err(_) => {
                // Already gone (a fetch error = including inaccessible, treated as "gone" to stay
                // on the safe side).
                changes.push(LiveSearchChange::Remove {
                    path,
                    subtree: true,
                });
                Ok(())
            }
            Ok(item) => {
                let item = item.with_relative_dir(cur_rel.clone());
                // An item that drops out of the view is removed along with everything below it
                // (#2338). When the hidden attribute is set on a folder (`Modified`), what had been
                // listed below it until then also vanishes here.
                if filter.excluded_by_name(&item) || filter.hidden_from_view(&item) {
                    changes.push(LiveSearchChange::Remove {
                        path,
                        subtree: true,
                    });
                    return Ok(());
                }
                let hit = filter.matches(&item)
                    && match filter.content_needle() {
                        Some(needle) => self.content_matches(&item, needle, cancel)?,
                        None => true,
                    };
                if hit {
                    changes.push(LiveSearchChange::Upsert(item.clone()));
                } else {
                    changes.push(LiveSearchChange::Remove {
                        path: path.clone(),
                        subtree: false,
                    });
                }
                if descend_into_added_folder && item.is_dir() && !item.is_reparse_point() {
                    let child_location = cur_location
                        .as_ref()
                        .and_then(|dir| child_location_of(dir, last, &path));
                    let child_rel = RelativeLocation::child(
                        cur_rel.as_ref(),
                        last,
                        self.separator,
                        child_location,
                    );
                    let mut sink = VecSink::default();
                    self.walk(&path, child_rel.as_ref(), filter, &mut sink, cancel, false)?;
                    for found in sink.items {
                        changes.push(LiveSearchChange::Upsert(found));
                    }
                }
                Ok(())
            }
        }
    }

    /// This search result location itself (`search://{base}?…`) = the location of the list the pane
    /// is showing.
    ///
    /// The derivation row → identity key (#1774) needs the origin, so it is rebuilt from `base` and
    /// the conditions. It becomes the same value as the current location of the pane, and the tag
    /// filter can go through **the same function as the badges of the list**.
    fn listing(&self) -> VirtualPath {
        VirtualPath::Search {
            base: Box::new(self.base.clone()),
            query: Box::new(self.query.clone()),
        }
    }

    /// The display name of the search location itself. The conditions are shown in the token
    /// grammar of the Omnibar, so the notation the user typed appears as it is in the tab name.
    fn label(&self) -> String {
        if self.query.is_flatten_only() {
            // A condition of flatten only (#1424) has no Omnibar notation, so the name of the
            // target folder is shown instead.
            let name = self
                .base
                .file_name()
                .unwrap_or_else(|| self.base.address_bar_path());
            return crate::fl!("flatten-result-name", name = name.as_str());
        }
        let text = self.query.to_omnibar_text();
        crate::fl!("search-result-name", term = text.as_str())
    }
}

impl FileSystem for SearchFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        if !is_search_location(path) {
            // The enumeration of a search result item (an actual path) is delegated to the base
            // file system
            return self.base_fs.list_directory(path, sink, cancel);
        }
        // With no condition at all, nothing matches. Avoid a useless walk of the whole base and
        // finish immediately. Judged by "all conditions are empty", not "the search term is empty"
        // (a search of `type=image` alone also goes through).
        if self.query.is_empty() {
            return Ok(());
        }
        let matcher = self.query.matcher();
        // The display rules are fetched from the receiver at every enumeration (#2338). The tab's
        // hidden-files display toggle and the temporary lifting of the always-hidden patterns only
        // re-enumerate without rebuilding this file system, so if they were held from creation, a
        // switch would not take effect on the descent.
        let filter = ItemFilter::new(
            &matcher,
            self.tags.as_ref(),
            &self.listing(),
            self.query.exclude_patterns(),
            sink.visibility().cloned(),
        )
        .with_cancel(cancel);
        match &self.strategy {
            // Multiple origins (`in:`, #1400) never come to this route —
            // `CloudSearchBackend::create` and `RecycleBinSearchBackend::create` reject
            // `!query.roots.is_empty()` in advance, so `self.roots` always stays the one element
            // `base` itself.
            SearchStrategy::Server => {
                debug_assert_eq!(
                    self.roots.len(),
                    1,
                    "server-side search does not support multiple in: roots"
                );
                self.search_via_server(&filter, sink, cancel)
            }
            // The return value (whether the origin is effectively empty) is a judgment about the
            // origin and not an enumerated item, so it is discarded. The location of the origin is
            // empty = for an item directly under the origin the "Location" column is blank (#653).
            SearchStrategy::Walk => {
                for root in &self.roots {
                    self.walk(
                        &root.path,
                        root.prefix.as_ref(),
                        &filter,
                        sink,
                        cancel,
                        true,
                    )?;
                }
                Ok(())
            }
            SearchStrategy::Index { index, toggle } => {
                if !toggle.is_enabled() {
                    log::info!(
                        "search(everything): base={} disabled by settings → recursive walk",
                        self.base_path.display()
                    );
                    for root in &self.roots {
                        self.walk(
                            &root.path,
                            root.prefix.as_ref(),
                            &filter,
                            sink,
                            cancel,
                            true,
                        )?;
                    }
                    return Ok(());
                }
                for root in &self.roots {
                    if index.covers(&root.path, cancel) {
                        let mut prefixed = PrefixSink {
                            prefix: root.prefix.as_ref(),
                            sink,
                        };
                        let mut filtered = FilteringSink {
                            filter: &filter,
                            ancestors: filter.ancestors(
                                Some((self.base_fs.as_ref(), root.path.as_path())),
                                cancel,
                            ),
                            sink: &mut prefixed,
                        };
                        index.search(&root.path, &self.query, &mut filtered, cancel)?;
                    } else {
                        self.walk(
                            &root.path,
                            root.prefix.as_ref(),
                            &filter,
                            sink,
                            cancel,
                            true,
                        )?;
                    }
                }
                Ok(())
            }
        }
    }

    fn exists(&self, path: &Path) -> bool {
        if is_search_location(path) {
            self.base_fs.exists(&self.base_path)
        } else {
            self.base_fs.exists(path)
        }
    }

    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        if is_search_location(path) {
            self.base_fs.try_exists(&self.base_path)
        } else {
            self.base_fs.try_exists(path)
        }
    }

    /// The base answers in its own way (one pass over an archive, handles only for MEGA), which the
    /// default would lose by asking [`try_exists`](Self::try_exists) one by one (#3471).
    fn try_exists_each(
        &self,
        paths: &[PathBuf],
        cancel: Option<&AtomicBool>,
        answered: &dyn Fn(usize),
    ) -> Vec<Result<bool, AppError>> {
        let paths: Vec<PathBuf> = paths
            .iter()
            .map(|path| match is_search_location(path) {
                true => self.base_path.clone(),
                false => path.clone(),
            })
            .collect();
        self.base_fs.try_exists_each(&paths, cancel, answered)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// The name used for the tab name and various displays (e.g. "Search: report type:image").
    fn get_display_name(&self, path: &Path) -> Option<String> {
        if is_search_location(path) {
            Some(self.label())
        } else {
            self.base_fs.get_display_name(path)
        }
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        if is_search_location(path) {
            let name = self.label();
            Ok(FileItem::new(
                name,
                path.to_path_buf(),
                FileType::Directory,
                0,
                None,
                0,
            ))
        } else {
            self.base_fs.get_item(path)
        }
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.base_fs.open_read(path)
    }

    /// Forwarded to the delegate as it is (#1387). With the default implementation
    /// (`open_read()`), the cache-bypassing read would not be used when the delegate is local.
    fn open_read_for_verify(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.base_fs.open_read_for_verify(path)
    }

    /// Forwarded to the delegate as it is (#1091). With the default implementation (`open_read()` +
    /// `take()`), the bounded implementation of the delegate would not be used when `base_fs` is an
    /// archive, and it would go back to extracting everything.
    fn open_read_bounded(
        &self,
        path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.base_fs.open_read_bounded(path, limit, cancel)
    }

    /// Forwarded to the delegate as it is (#2187). With the default implementation (`open_read()`),
    /// the route that asks for the key would vanish entirely when `base_fs` is an archive (the copy
    /// source is `archive://`).
    fn open_read_with_password(
        &self,
        path: &Path,
        source: crate::domain::file_system::PasswordSource<'_>,
    ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.base_fs.open_read_with_password(path, source)
    }

    /// Forwarded to the delegate as it is. The rows of a search result point to the actual items of
    /// the base file system, so the identifier of the actual item is also looked up in the base
    /// (with the default `None`, the folding of aliases would not work in a duplicate search that
    /// starts from a search result).
    fn file_identity(&self, path: &Path) -> Option<crate::domain::file_system::FileIdentity> {
        self.base_fs.file_identity(path)
    }

    /// The normalization to the real path is also done by the base file system (#2805). With the
    /// default identity, in a transfer to the same storage with a search result as the source only
    /// the destination side would have its links resolved, and when `/link/a.txt` found by a
    /// search from `/link` is carried to `/upload` (`/link` → `/upload`), it would not be
    /// recognized as the source itself and would proceed to an overwrite.
    fn canonicalize_path(&self, path: &Path) -> PathBuf {
        self.base_fs.canonicalize_path(path)
    }

    /// The identity check is also answered by the base file system (#1763).
    ///
    /// Since the `as_*` methods below are delegated, it is the base file system that actually
    /// does the reading, writing and OS shell operations, and this file system is **merely
    /// showing that entry point in the shape of search results**. Even so,
    /// `is_same_filesystem` used to answer with the address of this wrapper, so even when the
    /// base was exactly the same local file system it was always "another file system", and the
    /// decisions that presuppose the same file system — the redundant (no-op) guard, the refusal
    /// of a move into itself / its descendants, the default move of drag & drop, the dispatch of
    /// native transfers — all stopped working as soon as a search result became the source.
    ///
    /// Only one base is declared, and the base itself is **not swapped**. A search with a Recycle
    /// Bin base (#1586) returns `ShellFileSystem` and a cloud base returns each cloud file system,
    /// so if the destination is local it stays "another file system" as before (this is why the
    /// file system is not looked up again from the **item path** of a search result — a row of the
    /// Recycle Bin looks like a local physical path `C:\$Recycle.Bin\…`. See the note on
    /// `application::navigator::is_cross_fs_listing`).
    fn delegation_base(&self) -> Option<&dyn FileSystem> {
        Some(self.base_fs.as_ref())
    }

    /// How far names are treated as identical also follows the rule of the base file system
    /// (#970 / #2134).
    ///
    /// It is the base file system that actually does renaming, creation and collision checks, so
    /// the identification of names follows it too. With the default (`IgnoreCase`), a batch rename
    /// opened from the search results of a case-sensitive base (`sftp://` / `ftp://` / `s3://` /
    /// `webdav://`) treated `A.TXT` and `a.txt` as the same name and refused a name that does not
    /// exist as "already existing".
    fn name_equivalence(&self) -> NameEquivalence {
        self.base_fs.name_equivalence()
    }

    /// The per-folder rule is the base file system's too (#3386).
    fn name_equivalence_in(&self, dir: &Path, names: &[&str]) -> NameEquivalence {
        self.base_fs.name_equivalence_in(dir, names)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        self.base_fs.as_writable()
    }

    /// The zone of a fetched copy also follows the answer of the base file system (#2896).
    fn fetched_copy_zone(&self, path: &Path) -> Option<crate::domain::zone_identifier::ZoneId> {
        self.base_fs.fetched_copy_zone(path)
    }

    fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> {
        self.base_fs.as_shell_actionable()
    }

    /// The external-open capability is also delegated to the base file system (#652).
    ///
    /// The execution route (`FileExecuteController::open_file_item`) asks **the file system at the
    /// current location**, i.e. this file system during a search, for the capability in the order
    /// `as_shell_actionable()` → `as_web_openable()` if that is absent. For a local base the first
    /// one settles it and it never gets here, but for a cloud base the first one is `None`. Without
    /// the delegation here, merely trying to open a cloud file from the search results would give
    /// "nowhere to open it" ([`AppError::ExternalOpenUnavailable`]).
    ///
    /// The path passed is the actual path of the search result item (a cloud URL / id), so the base
    /// file system can resolve it as it is. The search location itself is never the target of an
    /// open.
    fn as_web_openable(&self) -> Option<&dyn crate::domain::file_system::WebOpenableFileSystem> {
        self.base_fs.as_web_openable()
    }

    fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
        // Compression is unsupported because the default destination path would be the search
        // location URL, which has no actual item
        None
    }

    /// The capability to convert and write out is also delegated to the base file system (#1874).
    ///
    /// **The item path of a search result is the complete location of the actual item** (for
    /// Drive, `gdrive://{id}`), so `open_export` passes through to the base as it is. Without the
    /// delegation, the same Google document would give the mismatch **it can be written out when
    /// opened from a folder, but opened from a search result it gives the error of #1868** — the
    /// same shape as what was seen in #1763: "forgetting to write the delegation makes the
    /// capability vanish as soon as that file system becomes the source".
    fn as_exportable(&self) -> Option<&dyn crate::domain::file_system::ExportableFileSystem> {
        self.base_fs.as_exportable()
    }

    /// Only searches that follow a local base by a walk (`Walk` / `Index`) are made the target of
    /// following (#2250).
    ///
    /// - The `Server` strategy is not allowed — the re-check of a server-side search is an API
    ///   call and cannot be answered cheaply from a single watch event.
    /// - Not allowed if the base file system has no [`as_watchable`](FileSystem::as_watchable)
    ///   (there is no watch to set up).
    /// - Not allowed if the conditions are empty (`self.query.is_empty()`) — `list_directory`
    ///   itself is a special route that finishes immediately with 0 items, and following has no
    ///   meaning.
    /// - **The empty-folder condition (`empty=folders`) is out of scope.** The decision of
    ///   "effectively empty" is not settled until everything below, including the ancestors, has
    ///   been seen, and the post-order convention of "listing only the outermost empty folders"
    ///   (the doc of [`Self::walk`]) cannot be built from the diff of a single event — adding or
    ///   removing one file can change which of the ancestor chain is the outermost.
    fn as_live_search(&self) -> Option<&dyn crate::domain::live_search::LiveSearchFileSystem> {
        let live = matches!(
            self.strategy,
            SearchStrategy::Walk | SearchStrategy::Index { .. }
        ) && self.base_fs.as_watchable().is_some()
            && !self.query.is_empty()
            && !self.query.matcher().empty_folders_only();
        live.then_some(self as &dyn crate::domain::live_search::LiveSearchFileSystem)
    }
}

impl crate::domain::live_search::LiveSearchFileSystem for SearchFileSystem {
    fn watch_roots(&self) -> Vec<PathBuf> {
        self.roots.iter().map(|r| r.path.clone()).collect()
    }

    fn rematch(
        &self,
        root: &Path,
        events: &[FsEvent],
        visibility: Option<&VisibilityFilter>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<crate::domain::live_search::LiveSearchChange>, AppError> {
        use crate::domain::live_search::LiveSearchChange;

        let Some(search_root) = self
            .roots
            .iter()
            .find(|r| path_components_equal(&r.path, root))
        else {
            return Ok(Vec::new());
        };
        let matcher = self.query.matcher();
        let filter = ItemFilter::new(
            &matcher,
            self.tags.as_ref(),
            &self.listing(),
            self.query.exclude_patterns(),
            visibility.cloned(),
        )
        .with_cancel(cancel);
        // The answers about ancestors are shared within this batch (the events of the same folder
        // arrive together).
        let mut ancestors = filter.ancestors(
            Some((self.base_fs.as_ref(), search_root.path.as_path())),
            cancel,
        );
        let mut changes = Vec::new();
        for event in events {
            // A stat is an I/O per item, so cancellation is also checked at the boundary of events
            // (the walk below and the reading of the contents look at `cancel` by themselves).
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(AppError::OperationCancelled);
            }
            match event {
                FsEvent::Overflow => {}
                FsEvent::Removed(rel) => {
                    changes.push(LiveSearchChange::Remove {
                        path: search_root.path.join(rel),
                        subtree: true,
                    });
                }
                FsEvent::Renamed { old_name, new_name } => {
                    changes.push(LiveSearchChange::Remove {
                        path: search_root.path.join(old_name),
                        subtree: true,
                    });
                    self.rematch_added_or_modified(
                        search_root,
                        new_name,
                        &filter,
                        &mut ancestors,
                        true,
                        &mut changes,
                        cancel,
                    )?;
                }
                FsEvent::Added(rel) => {
                    self.rematch_added_or_modified(
                        search_root,
                        rel,
                        &filter,
                        &mut ancestors,
                        true,
                        &mut changes,
                        cancel,
                    )?;
                }
                FsEvent::Modified(rel) => {
                    self.rematch_added_or_modified(
                        search_root,
                        rel,
                        &filter,
                        &mut ancestors,
                        false,
                        &mut changes,
                        cancel,
                    )?;
                }
            }
        }
        Ok(changes)
    }
}

// ─── Search backend registry (#886) ────────────────────────────────────────

/// The default search backend. It supplies the current implementation ([`SearchFileSystem`]) that
/// recursively walks under the base folder depth-first and checks every condition of
/// [`SearchQuery`] (the canonical check is `ItemFilter`; the multiple origins of `in:` are
/// resolved to origins by `local_search_roots`).
///
/// Capability: the base must be an **absolute local folder** (`VirtualPath::Physical` with
/// `is_absolute()`) only. `is_absolute()` rejects both pseudo roots (a `Physical` containing `://`
/// such as `onedrive-root://`) and relative paths (which would depend on the CWD). All kinds of
/// query conditions are supported, so whether it is supported is decided by the base alone.
pub struct RecursiveWalkSearchBackend {
    /// The base file system to walk and delegate to (the local file system).
    local_fs: Arc<dyn FileSystem>,
    tags: Arc<dyn TagStoreSource>,
}

impl RecursiveWalkSearchBackend {
    pub fn new(local_fs: Arc<dyn FileSystem>, tags: Arc<dyn TagStoreSource>) -> Self {
        Self { local_fs, tags }
    }
}

impl SearchBackendProvider for RecursiveWalkSearchBackend {
    fn supports(&self, base: &VirtualPath, _query: &SearchQuery) -> bool {
        matches!(base, VirtualPath::Physical(p) if p.is_absolute())
    }

    fn create(
        &self,
        base: &VirtualPath,
        query: &SearchQuery,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        if !self.supports(base, query) {
            return Err(AppError::InvalidPath(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!(
                    "recursive-walk search backend supports only absolute local folders: {}",
                    base.to_string_lossy()
                ),
            )));
        }
        let roots = local_search_roots(base, query)?;
        Ok(Arc::new(
            SearchFileSystem::new(self.local_fs.clone(), base.clone(), query.clone())
                .with_tag_store(self.tags.tag_store())
                .with_roots(roots),
        ))
    }
}

/// The search backend whose base is a cloud (Google Drive / OneDrive / SharePoint / Dropbox / Box /
/// pCloud) folder (#652 / #1301).
///
/// There are two ways to collect, and **it is decided by the declaration of the base file system
/// alone**:
///
/// 1. **Server-side search** (#1301). If the base file system exposes
///    [`SearchableFileSystem`](crate::domain::file_system::SearchableFileSystem) and its
///    `supports_search(base, query)` is true, the search is thrown at the search API in one
///    request (plus paging). The content search (`content:`) holds only on this route.
/// 2. **Recursive walk** (#652). If the above is false, `list_directory` is recursed with the same
///    [`SearchFileSystem`] as the default backend. The only difference is **which file system is
///    walked**, and each cloud file system makes the `FileItem.path` it returns from an enumeration
///    passable to `list_directory` as it is (for the flat-id kinds, the provider strips the
///    `gdrive://{id}` prefix), so the recursion connects. It costs one round trip per folder, but
///    results are displayed incrementally and cancellation works at the folder boundary.
///
/// Capability:
/// - **Base**: one for which [`VirtualPath::is_cloud`] is true. A pseudo root
///   (`onedrive-root://` etc.) is `Physical` and never comes here (it is a synthetic view across
///   services and cannot be the origin of a walk).
/// - **Query conditions**: all kinds are accepted by [`supports`](SearchBackendProvider::supports).
///   Whether a content search can be used cannot be known without asking the base file system, and
///   resolving that needs authentication — since `supports` must not look at the authentication
///   state, it cannot be decided here. At the point it is found unusable (inside `create`), it
///   returns [`AppError::SearchUnsupported`] instead of silently dropping the condition.
pub struct CloudSearchBackend {
    /// The entry that resolves the base `VirtualPath` to an authenticated cloud file system.
    resolver: Arc<dyn LocationFileSystemResolver>,
    tags: Arc<dyn TagStoreSource>,
}

impl CloudSearchBackend {
    pub fn new(
        resolver: Arc<dyn LocationFileSystemResolver>,
        tags: Arc<dyn TagStoreSource>,
    ) -> Self {
        Self { resolver, tags }
    }
}

impl SearchBackendProvider for CloudSearchBackend {
    fn supports(&self, base: &VirtualPath, _query: &SearchQuery) -> bool {
        base.is_cloud()
    }

    fn create(
        &self,
        base: &VirtualPath,
        query: &SearchQuery,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        if !base.is_cloud() {
            return Err(AppError::InvalidPath(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!(
                    "cloud search backend supports only cloud folders: {}",
                    base.to_string_lossy()
                ),
            )));
        }
        // Multiple origins (`in:`) are not accepted by a cloud base (#1400). A cloud base has no
        // parent-child relationship of a single `Path` like the local file system, so the prefix
        // construction of `local_search_roots` cannot be used.
        if !query.roots.is_empty() {
            return Err(AppError::SearchUnsupported(ErrorDetail::key(
                "search-unsupported-in-location",
            )));
        }
        // If not signed in or not configured, the same error as when navigating directly to that
        // folder is returned here (the authentication guidance looks the same as on the existing
        // route).
        let base_fs = self.resolver.resolve_location(base)?;
        // The origin of the search is the notation of the FS boundary (a URL for the URL kinds, a
        // bare id for the flat-id kinds). For both the walk and the server-side search, this is
        // the one form the base file system can read. Making it a canonical URL would look up a
        // nonexistent id, and the types would pass while the results silently became 0 items.
        let base_path = base.to_fs_path();
        // When there is an exclusion (`exclude:`, #1400), the server-side search is not used — the
        // rows the server returns have no ancestor folders, and whether they are under an excluded
        // ancestor cannot be confirmed (`ItemFilter::excluded_with_ancestors` needs
        // `relative_dir`).
        let has_exclude = !query.exclude.is_empty();
        let server_capable = !has_exclude
            && base_fs
                .as_searchable()
                .is_some_and(|s| s.supports_search(&base_path, query));

        if server_capable {
            return Ok(Arc::new(
                SearchFileSystem::with_server_search(base_fs, base.clone(), query.clone())
                    .with_tag_store(self.tags.tag_store()),
            ));
        }
        // The combination of exclusion and content search cannot be accepted by a walk either —
        // a content search holds only on the server-side search route (the `content` check below),
        // and since the exclusion blocked that route, this is judged first so that the reason is
        // not mixed up.
        if has_exclude && !query.content.is_empty() {
            return Err(AppError::SearchUnsupported(ErrorDetail::key(
                "search-unsupported-cloud-exclude-content",
            )));
        }
        // If it falls back to a walk, the content search cannot be accepted. A content check in a
        // recursive walk means "downloading, one by one, every file that passed the conditions of
        // name, type and modified time", which depending on the conditions becomes a transfer of
        // the whole subtree. The condition is not dropped silently; it is reported as unusable.
        if !query.content.is_empty() {
            return Err(AppError::SearchUnsupported(ErrorDetail::key(
                "search-unsupported-cloud-content",
            )));
        }
        Ok(Arc::new(
            SearchFileSystem::new(base_fs, base.clone(), query.clone())
                .with_tag_store(self.tags.tag_store()),
        ))
    }
}

/// The search backend whose base is a connection file system (SFTP / FTP·FTPS / WebDAV / S3 /
/// Seafile / MEGA / WPD) folder (#1388).
///
/// It collects with **the recursive walk only** ([`SearchFileSystem::new`]). A connection file
/// system has no server-side search API (no `as_searchable`), so the walk is the only choice. The
/// origin is the boundary notation of the base file system (`to_fs_path()` = the boundary path
/// passed to the file system. It is not necessarily a path of names — MEGA is a chain of handles),
/// and the children follow the `FileItem.path` returned by the enumeration as it is.
///
/// Capability:
/// - **Base**: one for which [`VirtualPath::is_connection`], not [`VirtualPath::is_cloud`], is
///   true. The query conditions are not looked at (whether the connection works is known by the
///   resolution inside `create`).
/// - **It accepts `content:`.** Unlike the clouds there is no alternative full-text search, and
///   refusing leaves no means. The candidates are read one by one, but a file whose known size
///   exceeds the 8MiB limit is not opened, and an unknown size is cut off with
///   `open_read_bounded` too (the behavior stays common to the walk backends). **The cost remains
///   in the same shape as the reason for refusing on the clouds** — specifying `content:` alone
///   without narrowing by name or type transfers every file up to the limit. On pay-per-use S3,
///   GET requests and the transfer volume are billed as they are. It is still accepted because
///   refusing leaves the user no other means, and the cost can be reduced by narrowing down.
/// - **If the connection is lost below, cut off.** The enumeration of [`SearchFileSystem::walk`]
///   and the reads of the content check return the `is_connection_lost` error as an error (only
///   failures specific to a folder / file, such as insufficient permission, skip an unreadable
///   folder or file).
/// - **`in:` (multiple origins) is refused.** `local_search_roots`, which presupposes the local
///   parent-child relationship, cannot be used (the same reason as the cloud base).
/// - **Following (#2250) naturally drops out.** A connection file system has no watch, so it
///   cannot be subscribed on the `as_live_search` side and no live update happens.
pub struct ConnectionSearchBackend {
    /// The entry that resolves the base `VirtualPath` to a connection file system.
    resolver: Arc<dyn LocationFileSystemResolver>,
    tags: Arc<dyn TagStoreSource>,
}

impl ConnectionSearchBackend {
    pub fn new(
        resolver: Arc<dyn LocationFileSystemResolver>,
        tags: Arc<dyn TagStoreSource>,
    ) -> Self {
        Self { resolver, tags }
    }
}

impl SearchBackendProvider for ConnectionSearchBackend {
    fn supports(&self, base: &VirtualPath, _query: &SearchQuery) -> bool {
        base.is_connection()
    }

    fn create(
        &self,
        base: &VirtualPath,
        query: &SearchQuery,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        if !base.is_connection() {
            return Err(AppError::InvalidPath(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!(
                    "connection search backend supports only connection folders: {}",
                    base.to_string_lossy()
                ),
            )));
        }
        if !query.roots.is_empty() {
            return Err(AppError::SearchUnsupported(ErrorDetail::key(
                "search-unsupported-in-location",
            )));
        }
        let base_fs = self.resolver.resolve_location(base)?;
        Ok(Arc::new(
            SearchFileSystem::new(base_fs, base.clone(), query.clone())
                .with_tag_store(self.tags.tag_store()),
        ))
    }
}

/// The search backend whose base is the Recycle Bin (the shell namespace) (#1586).
///
/// The Recycle Bin is a `VirtualPath::Shell`, so it matches neither
/// [`RecursiveWalkSearchBackend`] (absolute local base) nor [`CloudSearchBackend`] (cloud base),
/// and **the search itself ended with [`AppError::SearchUnsupported`]** — the reality of #1586
/// was "no search results appear", before "no route to restore appears in the search results".
///
/// The collection is left to the
/// [`SearchableFileSystem`](crate::domain::file_system::SearchableFileSystem) of the base file
/// system (`ShellFileSystem`) (= the Recycle Bin is enumerated only one level). It does not fall
/// back to the recursive walk ([`SearchStrategy::Walk`]) because the only unit that can be
/// restored is an item directly under the Recycle Bin — for the details see the comment of the
/// `SearchableFileSystem` implementation of `ShellFileSystem`.
///
/// **Only the base file system holds the declaration of capability.** Copying here which
/// conditions it can accept would double-manage it with the declaration on the file system side
/// and drift (see the documentation of `SearchableFileSystem`). This backend follows only the
/// answer of `supports_search`, and if false it returns the reason **without falling back to the
/// recursive walk** — because the Recycle Bin has no alternative means such as a walk.
pub struct RecycleBinSearchBackend {
    /// The entry that resolves the base `VirtualPath` to a file system that can read it
    /// (`ShellFileSystem`).
    resolver: Arc<dyn LocationFileSystemResolver>,
    tags: Arc<dyn TagStoreSource>,
}

impl RecycleBinSearchBackend {
    pub fn new(
        resolver: Arc<dyn LocationFileSystemResolver>,
        tags: Arc<dyn TagStoreSource>,
    ) -> Self {
        Self { resolver, tags }
    }
}

/// Whether the base is **the Recycle Bin itself as a shell namespace**. It differs from
/// [`VirtualPath::is_recycle_bin`] in 2 points, and both differences have a reason.
///
/// - **It does not see through `Search`.** That one is a predicate that answers "are we in the
///   **context** of the Recycle Bin", and it sees through to the origin of `search://` (the route
///   judgment of #1586 uses that). What is wanted here is **the shape of the path** — because
///   [`create`](RecycleBinSearchBackend::create) uses `to_fs_path()` as the parsing name passed to
///   `SHCreateItemFromParsingName`, using the see-through side would accept a nested
///   `search://search://shell://…` (reachable only by typing it by hand), the resolution of the
///   base would fail, and an [`AppError::InvalidPath`] modal would appear instead of the toast
///   "Cannot search from this location".
/// - **It does not accept anything below.** If a deleted folder inside the Recycle Bin were the
///   origin, what is enumerated would be the contents of that folder, but only the entries
///   directly under the Recycle Bin have the `undelete` verb and so cannot be restored
///   individually = **it would create, by the route of lowering the origin, the "can be pressed
///   but bears no fruit" that stopping the recursion prevented** (a review finding on PR#1603).
///   A form like `::{645FF040-…}\<name>` is currently not resolved by the shell and is not even
///   generated, so it is unreachable (measured in #1604), but it is closed on the side of the
///   form too. The judgment is centralized in [`is_recycle_bin_root_parsing_name`], the same as
///   `supports_search` of the base file system.
fn is_recycle_bin_shell_base(base: &VirtualPath) -> bool {
    matches!(base, VirtualPath::Shell(s) if is_recycle_bin_root_parsing_name(s))
}

impl SearchBackendProvider for RecycleBinSearchBackend {
    /// Accepts it if the base is the Recycle Bin itself (the root). Nothing below is accepted (for
    /// the reason see `is_recycle_bin_shell_base`). **The query conditions are not looked at
    /// here** — whether it works is decided by the capability declaration of the base file system,
    /// so excluding by conditions would put the same judgment in 2 places.
    fn supports(&self, base: &VirtualPath, _query: &SearchQuery) -> bool {
        is_recycle_bin_shell_base(base)
    }

    fn create(
        &self,
        base: &VirtualPath,
        query: &SearchQuery,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        if !is_recycle_bin_shell_base(base) {
            return Err(AppError::InvalidPath(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!(
                    "recycle bin search backend supports only the recycle bin: {}",
                    base.to_string_lossy()
                ),
            )));
        }
        // Multiple origins (`in:`) are not accepted by the Recycle Bin (#1400) — the Recycle Bin is
        // a one-level enumeration through the shell and does not have the local file system
        // parent-child relationship that `local_search_roots` presupposes.
        if !query.roots.is_empty() {
            return Err(AppError::SearchUnsupported(ErrorDetail::key(
                "search-unsupported-in-location",
            )));
        }
        let base_fs = self.resolver.resolve_location(base)?;
        // The shell parsing name (`::{645FF040-…}`). The Recycle Bin is not turned into a URL and
        // is passed in this form as it is to `SHCreateItemFromParsingName`.
        let base_path = base.to_fs_path();
        let capable = base_fs
            .as_searchable()
            .is_some_and(|s| s.supports_search(&base_path, query));
        if !capable {
            // A condition that cannot be accepted (content / empty:folders). If dropped silently,
            // items that cannot be confirmed to satisfy the condition are dropped by
            // `SearchMatcher` and it becomes **silently 0 items**. (`after:` moved to the accepted
            // side in #1571 when the enumeration started to carry the modified time)
            return Err(AppError::SearchUnsupported(ErrorDetail::key(
                "search-unsupported-recycle-condition",
            )));
        }
        Ok(Arc::new(
            SearchFileSystem::with_server_search(base_fs, base.clone(), query.clone())
                .with_tag_store(self.tags.tag_store()),
        ))
    }
}

/// Builds the registered registry of search backends (evaluated by first match).
///
/// Adding a new backend is completed by adding one line to this vector (Everything came in this
/// way, #651). Put the more specialized backends first and the generic fallback (currently
/// [`RecursiveWalkSearchBackend`]) at the end.
/// `tags` is the handle that looks up the place to check the tag filter (`tag:`, #1319) **each
/// time**. A handle rather than a value is passed because the assignment table is plugged in
/// midway through the app's startup (`set_tag_manager`) — fixing the value here would burn in the
/// `None` of the moment the registry was built.
/// `everything` is the shared switch for whether to use the external index (Everything, #651).
pub fn build_search_backends(
    local_fs: Arc<dyn FileSystem>,
    base_resolver: Arc<dyn LocationFileSystemResolver>,
    tags: Arc<dyn TagStoreSource>,
    everything: SearchIndexToggle,
) -> Vec<Arc<dyn SearchBackendProvider>> {
    vec![
        Arc::new(RecycleBinSearchBackend::new(
            base_resolver.clone(),
            tags.clone(),
        )),
        Arc::new(EverythingSearchBackend::new(
            Arc::new(EverythingIndex),
            local_fs.clone(),
            tags.clone(),
            everything,
        )),
        Arc::new(CloudSearchBackend::new(base_resolver.clone(), tags.clone())),
        Arc::new(ConnectionSearchBackend::new(base_resolver, tags.clone())),
        Arc::new(RecursiveWalkSearchBackend::new(local_fs, tags)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A search with the tag feature not wired (the premise of the existing tests). It does not
    /// affect behavior for a query without `tag:`.
    struct NoTags;
    impl TagStoreSource for NoTags {
        fn tag_store(&self) -> Option<Arc<dyn TagStore>> {
            None
        }
    }
    fn no_tags() -> Arc<dyn TagStoreSource> {
        Arc::new(NoTags)
    }
    use crate::domain::file_system::{SearchableFileSystem, collect_directory, is_same_filesystem};
    use crate::infrastructure::local_filesystem::LocalFileSystem;
    use crate::tests::mocks::file_system_mock::{CallLog, MockFileSystem};
    use std::fs;

    /// The zone of a fetched copy follows the answer of the base file system (#2896).
    #[test]
    fn fetched_copy_zone_delegates_to_the_base_fs() {
        use crate::domain::zone_identifier::ZoneId;

        let search = |base: MockFileSystem| {
            SearchFileSystem::new(
                Arc::new(base),
                VirtualPath::Physical(PathBuf::from("/base")),
                SearchQuery::new("a"),
            )
        };
        let none = search(MockFileSystem::new(vec![]).with_fetched_copy_zone(None));
        assert_eq!(none.fetched_copy_zone(Path::new("/base/a.txt")), None);
        let trusted =
            search(MockFileSystem::new(vec![]).with_fetched_copy_zone(Some(ZoneId::Trusted)));
        assert_eq!(
            trusted.fetched_copy_zone(Path::new("/base/a.txt")),
            Some(ZoneId::Trusted)
        );
    }

    /// A file system that searches by partial name match only.
    fn make_search_fs(base: &Path, term: &str) -> SearchFileSystem {
        SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery::new(term),
        )
    }

    /// A file system whose conditions are built with the Omnibar token grammar
    /// (`report type:image`) (#650).
    fn make_filtered_fs(base: &Path, omnibar_text: &str) -> SearchFileSystem {
        SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery::parse_omnibar_text(omnibar_text),
        )
    }

    /// In addition to [`make_filtered_fs`], resolves the `in:` token with [`local_search_roots`]
    /// and reflects it in the walk targets (#1400). A direct construction that does not go through
    /// the backend's `create` ([`SearchFileSystem::new`]) leaves `roots` by default as the one
    /// element `base` itself, so tests that look at the effect of `in:` use this.
    fn make_multi_root_fs(base: &Path, omnibar_text: &str) -> SearchFileSystem {
        let base_vp = VirtualPath::Physical(base.to_path_buf());
        let query = SearchQuery::parse_omnibar_text(omnibar_text);
        let roots = local_search_roots(&base_vp, &query).expect("local origins should resolve");
        SearchFileSystem::new(Arc::new(LocalFileSystem::new()), base_vp, query).with_roots(roots)
    }

    /// Collects the item names under `base` in ascending order.
    fn found_names(search_fs: &SearchFileSystem) -> Vec<String> {
        let mut names: Vec<String> = collect_directory(search_fs, &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        names.sort();
        names
    }

    /// The path that represents the search location itself (the form passed to list_directory etc.)
    fn search_url() -> PathBuf {
        PathBuf::from("search://file:///C:/ignored?q=x")
    }

    /// A `VirtualPath` imagining My Drive of Google Drive as the origin. `to_fs_path()` is a bare
    /// id (`root`), and [`VirtualPath::is_cloud`] is true = the separator of the "Location" column
    /// becomes `/`.
    fn gdrive_root() -> VirtualPath {
        VirtualPath::GoogleDrive {
            segments: vec![("root".to_string(), "Google Drive".to_string())],
        }
    }

    // ===== Tag filter (`tag:`, #1319) =====

    /// Creates `names` under `base` and returns the assignment table where each
    /// `(file name, list of tag names)` of `tagged` has its tags attached.
    fn tagged_store(base: &Path, tagged: &[(&str, &[&str])]) -> Arc<dyn TagStore> {
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::{TagColor, TagStore};

        let store = TagManager::new();
        let mut ids = std::collections::HashMap::new();
        for (_, tags) in tagged {
            for name in *tags {
                ids.entry(name.to_string())
                    .or_insert_with(|| store.create(name, TagColor::Red).id);
            }
        }
        for (file, tags) in tagged {
            let key = VirtualPath::Physical(base.join(file)).to_canonical_url();
            for name in *tags {
                store.assign(&key, &ids[*name]);
            }
        }
        Arc::new(store)
    }

    fn make_tag_filtered_fs(
        base: &Path,
        omnibar_text: &str,
        store: Option<Arc<dyn TagStore>>,
    ) -> SearchFileSystem {
        SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery::parse_omnibar_text(omnibar_text),
        )
        .with_tag_store(store)
    }

    /// A comma-separated list is OR, a repeated token is AND.
    #[test]
    fn a_tag_condition_filters_by_and_of_ors() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            fs::write(base.join(name), b"x").unwrap();
        }
        let store = tagged_store(
            base,
            &[
                ("a.txt", &["作業中", "重要"]),
                ("b.txt", &["あとで読む", "重要"]),
                ("c.txt", &["作業中"]),
                ("d.txt", &["重要"]),
            ],
        );

        // "`作業中` or `あとで読む`" and "`重要`" → a.txt and b.txt.
        let fs_and =
            make_tag_filtered_fs(base, "tag:作業中,あとで読む tag:重要", Some(store.clone()));
        assert_eq!(found_names(&fs_and), vec!["a.txt", "b.txt"]);

        // A single group is OR only.
        let fs_or = make_tag_filtered_fs(base, "tag:作業中,あとで読む", Some(store.clone()));
        assert_eq!(found_names(&fs_or), vec!["a.txt", "b.txt", "c.txt"]);

        // It also combines by AND with other conditions (the name).
        let fs_mixed = make_tag_filtered_fs(base, "a tag:重要", Some(store));
        assert_eq!(found_names(&fs_mixed), vec!["a.txt"]);
    }

    /// A tag attached by an auto-assign rule (#1455) can also be filtered with `tag:`.
    ///
    /// Going through **the same entry** as the badges of the list (`tags_for_item`) is the
    /// requirement here; without it, the mismatch "the badge is shown but it disappears when
    /// filtering with `tag:`" happens.
    #[test]
    fn a_tag_condition_matches_a_rule_granted_tag() {
        use crate::application::tag_manager::TagManager;
        use crate::application::tag_rule::TagRule;
        use crate::domain::tag::TagColor;

        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        for name in ["a.bak", "b.txt", "c.bak"] {
            fs::write(base.join(name), b"x").unwrap();
        }
        let store = TagManager::new();
        let red = store.create("要整理", TagColor::Red).id;
        // Attach it by hand to `c.bak` only. This checks that manual assignment and the rule merge
        // into the same entry.
        let manual = VirtualPath::Physical(base.join("c.bak")).to_canonical_url();
        crate::domain::tag::TagStore::assign(&store, &manual, &red);
        store.set_rules(vec![TagRule::new(red, "*.bak", "", true)]);

        let fs = make_tag_filtered_fs(base, "tag:要整理", Some(Arc::new(store)));
        assert_eq!(found_names(&fs), vec!["a.bak", "c.bak"]);
    }

    /// A disabled rule does not take effect on `tag:` either. If the interpretation of
    /// enabled/disabled split between display and search, something not shown in the list could be
    /// found only by search.
    #[test]
    fn a_disabled_rule_does_not_match_a_tag_condition() {
        use crate::application::tag_manager::TagManager;
        use crate::application::tag_rule::TagRule;
        use crate::domain::tag::TagColor;

        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("a.bak"), b"x").unwrap();
        let store = TagManager::new();
        let red = store.create("要整理", TagColor::Red).id;
        store.set_rules(vec![TagRule::new(red, "*.bak", "", false)]);

        let fs = make_tag_filtered_fs(base, "tag:要整理", Some(Arc::new(store)));
        assert!(found_names(&fs).is_empty());
    }

    /// **On a flat-ID cloud, a "location" limit deeper than the search origin takes effect**
    /// (#1947).
    ///
    /// The rule's limit is `Google Drive/報告`, and the search origin is **above** it (My Drive).
    /// In an implementation where the walk does not carry the route taken down, the witness would
    /// be the origin (`gdrive://root:Google%20Drive`), would not fall under the limit, and every
    /// item inside `報告` would be dropped without exception.
    ///
    /// The route is pinned as **producer (the location of `walk`) → `TagCondition`**. In a form
    /// that passes a hand-built location directly to `TagRuleSet`, it would pass even if the
    /// enumeration forgot to put the location (actually missed in PR #1945).
    #[test]
    fn a_location_scoped_rule_matches_below_a_shallower_search_base() {
        use crate::application::tag_manager::TagManager;
        use crate::application::tag_rule::TagRule;
        use crate::domain::tag::TagColor;

        let mock = Arc::new(MockFileSystem::new(vec![]));
        // The FS boundary notation of the origin (My Drive) is a bare id. The children are the
        // `gdrive://{id}` that the enumeration returns.
        mock.set_directory_listing(
            PathBuf::from("root"),
            vec![
                cloud_item("報告", "gdrive://fld123", true),
                cloud_item("圏外.txt", "gdrive://f0", false),
            ],
        );
        mock.set_directory_listing(
            PathBuf::from("gdrive://fld123"),
            vec![cloud_item("資料.txt", "gdrive://f1", false)],
        );

        let store = TagManager::new();
        let id = store.create("重要", TagColor::Red).id;
        // The limit is one level deeper than the origin. The same canonical URL form that a user
        // would paste into the "Location" field.
        let under = gdrive_root()
            .google_drive_child("fld123", "報告")
            .expect("a child of Google Drive")
            .to_canonical_url();
        store.set_rules(vec![TagRule::new(id, "", &under, true)]);

        let fs = SearchFileSystem::new(
            mock,
            gdrive_root(),
            SearchQuery::parse_omnibar_text("tag:重要"),
        )
        .with_tag_store(Some(Arc::new(store)));

        // The limit is "itself and what is below", so the `報告` folder itself matches too. Even
        // directly under the origin, `圏外.txt`, which is outside the limit, does not get in.
        assert_eq!(found_names(&fs), vec!["報告", "資料.txt"]);
    }

    /// Even when the location can be carried, it **does not widen beyond the limit** (#1947).
    ///
    /// A pair with the previous test, it checks that the coarse judgment from the days when the
    /// origin stood in as the representative — "if the origin is under the limit, everything
    /// matches" — has not come back. A folder that is a sibling of the limit must not match.
    #[test]
    fn a_location_scoped_rule_still_excludes_a_sibling_folder() {
        use crate::application::tag_manager::TagManager;
        use crate::application::tag_rule::TagRule;
        use crate::domain::tag::TagColor;

        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from("root"),
            vec![
                cloud_item("報告", "gdrive://fld123", true),
                cloud_item("下書き", "gdrive://fld999", true),
            ],
        );
        mock.set_directory_listing(
            PathBuf::from("gdrive://fld123"),
            vec![cloud_item("資料.txt", "gdrive://f1", false)],
        );
        mock.set_directory_listing(
            PathBuf::from("gdrive://fld999"),
            vec![cloud_item("下書き.txt", "gdrive://f2", false)],
        );

        let store = TagManager::new();
        let id = store.create("重要", TagColor::Red).id;
        let under = gdrive_root()
            .google_drive_child("fld123", "報告")
            .expect("a child of Google Drive")
            .to_canonical_url();
        store.set_rules(vec![TagRule::new(id, "", &under, true)]);

        let fs = SearchFileSystem::new(
            mock,
            gdrive_root(),
            SearchQuery::parse_omnibar_text("tag:重要"),
        )
        .with_tag_store(Some(Arc::new(store)));

        // Not one of the sibling (`下書き` and its contents) gets in.
        assert_eq!(found_names(&fs), vec!["報告", "資料.txt"]);
    }

    /// The limit also takes effect on an item **directly under** the origin (the level where the
    /// location is `None`, #1947).
    ///
    /// `relative_dir` being `None` is the contract "location = the origin itself", so there the
    /// canonical URL of the item is built from the origin. In the days when the origin stood in as
    /// the representative, this also fell to the URL of the origin, and it matched by accident only
    /// when the limit was the same as the origin.
    #[test]
    fn a_location_scoped_rule_matches_an_item_directly_under_the_base() {
        use crate::application::tag_manager::TagManager;
        use crate::application::tag_rule::TagRule;
        use crate::domain::tag::TagColor;

        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from("root"),
            vec![cloud_item("直下.txt", "gdrive://f0", false)],
        );

        let store = TagManager::new();
        let id = store.create("重要", TagColor::Red).id;
        // The limit is the origin itself.
        let under = gdrive_root().to_canonical_url();
        store.set_rules(vec![TagRule::new(id, "", &under, true)]);

        let fs = SearchFileSystem::new(
            mock,
            gdrive_root(),
            SearchQuery::parse_omnibar_text("tag:重要"),
        )
        .with_tag_store(Some(Arc::new(store)));

        assert_eq!(found_names(&fs), vec!["直下.txt"]);
    }

    /// For a base whose location cannot be derived, it **falls to the side where the origin stands
    /// in as the representative** (#1947).
    ///
    /// **This is a test of the contract, not of reachability.** Every base that reaches `walk` now
    /// has the derivation (`RecursiveWalkSearchBackend` is limited to absolute `Physical`,
    /// `CloudSearchBackend` to `is_cloud`. The Recycle Bin is taken over by
    /// `RecycleBinSearchBackend` with the server-side search only and does not fall back to a
    /// walk), so this configuration is not built at runtime — here it is built by calling
    /// `SearchFileSystem::new` directly.
    ///
    /// It is pinned anyway because **not making a false location when a base without the
    /// derivation reaches `walk` in the future** is the premise of the 3 branches of
    /// `scope_witness`. If `walk` fell to `Some(&self.base)` it would say "directly under the
    /// origin" and wrongly say that a deep item is inside the limit (over-assignment).
    #[test]
    fn a_base_without_a_derivable_location_carries_no_canonical_location() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        let base = VirtualPath::from_string(r"shell:::{645FF040-5081-101B-9F08-00AA002F954E}");
        assert!(base.is_shell(), "the Recycle Bin is a shell namespace");
        mock.set_directory_listing(
            base.to_fs_path(),
            vec![cloud_item("sub", r"C:\$Recycle.Bin\sub", true)],
        );
        mock.set_directory_listing(
            PathBuf::from(r"C:\$Recycle.Bin\sub"),
            vec![cloud_item("報告.txt", r"C:\$Recycle.Bin\sub\$R1", false)],
        );

        let fs = SearchFileSystem::new(mock, base, SearchQuery::new("報告"));
        let hits = collect_directory(&fs, &search_url()).unwrap();
        assert_eq!(hits.len(), 1);
        let location = hits[0]
            .relative_dir
            .as_ref()
            .expect("the location is attached");
        assert_eq!(
            location.display(),
            "sub",
            "the \"Location\" column appears as before"
        );
        assert!(
            location.location().is_none(),
            "no location is made where it cannot be derived"
        );
    }

    /// **The matching key of `tag:` equals the key attached during ordinary browsing** (#1774).
    ///
    /// The `path` of a row is a boundary path of the base file system (`/home/alice/a.txt`), and
    /// merely passing it to `from_string` turns it into `file:///%2Fhome%2Falice%2Fa.txt`. The
    /// assignment table holds the key attached during browsing (`sftp://…`), so once garbled,
    /// **nothing matches at all**.
    ///
    /// The requirement is to go through the same function as the badges of the list
    /// (`item_identity_key`), so the expected value is also built by the same derivation as the
    /// badge side — `item_identity_key` from the current location of the browsing.
    #[test]
    fn a_tag_condition_on_a_connection_fs_base_uses_the_browsing_key() {
        use crate::application::navigator::item_identity_key;
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::TagColor;

        let base = VirtualPath::from_string("sftp://host/home/alice");
        let hit = FileItem::new(
            "a.txt".to_string(),
            PathBuf::from("/home/alice/a.txt"),
            FileType::File,
            0,
            None,
            0,
        );
        let miss = FileItem::new(
            "another.txt".to_string(),
            PathBuf::from("/home/alice/another.txt"),
            FileType::File,
            0,
            None,
            0,
        );

        let store = TagManager::new();
        let id = store.create("重要", TagColor::Red).id;
        // The same key as the one attached during browsing. It goes in as a `sftp://` location.
        let key = item_identity_key(&base, &hit).expect("an item being browsed");
        assert!(key.starts_with("sftp://"), "{key}");
        store.assign(&key, &id);

        let mut listings = std::collections::HashMap::new();
        listings.insert(PathBuf::from("/home/alice"), vec![hit, miss]);
        let fs = SearchFileSystem::new(
            Arc::new(WalkMock { listings }),
            base,
            SearchQuery::parse_omnibar_text("txt tag:重要"),
        )
        .with_tag_store(Some(Arc::new(store)));

        let names: Vec<String> = collect_directory(&fs, &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        assert_eq!(
            names,
            vec!["a.txt"],
            "looking up with the boundary path as it is gives 0 items"
        );
    }

    /// If the tag feature is not wired, `tag:` **cannot be confirmed**. Seeing 0 items and knowing
    /// "it is not taking effect" is better than silently dropping the condition and lining up
    /// every item (the same way of falling as excluding an item whose modified time cannot be
    /// obtained).
    #[test]
    fn a_tag_condition_without_a_store_matches_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("a.txt"), b"x").unwrap();

        let without = make_tag_filtered_fs(base, "tag:作業中", None);
        assert!(found_names(&without).is_empty());
        // Without a tag condition, it is as before regardless of whether there is an assignment
        // table.
        let plain = make_tag_filtered_fs(base, "a", None);
        assert_eq!(found_names(&plain), vec!["a.txt"]);
    }

    #[test]
    fn test_search_finds_matching_names_recursively() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("report.txt"), b"x").unwrap();
        fs::write(base.join("other.txt"), b"x").unwrap();
        fs::create_dir(base.join("sub")).unwrap();
        fs::write(base.join("sub").join("Annual_Report.docx"), b"x").unwrap();
        fs::create_dir(base.join("reports")).unwrap();

        let search_fs = make_search_fs(base, "report");
        let items = collect_directory(&search_fs, &search_url()).unwrap();

        let mut names: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        names.sort();
        assert_eq!(names, vec!["Annual_Report.docx", "report.txt", "reports"]);
        // A result has the absolute path of the actual item
        for item in &items {
            assert!(item.path.is_absolute());
            assert!(item.path.exists());
        }
    }

    #[test]
    fn test_search_case_insensitive() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("README.md"), b"x").unwrap();

        let search_fs = make_search_fs(temp.path(), "readme");
        let items = collect_directory(&search_fs, &search_url()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "README.md");
    }

    #[test]
    fn test_search_empty_query_returns_nothing_without_walk() {
        // With no condition, it returns 0 items immediately without walking even if base does not
        // exist
        let search_fs = make_search_fs(Path::new(r"C:\__nextfiler_no_such_dir__"), "");
        let items = collect_directory(&search_fs, &search_url()).unwrap();
        assert!(items.is_empty());
    }

    /// Subfolder flattening (flatten, #1424). Even without other conditions every item (including
    /// folders) is listed, and the `relative_dir` of each item keeps the original hierarchy. If
    /// flatten is false it stays at 0 items, the same as no conditions (the same convention as
    /// [`test_search_empty_query_returns_nothing_without_walk`]).
    #[test]
    fn flatten_lists_every_descendant_file_and_folder() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("a.txt"), b"x").unwrap();
        fs::create_dir(base.join("sub")).unwrap();
        fs::write(base.join("sub").join("b.txt"), b"x").unwrap();
        fs::create_dir(base.join("sub").join("deep")).unwrap();
        fs::write(base.join("sub").join("deep").join("c.txt"), b"x").unwrap();

        let flatten_fs = SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery {
                flatten: true,
                ..Default::default()
            },
        );
        let items = collect_directory(&flatten_fs, &search_url()).unwrap();
        let mut names: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        names.sort();
        assert_eq!(names, vec!["a.txt", "b.txt", "c.txt", "deep", "sub"]);

        let b = items.iter().find(|i| i.name == "b.txt").unwrap();
        assert_eq!(
            b.relative_dir.as_ref().map(|r| r.display().to_string()),
            Some("sub".to_string())
        );
        let c = items.iter().find(|i| i.name == "c.txt").unwrap();
        assert_eq!(
            c.relative_dir.as_ref().map(|r| r.display().to_string()),
            Some(PathBuf::from("sub").join("deep").display().to_string())
        );

        // With flatten false (no conditions), it is 0 items as before.
        let empty_fs = SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery::default(),
        );
        assert!(
            collect_directory(&empty_fs, &search_url())
                .unwrap()
                .is_empty()
        );
    }

    /// The display name for a flatten-only condition is not the Omnibar notation (an empty
    /// string) but the target folder name put into `flatten-result-name` (the same style as the
    /// test that looks at `op-unknown`, #1424).
    #[test]
    fn flatten_only_display_name_uses_base_folder_name() {
        crate::tests::i18n::init_i18n();
        let flatten_fs = SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(PathBuf::from(r"C:\Users\foo")),
            SearchQuery {
                flatten: true,
                ..Default::default()
            },
        );
        let expected = || crate::fl!("flatten-result-name", name = "foo");
        let (before, name, after) = (
            expected(),
            flatten_fs.get_display_name(&search_url()).unwrap(),
            expected(),
        );
        assert!(
            name == before || name == after,
            "the target folder name is not in flatten-result-name: {name:?} (before {before:?} / after {after:?})"
        );
    }

    // ===== Detailed filters (#650) =====

    #[test]
    fn test_search_filters_by_type_group() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("report.png"), b"x").unwrap();
        fs::write(base.join("report.txt"), b"x").unwrap();
        fs::create_dir(base.join("sub")).unwrap();
        fs::write(base.join("sub").join("report.JPG"), b"x").unwrap();

        // The type takes effect at every level of the recursive walk and does not distinguish the
        // case of the extension.
        assert_eq!(
            found_names(&make_filtered_fs(base, "report type:image")),
            vec!["report.JPG", "report.png"]
        );
    }

    #[test]
    fn test_search_filters_by_raw_extension() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("a.png"), b"x").unwrap();
        fs::write(base.join("a.jpg"), b"x").unwrap();

        // A value that is not a group name is treated as a raw extension specification (narrower
        // than the image group).
        assert_eq!(
            found_names(&make_filtered_fs(base, "type:png")),
            vec!["a.png"]
        );
    }

    #[test]
    fn test_search_filters_by_type_without_a_term() {
        // It walks even with no search term and a type-only condition (it does not cut off on an
        // empty term).
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("holiday.png"), b"x").unwrap();
        fs::write(base.join("notes.txt"), b"x").unwrap();

        assert_eq!(
            found_names(&make_filtered_fs(base, "type:image")),
            vec!["holiday.png"]
        );
    }

    #[test]
    fn test_search_type_folder_finds_directories_only() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("work")).unwrap();
        fs::write(base.join("work.txt"), b"x").unwrap();

        assert_eq!(
            found_names(&make_filtered_fs(base, "work type:folder")),
            vec!["work"]
        );
    }

    #[test]
    fn test_search_filters_by_modified_since() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("fresh.txt"), b"x").unwrap();
        fs::write(base.join("stale.txt"), b"x").unwrap();
        // The modified time of a just-created file is "now", so files can be sorted out around a
        // date far in the past / future.
        set_modified(&base.join("stale.txt"), "2020-01-01");

        assert_eq!(
            found_names(&make_filtered_fs(base, "after:2026-01-01")),
            vec!["fresh.txt"]
        );
        // Specifying a date after the boundary drops even a file modified today.
        assert!(found_names(&make_filtered_fs(base, "after:2999-01-01")).is_empty());
    }

    #[test]
    fn test_search_combines_term_type_and_modified_since() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // Only report.png satisfies all 3 conditions.
        fs::write(base.join("report.png"), b"x").unwrap();
        fs::write(base.join("report.txt"), b"x").unwrap();
        fs::write(base.join("holiday.png"), b"x").unwrap();
        fs::write(base.join("report_old.png"), b"x").unwrap();
        set_modified(&base.join("report_old.png"), "2020-01-01");

        assert_eq!(
            found_names(&make_filtered_fs(
                base,
                "report type:image after:2026-01-01"
            )),
            vec!["report.png"]
        );
    }

    #[test]
    fn walk_applies_size_and_attr() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("small.txt"), vec![0u8; 100]).unwrap();
        let big_hidden = base.join("big_hidden.txt");
        fs::write(&big_hidden, vec![0u8; 5000]).unwrap();
        set_hidden(&big_hidden);

        assert_eq!(
            found_names(&make_filtered_fs(base, "size:>1KB")),
            vec!["big_hidden.txt"]
        );
        assert_eq!(
            found_names(&make_filtered_fs(base, "attr:hidden")),
            vec!["big_hidden.txt"]
        );
        // A hidden file is not read-only, so the AND gives 0 items.
        assert!(found_names(&make_filtered_fs(base, "size:>1KB attr:readonly")).is_empty());
    }

    /// Asserts the result of a metadata condition, branching on whether a handler exists. In an
    /// environment without a handler, it asserts that the values cannot be read and there are 0
    /// items (so it does not pass vacuously in either environment).
    fn assert_metadata_hits(base: &Path, text: &str, expected: &[&str]) {
        let got = found_names(&make_filtered_fs(base, text));
        if crate::infrastructure::item_metadata::fixtures::handler_registered(".jpg") {
            assert_eq!(got, expected, "{text}");
        } else {
            assert!(
                got.is_empty(),
                "should be 0 items without a handler: {text} -> {got:?}"
            );
        }
    }

    #[test]
    fn walk_filters_by_image_width() {
        use crate::infrastructure::item_metadata::fixtures::jpeg_bytes_with;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(
            base.join("big.jpg"),
            jpeg_bytes_with(2400, 1200, "2024:05:06 07:08:09"),
        )
        .unwrap();
        fs::write(
            base.join("small.jpg"),
            jpeg_bytes_with(800, 600, "2024:05:06 07:08:09"),
        )
        .unwrap();
        fs::write(base.join("note.txt"), b"text").unwrap();
        fs::create_dir(base.join("sub")).unwrap();
        fs::write(
            base.join("sub").join("deep.jpg"),
            jpeg_bytes_with(2000, 1000, "2024:05:06 07:08:09"),
        )
        .unwrap();

        assert_metadata_hits(base, "width:>1900", &["big.jpg", "deep.jpg"]);
        assert_metadata_hits(base, "height:600", &["small.jpg"]);
        assert_metadata_hits(base, "*.jpg width:<1000", &["small.jpg"]);
    }

    #[test]
    fn taken_filters_by_exif_year() {
        use crate::infrastructure::item_metadata::fixtures::jpeg_bytes_with;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(
            base.join("new.jpg"),
            jpeg_bytes_with(16, 8, "2024:05:06 12:00:00"),
        )
        .unwrap();
        fs::write(
            base.join("old.jpg"),
            jpeg_bytes_with(16, 8, "2023:01:02 12:00:00"),
        )
        .unwrap();

        assert_metadata_hits(base, "taken:2024", &["new.jpg"]);
    }

    /// A tag attached by a tag rule with a metadata condition (#2578) can also be filtered with
    /// `tag:`. The values are read from the file on the spot, because there are no scanned keys
    /// as there are in the list (the same values as the badges of the list).
    ///
    /// Fails when: no value provider is passed to `tags_for_item` (fixed to `None`, the rule does
    /// not match and there are 0 items). In an environment without a handler the values cannot be
    /// read and there are 0 items (the same branch as `assert_metadata_hits`).
    #[test]
    fn a_tag_condition_matches_a_metadata_rule_granted_tag() {
        use crate::application::tag_manager::TagManager;
        use crate::application::tag_rule::TagRule;
        use crate::domain::tag::TagColor;
        use crate::infrastructure::item_metadata::fixtures::jpeg_bytes_with;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(
            base.join("big.jpg"),
            jpeg_bytes_with(2400, 1200, "2024:05:06 07:08:09"),
        )
        .unwrap();
        fs::write(
            base.join("small.jpg"),
            jpeg_bytes_with(800, 600, "2024:05:06 07:08:09"),
        )
        .unwrap();
        fs::write(base.join("note.txt"), b"text").unwrap();
        let store = TagManager::new();
        let red = store.create("大きい", TagColor::Red).id;
        store.set_rules(vec![TagRule::new(red, "*.jpg width:>1900", "", true)]);

        let fs = make_tag_filtered_fs(base, "tag:大きい", Some(Arc::new(store)));
        let got = found_names(&fs);
        if crate::infrastructure::item_metadata::fixtures::handler_registered(".jpg") {
            assert_eq!(got, vec!["big.jpg"]);
        } else {
            assert!(
                got.is_empty(),
                "should be 0 items without a handler: {got:?}"
            );
        }
    }

    /// The re-check of the follow-up runs on a bare thread with COM uninitialized. Unless
    /// `metadata_matches` sets up a `ComScope` by itself, the property store cannot be opened and
    /// a row that should match becomes a `Remove`.
    #[test]
    fn rematch_reads_metadata_on_a_thread_without_com() {
        use crate::infrastructure::item_metadata::fixtures::{handler_registered, jpeg_bytes_with};
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().to_path_buf();
        fs::write(
            base.join("big.jpg"),
            jpeg_bytes_with(2400, 1200, "2024:05:06 07:08:09"),
        )
        .unwrap();

        let handle = std::thread::spawn(move || {
            let search_fs = make_filtered_fs(&base, "width:>1900");
            let live = search_fs.as_live_search().expect("a following target");
            live.rematch(&base, &[FsEvent::Added("big.jpg".to_string())], None, None)
                .unwrap()
        });
        let changes = handle.join().unwrap();
        assert_eq!(changes.len(), 1, "{changes:?}");
        if handler_registered(".jpg") {
            assert!(
                matches!(changes[0], LiveSearchChange::Upsert(_)),
                "{changes:?}"
            );
        } else {
            assert!(
                matches!(changes[0], LiveSearchChange::Remove { .. }),
                "{changes:?}"
            );
        }
    }

    /// An item whose path is not absolute (a cloud flat ID, a URL shape) does no I/O and is a
    /// mismatch.
    #[test]
    fn non_absolute_paths_skip_metadata_io() {
        let query = SearchQuery::parse_omnibar_text("width:>1");
        let matcher = query.matcher();
        let filter = ItemFilter::new(
            &matcher,
            None,
            &VirtualPath::Physical(std::env::temp_dir()),
            None,
            None,
        );
        let item = FileItem::new(
            "a.jpg".to_string(),
            PathBuf::from("gdrive://x/a.jpg"),
            FileType::File,
            10,
            None,
            0,
        );
        assert!(!filter.matches(&item));
    }

    /// An abnormal name with a trailing period would read a different item (`a.jpg`) through Win32
    /// normalization, so it does no I/O and is a mismatch.
    #[test]
    fn metadata_skips_shell_unaddressable_names() {
        use crate::infrastructure::item_metadata::fixtures::jpeg_bytes_with;
        // Put an existing `a.jpg` and point to it with the spelling with a trailing period
        // (normalization makes `a.jpg` readable). Set up COM: without it, even with the guard
        // removed the test would pass vacuously as "cannot read, so a mismatch".
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let temp = tempfile::tempdir().unwrap();
        fs::write(
            temp.path().join("a.jpg"),
            jpeg_bytes_with(2400, 1200, "2024:05:06 07:08:09"),
        )
        .unwrap();
        // Also put the actual item with the trailing period (it can only be created in verbatim
        // form). The attribute query points to this actual item.
        fs::write(
            crate::infrastructure::win32_path::exact_path(&temp.path().join("a.jpg.")),
            jpeg_bytes_with(2400, 1200, "2024:05:06 07:08:09"),
        )
        .unwrap();
        let query = SearchQuery::parse_omnibar_text("width:>1");
        let matcher = query.matcher();
        let filter = ItemFilter::new(
            &matcher,
            None,
            &VirtualPath::Physical(temp.path().to_path_buf()),
            None,
            None,
        );
        let item = FileItem::new(
            "a.jpg.".to_string(),
            temp.path().join("a.jpg."),
            FileType::File,
            10,
            None,
            0,
        );
        let matched = filter.matches(&item);
        // The actual item with the trailing period can only be deleted in verbatim form (do not
        // leave it to the cleanup of `tempdir`).
        let _ = fs::remove_file(crate::infrastructure::win32_path::exact_path(
            &temp.path().join("a.jpg."),
        ));
        assert!(!matched);
    }

    /// After the cancel is set, even an actual file that would match if read returns a mismatch
    /// without being read.
    #[test]
    fn metadata_reading_stops_after_cancel() {
        use crate::infrastructure::item_metadata::fixtures::{handler_registered, jpeg_bytes_with};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("big.jpg");
        fs::write(&path, jpeg_bytes_with(2400, 1200, "2024:05:06 07:08:09")).unwrap();
        let item = FileItem::new("big.jpg".to_string(), path, FileType::File, 10, None, 0);
        let query = SearchQuery::parse_omnibar_text("width:>1");
        let matcher = query.matcher();
        let listing = VirtualPath::Physical(temp.path().to_path_buf());
        let cancel = AtomicBool::new(false);

        // Control: if the cancel is not set, it matches in an environment with a handler.
        let live = ItemFilter::new(&matcher, None, &listing, None, None).with_cancel(Some(&cancel));
        if handler_registered(".jpg") {
            assert!(
                live.matches(&item),
                "premise: before the cancel it can be read and matches"
            );
        }
        cancel.store(true, Ordering::Relaxed);
        assert!(!live.matches(&item), "it does not read after the cancel");
    }

    /// Sets the modified time of a file to the given date (12:00 local).
    fn set_modified(path: &Path, date: &str) {
        let naive = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap();
        let local = chrono::TimeZone::from_local_datetime(&chrono::Local, &naive)
            .earliest()
            .unwrap();
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(std::time::SystemTime::from(local))
            .unwrap();
    }

    #[test]
    fn test_search_nonexistent_base_returns_error() {
        // If the search origin does not exist / cannot be read, it is an error rather than "0
        // items" (the error kind of the base file system depends on the environment, so only is_err
        // is verified)
        let search_fs = make_search_fs(Path::new(r"C:\__nextfiler_no_such_dir__"), "a");
        let result = collect_directory(&search_fs, &search_url());
        assert!(result.is_err());
    }

    #[test]
    fn test_search_cancel_aborts() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.txt"), b"x").unwrap();

        let search_fs = make_search_fs(temp.path(), "a");
        let cancel = AtomicBool::new(true);
        let mut sink = VecSink::default();
        let result = search_fs.list_directory(&search_url(), &mut sink, Some(&cancel));
        assert!(matches!(result, Err(AppError::OperationCancelled)));
    }

    #[test]
    fn test_search_does_not_recurse_into_reparse_points() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("real")).unwrap();
        fs::write(base.join("real").join("target.txt"), b"x").unwrap();
        // A directory junction (reparse point) to base\real. Recursing would enumerate the same
        // actual item twice. The junction is created with mklink /J (no administrator rights
        // needed).
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(base.join("junction"))
            .arg(base.join("real"))
            .status()
            .unwrap();
        if !status.success() {
            // Skip the test in an environment where the junction cannot be created
            return;
        }

        let search_fs = make_search_fs(base, "target");
        let items = collect_directory(&search_fs, &search_url()).unwrap();
        // Below the junction is not walked, and only the 1 item real\target.txt
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, base.join("real").join("target.txt"));
    }

    // ─── Content search (content, #800) ─────────────────────────────────────

    #[test]
    fn test_content_search_finds_files_by_body_recursively() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("hit.txt"), b"the quick VirtualPath fox").unwrap();
        fs::write(base.join("miss.txt"), b"nothing here").unwrap();
        fs::create_dir(base.join("sub")).unwrap();
        fs::write(base.join("sub").join("deep.rs"), b"use VirtualPath;").unwrap();

        // A content match takes effect at every level and does not care about the name.
        assert_eq!(
            found_names(&make_filtered_fs(base, "content:VirtualPath")),
            vec!["deep.rs", "hit.txt"]
        );
    }

    #[test]
    fn test_content_search_is_case_insensitive() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.txt"), b"Hello WORLD").unwrap();

        assert_eq!(
            found_names(&make_filtered_fs(temp.path(), "content:world")),
            vec!["a.txt"]
        );
    }

    #[test]
    fn test_content_search_skips_binary_files() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // It contains the search term but has a NUL byte = binary. It is skipped.
        fs::write(base.join("bin.dat"), b"needle\0\x01\x02").unwrap();
        // Text with the same word matches.
        fs::write(base.join("text.txt"), b"needle here").unwrap();

        assert_eq!(
            found_names(&make_filtered_fs(base, "content:needle")),
            vec!["text.txt"]
        );
    }

    #[test]
    fn test_content_search_skips_oversized_files() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // A file over the limit is skipped without opening (even if the search term is at its
        // head).
        let mut big = b"needle".to_vec();
        big.resize((MAX_CONTENT_SCAN_BYTES + 1) as usize, b'a');
        fs::write(base.join("big.txt"), &big).unwrap();
        // A file at or under the limit matches as usual.
        fs::write(base.join("small.txt"), b"needle").unwrap();

        assert_eq!(
            found_names(&make_filtered_fs(base, "content:needle")),
            vec!["small.txt"]
        );
    }

    /// The limit is passed to `base_fs.open_read_bounded()` (#1091).
    ///
    /// In the form of `open_read()` followed by `take()` on the reading side, when `base_fs` is an
    /// archive the whole entry comes back already extracted, which is too late. The number of
    /// bytes read cannot tell them apart, so the call itself is pinned.
    #[test]
    fn content_search_reads_through_bounded_entry_point() {
        let base = Arc::new(MockFileSystem::new(vec!["/base/a.txt"]));
        base.set_read_data(PathBuf::from("/base/a.txt"), b"needle here".to_vec());

        let item = FileItem::new(
            "a.txt".to_string(),
            PathBuf::from("/base/a.txt"),
            FileType::File,
            11,
            None,
            0,
        );
        let fs = SearchFileSystem::new(
            base.clone(),
            VirtualPath::Physical(PathBuf::from("/base")),
            SearchQuery::parse_omnibar_text("content:needle"),
        );

        assert!(
            fs.content_matches(&item, "needle", None)
                .expect("content_matches failed")
        );
        assert!(
            base.get_calls().iter().any(|c| matches!(
                c,
                CallLog::OpenReadBounded(_, limit) if *limit == MAX_CONTENT_SCAN_BYTES + 1
            )),
            "limit + 1 should be passed to the entry point of base_fs: {:?}",
            base.get_calls()
        );
        assert!(
            !base
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::OpenRead(_))),
            "open_read() without a limit must not be used: {:?}",
            base.get_calls()
        );
    }

    /// `cancel` reaches the entry point also for the `content_matches` called from `walk` (#2108).
    /// It is driven from `list_directory()` (the production route through `walk`) and pinned
    /// separately from the case of calling `content_matches` alone
    /// (`content_search_reads_through_bounded_entry_point`).
    #[test]
    fn content_search_hands_the_cancel_token_to_the_bounded_read() {
        let base = Arc::new(MockFileSystem::new(vec!["/base/a.txt"]));
        base.set_read_data(PathBuf::from("/base/a.txt"), b"needle here".to_vec());
        base.set_directory_listing(
            PathBuf::from("/base"),
            vec![FileItem::new(
                "a.txt".to_string(),
                PathBuf::from("/base/a.txt"),
                FileType::File,
                11,
                None,
                0,
            )],
        );

        let fs = SearchFileSystem::new(
            base.clone(),
            VirtualPath::Physical(PathBuf::from("/base")),
            SearchQuery::parse_omnibar_text("content:needle"),
        );

        let mut sink = VecSink::default();
        let cancel = AtomicBool::new(false);
        fs.list_directory(&search_url(), &mut sink, Some(&cancel))
            .expect("list_directory failed");

        assert_eq!(
            *base.open_read_bounded_cancel_supplied.lock().unwrap(),
            vec![true],
            "walk() should pass the cancel token to content_matches()"
        );
    }

    /// A cancel set **during the read** also ends `list_directory` with `OperationCancelled`
    /// (#2108). `walk` looks at the token only before a read, so a cancel set during the read of
    /// the last candidate can be picked up only by propagating the reader's
    /// `Err(OperationCancelled)`. If `content_matches` collapsed every read failure into a
    /// "mismatch", this would exit with `Ok` and the cancel would not become a completion
    /// notification.
    #[test]
    fn a_cancellation_raised_inside_the_bounded_read_ends_the_listing_as_cancelled() {
        /// A base file system that sets the token inside the reader and returns
        /// `OperationCancelled`, as the merge point of archives
        /// (`ArchiveFileSystem::open_read_bounded`) does. The listing is delegated to
        /// `MockFileSystem`.
        struct CancelInsideReadFs(Arc<MockFileSystem>);

        impl FileSystem for CancelInsideReadFs {
            fn list_directory(
                &self,
                path: &Path,
                sink: &mut dyn ListingSink,
                cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                self.0.list_directory(path, sink, cancel)
            }
            fn exists(&self, path: &Path) -> bool {
                self.0.exists(path)
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                self.0.list_drives()
            }
            fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
                self.0.get_item(path)
            }
            fn open_read_bounded(
                &self,
                _: &Path,
                _: u64,
                cancel: Option<&AtomicBool>,
            ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
                cancel
                    .expect("walk should pass the token to the reader")
                    .store(true, Ordering::Relaxed);
                Err(AppError::OperationCancelled)
            }
        }

        let inner = Arc::new(MockFileSystem::new(vec!["/base/a.txt"]));
        inner.set_directory_listing(
            PathBuf::from("/base"),
            vec![FileItem::new(
                "a.txt".to_string(),
                PathBuf::from("/base/a.txt"),
                FileType::File,
                11,
                None,
                0,
            )],
        );
        let fs = SearchFileSystem::new(
            Arc::new(CancelInsideReadFs(inner)),
            VirtualPath::Physical(PathBuf::from("/base")),
            SearchQuery::parse_omnibar_text("content:needle"),
        );

        let mut sink = VecSink::default();
        let cancel = AtomicBool::new(false);
        let result = fs.list_directory(&search_url(), &mut sink, Some(&cancel));
        assert!(
            matches!(result, Err(AppError::OperationCancelled)),
            "a cancel during the read should end with OperationCancelled: {result:?}"
        );
    }

    /// The rule of treating names as identical is the base file system's (#2134). If it fell to the
    /// default `IgnoreCase`, a batch rename opened from the search results of a case-sensitive
    /// base would treat `A.TXT` / `a.txt` as the same name.
    #[test]
    fn name_equivalence_follows_the_base_fs() {
        /// A case-sensitive base (a stand-in for `sftp://` etc.). The listing is delegated to
        /// `MockFileSystem`.
        struct ExactNameFs(Arc<MockFileSystem>);

        impl FileSystem for ExactNameFs {
            fn list_directory(
                &self,
                path: &Path,
                sink: &mut dyn ListingSink,
                cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                self.0.list_directory(path, sink, cancel)
            }
            fn exists(&self, path: &Path) -> bool {
                self.0.exists(path)
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                self.0.list_drives()
            }
            fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
                self.0.get_item(path)
            }
            fn name_equivalence(&self) -> NameEquivalence {
                NameEquivalence::Exact
            }
        }

        let fs = SearchFileSystem::new(
            Arc::new(ExactNameFs(Arc::new(MockFileSystem::new(vec![])))),
            VirtualPath::Physical(PathBuf::from("/base")),
            SearchQuery::new("a"),
        );
        assert_eq!(
            fs.name_equivalence(),
            NameEquivalence::Exact,
            "the file system of a search result should return the name rule of the base as it is"
        );
    }

    /// The per-folder rule is the base file system's (#3386).
    /// Fails when: it falls to the default (`name_equivalence()` of the search file system), so a
    /// folder the base declares `Exact` is treated as `IgnoreCase`, or the listing is dropped.
    #[test]
    fn name_equivalence_in_follows_the_base_fs() {
        let base = Arc::new(MockFileSystem::new(vec![]));
        base.set_name_equivalence_in(PathBuf::from("/base/cs"), NameEquivalence::Exact);
        let fs = SearchFileSystem::new(
            base,
            VirtualPath::Physical(PathBuf::from("/base")),
            SearchQuery::new("a"),
        );
        assert_eq!(fs.name_equivalence(), NameEquivalence::IgnoreCase);
        assert_eq!(
            fs.name_equivalence_in(Path::new("/base/cs"), &[]),
            NameEquivalence::Exact
        );
        assert_eq!(
            fs.name_equivalence_in(Path::new("/base/other"), &[]),
            NameEquivalence::IgnoreCase
        );
        // The listing reaches the base as well.
        assert_eq!(
            fs.name_equivalence_in(Path::new("/base/other"), &["A.txt", "a.txt"]),
            NameEquivalence::Exact
        );
    }

    /// The normalization to the real path is the base file system's (#2805).
    /// Fails when: it falls to the default identity, and in a transfer with a search result as the
    /// source only the destination side has its links resolved.
    #[test]
    fn canonicalize_path_follows_the_base_fs() {
        /// A base that resolves `/link` to `/upload` (a stand-in for the realpath of SFTP).
        struct LinkResolvingFs(Arc<MockFileSystem>);

        impl FileSystem for LinkResolvingFs {
            fn list_directory(
                &self,
                path: &Path,
                sink: &mut dyn ListingSink,
                cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                self.0.list_directory(path, sink, cancel)
            }
            fn exists(&self, path: &Path) -> bool {
                self.0.exists(path)
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                self.0.list_drives()
            }
            fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
                self.0.get_item(path)
            }
            fn canonicalize_path(&self, path: &Path) -> PathBuf {
                match path.strip_prefix("/link") {
                    Ok(rest) => Path::new("/upload").join(rest),
                    Err(_) => path.to_path_buf(),
                }
            }
        }

        let fs = SearchFileSystem::new(
            Arc::new(LinkResolvingFs(Arc::new(MockFileSystem::new(vec![])))),
            VirtualPath::Physical(PathBuf::from("/link")),
            SearchQuery::new("a"),
        );
        assert_eq!(
            fs.canonicalize_path(Path::new("/link/a.txt")),
            PathBuf::from("/upload/a.txt"),
            "the file system of a search result should return the normalization of the base as it is"
        );
    }

    /// A read failure other than a cancel (access denied, etc.) is still a "mismatch" as before,
    /// and the walk continues (this prevents over-conversion when #2108 changed only
    /// `OperationCancelled` to propagate).
    #[test]
    fn a_plain_read_failure_is_still_a_mismatch_not_an_error() {
        let base = Arc::new(MockFileSystem::new(vec!["/base/a.txt", "/base/b.txt"]));
        // a.txt has no read_data set = open_read fails. b.txt matches.
        base.set_read_data(PathBuf::from("/base/b.txt"), b"needle".to_vec());
        base.set_directory_listing(
            PathBuf::from("/base"),
            vec![
                FileItem::new(
                    "a.txt".to_string(),
                    PathBuf::from("/base/a.txt"),
                    FileType::File,
                    6,
                    None,
                    0,
                ),
                FileItem::new(
                    "b.txt".to_string(),
                    PathBuf::from("/base/b.txt"),
                    FileType::File,
                    6,
                    None,
                    0,
                ),
            ],
        );
        let fs = SearchFileSystem::new(
            base,
            VirtualPath::Physical(PathBuf::from("/base")),
            SearchQuery::parse_omnibar_text("content:needle"),
        );

        let mut sink = VecSink::default();
        fs.list_directory(&search_url(), &mut sink, Some(&AtomicBool::new(false)))
            .expect("the walk does not fail even with one unreadable file");
        let names: Vec<&str> = sink.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["b.txt"]);
    }

    /// `SearchFileSystem` **forwards** `open_read_bounded()` to the delegate (#1091).
    ///
    /// With the default implementation (`open_read()` + `take()`), the bounded implementation of
    /// the delegate (an archive) would not be called and it would go back to extracting
    /// everything.
    #[test]
    fn bounded_read_is_forwarded_to_base_fs() {
        let base = Arc::new(MockFileSystem::new(vec!["/base/a.txt"]));
        base.set_read_data(PathBuf::from("/base/a.txt"), b"hello".to_vec());
        let fs = SearchFileSystem::new(
            base.clone(),
            VirtualPath::Physical(PathBuf::from("/base")),
            SearchQuery::new(""),
        );

        let token = AtomicBool::new(false);
        fs.open_read_bounded(Path::new("/base/a.txt"), 3, Some(&token))
            .expect("bounded read failed");

        assert!(
            base.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::OpenReadBounded(_, 3))),
            "open_read_bounded() of the delegate should be called: {:?}",
            base.get_calls()
        );
        assert_eq!(
            *base.open_read_bounded_cancel_supplied.lock().unwrap(),
            vec![true],
            "the cancel token should be forwarded to the delegate too"
        );
    }

    /// `SearchFileSystem` **forwards** `open_read_with_password()` to the delegate (#2187).
    ///
    /// With the default implementation (`open_read()`), the route that asks for the key would
    /// vanish entirely when `base_fs` is an archive — `MockFileSystem` does not override
    /// `open_read_with_password` (it stays the default), so a base file system of our own is used
    /// for recording.
    #[test]
    fn open_read_with_password_is_forwarded_to_base_fs() {
        /// A base file system that records whether the `source` passed to
        /// `open_read_with_password` was `Some`.
        struct RecordingPasswordFs {
            inner: Arc<MockFileSystem>,
            seen_source: std::sync::Mutex<Option<bool>>,
        }

        impl FileSystem for RecordingPasswordFs {
            fn list_directory(
                &self,
                path: &Path,
                sink: &mut dyn ListingSink,
                cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                self.inner.list_directory(path, sink, cancel)
            }
            fn exists(&self, path: &Path) -> bool {
                self.inner.exists(path)
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                self.inner.list_drives()
            }
            fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
                self.inner.get_item(path)
            }
            fn open_read_with_password(
                &self,
                path: &Path,
                source: crate::domain::file_system::PasswordSource<'_>,
            ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
                *self.seen_source.lock().unwrap() = Some(source.is_some());
                self.inner.open_read(path)
            }
        }

        struct NoopSource;
        impl crate::domain::file_system::ArchivePasswordSource for NoopSource {
            fn password(&self, _archive_path: &Path, _retry: bool) -> Option<String> {
                None
            }
            fn accept(&self, _archive_path: &Path, _password: &str) {}
        }

        let inner = Arc::new(MockFileSystem::new(vec!["/base/a.txt"]));
        inner.set_read_data(PathBuf::from("/base/a.txt"), b"hello".to_vec());
        let base = Arc::new(RecordingPasswordFs {
            inner,
            seen_source: std::sync::Mutex::new(None),
        });
        let fs = SearchFileSystem::new(
            base.clone(),
            VirtualPath::Physical(PathBuf::from("/base")),
            SearchQuery::new(""),
        );

        let source = NoopSource;
        fs.open_read_with_password(Path::new("/base/a.txt"), Some(&source))
            .expect("read failed");

        assert_eq!(
            *base.seen_source.lock().unwrap(),
            Some(true),
            "source did not reach the delegate as Some"
        );
    }

    #[test]
    fn test_content_search_combines_with_name_and_type() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // Only report.rs has name=report, type=rs and contains TODO in its contents.
        fs::write(base.join("report.rs"), b"// TODO: fix").unwrap();
        fs::write(base.join("report.txt"), b"// TODO: fix").unwrap(); // different type
        fs::write(base.join("other.rs"), b"// TODO: fix").unwrap(); // different name
        fs::write(base.join("report2.rs"), b"done").unwrap(); // different contents

        assert_eq!(
            found_names(&make_filtered_fs(base, "report type:rs content:TODO")),
            vec!["report.rs"]
        );
    }

    #[test]
    fn test_content_search_excludes_directories() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // A folder whose name also contains the content word, but folders are outside the content
        // check.
        fs::create_dir(base.join("needle_dir")).unwrap();
        fs::write(base.join("needle_dir").join("f.txt"), b"needle inside").unwrap();

        // Only the file f.txt matches (the folder itself is not included).
        assert_eq!(
            found_names(&make_filtered_fs(base, "content:needle")),
            vec!["f.txt"]
        );
    }

    #[test]
    fn test_content_search_cancel_aborts() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.txt"), b"needle").unwrap();

        let search_fs = make_filtered_fs(temp.path(), "content:needle");
        let cancel = AtomicBool::new(true);
        let mut sink = VecSink::default();
        let result = search_fs.list_directory(&search_url(), &mut sink, Some(&cancel));
        assert!(matches!(result, Err(AppError::OperationCancelled)));
    }

    // ─── Empty-folder search (empty, #941) ───────────────────────────────

    /// Collects the results as paths relative to `base` (`\`-separated). For an empty-folder
    /// search the position in the hierarchy is the essence, so names alone do not make a
    /// verification.
    fn found_relative(search_fs: &SearchFileSystem, base: &Path) -> Vec<String> {
        let mut paths: Vec<String> = collect_directory(search_fs, &search_url())
            .unwrap()
            .iter()
            .map(|i| {
                i.path
                    .strip_prefix(base)
                    .expect("a result is an actual path under base")
                    .to_string_lossy()
                    .to_string()
            })
            .collect();
        paths.sort();
        paths
    }

    #[test]
    fn test_empty_search_lists_only_the_outermost_empty_folder() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // A parent containing only empty folders is also "effectively empty". The parent can be
        // deleted together, so the children are not listed.
        fs::create_dir_all(base.join("outer").join("middle").join("inner")).unwrap();
        // A sibling non-empty folder (with a file below it) is not listed.
        fs::create_dir(base.join("kept")).unwrap();
        fs::write(base.join("kept").join("a.txt"), b"x").unwrap();

        assert_eq!(
            found_relative(&make_filtered_fs(base, "empty:folders"), base),
            vec!["outer"]
        );
    }

    #[test]
    fn test_empty_search_lists_empty_children_of_a_non_empty_parent() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // The parent has a file, so it is non-empty. The empty folders directly under it become the
        // outermost.
        fs::create_dir(base.join("parent")).unwrap();
        fs::write(base.join("parent").join("keep.txt"), b"x").unwrap();
        fs::create_dir(base.join("parent").join("empty_a")).unwrap();
        fs::create_dir_all(base.join("parent").join("empty_b").join("nested")).unwrap();

        assert_eq!(
            found_relative(&make_filtered_fs(base, "empty:folders"), base),
            vec![r"parent\empty_a", r"parent\empty_b"]
        );
    }

    #[test]
    fn test_empty_search_never_returns_files() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("lonely.txt"), b"").unwrap();
        fs::create_dir(base.join("void")).unwrap();

        // A 0-byte file is not an "empty folder" either.
        assert_eq!(
            found_relative(&make_filtered_fs(base, "empty:folders"), base),
            vec!["void"]
        );
    }

    #[test]
    fn test_empty_search_treats_hidden_files_as_content() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // Hidden files are not excluded at the FS layer (the exclusion is in the presentation
        // layer,
        // #835). Missing this would offer a folder with contents as a deletion candidate.
        fs::create_dir(base.join("has_hidden")).unwrap();
        let hidden = base.join("has_hidden").join("desktop.ini");
        fs::write(&hidden, b"x").unwrap();
        set_hidden(&hidden);

        assert!(
            found_relative(&make_filtered_fs(base, "empty:folders"), base).is_empty(),
            "a folder with a hidden file is not empty"
        );
    }

    #[test]
    fn test_empty_search_excludes_the_search_base_itself() {
        // Even if base itself is empty the result is 0 items (what is enumerated is below it, and
        // the origin cannot be deleted).
        let temp = tempfile::tempdir().unwrap();
        assert!(
            found_relative(&make_filtered_fs(temp.path(), "empty:folders"), temp.path()).is_empty()
        );
    }

    #[test]
    fn test_empty_search_with_content_filter_yields_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("void")).unwrap();
        fs::write(base.join("needle.txt"), b"needle").unwrap();

        // The content condition cannot hold for a folder (an AND, so 0 items). This detects the
        // regression of returning only the empty folders and silently dropping content.
        assert!(
            found_relative(
                &make_filtered_fs(base, "content:needle empty:folders"),
                base
            )
            .is_empty()
        );
    }

    #[test]
    fn test_empty_search_combines_with_name_filter() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("tmp_old")).unwrap();
        fs::create_dir(base.join("keep_me")).unwrap();

        // The name condition takes effect as an AND on the outermost empty folders.
        assert_eq!(
            found_relative(&make_filtered_fs(base, "tmp empty:folders"), base),
            vec!["tmp_old"]
        );
    }

    #[test]
    fn test_empty_search_treats_reparse_points_as_content() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("real")).unwrap();
        fs::write(base.join("real").join("target.txt"), b"x").unwrap();
        // `holder` has only a junction. Its contents are not walked, so it cannot be called "empty"
        // and must not be offered as a deletion candidate (it would delete the junction).
        fs::create_dir(base.join("holder")).unwrap();
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(base.join("holder").join("link"))
            .arg(base.join("real"))
            .status()
            .unwrap();
        if !status.success() {
            // Skip the test in an environment where the junction cannot be created
            return;
        }

        // Neither holder nor the junction inside it is listed.
        assert!(found_relative(&make_filtered_fs(base, "empty:folders"), base).is_empty());
    }

    /// Sets `FILE_ATTRIBUTE_HIDDEN` on a file.
    fn set_hidden(path: &Path) {
        use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            SetFileAttributesW(windows::core::PCWSTR(wide.as_ptr()), FILE_ATTRIBUTE_HIDDEN)
                .unwrap();
        }
    }

    // ─── Dispatch on the path argument (actual paths are delegated to base_fs) ───────────────

    #[test]
    fn test_get_item_delegates_real_paths_to_base_fs() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("report.txt");
        fs::write(&file, b"hello").unwrap();

        let search_fs = make_search_fs(temp.path(), "report");
        // The actual path of a search result item → the file information of the actual item (not a
        // Directory)
        let item = search_fs.get_item(&file).unwrap();
        assert_eq!(item.file_type, FileType::File);
        assert_eq!(item.name, "report.txt");
        // The search location itself → a synthetic Directory
        let loc = search_fs.get_item(&search_url()).unwrap();
        assert_eq!(loc.file_type, FileType::Directory);
    }

    #[test]
    fn test_exists_delegates_real_paths_to_base_fs() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("a.txt");
        fs::write(&file, b"x").unwrap();

        let search_fs = make_search_fs(temp.path(), "a");
        assert!(search_fs.exists(&file));
        // A nonexistent actual path is false (it is not answered by the existence of base)
        assert!(!search_fs.exists(&temp.path().join("no_such_file.txt")));
        // The search location itself is answered by the existence of base
        assert!(search_fs.exists(&search_url()));
    }

    #[test]
    fn test_list_directory_delegates_real_dir_to_base_fs() {
        let temp = tempfile::tempdir().unwrap();
        let sub = temp.path().join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("child.txt"), b"x").unwrap();

        let search_fs = make_search_fs(temp.path(), "sub");
        // The enumeration of an actual directory is delegated to base_fs, and the search is not
        // re-run
        let items = collect_directory(&search_fs, &sub).unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert!(names.contains(&"child.txt"));
    }

    #[test]
    fn test_writable_capabilities_delegate_to_base_fs() {
        let temp = tempfile::tempdir().unwrap();
        let search_fs = make_search_fs(temp.path(), "a");
        // The capability of base (local) is delegated so that delete / rename etc. on an actual
        // path work
        assert!(search_fs.as_writable().is_some());
        // Compression stays unsupported because the destination would be the search URL
        assert!(search_fs.as_compressible().is_none());
    }

    /// The external-open capability (`as_web_openable`) is also delegated to the base file system
    /// (#652).
    ///
    /// The execution route asks the file system at the current location in the order
    /// `as_shell_actionable()` → `as_web_openable()`. **With a local base the first one settles
    /// it, so a missing delegation does not show.** With a cloud base the first one is `None`, and
    /// if this is `None` merely trying to open a file from the search results gives the
    /// "nowhere to open it" notification (hit in in-app verification).
    #[test]
    fn web_open_capability_delegates_to_base_fs() {
        // Cloud equivalent: shell execution is impossible, a Web URL can be produced.
        let cloud = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let search_fs =
            SearchFileSystem::new(cloud.clone(), gdrive_root(), SearchQuery::new("report"));
        assert!(
            search_fs.as_shell_actionable().is_none(),
            "a cloud base has no shell execution capability (if this premise breaks, this test is meaningless)"
        );
        assert!(
            search_fs.as_web_openable().is_some(),
            "the Web URL capability should be delegated so that a search result of a cloud base can be opened externally"
        );

        // For a base without the capability, it stays None even when delegated (nothing is grown
        // on its own).
        let plain = Arc::new(MockFileSystem::new(vec![]));
        let plain_search = SearchFileSystem::new(plain, gdrive_root(), SearchQuery::new("report"));
        assert!(plain_search.as_web_openable().is_none());
    }

    /// The capability to convert and write out (`as_exportable`) is also delegated to the base
    /// file system (#1874).
    ///
    /// **A missing delegation does not show with a local base** (no item is converted, so `None`
    /// is correct). It takes effect for the first time with a cloud base, and if it is missing,
    /// **the same Google document can be written out as `.docx` when copied from a folder, but
    /// gives the error of #1868 when copied from a search result** — a mismatch of the same shape
    /// as the missing `as_web_openable` (#652).
    #[test]
    fn export_capability_delegates_to_base_fs() {
        let cloud = Arc::new(MockFileSystem::new(vec![]).exportable());
        let search_fs =
            SearchFileSystem::new(cloud.clone(), gdrive_root(), SearchQuery::new("report"));
        assert!(
            search_fs.as_exportable().is_some(),
            "the capability should be delegated so that a search result of a cloud base can also be converted and written out"
        );

        // For a base without the capability, it stays None even when delegated (nothing is grown
        // on its own).
        let plain = Arc::new(MockFileSystem::new(vec![]));
        let plain_search = SearchFileSystem::new(plain, gdrive_root(), SearchQuery::new("report"));
        assert!(plain_search.as_exportable().is_none());
    }

    /// The identity check is also answered by the base file system (#1763).
    ///
    /// In a search from a local origin, `base_fs` is **the very local file system the pane uses**
    /// (`scheme_provider` hands out the same `Arc`). If this is not stripped away, even a
    /// completely identical base is "another file system", and the redundant (no-op) guard, the
    /// refusal of a move into itself / its descendants, the default move of drag & drop and the
    /// dispatch of native transfers all stop working as soon as a search result becomes the
    /// source.
    #[test]
    fn identity_resolves_to_the_base_fs() {
        let base: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let search: Arc<dyn FileSystem> = Arc::new(SearchFileSystem::new(
            base.clone(),
            VirtualPath::Physical(PathBuf::from(r"C:\work")),
            SearchQuery::new("report"),
        ));

        assert!(
            is_same_filesystem(search.as_ref(), base.as_ref()),
            "the search file system is the same file system as the base"
        );
        assert!(
            is_same_filesystem(base.as_ref(), search.as_ref()),
            "the same when the direction is swapped"
        );
    }

    /// The base is **not swapped** (#1763).
    ///
    /// The base of a search with a Recycle Bin origin (#1586) is `ShellFileSystem`, and that of a
    /// cloud origin is each cloud file system, and all of them stay separate instances from the
    /// local file system of the destination. This is also why the file system is not looked up
    /// again from the **item path** of a search result: a row of the Recycle Bin looks like a local
    /// physical path `C:\$Recycle.Bin\…` (the note on
    /// `application::navigator::is_cross_fs_listing`).
    #[test]
    fn identity_does_not_leak_across_different_bases() {
        let recycle_like: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let search: Arc<dyn FileSystem> = Arc::new(SearchFileSystem::new(
            recycle_like.clone(),
            VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".to_string()),
            SearchQuery::new("report"),
        ));

        assert!(
            !is_same_filesystem(search.as_ref(), local.as_ref()),
            "a search with a different base stays a separate file system from the local destination file system"
        );
        assert!(is_same_filesystem(search.as_ref(), recycle_like.as_ref()));
    }

    /// If two search tabs walk the same base, they are the same file system as each other (#1763).
    /// The wrapper is rebuilt for each search condition, so if this stayed instance identity,
    /// merely "searching the same folder in two ways" would be treated as different file
    /// systems.
    #[test]
    fn two_searches_over_the_same_base_are_the_same_filesystem() {
        let base: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let one: Arc<dyn FileSystem> = Arc::new(SearchFileSystem::new(
            base.clone(),
            VirtualPath::Physical(PathBuf::from(r"C:\work")),
            SearchQuery::new("report"),
        ));
        let two: Arc<dyn FileSystem> = Arc::new(SearchFileSystem::new(
            base,
            VirtualPath::Physical(PathBuf::from(r"C:\work\sub")),
            SearchQuery::new("draft"),
        ));

        assert!(is_same_filesystem(one.as_ref(), two.as_ref()));
    }

    // ─── Search backend registry (#886) ────────────────────────────────

    /// The base of a `Search` that represents an absolute local folder.
    fn abs_local_base() -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(r"C:\work"))
    }

    #[test]
    fn recursive_walk_backend_supports_absolute_local_base() {
        let backend = RecursiveWalkSearchBackend::new(Arc::new(LocalFileSystem::new()), no_tags());
        // Whatever the query conditions, whether it is supported is decided only by whether the
        // base is an absolute local one.
        assert!(backend.supports(&abs_local_base(), &SearchQuery::new("x")));
        assert!(backend.supports(&abs_local_base(), &SearchQuery::default()));
    }

    #[test]
    fn recursive_walk_backend_rejects_relative_and_pseudo_root_base() {
        let backend = RecursiveWalkSearchBackend::new(Arc::new(LocalFileSystem::new()), no_tags());
        let q = SearchQuery::new("x");
        // A relative path (CWD dependent) is unsupported.
        assert!(!backend.supports(&VirtualPath::Physical(PathBuf::from(r"work\sub")), &q));
        // A pseudo root (a Physical containing `://`; is_absolute() is false) is unsupported.
        assert!(!backend.supports(
            &VirtualPath::Physical(PathBuf::from("onedrive-root://")),
            &q
        ));
        // A non-Physical variant (cloud, etc.) is not accepted. The clouds are taken by the
        // dedicated backend ([`CloudSearchBackend`], #652).
        assert!(!backend.supports(
            &VirtualPath::Dropbox {
                url: "dropbox://root".to_string(),
            },
            &q
        ));
    }

    #[test]
    fn recursive_walk_backend_create_builds_working_search_fs() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("report.txt"), b"x").unwrap();
        fs::write(temp.path().join("other.txt"), b"x").unwrap();

        let backend = RecursiveWalkSearchBackend::new(Arc::new(LocalFileSystem::new()), no_tags());
        let base = VirtualPath::Physical(temp.path().to_path_buf());
        let search_fs = backend.create(&base, &SearchQuery::new("report")).unwrap();
        // The generated file system can run a search, the same as the current SearchFileSystem.
        let items = collect_directory(search_fs.as_ref(), &search_url()).unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["report.txt"]);
    }

    #[test]
    fn recursive_walk_backend_create_rejects_non_local_base() {
        let backend = RecursiveWalkSearchBackend::new(Arc::new(LocalFileSystem::new()), no_tags());
        let result = backend.create(
            &VirtualPath::Dropbox {
                url: "dropbox://root".to_string(),
            },
            &SearchQuery::new("x"),
        );
        // Arc<dyn FileSystem> does not implement Debug, so unwrap_err() cannot be used.
        assert!(matches!(result, Err(AppError::InvalidPath(_))));
    }

    #[test]
    fn registry_selects_default_backend_for_local_base() {
        let backends = build_search_backends(
            Arc::new(LocalFileSystem::new()),
            stub_resolver(None),
            no_tags(),
            SearchIndexToggle::default(),
        );
        // The default registry has at least one recursive-walk backend registered.
        assert!(!backends.is_empty());
        let q = SearchQuery::new("x");
        let base = abs_local_base();
        assert!(
            backends.iter().any(|b| b.supports(&base, &q)),
            "a backend that supports an absolute local base should be registered"
        );
    }

    // ─── Search of a cloud base (#652) ─────────────────────────────────────────

    /// A [`LocationFileSystemResolver`] for tests. If `fs` is `None` it returns an error equivalent
    /// to not being signed in. It records the requested base, so even "what it went to resolve"
    /// can be pinned.
    struct StubBaseResolver {
        fs: Option<Arc<dyn FileSystem>>,
        seen: std::sync::Mutex<Vec<String>>,
    }

    impl LocationFileSystemResolver for StubBaseResolver {
        fn resolve_location(&self, base: &VirtualPath) -> Result<Arc<dyn FileSystem>, AppError> {
            self.seen.lock().unwrap().push(base.to_string_lossy());
            match &self.fs {
                Some(fs) => Ok(fs.clone()),
                None => Err(AppError::GoogleDriveError(
                    "Google Drive is not configured or not logged in"
                        .to_string()
                        .into(),
                )),
            }
        }

        fn resolve_location_unverified(
            &self,
            location: &VirtualPath,
        ) -> Result<Arc<dyn FileSystem>, AppError> {
            self.resolve_location(location)
        }
    }

    fn stub_resolver(fs: Option<Arc<dyn FileSystem>>) -> Arc<StubBaseResolver> {
        Arc::new(StubBaseResolver {
            fs,
            seen: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// An item that a cloud listing returns. `path` is in **a form that file system can read as it
    /// is** (`gdrive://{id}` for the flat-id kinds, a full URL for the URL kinds), and this is the
    /// joint of the recursion.
    fn cloud_item(name: &str, path: &str, dir: bool) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            if dir {
                FileType::Directory
            } else {
                FileType::File
            },
            1,
            None,
            0,
        )
    }

    /// Accepts the cloud base of all 5 variants **regardless of the conditions**.
    ///
    /// Whether `content:` works cannot be known without asking the capability declaration of the
    /// base file system, and resolving that needs authentication. Since `supports` must not look at
    /// authentication, it cannot be decided here, so the base as a whole is accepted and the
    /// judgment is made inside `create`
    /// ([`cloud_backend_rejects_content_search_without_server_search`]).
    #[test]
    fn cloud_backend_supports_every_cloud_base_regardless_of_conditions() {
        let backend = CloudSearchBackend::new(stub_resolver(None), no_tags());
        let q = SearchQuery::new("x");
        let cloud_bases = [
            VirtualPath::GoogleDrive {
                segments: vec![("root".into(), "Google Drive".into())],
            },
            VirtualPath::Box {
                segments: vec![("0".into(), "Box".into())],
            },
            VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home".to_string(),
            },
            VirtualPath::OneDrive {
                url: "https://onedrive.live.com/Documents".to_string(),
            },
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents".to_string(),
            },
        ];
        for base in &cloud_bases {
            assert!(
                backend.supports(base, &q),
                "a cloud base should be accepted: {}",
                base.to_string_lossy()
            );
            assert!(
                backend.supports(base, &SearchQuery::parse_omnibar_text("content:needle")),
                "the base as a whole should be accepted even with content: {}",
                base.to_string_lossy()
            );
        }
        // A local base is the domain of the default backend.
        assert!(!backend.supports(&abs_local_base(), &q));
    }

    /// **Not being signed in shows up in `create`, not in `supports`.** Making `supports` false
    /// here would turn into "Cannot search from this location" and clash with the guidance shown
    /// when the folder is opened directly.
    #[test]
    fn cloud_backend_supports_does_not_depend_on_authentication() {
        // Even when the resolver returns only errors (= not signed in), the capability declaration
        // is true.
        let backend = CloudSearchBackend::new(stub_resolver(None), no_tags());
        let base = VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home".to_string(),
        };
        assert!(backend.supports(&base, &SearchQuery::new("x")));

        let result = backend.create(&base, &SearchQuery::new("x"));
        // The same error as navigation is propagated as it is.
        assert!(matches!(result, Err(AppError::GoogleDriveError(_))));
    }

    /// The tree below a flat-id kind (Google Drive / Box) can be walked recursively.
    ///
    /// The observation point is **that `item.path` is passed as it is to the enumeration of a
    /// child**. Processing it into a bare id or joining it to the parent path here would, on a real
    /// file system, give "results only for the first level and silently 0 items after that".
    #[test]
    fn cloud_backend_walks_flat_id_tree_using_item_paths() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        // base (the origin of the walk) is a bare id, the children are `gdrive://{id}`.
        mock.set_directory_listing(
            PathBuf::from("workid"),
            vec![
                cloud_item("report.txt", "gdrive://f1", false),
                cloud_item("sub", "gdrive://subid", true),
            ],
        );
        mock.set_directory_listing(
            PathBuf::from("gdrive://subid"),
            vec![cloud_item("Annual_Report.docx", "gdrive://f2", false)],
        );

        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let base = VirtualPath::GoogleDrive {
            segments: vec![
                ("root".into(), "Google Drive".into()),
                ("workid".into(), "work".into()),
            ],
        };
        let search_fs = backend.create(&base, &SearchQuery::new("report")).unwrap();

        let mut names: Vec<String> = collect_directory(search_fs.as_ref(), &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["Annual_Report.docx", "report.txt"]);
        assert!(
            mock.get_calls().iter().any(
                |c| matches!(c, CallLog::ListDirectory(p) if p == Path::new("gdrive://subid"))
            ),
            "the enumeration of a child folder should pass item.path as it is: {:?}",
            mock.get_calls()
        );
    }

    /// The origin of the walk is **the id of the last segment** of base (`to_fs_path()`). Passing
    /// the canonical URL (`gdrive://root/workid:work`) would look up an id that does not exist on a
    /// real file system. Even if mixed up the types pass and the results merely become silently 0
    /// items, so the call is pinned.
    #[test]
    fn cloud_backend_walk_root_is_the_fs_boundary_path() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(PathBuf::from("workid"), vec![]);

        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let base = VirtualPath::GoogleDrive {
            segments: vec![
                ("root".into(), "Google Drive".into()),
                ("workid".into(), "work".into()),
            ],
        };
        let search_fs = backend.create(&base, &SearchQuery::new("x")).unwrap();
        collect_directory(search_fs.as_ref(), &search_url()).unwrap();

        assert_eq!(
            mock.get_calls(),
            vec![CallLog::ListDirectory(PathBuf::from("workid"))],
            "the origin of the walk should be the id of the last segment"
        );
    }

    /// The tree below a URL kind (OneDrive / SharePoint / Dropbox) can be walked by the same
    /// mechanism.
    ///
    /// A Graph listing mixes the parent (`..`) in at the head. The walking side **does not put it
    /// in the results either**. `..` makes `FileItem::is_dir()` false (`ParentDir` is not
    /// `Directory`), so without the exclusion it would slip through and match a file condition such
    /// as `type:file`, and a `..` that can be neither opened nor deleted would line up in the
    /// search results. Checking it here with a name condition via `q=` would detect nothing,
    /// because the name `..` does not match any practical search term.
    #[test]
    fn cloud_backend_walks_url_tree_and_never_yields_parent_entries() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        let base_url = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Work";
        let sub_url = format!("{base_url}/Sub");
        let mut base_listing = vec![FileItem::new(
            "..".to_string(),
            PathBuf::from("https://contoso.sharepoint.com/sites/Team/Shared%20Documents"),
            FileType::ParentDir,
            0,
            None,
            0,
        )];
        base_listing.push(cloud_item(
            "report.txt",
            &format!("{base_url}/report.txt"),
            false,
        ));
        base_listing.push(cloud_item("Sub", &sub_url, true));
        mock.set_directory_listing(PathBuf::from(base_url), base_listing);
        mock.set_directory_listing(
            PathBuf::from(&sub_url),
            vec![cloud_item(
                "report_2024.pdf",
                &format!("{sub_url}/report_2024.pdf"),
                false,
            )],
        );

        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let base = VirtualPath::SharePoint {
            url: base_url.to_string(),
        };
        // Search with a file condition only. If `..` were missed it would line up here.
        let search_fs = backend
            .create(&base, &SearchQuery::parse_omnibar_text("type:file"))
            .unwrap();

        let mut names: Vec<String> = collect_directory(search_fs.as_ref(), &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["report.txt", "report_2024.pdf"]);
        // It must not climb up (walking the parent would go back endlessly).
        assert!(
            !mock.get_calls().iter().any(|c| matches!(
                c,
                CallLog::ListDirectory(p)
                    if p == Path::new("https://contoso.sharepoint.com/sites/Team/Shared%20Documents")
            )),
            "it should not walk to the parent (..): {:?}",
            mock.get_calls()
        );
    }

    /// `type:` / `after:` take effect as they are on a cloud base too (the check is the
    /// FS-independent `SearchMatcher`).
    #[test]
    fn cloud_backend_applies_type_filter() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from("0"),
            vec![
                cloud_item("holiday.png", "box://f1", false),
                cloud_item("notes.txt", "box://f2", false),
            ],
        );

        let backend = CloudSearchBackend::new(stub_resolver(Some(mock)), no_tags());
        let base = VirtualPath::Box {
            segments: vec![("0".into(), "Box".into())],
        };
        let search_fs = backend
            .create(&base, &SearchQuery::parse_omnibar_text("type:image"))
            .unwrap();

        let items = collect_directory(search_fs.as_ref(), &search_url()).unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["holiday.png"]);
    }

    #[test]
    fn cloud_backend_create_rejects_non_cloud_base() {
        let resolver = stub_resolver(Some(Arc::new(MockFileSystem::new(vec![]))));
        let backend = CloudSearchBackend::new(resolver.clone(), no_tags());
        let result = backend.create(&abs_local_base(), &SearchQuery::new("x"));
        assert!(matches!(result, Err(AppError::InvalidPath(_))));
        // For an unsupported base it does not go to resolution (no needless authentication
        // request is made).
        assert!(resolver.seen.lock().unwrap().is_empty());
    }

    #[test]
    fn registry_selects_cloud_backend_for_cloud_base() {
        let backends = build_search_backends(
            Arc::new(LocalFileSystem::new()),
            stub_resolver(None),
            no_tags(),
            SearchIndexToggle::default(),
        );
        let base = VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home".to_string(),
        };
        assert!(
            backends
                .iter()
                .any(|b| b.supports(&base, &SearchQuery::new("x"))),
            "a backend that supports a cloud base should be registered"
        );
        // The cloud backend accepts it even with `content:`. Whether it can be used depends on the
        // capability declaration of the base file system, which is known only inside `create`.
        assert!(
            backends
                .iter()
                .any(|b| b.supports(&base, &SearchQuery::parse_omnibar_text("content:needle"))),
            "a cloud base should be accepted regardless of the conditions"
        );
    }

    // ─── Location of a result item = the "Location" column (#1303) ───────────────────────────────

    /// A base file system into which a listing per path can be loaded. Used to try the walk with
    /// names that cannot be created locally (containing the separator, etc.).
    struct WalkMock {
        listings: std::collections::HashMap<PathBuf, Vec<FileItem>>,
    }

    impl FileSystem for WalkMock {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            if let Some(items) = self.listings.get(path) {
                sink.push_batch(items.clone());
            }
            Ok(())
        }
        fn exists(&self, _path: &Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _path: &Path) -> Result<FileItem, AppError> {
            Err(AppError::PathNotFound(String::new()))
        }
    }

    /// **A level of the location is not split even for a folder name containing the separator**
    /// (#1645 review).
    ///
    /// Google Drive allows `/` in a folder name. In the days when the location was carried as "one
    /// string concatenated with the separator", a single folder `2024/Q1` was created as 2 levels,
    /// `2024` → `Q1`, by a hierarchy-preserving copy — and since each split piece is valid as a
    /// real name, even a later check could not notice. The walk stacks the segments as they are, so
    /// this must stay one level.
    #[test]
    fn a_folder_name_containing_the_separator_stays_one_segment() {
        // The origin of the walk is the FS boundary notation of the origin = a **bare id** for flat
        // ids. The children follow the `item.path` the enumeration returned as it is, so they take
        // the form `gdrive://{id}`.
        let root = PathBuf::from("root");
        let sub = PathBuf::from("gdrive://sub");
        let mut listings = std::collections::HashMap::new();
        listings.insert(
            root.clone(),
            vec![FileItem::new(
                "2024/Q1".to_string(),
                sub.clone(),
                FileType::Directory,
                0,
                None,
                0,
            )],
        );
        listings.insert(
            sub,
            vec![FileItem::new(
                "report.txt".to_string(),
                PathBuf::from("gdrive://file"),
                FileType::File,
                0,
                None,
                0,
            )],
        );

        let fs = SearchFileSystem::new(
            Arc::new(WalkMock { listings }),
            gdrive_root(),
            SearchQuery::new("report"),
        );
        let hits = collect_directory(&fs, &search_url()).unwrap();
        assert_eq!(hits.len(), 1, "one file below should be found");
        let location = hits[0].relative_dir.as_ref().expect("it has a location");
        assert_eq!(
            location.segments().len(),
            1,
            "one level even for a name containing the separator (if split, it is placed in another location)"
        );
        assert_eq!(location.segments()[0].as_ref(), "2024/Q1");
        assert_eq!(
            location.display(),
            "2024/Q1",
            "the display is the name itself"
        );
    }

    /// Collects the results as `(name, location)` pairs in ascending name order. The location is
    /// [`FileItem::relative_dir`].
    fn found_locations(fs: &dyn FileSystem) -> Vec<(String, Option<String>)> {
        let mut rows: Vec<(String, Option<String>)> = collect_directory(fs, &search_url())
            .unwrap()
            .iter()
            .map(|i| {
                (
                    i.name.clone(),
                    i.relative_dir.as_ref().map(|r| r.display().to_string()),
                )
            })
            .collect();
        rows.sort();
        rows
    }

    /// The location is the chain of names from the search origin. Directly under the origin it is
    /// `None` (= the "Location" column is blank).
    #[test]
    fn results_carry_their_location_relative_to_the_base() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("report.txt"), b"x").unwrap();
        fs::create_dir_all(base.join("sub").join("deep")).unwrap();
        fs::write(base.join("sub").join("report2.txt"), b"x").unwrap();
        fs::write(base.join("sub").join("deep").join("report3.txt"), b"x").unwrap();

        assert_eq!(
            found_locations(&make_search_fs(base, "report")),
            vec![
                ("report.txt".to_string(), None),
                ("report2.txt".to_string(), Some("sub".to_string())),
                ("report3.txt".to_string(), Some(r"sub\deep".to_string())),
            ]
        );
    }

    /// **The location appears even on a flat-id cloud (the core of #1303).** The `path` of an item
    /// is `gdrive://{id}` with no means to walk to the parent, and an implementation that
    /// relativizes from the path would leave this empty. As a control showing that the walk builds
    /// the location, the fact that `path` has no ancestors is pinned as well.
    ///
    /// The separator is **the URL's `/`** (unlike the `\` of a local base). The breadcrumbs and the
    /// address bar show the cloud hierarchy with `/`, so if only the column used `\`, the same
    /// hierarchy would show a different face depending on the location on screen.
    #[test]
    fn flat_id_cloud_results_carry_their_location() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from("workid"),
            vec![
                cloud_item("report.txt", "gdrive://f1", false),
                cloud_item("sub", "gdrive://subid", true),
            ],
        );
        mock.set_directory_listing(
            PathBuf::from("gdrive://subid"),
            vec![
                cloud_item("report2.txt", "gdrive://f2", false),
                cloud_item("deep", "gdrive://deepid", true),
            ],
        );
        mock.set_directory_listing(
            PathBuf::from("gdrive://deepid"),
            vec![cloud_item("report3.txt", "gdrive://f3", false)],
        );

        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let base = VirtualPath::GoogleDrive {
            segments: vec![
                ("root".into(), "Google Drive".into()),
                ("workid".into(), "work".into()),
            ],
        };
        let search_fs = backend.create(&base, &SearchQuery::new("report")).unwrap();

        assert_eq!(
            found_locations(search_fs.as_ref()),
            vec![
                ("report.txt".to_string(), None),
                ("report2.txt".to_string(), Some("sub".to_string())),
                ("report3.txt".to_string(), Some("sub/deep".to_string())),
            ]
        );
        // Control: the location cannot be restored from `path`. `path` is a single opaque id and
        // contains the names of the ancestors (`sub` / `deep`) nowhere — an implementation that
        // relativizes the path would leave this empty.
        let deep = collect_directory(search_fs.as_ref(), &search_url())
            .unwrap()
            .into_iter()
            .find(|i| i.name == "report3.txt")
            .unwrap();
        assert_eq!(deep.path, PathBuf::from("gdrive://f3"));
        let path_text = deep.path.to_string_lossy();
        assert!(
            !path_text.contains("sub") && !path_text.contains("deep"),
            "path does not contain the names of the ancestors: {path_text}"
        );
    }

    /// The results of an empty-folder search (#941) **flow from the parent frame**, so the
    /// location is the location of the parent. Including its own name in the location would line
    /// up the same word twice in the column and the name.
    #[test]
    fn empty_folder_hits_carry_the_location_of_their_parent() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // The parent has a file, so it is non-empty. The empty folders directly under it become the
        // outermost.
        fs::create_dir(base.join("parent")).unwrap();
        fs::write(base.join("parent").join("keep.txt"), b"x").unwrap();
        fs::create_dir(base.join("parent").join("hollow")).unwrap();

        assert_eq!(
            found_locations(&make_filtered_fs(base, "empty:folders")),
            vec![("hollow".to_string(), Some("parent".to_string()))]
        );
    }

    /// The separator is decided by **the kind of the base** (#1303). Local is the Windows `\`, the
    /// 5 cloud families are the URL `/`. Missing even one cloud would make only that service's
    /// column use another style.
    #[test]
    fn location_separator_follows_the_base_kind() {
        assert_eq!(location_separator(&abs_local_base()), '\\');
        let cloud_bases = [
            VirtualPath::GoogleDrive {
                segments: vec![("root".into(), "Google Drive".into())],
            },
            VirtualPath::Box {
                segments: vec![("0".into(), "Box".into())],
            },
            VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home".to_string(),
            },
            VirtualPath::OneDrive {
                url: "https://onedrive.live.com/Documents".to_string(),
            },
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents".to_string(),
            },
        ];
        for base in &cloud_bases {
            assert_eq!(
                location_separator(base),
                '/',
                "a cloud base uses the URL separator: {}",
                base.to_string_lossy()
            );
        }
    }

    /// The walk builds the location on a URL-kind cloud (Dropbox) too. **It is not a string
    /// relativization of the base URL** — the separator is `/` because it is decided by the kind of
    /// the base, not as the result of cutting `path`.
    #[test]
    fn url_cloud_results_carry_their_location_with_url_separator() {
        let home = "https://www.dropbox.com/home";
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from(home),
            vec![cloud_item("Work", &format!("{home}/Work"), true)],
        );
        mock.set_directory_listing(
            PathBuf::from(format!("{home}/Work")),
            vec![cloud_item("2024", &format!("{home}/Work/2024"), true)],
        );
        mock.set_directory_listing(
            PathBuf::from(format!("{home}/Work/2024")),
            vec![cloud_item(
                "report.txt",
                &format!("{home}/Work/2024/report.txt"),
                false,
            )],
        );

        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let base = VirtualPath::Dropbox {
            url: home.to_string(),
        };
        let search_fs = backend.create(&base, &SearchQuery::new("report")).unwrap();

        assert_eq!(
            found_locations(search_fs.as_ref()),
            vec![("report.txt".to_string(), Some("Work/2024".to_string()))]
        );
    }

    // ─── Connection file system (SFTP / FTP / WebDAV / S3) base (#1388) ─────────────────────

    fn sftp_base(path: &str) -> VirtualPath {
        VirtualPath::Sftp {
            host: "example.com".to_string(),
            port: 22,
            user: "alice".to_string(),
            path: path.to_string(),
        }
    }

    /// A connection file system with `report.txt`, `sub/Report2.txt` and `sub/deeper/report3.txt`
    /// under `/home/alice`.
    fn sftp_tree_mock() -> Arc<MockFileSystem> {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from("/home/alice"),
            vec![
                cloud_item("report.txt", "/home/alice/report.txt", false),
                cloud_item("other.txt", "/home/alice/other.txt", false),
                cloud_item("sub", "/home/alice/sub", true),
            ],
        );
        mock.set_directory_listing(
            PathBuf::from("/home/alice/sub"),
            vec![
                cloud_item("Report2.txt", "/home/alice/sub/Report2.txt", false),
                cloud_item("deeper", "/home/alice/sub/deeper", true),
            ],
        );
        mock.set_directory_listing(
            PathBuf::from("/home/alice/sub/deeper"),
            vec![cloud_item(
                "report3.txt",
                "/home/alice/sub/deeper/report3.txt",
                false,
            )],
        );
        mock
    }

    /// Accepts only the connection bases (SFTP, FTP, WebDAV, S3, Seafile, MEGA), regardless of the
    /// conditions. Cloud and local are the domain of other backends.
    #[test]
    fn connection_backend_supports_only_connection_bases() {
        let backend = ConnectionSearchBackend::new(stub_resolver(None), no_tags());
        let q = SearchQuery::new("x");
        let connection_bases = [
            sftp_base("/home/alice"),
            VirtualPath::Ftp {
                host: "example.com".to_string(),
                port: 21,
                user: "alice".to_string(),
                path: "/pub".to_string(),
                secure: false,
            },
            VirtualPath::WebDav {
                host: "cloud.example.com".to_string(),
                port: 443,
                user: "alice".to_string(),
                path: "/dav".to_string(),
                secure: true,
            },
            VirtualPath::S3 {
                host: "s3.amazonaws.com".to_string(),
                port: 443,
                user: "AKIAEXAMPLE".to_string(),
                path: "/bucket".to_string(),
                secure: true,
            },
            VirtualPath::Seafile {
                host: "seafile.example.com".to_string(),
                port: 443,
                user: "alice@example.com".to_string(),
                path: "/0f3c2b1a-0000-4000-8000-000000000000/docs".to_string(),
                secure: true,
            },
            VirtualPath::Mega {
                user: "alice@example.com".to_string(),
                path: "/AbCd1234/EfGh5678".to_string(),
            },
        ];
        for base in &connection_bases {
            assert!(
                backend.supports(base, &q),
                "a connection base should be accepted: {}",
                base.to_string_lossy()
            );
            assert!(
                backend.supports(base, &SearchQuery::parse_omnibar_text("content:needle")),
                "it should be accepted even with content: {}",
                base.to_string_lossy()
            );
        }
        assert!(!backend.supports(&abs_local_base(), &q));
        assert!(!backend.supports(
            &VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home".to_string(),
            },
            &q
        ));
        assert!(!backend.supports(&gdrive_root(), &q));
        // If a non-connection base is passed to create, it refuses instead of silently walking.
        assert!(matches!(
            backend.create(&abs_local_base(), &q),
            Err(AppError::InvalidPath(_))
        ));
    }

    /// It is registered in the production registry (`build_search_backends`), and a search from an
    /// SFTP origin reaches the connection backend by first match and is walked.
    #[test]
    fn registry_selects_connection_backend_for_sftp_base() {
        let mock = sftp_tree_mock();
        let backends = build_search_backends(
            Arc::new(LocalFileSystem::new()),
            stub_resolver(Some(mock.clone())),
            no_tags(),
            SearchIndexToggle::default(),
        );
        let base = sftp_base("/home/alice");
        let q = SearchQuery::new("report");
        let backend = backends
            .iter()
            .find(|b| b.supports(&base, &q))
            .expect("a backend that supports a connection base should be registered");
        let search_fs = backend.create(&base, &q).unwrap();
        let mut names: Vec<String> = collect_directory(search_fs.as_ref(), &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["Report2.txt", "report.txt", "report3.txt"]);
    }

    /// The origin of the walk is the path on the server (`to_fs_path()`). Passing the canonical URL
    /// (`sftp://…`) would look up a path that does not exist on a real file system, and the results
    /// would silently become 0 items.
    #[test]
    fn connection_backend_walk_root_is_the_server_path() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(PathBuf::from("/home/alice"), vec![]);
        let backend = ConnectionSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let search_fs = backend
            .create(&sftp_base("/home/alice"), &SearchQuery::new("x"))
            .unwrap();
        collect_directory(search_fs.as_ref(), &search_url()).unwrap();

        assert_eq!(
            mock.get_calls(),
            vec![CallLog::ListDirectory(PathBuf::from("/home/alice"))],
            "the origin should be enumerated with the path on the server: {:?}",
            mock.get_calls()
        );
    }

    #[test]
    fn connection_backend_walks_nested_folders() {
        let mock = sftp_tree_mock();
        let backend = ConnectionSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let search_fs = backend
            .create(&sftp_base("/home/alice"), &SearchQuery::new("report"))
            .unwrap();
        let mut names: Vec<String> = collect_directory(search_fs.as_ref(), &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["Report2.txt", "report.txt", "report3.txt"]);
        assert!(
            !names.iter().any(|n| n == ".."),
            "no item for the parent is produced: {names:?}"
        );
        assert!(
            mock.get_calls().iter().any(|c| matches!(
                c,
                CallLog::ListDirectory(p) if p == Path::new("/home/alice/sub/deeper")
            )),
            "the enumeration of a child folder should pass item.path as it is: {:?}",
            mock.get_calls()
        );
    }

    /// The separator of the "Location" column is `/` for a connection file system too (not the
    /// local backslash).
    #[test]
    fn connection_results_location_uses_slash() {
        let mock = sftp_tree_mock();
        let backend = ConnectionSearchBackend::new(stub_resolver(Some(mock)), no_tags());
        let search_fs = backend
            .create(&sftp_base("/home/alice"), &SearchQuery::new("report3"))
            .unwrap();
        assert_eq!(
            found_locations(search_fs.as_ref()),
            vec![("report3.txt".to_string(), Some("sub/deeper".to_string()))]
        );
        assert_eq!(location_separator(&sftp_base("/home/alice")), '/');
    }

    /// `in:` (multiple origins) is refused. Ignoring it silently would turn a search that was meant
    /// to be limited into a search of everything.
    #[test]
    fn connection_backend_refuses_in() {
        let backend =
            ConnectionSearchBackend::new(stub_resolver(Some(sftp_tree_mock())), no_tags());
        let result = backend.create(
            &sftp_base("/home/alice"),
            &SearchQuery::parse_omnibar_text("report in:sub"),
        );
        match result {
            Err(AppError::SearchUnsupported(_)) => {}
            Err(e) => panic!("it should be SearchUnsupported: {e:?}"),
            Ok(_) => panic!("in: should be refused"),
        }
    }

    /// `content:` is accepted by a walk on a connection file system (unlike the clouds there is no
    /// alternative full-text search).
    #[test]
    fn connection_backend_accepts_content_search() {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from("/home/alice"),
            vec![
                cloud_item("a.txt", "/home/alice/a.txt", false),
                cloud_item("b.txt", "/home/alice/b.txt", false),
            ],
        );
        mock.set_read_data(
            PathBuf::from("/home/alice/a.txt"),
            b"has the needle".to_vec(),
        );
        mock.set_read_data(PathBuf::from("/home/alice/b.txt"), b"nothing".to_vec());
        let backend = ConnectionSearchBackend::new(stub_resolver(Some(mock)), no_tags());
        let search_fs = backend
            .create(
                &sftp_base("/home/alice"),
                &SearchQuery::parse_omnibar_text("content:needle"),
            )
            .expect("content: is accepted on a connection file system");
        let names: Vec<String> = collect_directory(search_fs.as_ref(), &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        assert_eq!(names, vec!["a.txt"]);
    }

    /// A base file system that fails the enumeration of only one folder with a given error. The
    /// rest is delegated to `MockFileSystem`.
    struct FailingListFs {
        inner: Arc<MockFileSystem>,
        fail_at: PathBuf,
        error: fn() -> AppError,
    }

    impl FileSystem for FailingListFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn ListingSink,
            cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            if path == self.fail_at {
                return Err((self.error)());
            }
            self.inner.list_directory(path, sink, cancel)
        }
        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.inner.list_drives()
        }
        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            self.inner.get_item(path)
        }
    }

    /// A tree with `sub` directly under `/base` (its enumeration fails) and `sub2/report2.txt`
    /// after it. `base` is used in the same form whether it is a server path equivalent to
    /// `/home/alice` or a local path.
    fn tree_failing_at_sub(base: &str, error: fn() -> AppError) -> (Arc<FailingListFs>, PathBuf) {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from(base),
            vec![
                cloud_item("report.txt", &format!("{base}/report.txt"), false),
                cloud_item("sub", &format!("{base}/sub"), true),
                cloud_item("sub2", &format!("{base}/sub2"), true),
            ],
        );
        mock.set_directory_listing(
            PathBuf::from(format!("{base}/sub2")),
            vec![cloud_item(
                "report2.txt",
                &format!("{base}/sub2/report2.txt"),
                false,
            )],
        );
        let sub2 = PathBuf::from(format!("{base}/sub2"));
        (
            Arc::new(FailingListFs {
                inner: mock,
                fail_at: PathBuf::from(format!("{base}/sub")),
                error,
            }),
            sub2,
        )
    }

    fn connection_reset() -> AppError {
        AppError::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "reset",
        ))
    }

    /// If the connection is lost at a connection file system origin, the walk is cut off and made
    /// an error at a folder below it too (#1388). Skipping and continuing would wait for a
    /// reconnect for each remaining folder, and in the end the missing results would appear as if
    /// completed.
    #[test]
    fn connection_walk_stops_when_the_connection_is_lost() {
        let (fs, sub2) = tree_failing_at_sub("/home/alice", connection_reset);
        let search_fs = SearchFileSystem::new(
            fs.clone(),
            sftp_base("/home/alice"),
            SearchQuery::new("report"),
        );
        let result = collect_directory(&search_fs, &search_url());
        assert!(
            matches!(result, Err(AppError::Io(_))),
            "the loss of the connection should be returned as an error: {result:?}"
        );
        assert!(
            !fs.inner
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::ListDirectory(p) if *p == sub2)),
            "it must not go to enumerate a folder after the connection was lost"
        );
    }

    /// A failure specific to a folder (insufficient permission) is skipped and the walk continues
    /// as before on a connection file system too.
    #[test]
    fn connection_walk_skips_a_folder_it_may_not_read() {
        let (fs, _) = tree_failing_at_sub("/home/alice", || {
            AppError::PermissionDenied("denied".to_string())
        });
        let search_fs =
            SearchFileSystem::new(fs, sftp_base("/home/alice"), SearchQuery::new("report"));
        let mut names: Vec<String> = collect_directory(&search_fs, &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["report.txt", "report2.txt"]);
    }

    /// A base file system that fails, by a disconnection, only the read of a given file in the
    /// content check (`content:`). If `at_open` is true it fails at the time of opening; if false
    /// the reader returns the disconnection at the first `read`.
    struct FailingReadFs {
        inner: Arc<MockFileSystem>,
        fail_at: PathBuf,
        at_open: bool,
    }

    /// A reader that returns a connection loss at the first `read` (the shape of being cut midway
    /// through the stream).
    struct ResetReader;

    impl std::io::Read for ResetReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "reset",
            ))
        }
    }

    impl FileSystem for FailingReadFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn ListingSink,
            cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.inner.list_directory(path, sink, cancel)
        }
        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.inner.list_drives()
        }
        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            self.inner.get_item(path)
        }
        fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.inner.open_read(path)
        }
        fn open_read_bounded(
            &self,
            path: &Path,
            limit: u64,
            cancel: Option<&AtomicBool>,
        ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            if path == self.fail_at {
                if self.at_open {
                    return Err(connection_reset());
                }
                return Ok(Box::new(ResetReader));
            }
            self.inner.open_read_bounded(path, limit, cancel)
        }
    }

    /// A tree with only the files `a.txt` (disconnects when read) and `b.txt` (contains `needle`)
    /// directly under `base`. There is no subfolder, so the enumeration side has no chance to
    /// notice the loss of the connection.
    fn files_failing_read_at_a(base: &str, at_open: bool) -> Arc<FailingReadFs> {
        let mock = Arc::new(MockFileSystem::new(vec![]));
        mock.set_directory_listing(
            PathBuf::from(base),
            vec![
                cloud_item("a.txt", &format!("{base}/a.txt"), false),
                cloud_item("b.txt", &format!("{base}/b.txt"), false),
            ],
        );
        mock.set_read_data(PathBuf::from(format!("{base}/b.txt")), b"needle".to_vec());
        Arc::new(FailingReadFs {
            inner: mock,
            fail_at: PathBuf::from(format!("{base}/a.txt")),
            at_open,
        })
    }

    /// A loss of the connection at the time of opening in the content check is also made an error
    /// at a connection file system origin (a finding on PR#2431). Collapsing it into a mismatch
    /// would end with `Ok` and the results still missing, because no enumeration follows.
    #[test]
    fn connection_content_search_stops_when_open_loses_the_connection() {
        let fs = files_failing_read_at_a("/home/alice", true);
        let search_fs = SearchFileSystem::new(
            fs,
            sftp_base("/home/alice"),
            SearchQuery::parse_omnibar_text("content:needle"),
        );
        let result = collect_directory(&search_fs, &search_url());
        assert!(
            matches!(result, Err(AppError::Io(_))),
            "a loss of the connection at the time of opening should be returned as an error: {result:?}"
        );
    }

    /// A disconnection midway through the read (first seen in the stream) is made an error in the
    /// same way.
    #[test]
    fn connection_content_search_stops_when_the_read_loses_the_connection() {
        let fs = files_failing_read_at_a("/home/alice", false);
        let search_fs = SearchFileSystem::new(
            fs,
            sftp_base("/home/alice"),
            SearchQuery::parse_omnibar_text("content:needle"),
        );
        let result = collect_directory(&search_fs, &search_url());
        assert!(
            matches!(result, Err(AppError::Io(_))),
            "a disconnection midway through the read should be returned as an error: {result:?}"
        );
    }

    /// At a local origin, a read failure in the content check is a mismatch as before, and the walk
    /// continues.
    #[test]
    fn local_content_search_still_treats_a_failed_read_as_a_mismatch() {
        let fs = files_failing_read_at_a("C:/base", false);
        let search_fs = SearchFileSystem::new(
            fs,
            VirtualPath::Physical(PathBuf::from("C:/base")),
            SearchQuery::parse_omnibar_text("content:needle"),
        );
        let names: Vec<String> = collect_directory(&search_fs, &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        assert_eq!(names, vec!["b.txt"]);
    }

    /// A local origin skips a folder as before even on a disconnection-type error (a temporary
    /// glitch of a NAS does not stop the whole search). The cut-off is limited to connection file
    /// system origins.
    #[test]
    fn local_walk_still_skips_a_disconnected_folder() {
        let (fs, _) = tree_failing_at_sub("C:/base", connection_reset);
        let search_fs = SearchFileSystem::new(
            fs,
            VirtualPath::Physical(PathBuf::from("C:/base")),
            SearchQuery::new("report"),
        );
        let mut names: Vec<String> = collect_directory(&search_fs, &search_url())
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        names.sort();
        assert_eq!(names, vec!["report.txt", "report2.txt"]);
    }

    // ─── Server-side search (#1301) ───────────────────────────────────────

    /// A stub of a base file system that has a server-side search. The answer of `supports_search`
    /// and the arguments `search` received and the items it returns can be swapped.
    struct SearchableMock {
        /// The value `supports_search` returns.
        capable: bool,
        /// The items `search` flows to the sink (1 batch).
        results: Vec<FileItem>,
        /// A record of the (base, query) `search` received. Stays empty if never called.
        searched: std::sync::Mutex<Vec<(PathBuf, SearchQuery)>>,
        /// The listing response used to detect that it fell to the walk route.
        listing: Vec<FileItem>,
    }

    impl SearchableMock {
        fn new(capable: bool, results: Vec<FileItem>) -> Arc<Self> {
            Arc::new(Self {
                capable,
                results,
                searched: std::sync::Mutex::new(Vec::new()),
                listing: Vec::new(),
            })
        }

        /// A stub loaded with the items enumerated on the walk route (server-side search is
        /// unsupported).
        fn walkable(listing: Vec<FileItem>) -> Arc<Self> {
            Arc::new(Self {
                capable: false,
                results: Vec::new(),
                searched: std::sync::Mutex::new(Vec::new()),
                listing,
            })
        }
    }

    impl FileSystem for SearchableMock {
        fn list_directory(
            &self,
            _path: &Path,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            if !self.listing.is_empty() {
                sink.push_batch(self.listing.clone());
            }
            Ok(())
        }
        fn exists(&self, _path: &Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _path: &Path) -> Result<FileItem, AppError> {
            Err(AppError::PathNotFound(String::new()))
        }
        fn as_searchable(&self) -> Option<&dyn SearchableFileSystem> {
            Some(self)
        }
    }

    impl SearchableFileSystem for SearchableMock {
        fn supports_search(&self, _base: &Path, _query: &SearchQuery) -> bool {
            self.capable
        }

        fn search(
            &self,
            base: &Path,
            query: &SearchQuery,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.searched
                .lock()
                .unwrap()
                .push((base.to_path_buf(), query.clone()));
            if !self.results.is_empty() {
                sink.push_batch(self.results.clone());
            }
            Ok(())
        }
    }

    fn dropbox_base() -> VirtualPath {
        VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home/Work".to_string(),
        }
    }

    /// If the base file system declares a server-side search, the search API is used instead of a
    /// walk.
    ///
    /// The observation point is **that `list_directory` is never called**. Looking at the results
    /// alone, the walk route could produce the same items and a mix-up of routes could not be
    /// detected.
    #[test]
    fn cloud_backend_uses_server_search_when_the_base_fs_declares_it() {
        let mock = SearchableMock::new(
            true,
            vec![cloud_item(
                "report.txt",
                "https://www.dropbox.com/home/Work/Sub/report.txt",
                false,
            )],
        );
        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let search_fs = backend
            .create(&dropbox_base(), &SearchQuery::new("report"))
            .unwrap();

        let items = collect_directory(search_fs.as_ref(), &search_url()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "report.txt");

        let searched = mock.searched.lock().unwrap();
        assert_eq!(
            searched.len(),
            1,
            "the search API should be called exactly once"
        );
        // The origin is the FS boundary notation (`to_fs_path()`). Passing the canonical URL would
        // be a different thing on a real file system.
        assert_eq!(
            searched[0].0,
            PathBuf::from("https://www.dropbox.com/home/Work")
        );
        assert_eq!(searched[0].1, SearchQuery::new("report"));
    }

    /// If the declaration is false it falls back to a walk as before (the route is decided by the
    /// presence of the capability alone).
    #[test]
    fn cloud_backend_falls_back_to_walk_when_server_search_is_unavailable() {
        let mock = SearchableMock::walkable(vec![cloud_item(
            "report.txt",
            "https://www.dropbox.com/home/Work/report.txt",
            false,
        )]);
        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let search_fs = backend
            .create(&dropbox_base(), &SearchQuery::new("report"))
            .unwrap();

        let items = collect_directory(search_fs.as_ref(), &search_url()).unwrap();
        assert_eq!(items.len(), 1);
        assert!(
            mock.searched.lock().unwrap().is_empty(),
            "the search API of a file system that declared it unsupported must not be called"
        );
    }

    /// If `content:` is specified on a base where the server-side search cannot be used, the
    /// condition is not dropped silently and the result is [`AppError::SearchUnsupported`]. A
    /// content check by a walk would mean downloading every file, so it cannot be accepted.
    #[test]
    fn cloud_backend_rejects_content_search_without_server_search() {
        let mock = SearchableMock::walkable(vec![]);
        let backend = CloudSearchBackend::new(stub_resolver(Some(mock)), no_tags());
        let result = backend.create(
            &dropbox_base(),
            &SearchQuery::parse_omnibar_text("content:needle"),
        );
        assert!(
            matches!(result, Err(AppError::SearchUnsupported(_))),
            "got {:?}",
            result.err()
        );
    }

    /// If the server-side search can be used, `content:` passes through as it is (the cloud part of
    /// #800).
    #[test]
    fn cloud_backend_accepts_content_search_with_server_search() {
        let mock = SearchableMock::new(true, vec![]);
        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let query = SearchQuery::parse_omnibar_text("content:needle");
        let search_fs = backend.create(&dropbox_base(), &query).unwrap();
        collect_directory(search_fs.as_ref(), &search_url()).unwrap();

        // The content condition is not dropped and is passed to the file system as it is (the
        // server's full-text index becomes the answer).
        assert_eq!(mock.searched.lock().unwrap()[0].1, query);
    }

    /// **Do not trust the server's answer as it is.** The semantics of the search API do not match
    /// `SearchQuery` (the extension groups of `type:` cannot be expressed, the word segmentation
    /// differs), so the name, type and modified time are re-judged by `SearchMatcher` before being
    /// output.
    ///
    /// Without the re-check all 3 items would line up, so this observation point fails.
    #[test]
    fn server_search_results_are_rechecked_against_metadata_conditions() {
        let mock = SearchableMock::new(
            true,
            vec![
                // As per the conditions.
                cloud_item("holiday_report.png", "box://f1", false),
                // The server picked up the name condition loosely (does not match the term).
                cloud_item("holiday.png", "box://f2", false),
                // The server could not narrow by type (does not match `type:image`).
                cloud_item("report.txt", "box://f3", false),
            ],
        );
        let backend = CloudSearchBackend::new(stub_resolver(Some(mock)), no_tags());
        let base = VirtualPath::Box {
            segments: vec![("0".into(), "Box".into())],
        };
        let search_fs = backend
            .create(&base, &SearchQuery::parse_omnibar_text("report type:image"))
            .unwrap();

        let items = collect_directory(search_fs.as_ref(), &search_url()).unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["holiday_report.png"]);
    }

    /// Even if the search API returns the parent (`..`), it is not put in the results. `ParentDir`
    /// is not a `Directory`, so it would slip through and match a file condition such as
    /// `type:file`, and an item that can be neither opened nor deleted would line up (#652 stepped
    /// on the same trap on the walk route).
    #[test]
    fn server_search_never_yields_parent_entries() {
        let mock = SearchableMock::new(
            true,
            vec![
                FileItem::new(
                    "..".to_string(),
                    PathBuf::from("https://www.dropbox.com/home"),
                    FileType::ParentDir,
                    0,
                    None,
                    0,
                ),
                cloud_item(
                    "report.txt",
                    "https://www.dropbox.com/home/Work/report.txt",
                    false,
                ),
            ],
        );
        let backend = CloudSearchBackend::new(stub_resolver(Some(mock)), no_tags());
        let search_fs = backend
            .create(
                &dropbox_base(),
                &SearchQuery::parse_omnibar_text("type:file"),
            )
            .unwrap();

        let items = collect_directory(search_fs.as_ref(), &search_url()).unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["report.txt"]);
    }

    // ─── Search from a Recycle Bin origin (#1586) ──────────────────────────────────────────

    use crate::domain::file_system::ShellActionFileSystem;
    use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;

    fn recycle_bin_base() -> VirtualPath {
        VirtualPath::from_shell(RECYCLE_BIN_PARSING_NAME.to_string())
    }

    /// An item that the Recycle Bin listing returns. **`path` is an obfuscated actual path**
    /// (`SIGDN_DESKTOPABSOLUTEPARSING`), and only the name is the original file name
    /// (`SIGDN_PARENTRELATIVEFORUI`) — as measured in #1564. This mismatch is why "walking
    /// `$Recycle.Bin` with the local file system does not find the wanted item".
    fn bin_item(name: &str, mangled: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\{mangled}")),
            FileType::File,
            4096,
            // The shell's enumeration carries the size and the modified time (#1571). **Do not put
            // a shape that does not exist in the fixture** — leaving 0 / `None` would let a test
            // using this mock pass even on the premise that "there is no value" (the lesson of
            // #1572).
            Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_704_067_200)),
            0,
        )
    }

    /// A stub of a base file system that enumerates the Recycle Bin flat and also takes the
    /// restore (a shell operation).
    ///
    /// `capable` is a flag for giving, from outside, the answer of the real
    /// `ShellFileSystem::supports_search`; the tests of the judgment itself are held by the
    /// implementation side (`shell_filesystem.rs`). What is to be seen here is **how the backend
    /// follows that answer**.
    struct RecycleBinMock {
        capable: bool,
        listing: Vec<FileItem>,
        searched: std::sync::Mutex<Vec<PathBuf>>,
        listed: std::sync::Mutex<Vec<PathBuf>>,
    }

    impl RecycleBinMock {
        fn new(capable: bool, listing: Vec<FileItem>) -> Arc<Self> {
            Arc::new(Self {
                capable,
                listing,
                searched: std::sync::Mutex::new(Vec::new()),
                listed: std::sync::Mutex::new(Vec::new()),
            })
        }
    }

    impl FileSystem for RecycleBinMock {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.listed.lock().unwrap().push(path.to_path_buf());
            if !self.listing.is_empty() {
                sink.push_batch(self.listing.clone());
            }
            Ok(())
        }
        fn exists(&self, _path: &Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _path: &Path) -> Result<FileItem, AppError> {
            Err(AppError::PathNotFound(String::new()))
        }
        fn as_searchable(&self) -> Option<&dyn SearchableFileSystem> {
            Some(self)
        }
        fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> {
            Some(self)
        }
    }

    impl SearchableFileSystem for RecycleBinMock {
        fn supports_search(&self, _base: &Path, _query: &SearchQuery) -> bool {
            self.capable
        }
        fn search(
            &self,
            base: &Path,
            _query: &SearchQuery,
            sink: &mut dyn ListingSink,
            cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.searched.lock().unwrap().push(base.to_path_buf());
            self.list_directory(base, sink, cancel)
        }
    }

    impl ShellActionFileSystem for RecycleBinMock {
        fn execute(&self, _path: &Path, _window: Option<isize>) -> Result<(), AppError> {
            Ok(())
        }
        fn edit(&self, _path: &Path, _window: Option<isize>) -> Result<(), AppError> {
            Ok(())
        }
        fn show_properties(&self, _path: &Path, _window: Option<isize>) -> Result<(), AppError> {
            Ok(())
        }
        fn restore_items(
            &self,
            _paths: &[PathBuf],
            _window: Option<isize>,
        ) -> (
            crate::domain::file_system::RestoreOutcome,
            Result<(), AppError>,
        ) {
            (
                crate::domain::file_system::RestoreOutcome::restored(),
                Ok(()),
            )
        }
        fn restore_all_items(
            &self,
            _window: Option<isize>,
        ) -> (
            crate::domain::file_system::RestoreOutcome,
            Result<(), AppError>,
        ) {
            (
                crate::domain::file_system::RestoreOutcome::restored(),
                Ok(()),
            )
        }
        fn empty_recycle_bin(
            &self,
            _window: Option<isize>,
        ) -> (
            crate::domain::file_system::DeleteOutcome,
            Result<(), AppError>,
        ) {
            (crate::domain::file_system::DeleteOutcome::none(), Ok(()))
        }
        fn delete_recycle_bin_items(
            &self,
            _paths: &[PathBuf],
            _window: Option<isize>,
        ) -> (
            crate::domain::file_system::DeleteOutcome,
            Result<(), AppError>,
        ) {
            (crate::domain::file_system::DeleteOutcome::none(), Ok(()))
        }
    }

    /// Accepts it if the base is the Recycle Bin. Other shell namespaces, local and cloud are not
    /// accepted (accepting them would turn a search of This PC or the network into an enumeration
    /// through the shell).
    #[test]
    fn recycle_bin_backend_supports_only_the_bin() {
        let backend = RecycleBinSearchBackend::new(stub_resolver(None), no_tags());
        let q = SearchQuery::new("x");
        assert!(backend.supports(&recycle_bin_base(), &q));
        // It is not excluded by conditions (the declaration of capability is held by the base file
        // system).
        assert!(backend.supports(
            &recycle_bin_base(),
            &SearchQuery::parse_omnibar_text("content:needle")
        ));
        // Another shell namespace (This PC).
        assert!(!backend.supports(
            &VirtualPath::from_shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string()),
            &q
        ));
        assert!(!backend.supports(&abs_local_base(), &q));
        assert!(!backend.supports(&dropbox_base(), &q));
    }

    /// A search whose origin is **below** the Recycle Bin (a deleted folder) is not accepted
    /// (PR#1603 review P2).
    ///
    /// If accepted, what is enumerated is the contents of that folder, which has no `undelete` verb
    /// = cannot be restored — **it would create, by the route of lowering the origin, the "can be
    /// pressed but bears no fruit" that the no-recursion design was supposed to prevent**. If not
    /// accepted, it falls to the toast "Cannot search from this location".
    ///
    /// This shape itself is currently not resolved by the shell and not even generated (measured in
    /// #1604), so **what is closed now is not a reachable hole but a future pass-through**. The
    /// context predicate (`is_recycle_bin()`) was also aligned to root matching in #1604, so this
    /// also pins that the two predicates do not disagree.
    #[test]
    fn recycle_bin_backend_rejects_a_base_below_the_bin_root() {
        let backend = RecycleBinSearchBackend::new(stub_resolver(None), no_tags());
        let q = SearchQuery::new("x");
        let below = VirtualPath::from_shell(format!(r"{RECYCLE_BIN_PARSING_NAME}\DeletedFolder"));
        assert!(
            !below.is_recycle_bin(),
            "below the bin is not the Recycle Bin as a context either (aligned in #1604)"
        );
        assert!(!backend.supports(&below, &q));
        // Nobody in the whole registry accepts it either.
        let backends = build_search_backends(
            Arc::new(LocalFileSystem::new()),
            stub_resolver(None),
            no_tags(),
            SearchIndexToggle::default(),
        );
        assert!(backends.iter().all(|b| !b.supports(&below, &q)));
    }

    /// Only the Recycle Bin **as a shell namespace** is accepted, and it does not ride on the
    /// see-through of `VirtualPath::is_recycle_bin` (the route judgment of #1586).
    ///
    /// A nested `search://search://shell://…` can only be made by typing it by hand
    /// (`search_target` inherits the origin, so it does not nest), but if accepted here
    /// `to_fs_path()` would return `search://…` and the resolution of the base would fail with
    /// [`AppError::InvalidPath`] (a modal). If not accepted, it passes through every backend and
    /// becomes the toast "Cannot search from this location".
    #[test]
    fn recycle_bin_backend_does_not_claim_a_nested_search_over_the_bin() {
        let backend = RecycleBinSearchBackend::new(stub_resolver(None), no_tags());
        let nested = VirtualPath::Search {
            base: Box::new(recycle_bin_base()),
            query: Box::new(SearchQuery::new("inner")),
        };
        assert!(
            nested.is_recycle_bin(),
            "it is the Recycle Bin as a context (if this premise breaks, this test is meaningless)"
        );
        assert!(
            !backend.supports(&nested, &SearchQuery::new("outer")),
            "accepting with the predicate that sees through to the origin would pass a value that is not a parsing name to the shell"
        );
        // Nobody in the whole registry accepts it either = it falls to the `SearchUnsupported`
        // toast.
        let backends = build_search_backends(
            Arc::new(LocalFileSystem::new()),
            stub_resolver(None),
            no_tags(),
            SearchIndexToggle::default(),
        );
        assert!(
            backends
                .iter()
                .all(|b| !b.supports(&nested, &SearchQuery::new("outer")))
        );
    }

    /// The registry receives the Recycle Bin base with this backend. **This is the reality of
    /// #1586** — before the registration no backend accepted `Shell`, and the search itself ended
    /// with "Cannot search from this location" (= no result list appears, so fixing the route
    /// judgment would not have reached it).
    #[test]
    fn registry_routes_the_recycle_bin_to_the_recycle_bin_backend() {
        let backends = build_search_backends(
            Arc::new(LocalFileSystem::new()),
            stub_resolver(None),
            no_tags(),
            SearchIndexToggle::default(),
        );
        let base = recycle_bin_base();
        let q = SearchQuery::new("x");
        let hit = backends
            .iter()
            .position(|b| b.supports(&base, &q))
            .expect("a backend that accepts the Recycle Bin base should be registered");
        // Neither of the existing 2 (cloud, recursive walk) accepts the Recycle Bin. That the one
        // chosen by first match is the dedicated backend is pinned by all the following ones being
        // unsupported.
        assert!(
            backends[hit + 1..].iter().all(|b| !b.supports(&base, &q)),
            "exactly one backend should accept the Recycle Bin"
        );
        // The other way: an absolute local base is not preempted by the Recycle Bin backend (it is
        // stacked at the head, so a wrong order would turn every ordinary search into one through
        // the shell).
        assert!(!backends[hit].supports(&abs_local_base(), &q));
    }

    /// If the condition can be answered by a flat enumeration, it is routed to the search
    /// capability of the base file system.
    ///
    /// The observation point is **that the path passed as the origin is the shell parsing name**.
    /// If this became `search://…` or a canonical URL, `SHCreateItemFromParsingName` could not
    /// resolve it, and the types would pass while the result became 0 items.
    #[test]
    fn recycle_bin_backend_searches_the_bin_flat_through_the_shell() {
        let mock = RecycleBinMock::new(
            true,
            vec![
                bin_item("report.txt", "$R0AK2OO.txt"),
                bin_item("memo.txt", "$R0EJWML.txt"),
            ],
        );
        let backend = RecycleBinSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let search_fs = backend
            .create(&recycle_bin_base(), &SearchQuery::new("report"))
            .unwrap();

        let items = collect_directory(search_fs.as_ref(), &search_url()).unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["report.txt"]);

        let searched = mock.searched.lock().unwrap();
        assert_eq!(
            searched.len(),
            1,
            "the Recycle Bin should be enumerated exactly once"
        );
        assert_eq!(searched[0], PathBuf::from(RECYCLE_BIN_PARSING_NAME));

        // The `path` of the result stays the obfuscated actual path — the restore (the `undelete`
        // verb) takes this form.
        assert_eq!(
            items[0].path,
            PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R0AK2OO.txt")
        );
    }

    /// A condition that cannot be accepted (`content:` / `empty:folders`) returns the reason
    /// **without falling back to a recursive walk**.
    ///
    /// The cloud ([`CloudSearchBackend`]) falls back because it has the alternative means of a
    /// walk, but the Recycle Bin has none. Silently accepting would make `SearchMatcher` drop every
    /// item that cannot be confirmed to satisfy the condition, and it would be **0 items without
    /// any error**.
    ///
    /// Use a condition that **actually stays unsupported**. `after:` moved to the accepted side in
    /// #1571, so leaving it here would pin a combination, `capable=false`, that the implementation
    /// cannot produce.
    #[test]
    fn recycle_bin_backend_reports_conditions_it_cannot_answer() {
        let mock = RecycleBinMock::new(false, vec![bin_item("report.txt", "$R0AK2OO.txt")]);
        let backend = RecycleBinSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let result = backend.create(
            &recycle_bin_base(),
            &SearchQuery::parse_omnibar_text("report content:needle"),
        );
        assert!(
            matches!(result, Err(AppError::SearchUnsupported(_))),
            "got {:?}",
            result.err()
        );
        assert!(
            mock.searched.lock().unwrap().is_empty() && mock.listed.lock().unwrap().is_empty(),
            "a base declared unsupported must not be re-scanned by a walk"
        );
    }

    /// The file system of a search result **exposes the shell-action capability** (the execution
    /// side of the route of #1586).
    ///
    /// The restore (`FileOperationController::handle_restore_items`) asks **the file system at the
    /// current location** for `as_shell_actionable()`. If this is `None`, even when "Undo"
    /// (Restore) appears in the menu nothing happens the moment it is pressed — the return of the
    /// "can be pressed but bears no fruit" that #1326 stamped out.
    #[test]
    fn recycle_bin_search_results_expose_shell_actions_for_restore() {
        let mock = RecycleBinMock::new(true, vec![bin_item("report.txt", "$R0AK2OO.txt")]);
        let backend = RecycleBinSearchBackend::new(stub_resolver(Some(mock)), no_tags());
        let search_fs = backend
            .create(&recycle_bin_base(), &SearchQuery::new("report"))
            .unwrap();
        assert!(
            search_fs.as_shell_actionable().is_some(),
            "the shell-action capability should be delegated to the base so that a restore also works from the search results"
        );
    }

    // ─── External index (Everything, #651) ─────────────────────────────────────────

    /// A [`SearchIndex`] for tests. `covers` / `hits` / `fail` can be fixed.
    struct FakeIndex {
        covers: bool,
        hits: Vec<FileItem>,
        fail: bool,
        searched: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl SearchIndex for FakeIndex {
        fn supports_query(&self, _query: &SearchQuery) -> bool {
            true
        }

        fn covers(&self, _base: &Path, _cancel: Option<&AtomicBool>) -> bool {
            self.covers
        }

        fn search(
            &self,
            _base: &Path,
            _query: &SearchQuery,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            if self.fail {
                return Err(AppError::SearchUnsupported(ErrorDetail::key(
                    "search-everything-no-reply",
                )));
            }
            self.searched
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if !self.hits.is_empty() {
                sink.push_batch(self.hits.clone());
            }
            Ok(())
        }
    }

    /// Whether the base is absolute, its non-local kind, and conditions the index cannot express
    /// affect whether it is supported (the settings switch does not). The unsupportedness of
    /// `content:` is a judgment the index syntax ([`EverythingIndex::supports_query`]) actually
    /// holds, so the real implementation is used rather than a `FakeIndex` that always returns
    /// true. **No IPC is made** — `supports` calls only `supports_query` and does not touch
    /// `covers`/`search`.
    #[test]
    fn everything_backend_supports_only_absolute_local_bases_with_representable_conditions() {
        let backend = EverythingSearchBackend::new(
            Arc::new(EverythingIndex),
            Arc::new(LocalFileSystem::new()),
            no_tags(),
            SearchIndexToggle::default(),
        );
        let q = SearchQuery::new("report");

        assert!(backend.supports(&abs_local_base(), &q));

        // A relative path (CWD dependent) is unsupported.
        assert!(!backend.supports(&VirtualPath::Physical(PathBuf::from("rel")), &q));
        // A pseudo root (`is_absolute()` is false) is unsupported.
        assert!(!backend.supports(
            &VirtualPath::Physical(PathBuf::from("onedrive-root://")),
            &q
        ));
        // A cloud base is unsupported.
        assert!(!backend.supports(&gdrive_root(), &q));
        // A shell namespace is unsupported.
        assert!(!backend.supports(
            &VirtualPath::from_shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string()),
            &q
        ));
        // A condition the index cannot express (`content:`) is unsupported.
        assert!(!backend.supports(
            &abs_local_base(),
            &SearchQuery::parse_omnibar_text("content:x")
        ));
        // The settings switch is not looked at in `supports` (it is accepted and falls to a walk at
        // enumeration time,
        // `a_disabled_toggle_makes_an_existing_search_fs_walk_on_the_next_listing`). If looked at
        // here, a tab opened while it is off would be fixed to the walk backend and would not use
        // the index even after it is turned back on.
        let disabled_backend = EverythingSearchBackend::new(
            Arc::new(FakeIndex {
                covers: true,
                hits: Vec::new(),
                fail: false,
                searched: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }),
            Arc::new(LocalFileSystem::new()),
            no_tags(),
            SearchIndexToggle::new(false),
        );
        assert!(disabled_backend.supports(&abs_local_base(), &q));
    }

    /// If the index cannot answer for the origin, it falls on the spot to the recursive walk
    /// `SearchFileSystem` has of its own.
    #[test]
    fn an_index_that_does_not_cover_the_base_falls_back_to_walk() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("report.txt"), b"x").unwrap();
        fs::create_dir(temp.path().join("sub")).unwrap();
        fs::write(temp.path().join("sub").join("report2.txt"), b"x").unwrap();

        let searched = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let index = Arc::new(FakeIndex {
            covers: false,
            hits: Vec::new(),
            fail: false,
            searched: searched.clone(),
        });
        let search_fs = SearchFileSystem::with_index(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(temp.path().to_path_buf()),
            SearchQuery::new("report"),
            index,
            SearchIndexToggle::default(),
        );
        assert_eq!(found_names(&search_fs), vec!["report.txt", "report2.txt"]);
        assert_eq!(
            searched.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "search of the index must not be called when the index cannot answer for the origin"
        );
    }

    /// The settings switch is looked at **at every enumeration**. A search tab that stays open
    /// re-enumerates the same `SearchFileSystem`, so if it were looked at only at creation, the tab
    /// would keep using the index even after the setting is turned off (a review finding on
    /// PR#2096).
    #[test]
    fn a_disabled_toggle_makes_an_existing_search_fs_walk_on_the_next_listing() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("report-on-disk.txt"), b"x").unwrap();
        let base = temp.path().to_path_buf();
        // The index returns a row that is not on disk = which way of collecting was used can be
        // told by the name.
        let searched = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let index = Arc::new(FakeIndex {
            covers: true,
            hits: vec![cloud_item(
                "report-from-index.txt",
                base.join("report-from-index.txt")
                    .to_string_lossy()
                    .as_ref(),
                false,
            )],
            fail: false,
            searched: searched.clone(),
        });
        let toggle = SearchIndexToggle::new(true);
        let search_fs = SearchFileSystem::with_index(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base),
            SearchQuery::new("report"),
            index,
            toggle.clone(),
        );
        assert_eq!(found_names(&search_fs), vec!["report-from-index.txt"]);
        assert_eq!(searched.load(std::sync::atomic::Ordering::Relaxed), 1);

        toggle.set(false);
        assert_eq!(
            found_names(&search_fs),
            vec!["report-on-disk.txt"],
            "the re-enumeration after turning it off must be a walk"
        );
        assert_eq!(
            searched.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "after turning it off the index is not asked"
        );

        toggle.set(true);
        assert_eq!(found_names(&search_fs), vec!["report-from-index.txt"]);
    }

    /// The rows an index returns are also re-checked against the metadata conditions, the same as
    /// the other way of collecting (server-side search).
    #[test]
    fn index_results_are_rechecked_against_metadata_conditions() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().to_path_buf();
        let index = Arc::new(FakeIndex {
            covers: true,
            hits: vec![
                cloud_item(
                    "report.txt",
                    base.join("report.txt").to_string_lossy().as_ref(),
                    false,
                ),
                cloud_item(
                    "other.txt",
                    base.join("other.txt").to_string_lossy().as_ref(),
                    false,
                ),
            ],
            fail: false,
            searched: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        });
        let search_fs = SearchFileSystem::with_index(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base),
            SearchQuery::new("report"),
            index,
            SearchIndexToggle::default(),
        );
        assert_eq!(found_names(&search_fs), vec!["report.txt"]);
    }

    /// If replies stop midway, rows have already been flowed, so it does not fall back to a walk
    /// and shows the error instead (falling back would produce the same rows twice).
    #[test]
    fn an_index_that_stops_replying_surfaces_the_error_instead_of_walking() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("report.txt"), b"x").unwrap();

        let index = Arc::new(FakeIndex {
            covers: true,
            hits: Vec::new(),
            fail: true,
            searched: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        });
        let search_fs = SearchFileSystem::with_index(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(temp.path().to_path_buf()),
            SearchQuery::new("report"),
            index,
            SearchIndexToggle::default(),
        );
        let mut sink = VecSink::default();
        let result = search_fs.list_directory(&search_url(), &mut sink, None);
        assert!(
            matches!(result, Err(AppError::SearchUnsupported(_))),
            "got {:?}",
            result.err()
        );
        assert!(
            sink.items.is_empty(),
            "on an error it must not fall back to a walk and produce rows twice"
        );
    }

    // ─── Multi-folder-origin search (`in:`, #1400) ─────────────────────────────

    #[test]
    fn multiple_roots_find_items_in_each_root() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        for sub in ["a", "b", "c"] {
            fs::create_dir(base.join(sub)).unwrap();
            fs::write(base.join(sub).join("x.txt"), b"x").unwrap();
        }
        fs::write(base.join("x.txt"), b"x").unwrap();

        let fs_multi = make_multi_root_fs(base, "x in:a;b");
        assert_eq!(
            found_locations(&fs_multi),
            vec![
                ("x.txt".to_string(), Some("a".to_string())),
                ("x.txt".to_string(), Some("b".to_string())),
            ],
            "only a and b should be the origins, and c and directly under base should not appear"
        );
    }

    #[test]
    fn roots_under_the_base_carry_the_relative_location() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("a").join("sub")).unwrap();
        fs::write(base.join("a").join("sub").join("report.txt"), b"x").unwrap();

        let fs_in = make_multi_root_fs(base, r"report in:a\sub");
        let items = collect_directory(&fs_in, &search_url()).unwrap();
        assert_eq!(items.len(), 1);
        let loc = items[0].relative_dir.as_ref().expect("it has a location");
        assert_eq!(loc.display(), r"a\sub");
    }

    #[test]
    fn a_root_outside_the_base_is_prefixed_by_drive_and_folders() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("report.txt"), b"x").unwrap();

        let text = format!("report in:{}", outside.path().display());
        let fs_in = make_multi_root_fs(base, &text);
        let items = collect_directory(&fs_in, &search_url()).unwrap();
        assert_eq!(items.len(), 1);
        let loc = items[0].relative_dir.as_ref().expect("it has a location");
        let first_seg = loc
            .segments()
            .first()
            .expect("there should be a first segment");
        assert_eq!(
            first_seg.len(),
            1,
            "the head should be a single drive letter (without `:`): {first_seg}"
        );
        assert!(!first_seg.contains(':'));
        assert_eq!(
            loc.location().map(|l| l.to_fs_path()),
            Some(outside.path().to_path_buf()),
            "the canonical location of the location is the origin itself"
        );
    }

    #[test]
    fn overlapping_roots_do_not_duplicate() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("a").join("sub")).unwrap();
        fs::write(base.join("a").join("item1.txt"), b"x").unwrap();
        fs::write(base.join("a").join("sub").join("item2.txt"), b"x").unwrap();

        // The same even when the parent is written later (self-review high) — if the child were
        // kept first, the walk of the parent would pick up what is below `a\sub` once more.
        for text in [r"item in:a;a\sub", r"item in:a\sub;a"] {
            let fs_in = make_multi_root_fs(base, text);
            assert_eq!(
                found_names(&fs_in),
                vec!["item1.txt", "item2.txt"],
                "overlapping origins are deduplicated into one, and the items below must not appear twice: {text}"
            );
        }
    }

    /// The head of a UNC origin is replaced by 2 levels, `server` and `share` (`\\` and `:` are not
    /// put into a level).
    #[test]
    fn a_unc_root_is_prefixed_by_server_and_share() {
        let base = VirtualPath::Physical(PathBuf::from(r"C:\work"));
        let query = SearchQuery::parse_omnibar_text(r"x in:\\nas\share\docs");
        let roots = local_search_roots(&base, &query).expect("UNC is a local origin");
        assert_eq!(roots.len(), 1);
        let prefix = roots[0]
            .prefix
            .as_ref()
            .expect("it is outside the origin, so it has a prefix");
        let segments: Vec<&str> = prefix.segments().iter().map(|s| s.as_ref()).collect();
        assert_eq!(segments, vec!["nas", "share", "docs"]);
    }

    #[test]
    fn a_missing_root_is_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let fs_in = make_multi_root_fs(base, "report in:missing");
        let mut sink = VecSink::default();
        let result = fs_in.list_directory(&search_url(), &mut sink, None);
        assert!(
            result.is_err(),
            "the enumeration failure of a nonexistent origin should propagate, distinguished from 0 items"
        );
    }

    #[test]
    fn local_search_roots_rejects_urls() {
        let base = VirtualPath::Physical(PathBuf::from(r"C:\work"));
        let query = SearchQuery::parse_omnibar_text("report in:gdrive://x");
        let result = local_search_roots(&base, &query);
        assert!(
            matches!(result, Err(AppError::SearchUnsupported(_))),
            "got {:?}",
            result.err()
        );
    }

    // ─── Exclusion patterns (`exclude:`, #1400) ───────────────────────────────

    #[test]
    fn excluded_folder_is_not_descended() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("proj").join("node_modules")).unwrap();
        fs::write(base.join("proj").join("node_modules").join("lib.js"), b"x").unwrap();
        fs::create_dir(base.join("other")).unwrap();
        // A node_modules that is a file (no extension). The dir_only exclusion does not apply, and
        // it should remain in the results.
        fs::write(base.join("other").join("node_modules"), b"x").unwrap();

        let fs_ex = make_filtered_fs(base, "node_modules exclude:node_modules/");
        assert_eq!(
            found_names(&fs_ex),
            vec!["node_modules"],
            "the folder is excluded and nothing below it appears. A file of the same name appears"
        );
    }

    #[test]
    fn excluded_file_names_are_not_listed() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("report.txt"), b"x").unwrap();
        fs::write(base.join("report.tmp"), b"x").unwrap();

        let fs_ex = make_filtered_fs(base, "report exclude:*.tmp");
        assert_eq!(found_names(&fs_ex), vec!["report.txt"]);
    }

    #[test]
    fn excluded_content_keeps_a_folder_non_empty() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("cache")).unwrap();
        fs::write(base.join("cache").join("x.tmp"), b"x").unwrap();

        let fs_ex = make_filtered_fs(base, "empty:folders exclude:*.tmp");
        assert!(
            found_names(&fs_ex).is_empty(),
            "a folder with excluded contents must not appear as an \"empty folder\" even if it is \
             empty after the exclusion (safe side: not offered as a deletion candidate)"
        );
    }

    #[test]
    fn index_results_are_excluded_by_ancestor_segments_and_prefixed() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let root_a = base.join("a");
        fs::create_dir_all(&root_a).unwrap();

        let prefix = RelativeLocation::new(vec![Arc::from("a")], LOCAL_LOCATION_SEPARATOR)
            .unwrap()
            .with_location(Some(VirtualPath::Physical(root_a.clone())));

        let kept = cloud_item(
            "item-keep.txt",
            root_a.join("item-keep.txt").to_string_lossy().as_ref(),
            false,
        );
        let mut dropped = cloud_item(
            "item-drop.txt",
            root_a
                .join("node_modules")
                .join("item-drop.txt")
                .to_string_lossy()
                .as_ref(),
            false,
        );
        dropped.relative_dir =
            RelativeLocation::new(vec![Arc::from("node_modules")], LOCAL_LOCATION_SEPARATOR);

        let index = Arc::new(FakeIndex {
            covers: true,
            hits: vec![kept, dropped],
            fail: false,
            searched: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        });
        let search_fs = SearchFileSystem::with_index(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery::parse_omnibar_text("item exclude:node_modules/"),
            index,
            SearchIndexToggle::default(),
        )
        .with_roots(vec![SearchRoot {
            path: root_a,
            prefix: Some(prefix),
        }]);

        assert_eq!(
            found_locations(&search_fs),
            vec![("item-keep.txt".to_string(), Some("a".to_string()))],
            "a row that matches an ancestor segment is dropped, and the location of the remaining row is under the prefix of the origin"
        );
    }

    // ─── Cloud / Recycle Bin backends and in: / exclude: (#1400) ───────────────

    #[test]
    fn cloud_backend_refuses_in() {
        let backend = CloudSearchBackend::new(stub_resolver(None), no_tags());
        let result = backend.create(
            &dropbox_base(),
            &SearchQuery::parse_omnibar_text("report in:sub"),
        );
        assert!(
            matches!(result, Err(AppError::SearchUnsupported(_))),
            "got {:?}",
            result.err()
        );
    }

    #[test]
    fn cloud_backend_does_not_use_server_search_with_exclude() {
        let mock = SearchableMock::new(
            true,
            vec![cloud_item(
                "report.txt",
                "https://www.dropbox.com/home/Work/report.txt",
                false,
            )],
        );
        let backend = CloudSearchBackend::new(stub_resolver(Some(mock.clone())), no_tags());
        let query = SearchQuery::parse_omnibar_text("report exclude:*.tmp");
        let search_fs = backend.create(&dropbox_base(), &query).unwrap();
        collect_directory(search_fs.as_ref(), &search_url()).unwrap();
        assert!(
            mock.searched.lock().unwrap().is_empty(),
            "the server-side search must not be used together with exclude: (the ancestors cannot be confirmed)"
        );
    }

    #[test]
    fn cloud_backend_refuses_exclude_with_content() {
        let mock = SearchableMock::walkable(vec![]);
        let backend = CloudSearchBackend::new(stub_resolver(Some(mock)), no_tags());
        let result = backend.create(
            &dropbox_base(),
            &SearchQuery::parse_omnibar_text("report exclude:*.tmp content:needle"),
        );
        let expected = ErrorDetail::key("search-unsupported-cloud-exclude-content");
        match result {
            Err(AppError::SearchUnsupported(detail)) => assert_eq!(
                detail, expected,
                "the combination of exclude and content should be refused with its dedicated reason (not mixed up with cloud-content)"
            ),
            other => panic!("got {:?}", other.err()),
        }
    }

    #[test]
    fn recycle_backend_refuses_in() {
        let backend = RecycleBinSearchBackend::new(stub_resolver(None), no_tags());
        let result = backend.create(
            &recycle_bin_base(),
            &SearchQuery::parse_omnibar_text("report in:sub"),
        );
        assert!(
            matches!(result, Err(AppError::SearchUnsupported(_))),
            "got {:?}",
            result.err()
        );
    }

    // ─── Following of live search (`rematch`, #2250 M2) ─────────────────────────────

    use crate::domain::live_search::LiveSearchChange;

    #[test]
    fn rematch_adds_a_matching_file_with_its_location() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("sub")).unwrap();
        fs::write(base.join("sub").join("x.txt"), b"hi").unwrap();

        let search_fs = make_filtered_fs(base, "x");
        let live = search_fs
            .as_live_search()
            .expect("a local walk search is a following target");

        let changes = live
            .rematch(
                base,
                &[FsEvent::Added("sub\\x.txt".to_string())],
                None,
                None,
            )
            .unwrap();
        assert_eq!(changes.len(), 1);
        let LiveSearchChange::Upsert(item) = &changes[0] else {
            panic!("got {:?}", changes);
        };
        assert_eq!(item.path, base.join("sub").join("x.txt"));

        // It must derive the same location (`relative_dir`) as walk.
        let listed = collect_directory(&search_fs, &search_url()).unwrap();
        let expected = listed
            .iter()
            .find(|i| i.name == "x.txt")
            .unwrap()
            .relative_dir
            .as_ref()
            .unwrap();
        let got = item.relative_dir.as_ref().unwrap();
        assert_eq!(got.display(), expected.display());
        assert_eq!(
            got.location().map(|l| l.to_fs_path()),
            expected.location().map(|l| l.to_fs_path())
        );
    }

    #[test]
    fn rematch_drops_a_file_that_stops_matching() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        // The ".txt" extension contains "x", so to make something outside the condition the
        // extension itself is changed.
        fs::write(base.join("z.dat"), b"hi").unwrap();

        let search_fs = make_filtered_fs(base, "x");
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(base, &[FsEvent::Modified("z.dat".to_string())], None, None)
            .unwrap();
        assert_eq!(changes.len(), 1);
        match &changes[0] {
            LiveSearchChange::Remove { path, subtree } => {
                assert_eq!(path, &base.join("z.dat"));
                assert!(
                    !subtree,
                    "the mismatch of the item itself does not involve the subtree"
                );
            }
            other => panic!("got {:?}", other),
        }
    }

    #[test]
    fn rematch_removes_a_gone_path_with_its_subtree() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();

        let search_fs = make_filtered_fs(base, "x");
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(
                base,
                &[
                    FsEvent::Added("gone-x.txt".to_string()),
                    FsEvent::Removed("also-gone.txt".to_string()),
                ],
                None,
                None,
            )
            .unwrap();
        assert_eq!(changes.len(), 2);
        for change in &changes {
            match change {
                LiveSearchChange::Remove { subtree, .. } => {
                    assert!(
                        subtree,
                        "a gone path should be removed with everything below it"
                    )
                }
                other => panic!("got {:?}", other),
            }
        }
    }

    #[test]
    fn rematch_walks_a_moved_in_folder() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("d").join("e")).unwrap();
        fs::write(base.join("d").join("e").join("x.txt"), b"hi").unwrap();

        let search_fs = make_filtered_fs(base, "x");
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(base, &[FsEvent::Added("d".to_string())], None, None)
            .unwrap();

        let upserted: Vec<&FileItem> = changes
            .iter()
            .filter_map(|c| match c {
                LiveSearchChange::Upsert(item) => Some(item),
                _ => None,
            })
            .collect();
        let found = upserted
            .iter()
            .find(|i| i.name == "x.txt")
            .expect("x.txt below should be upserted");
        assert_eq!(
            found.relative_dir.as_ref().map(|r| r.display()),
            Some("d\\e")
        );
    }

    #[test]
    fn rematch_does_not_descend_on_modified_folder() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("d").join("e")).unwrap();
        fs::write(base.join("d").join("e").join("x.txt"), b"hi").unwrap();

        let search_fs = make_filtered_fs(base, "x");
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(base, &[FsEvent::Modified("d".to_string())], None, None)
            .unwrap();

        assert!(
            !changes
                .iter()
                .any(|c| matches!(c, LiveSearchChange::Upsert(item) if item.name == "x.txt")),
            "Modified must not descend below the folder: {:?}",
            changes
        );
    }

    #[test]
    fn rematch_ignores_paths_under_excluded_ancestors() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("skip")).unwrap();
        fs::write(base.join("skip").join("x.txt"), b"hi").unwrap();

        let search_fs = make_filtered_fs(base, "x exclude:skip/");
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(
                base,
                &[FsEvent::Added("skip\\x.txt".to_string())],
                None,
                None,
            )
            .unwrap();
        assert_eq!(changes.len(), 1);
        match &changes[0] {
            LiveSearchChange::Remove { path, subtree } => {
                assert_eq!(path, &base.join("skip").join("x.txt"));
                assert!(subtree);
            }
            other => panic!("got {:?}", other),
        }
    }

    #[test]
    fn rematch_prefixes_an_in_root_outside_the_base() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("report-existing.txt"), b"x").unwrap();
        fs::write(outside.path().join("report-new.txt"), b"x").unwrap();

        let text = format!("report in:{}", outside.path().display());
        let search_fs = make_multi_root_fs(base, &text);
        let live = search_fs
            .as_live_search()
            .expect("a local origin + walk is a following target");
        assert_eq!(live.watch_roots(), vec![outside.path().to_path_buf()]);

        let changes = live
            .rematch(
                outside.path(),
                &[FsEvent::Added("report-new.txt".to_string())],
                None,
                None,
            )
            .unwrap();
        let LiveSearchChange::Upsert(item) = &changes[0] else {
            panic!("got {:?}", changes);
        };

        // It must match the location (with the prefix) in the list_directory result of an existing
        // item.
        let listed = collect_directory(&search_fs, &search_url()).unwrap();
        let expected = listed[0].relative_dir.as_ref().unwrap();
        assert_eq!(
            item.relative_dir.as_ref().unwrap().display(),
            expected.display()
        );
    }

    #[test]
    fn rematch_renamed_removes_old_and_matches_new() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("new-x.txt"), b"hi").unwrap();

        let search_fs = make_filtered_fs(base, "x");
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(
                base,
                &[FsEvent::Renamed {
                    old_name: "old-x.txt".to_string(),
                    new_name: "new-x.txt".to_string(),
                }],
                None,
                None,
            )
            .unwrap();
        assert_eq!(changes.len(), 2);
        match &changes[0] {
            LiveSearchChange::Remove { path, subtree } => {
                assert_eq!(path, &base.join("old-x.txt"));
                assert!(subtree);
            }
            other => panic!("got {:?}", other),
        }
        match &changes[1] {
            LiveSearchChange::Upsert(item) => assert_eq!(item.path, base.join("new-x.txt")),
            other => panic!("got {:?}", other),
        }
    }

    #[test]
    fn empty_folder_search_is_not_live() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let search_fs = make_filtered_fs(base, "empty:folders");
        assert!(search_fs.as_live_search().is_none());
    }

    #[test]
    fn server_search_is_not_live() {
        let mock = SearchableMock::new(true, vec![]);
        let search_fs =
            SearchFileSystem::with_server_search(mock, dropbox_base(), SearchQuery::new("x"));
        assert!(search_fs.as_live_search().is_none());
    }

    #[test]
    fn walk_search_over_local_fs_is_live_with_its_roots() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("a")).unwrap();
        fs::create_dir_all(base.join("b")).unwrap();

        let search_fs = make_multi_root_fs(base, "x in:a;b");
        let live = search_fs
            .as_live_search()
            .expect("a local walk + in: is a following target");
        let mut roots = live.watch_roots();
        roots.sort();
        let mut expected = vec![base.join("a"), base.join("b")];
        expected.sort();
        assert_eq!(roots, expected);
    }

    /// The flattened display (a flatten-only condition, #1424) is also a following target, and an
    /// added folder enters the results along with everything below it (if it were dropped on
    /// the same footing as an empty condition, only the flattened display would silently stop
    /// following).
    #[test]
    fn flatten_only_search_is_live_and_descends_into_an_added_folder() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("new")).unwrap();
        fs::write(base.join("new").join("c.txt"), b"x").unwrap();

        let search_fs = SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery {
                flatten: true,
                ..Default::default()
            },
        );
        let live = search_fs
            .as_live_search()
            .expect("the flattened display is a following target");
        let changes = live
            .rematch(base, &[FsEvent::Added("new".to_string())], None, None)
            .unwrap();
        let mut names: Vec<String> = changes
            .iter()
            .filter_map(|c| match c {
                LiveSearchChange::Upsert(item) => Some(item.name.clone()),
                _ => None,
            })
            .collect();
        names.sort();
        assert_eq!(names, vec!["c.txt", "new"]);
    }

    /// If the cancel mark is set, it returns canceled without statting a single event (#2250).
    /// The re-check holds the claim ticket for applying diffs of the same pane, so it needs to stop
    /// once the search is left.
    #[test]
    fn rematch_stops_when_cancelled() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::write(base.join("x.txt"), b"hi").unwrap();
        let search_fs = make_filtered_fs(base, "x");
        let live = search_fs.as_live_search().unwrap();
        let cancel = AtomicBool::new(true);

        let result = live.rematch(
            base,
            &[FsEvent::Added("x.txt".to_string())],
            None,
            Some(&cancel),
        );

        assert!(
            matches!(result, Err(AppError::OperationCancelled)),
            "a re-check that is already canceled should return OperationCancelled"
        );
    }

    // ─── Below a folder that drops out of the view (#2338) ──────────────────────────────

    /// A receiver with display rules (standing in for the `StreamingSink` of the list). It drops
    /// rows with `admits` and passes the rules to the file system through
    /// [`ListingSink::visibility`].
    struct VisibleSink {
        items: Vec<FileItem>,
        visibility: VisibilityFilter,
    }

    impl ListingSink for VisibleSink {
        fn push_batch(&mut self, mut items: Vec<FileItem>) {
            items.retain(|i| self.visibility.admits(i));
            self.items.extend(items);
        }
        fn visibility(&self) -> Option<&VisibilityFilter> {
            Some(&self.visibility)
        }
    }

    fn visibility(show_hidden: bool, hide: Option<&str>) -> VisibilityFilter {
        VisibilityFilter {
            show_hidden,
            hide: hide.and_then(|m| {
                crate::domain::name_matcher::NameMatcher::parse_masks(m).map(Arc::new)
            }),
        }
    }

    /// Enumerates to a receiver with rules and returns the item names in ascending order.
    fn visible_names(search_fs: &SearchFileSystem, visibility: VisibilityFilter) -> Vec<String> {
        let mut sink = VisibleSink {
            items: Vec::new(),
            visibility,
        };
        search_fs
            .list_directory(&search_url(), &mut sink, None)
            .unwrap();
        let mut names: Vec<String> = sink.items.into_iter().map(|i| i.name).collect();
        names.sort();
        names
    }

    fn flatten_fs(base: &Path) -> SearchFileSystem {
        SearchFileSystem::new(
            Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery {
                flatten: true,
                ..Default::default()
            },
        )
    }

    /// It does not descend below a folder with the hidden attribute only when the receiver's rules
    /// drop hidden items.
    ///
    /// Fails when: the walk descends without looking at the rules (`b.txt` appears) / it does not
    /// descend even with the setting that shows hidden items (`b.txt` does not appear).
    #[test]
    fn walk_does_not_descend_into_a_hidden_folder_the_sink_hides() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("vis")).unwrap();
        fs::write(base.join("vis").join("a.txt"), b"x").unwrap();
        fs::create_dir(base.join("hid")).unwrap();
        fs::write(base.join("hid").join("b.txt"), b"x").unwrap();
        set_hidden(&base.join("hid"));

        let search_fs = flatten_fs(base);
        assert_eq!(
            visible_names(&search_fs, visibility(false, None)),
            vec!["a.txt", "vis"]
        );
        assert_eq!(
            visible_names(&search_fs, visibility(true, None)),
            vec!["a.txt", "b.txt", "hid", "vis"]
        );
    }

    /// It does not descend below a folder that hits the always-hidden patterns either
    /// (independent of the display of hidden items).
    ///
    /// Fails when: the walk descends into `.git` without looking at the patterns.
    #[test]
    fn walk_does_not_descend_into_a_hide_pattern_folder() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join(".git")).unwrap();
        fs::write(base.join(".git").join("c.txt"), b"x").unwrap();
        fs::write(base.join("a.txt"), b"x").unwrap();

        assert_eq!(
            visible_names(&flatten_fs(base), visibility(true, Some(".git"))),
            vec!["a.txt"]
        );
    }

    /// A folder that drops out of the view has not had its contents confirmed, so the parent
    /// containing it is not called an empty folder (#941).
    ///
    /// Fails when: the hidden folder that was not descended into is counted as "empty", and `p`
    /// appears as a deletion candidate.
    #[test]
    fn a_hidden_subfolder_keeps_its_parent_out_of_empty_folders() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("p").join("hid")).unwrap();
        set_hidden(&base.join("p").join("hid"));

        let search_fs = make_filtered_fs(base, "empty:folders");
        assert!(
            visible_names(&search_fs, visibility(false, None)).is_empty(),
            "p, which contains a hidden folder, is not called empty"
        );
    }

    /// A local file system that counts the number of `get_item` calls.
    struct CountingFs {
        inner: LocalFileSystem,
        stats: std::sync::atomic::AtomicUsize,
    }

    impl FileSystem for CountingFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn ListingSink,
            cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.inner.list_directory(path, sink, cancel)
        }
        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.inner.list_drives()
        }
        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            self.stats
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.inner.get_item(path)
        }
    }

    /// Puts, on a row of the index, the location `segments` as seen from `base`.
    fn index_hit(base: &Path, segments: &[&str], name: &str) -> FileItem {
        let mut rel: Option<RelativeLocation> = None;
        let mut path = base.to_path_buf();
        for seg in segments {
            rel = RelativeLocation::child(rel.as_ref(), seg, '\\', None);
            path.push(seg);
        }
        FileItem::new(
            name.to_string(),
            path.join(name),
            FileType::File,
            1,
            None,
            0,
        )
        .with_relative_dir(rel)
    }

    /// The rows of an index arrive without walking the ancestors, so the rows below an ancestor
    /// with the hidden attribute or one that hits a pattern are dropped by checking the ancestors.
    /// An ancestor is looked up only once, and not at all with the setting that shows hidden items.
    ///
    /// Fails when: an index row passes without looking at the ancestors / the same ancestor is
    /// looked up for every row / it is looked up even with the setting that shows hidden items.
    #[test]
    fn index_hits_under_a_hidden_ancestor_are_dropped() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("hid").join("deep")).unwrap();
        fs::create_dir(base.join("vis")).unwrap();
        fs::create_dir(base.join(".git")).unwrap();
        set_hidden(&base.join("hid"));

        let hits = vec![
            index_hit(base, &["vis"], "a.txt"),
            index_hit(base, &["vis"], "a2.txt"),
            index_hit(base, &["hid"], "b.txt"),
            index_hit(base, &["hid", "deep"], "c.txt"),
            index_hit(base, &[".git"], "d.txt"),
        ];
        let counting = Arc::new(CountingFs {
            inner: LocalFileSystem::new(),
            stats: std::sync::atomic::AtomicUsize::new(0),
        });
        let search_fs = SearchFileSystem::with_index(
            counting.clone(),
            VirtualPath::Physical(base.to_path_buf()),
            SearchQuery {
                flatten: true,
                ..Default::default()
            },
            Arc::new(FakeIndex {
                covers: true,
                hits,
                fail: false,
                searched: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }),
            SearchIndexToggle::default(),
        );

        assert_eq!(
            visible_names(&search_fs, visibility(false, Some(".git"))),
            vec!["a.txt", "a2.txt"]
        );
        // The 2 levels vis / hid (vis is once for 2 rows). hid\deep drops out at hid so it is not
        // looked up, and .git drops out by name alone so it is not looked up.
        assert_eq!(
            counting.stats.load(std::sync::atomic::Ordering::Relaxed),
            2,
            "an ancestor is looked up only once per level, and only for levels not decided by name"
        );

        counting
            .stats
            .store(0, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            visible_names(&search_fs, visibility(true, Some(".git"))),
            vec!["a.txt", "a2.txt", "b.txt", "c.txt"]
        );
        assert_eq!(
            counting.stats.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "with the setting that shows hidden items the attributes of ancestors are not looked up"
        );
    }

    /// The rows of a server-side search also drop what is below an ancestor that hits a pattern
    /// (judged by name alone).
    ///
    /// Fails when: a server row passes without looking at the ancestors.
    #[test]
    fn server_hits_under_a_hide_pattern_ancestor_are_dropped() {
        let located = |segments: &[&str], name: &str| {
            let mut rel: Option<RelativeLocation> = None;
            for seg in segments {
                rel = RelativeLocation::child(rel.as_ref(), seg, '/', None);
            }
            cloud_item(
                name,
                &format!("https://www.dropbox.com/home/Work/{name}"),
                false,
            )
            .with_relative_dir(rel)
        };
        let mock = SearchableMock::new(
            true,
            vec![
                located(&["src"], "report-a.txt"),
                located(&["repo", ".git"], "report-b.txt"),
            ],
        );
        let search_fs =
            SearchFileSystem::with_server_search(mock, dropbox_base(), SearchQuery::new("report"));
        assert_eq!(
            visible_names(&search_fs, visibility(false, Some(".git"))),
            vec!["report-a.txt"]
        );
    }

    /// A change that happens inside a hidden folder becomes a change that removes it along with
    /// everything below it.
    ///
    /// Fails when: the re-check does an `Upsert` without looking at the hidden attribute of the
    /// ancestors.
    #[test]
    fn rematch_removes_a_path_under_a_hidden_ancestor() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("hid")).unwrap();
        fs::write(base.join("hid").join("x.txt"), b"x").unwrap();
        set_hidden(&base.join("hid"));

        let search_fs = make_search_fs(base, "x");
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(
                base,
                &[FsEvent::Added("hid\\x.txt".to_string())],
                Some(&visibility(false, None)),
                None,
            )
            .unwrap();
        assert!(
            matches!(
                changes.as_slice(),
                [LiveSearchChange::Remove { path, subtree: true }]
                    if path == &base.join("hid").join("x.txt")
            ),
            "{changes:?}"
        );

        // If the rules show hidden items, it is output as usual.
        let changes = live
            .rematch(
                base,
                &[FsEvent::Added("hid\\x.txt".to_string())],
                Some(&visibility(true, None)),
                None,
            )
            .unwrap();
        assert!(
            matches!(changes.as_slice(), [LiveSearchChange::Upsert(item)] if item.name == "x.txt"),
            "{changes:?}"
        );
    }

    /// When the hidden attribute is set on a folder (`Modified`), it is removed along with
    /// everything below it that had been listed until then.
    ///
    /// Fails when: only its own row is removed, as an item that does not match the conditions, and
    /// what is below it remains.
    #[test]
    fn rematch_removes_the_subtree_of_a_folder_that_became_hidden() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir(base.join("dir")).unwrap();
        set_hidden(&base.join("dir"));

        let search_fs = flatten_fs(base);
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(
                base,
                &[FsEvent::Modified("dir".to_string())],
                Some(&visibility(false, None)),
                None,
            )
            .unwrap();
        assert!(
            matches!(
                changes.as_slice(),
                [LiveSearchChange::Remove { path, subtree: true }] if path == &base.join("dir")
            ),
            "{changes:?}"
        );
    }

    /// When walking below a folder that was moved in, it does not descend into a folder that drops
    /// out of the view either.
    ///
    /// Fails when: the rules are not passed to the walk at move-in time, and `moved\hid\b.txt` is
    /// `Upsert`ed.
    #[test]
    fn rematch_walk_into_an_added_folder_prunes_hidden_subfolders() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        fs::create_dir_all(base.join("moved").join("hid")).unwrap();
        fs::write(base.join("moved").join("a.txt"), b"x").unwrap();
        fs::write(base.join("moved").join("hid").join("b.txt"), b"x").unwrap();
        set_hidden(&base.join("moved").join("hid"));

        let search_fs = flatten_fs(base);
        let live = search_fs.as_live_search().unwrap();
        let changes = live
            .rematch(
                base,
                &[FsEvent::Added("moved".to_string())],
                Some(&visibility(false, None)),
                None,
            )
            .unwrap();
        let upserted: Vec<String> = changes
            .iter()
            .filter_map(|c| match c {
                LiveSearchChange::Upsert(item) => Some(item.name.clone()),
                LiveSearchChange::Remove { .. } => None,
            })
            .collect();
        assert!(
            !upserted.contains(&"b.txt".to_string()),
            "what is below a hidden folder must not be brought in: {upserted:?}"
        );
        assert!(upserted.contains(&"a.txt".to_string()), "{upserted:?}");
    }
}
