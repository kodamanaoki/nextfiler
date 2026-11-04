//! Uses voidtools Everything as the external index of `search://` (#651).
//!
//! The default recursive scan (`RecursiveWalkSearchBackend`) is slow on a large drive. If
//! Everything is resident, it can answer at once from the NTFS index, so a search whose base is a
//! local folder is taken in advance through [`SearchIndex`], and if Everything is not there, or the
//! index does not have the base, **the same `SearchFileSystem` falls to a scan on the spot**. Only
//! the speed of the result changes; the real entities of the rows (open, delete, copy) stay
//! delegated to the local file system.
//!
//! Structure:
//!
//! - [`ipc`] — the QUERY2 protocol of `WM_COPYDATA` (building the request, interpreting the reply,
//!   the reply window and the wait).
//! - [`coverage`] — reads Everything's exclusion settings and decides whether the **whole** base is
//!   in the index.
//! - [`syntax`] — [`SearchQuery`] → the Everything search string, and the decision about the
//!   conditions it does not take on.
//! - [`EverythingIndex`] — the [`SearchIndex`] implementation that binds the two. Building the rows
//!   (location, kind) is here too.
//! - [`EverythingSearchBackend`] — the
//!   [`SearchBackendProvider`](crate::domain::search_backend::SearchBackendProvider)
//!   implementation registered with the registry of search backends.
//!
//! **Not trusting Everything's answer as it is** is the same as in the other server-side searches
//! (#1301): a row comes out only after `FilteringSink` of `SearchFileSystem` has checked the name,
//! kind, modification time and tags again. Here the rule is "narrow as far as the index can".
//!
//! The freshness of the index depends on Everything (NTFS is almost immediate through the USN
//! journal; other media follow the rescan interval). A place outside the index (by default network
//! drives and excluded folders) makes [`SearchIndex::covers`] return false and falls to a scan.

pub mod coverage;
pub mod ipc;
pub mod syntax;

use crate::domain::FileSystem;
use crate::domain::archive_provider::is_archive_extension;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{FileItem, FileType, ListingSink, RelativeLocation};
use crate::domain::search_backend::{SearchBackendProvider, SearchIndex, SearchIndexToggle};
use crate::domain::tag::TagStoreSource;
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use crate::infrastructure::search_filesystem::SearchFileSystem;
use ipc::{Hit, IpcError, ReplyWindow, find_everything_window};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};

pub use ipc::probe_version;

/// The number of rows received per round trip. 1000 rows are ~250 KB and tens of ms (measured).
/// Cancellation is checked at page boundaries, so a larger page would not be faster and would only
/// make the response to a cancel slower.
const PAGE_SIZE: u32 = 1000;

/// The deadline of [`SearchIndex::covers`]. While Everything is indexing a new volume, the reply is
/// delayed by several seconds (7 seconds was measured right after `subst`). If the wait does not
/// finish here, it only falls to a scan and the result does not change, so the deadline is kept
/// short to cut off the case where "scanning is faster than waiting for Everything".
const COVERS_DEADLINE: Duration = Duration::from_secs(3);

/// The deadline per page of [`SearchIndex::search`]. A search cut off midway cannot fall to a scan
/// (the rows already streamed would be duplicated), so this one gets more slack.
const PAGE_DEADLINE: Duration = Duration::from_secs(15);

/// The separator of the "Location" column (#1303). `\`, because the base is local.
const SEPARATOR: char = '\\';

/// Presents the Everything index as a [`SearchIndex`]. It holds no state (the window is looked up
/// on every round trip).
#[derive(Debug, Default, Clone, Copy)]
pub struct EverythingIndex;

impl SearchIndex for EverythingIndex {
    fn supports_query(&self, query: &SearchQuery) -> bool {
        syntax::supports_query(query)
    }

    fn covers(&self, base: &Path, cancel: Option<&AtomicBool>) -> bool {
        let Some(everything) = find_everything_window() else {
            log::info!(
                "search(everything): base={} Everything is not running → recursive walk",
                base.display()
            );
            return false;
        };
        // Anything other than 1.4.x (when a 1.5 alpha is showing a 1.4 window) has a different form
        // of settings and cannot prove the coverage, so it is not taken on.
        match ipc::probe_version_parts(everything) {
            Some(parts) if ipc::is_supported_version(parts) => {}
            Some(parts) => {
                log::info!(
                    "search(everything): base={} Everything {}.{}.{}.{} is not 1.4 → recursive walk",
                    base.display(),
                    parts[0],
                    parts[1],
                    parts[2],
                    parts[3]
                );
                return false;
            }
            None => {
                log::info!(
                    "search(everything): base={} Everything did not report its version → recursive walk",
                    base.display()
                );
                return false;
            }
        }
        let Ok(window) = ReplyWindow::new() else {
            log::warn!("search(everything): could not create the reply window → recursive walk");
            return false;
        };
        // "Is there at least one row under the base?" A place that is not in the index (network,
        // excluded) and a folder that does not exist return 0 rows with no error (measured), so
        // this is the decision of "can it answer". A folder that is in the index but really empty
        // also gives false, but scanning it finishes instantly.
        let prefix = syntax::base_prefix(base);
        let probe = format!("\"{prefix}\"");
        match window.query(everything, &probe, 0, 1, COVERS_DEADLINE, cancel) {
            // Even with one row, if part of the base hits Everything's exclusion settings the index
            // does not return that part, and the later re-check cannot recover what is not there.
            // Read the settings to confirm the coverage of the **whole** base, and if it cannot be
            // proven, fall to a scan ([`coverage`]).
            Ok(reply) if reply.total > 0 => match coverage::base_fully_indexed(everything, &prefix)
            {
                Ok(()) => true,
                Err(why) => {
                    log::info!(
                        "search(everything): base={} not fully covered ({why}) → recursive walk",
                        base.display()
                    );
                    false
                }
            },
            Ok(_) => {
                log::info!(
                    "search(everything): base={} not covered by the index → recursive walk",
                    base.display()
                );
                false
            }
            Err(e) => {
                log::warn!(
                    "search(everything): base={} probe failed ({e}) → recursive walk",
                    base.display()
                );
                false
            }
        }
    }

    fn search(
        &self,
        base: &Path,
        query: &SearchQuery,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let everything = find_everything_window().ok_or_else(no_reply)?;
        let window = ReplyWindow::new().map_err(|_| no_reply())?;
        let prefix = syntax::base_prefix(base);
        let search = syntax::build_search(base, query);
        let mut locations: HashMap<String, Option<RelativeLocation>> = HashMap::new();
        let mut offset: u32 = 0;
        let mut pages: u32 = 0;
        let total = loop {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(AppError::OperationCancelled);
            }
            let reply = window
                .query(
                    everything,
                    &search,
                    offset,
                    PAGE_SIZE,
                    PAGE_DEADLINE,
                    cancel,
                )
                .map_err(|e| match e {
                    IpcError::Cancelled => AppError::OperationCancelled,
                    other => {
                        log::warn!(
                            "search(everything): base={} page at {offset} failed: {other}",
                            base.display()
                        );
                        no_reply()
                    }
                })?;
            pages += 1;
            let received = reply.hits.len() as u32;
            let items = hits_to_items(&prefix, reply.hits, &mut locations);
            if !items.is_empty() {
                sink.push_batch(items);
            }
            offset = offset.saturating_add(received);
            if received == 0 || offset >= reply.total {
                break reply.total;
            }
        };
        log::info!(
            "search(everything): base={} total={total} pages={pages}",
            base.display()
        );
        Ok(())
    }
}

/// The replies stopped midway. It does not fall to a scan (that would duplicate rows) and is shown
/// as a search error.
fn no_reply() -> AppError {
    AppError::SearchUnsupported(ErrorDetail::key("search-everything-no-reply"))
}

/// Turns the rows of the reply into list items.
///
/// - **Rows outside the base are dropped.** The `"C:\base\"` placed at the head of the search
///   string is a partial match against the whole path, and a drive letter followed by `:` does not
///   appear in the middle of a path, so in practice it behaves as a prefix match, but as a
///   contract it is checked here. The comparison **ignores case** — because Everything returns the
///   spelling on disk, while the base keeps the spelling the user typed.
/// - The location (`relative_dir`, #1303) is the sequence of names left after stripping the base
///   from the parent folder. One is built per folder and shared through `locations` (the same cost
///   profile as the scan, which makes one per frame). The canonical location is
///   `VirtualPath::Physical(parent)` — with a local base, building it needs no help from the
///   application layer.
/// - The kind is decided by the same rules as the listing of the local file system
///   (`local_filesystem::query`).
pub(crate) fn hits_to_items(
    prefix: &str,
    hits: Vec<Hit>,
    locations: &mut HashMap<String, Option<RelativeLocation>>,
) -> Vec<FileItem> {
    hits.into_iter()
        .filter_map(|hit| {
            let Some(rest) = strip_prefix_ci(&hit.full_path, prefix) else {
                log::debug!(
                    "search(everything): dropped a hit outside the base: {}",
                    hit.full_path
                );
                return None;
            };
            // The relative part of the parent = what is left after stripping, minus the file name.
            let relative_parent = rest.rfind(SEPARATOR).map(|cut| &rest[..cut]).unwrap_or("");
            let parent_len = hit.full_path.len() - rest.len() + relative_parent.len();
            let parent = &hit.full_path[..parent_len];
            let rel = locations
                .entry(parent.to_string())
                .or_insert_with(|| {
                    let segments: Vec<std::sync::Arc<str>> = relative_parent
                        .split(SEPARATOR)
                        .filter(|s| !s.is_empty())
                        .map(std::sync::Arc::from)
                        .collect();
                    RelativeLocation::new(segments, SEPARATOR).map(|rel| {
                        rel.with_location(Some(VirtualPath::Physical(PathBuf::from(parent))))
                    })
                })
                .clone();
            let is_directory = hit.is_folder || hit.attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
            // The reparse tag is not set (`reparse_tag` stays 0). The request flags of Everything's
            // IPC (QUERY2) have no tag, and the only way to get it is to call `FindFirstFileW` for
            // every result row. So a deduplicated file (tag 0x80000013) becomes `Symlink` here,
            // unlike in the local listing (where `classify_file_type` makes it a File) (#2407).
            //
            // Leaving it out is fine because this `FileItem` is **used only for display**. The file
            // system of the search view (`SearchFileSystem`) delegates `get_item` /
            // `list_directory` of a result item to the local file system of the base, so copy
            // (`copy_one_item` looks the item up again with `get_item`), drag and drop (for a
            // `Symlink` at the upper level, `resolve_kind` looks it up again with `get_item`),
            // flatten copy, duplicate search and folder size all see the local item that carries
            // the tag. The display side does not distinguish `Symlink` from `File` (the open
            // operation takes the same branch, and the coloring follows the extension rules). If a
            // route is added that passes this row's `FileItem` as it is to the scan's decisions
            // (`is_opaque_reparse_point` etc.), look up the tag first.
            let is_reparse = hit.attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0;
            let file_type = if is_directory {
                FileType::Directory
            } else if is_archive_extension(&hit.name) {
                FileType::Archive
            } else if is_reparse {
                FileType::Symlink
            } else {
                FileType::File
            };
            Some(
                FileItem::new(
                    hit.name,
                    PathBuf::from(&hit.full_path),
                    file_type,
                    hit.size,
                    hit.modified,
                    hit.attributes,
                )
                .with_created(hit.created)
                .with_relative_dir(rel),
            )
        })
        .collect()
}

/// Checks whether `haystack` starts with `prefix` (ignoring case) and returns the rest.
///
/// It compares character by character after lowercasing. Strictly, Windows compares paths with the
/// NTFS upcase table, but what is looked at here is the same path in "the spelling Everything
/// returned" and "the spelling the user typed", so absorbing simple Unicode case differences is
/// enough.
fn strip_prefix_ci<'a>(haystack: &'a str, prefix: &str) -> Option<&'a str> {
    let mut rest = haystack.char_indices();
    let mut consumed = 0;
    for expected in prefix.chars() {
        let (i, actual) = rest.next()?;
        if !actual.to_lowercase().eq(expected.to_lowercase()) {
            return None;
        }
        consumed = i + actual.len_utf8();
    }
    Some(&haystack[consumed..])
}

/// The [`SearchBackendProvider`] implementation registered with the registry of search backends
/// (#651).
///
/// [`SearchIndex`] knows "whether the index can answer for the origin", but that is known **only by
/// a round trip from the listing worker to an external process**. `supports` of the registry is
/// called from the UI thread, so here only the static [`SearchIndex::supports_query`] is looked at
/// — no IPC is sent.
///
/// The conditions it does not take on (a relative path, a pseudo root, a non-local base, a query
/// the index cannot express) are picked up by [`RecursiveWalkSearchBackend`](crate::infrastructure::search_filesystem::RecursiveWalkSearchBackend).
/// Whether the origin is really in the index is checked by [`SearchIndex::covers`] at listing time
/// (`SearchFileSystem::list_directory`).
pub struct EverythingSearchBackend {
    index: Arc<dyn SearchIndex>,
    local_fs: Arc<dyn FileSystem>,
    tags: Arc<dyn TagStoreSource>,
    toggle: SearchIndexToggle,
}

impl EverythingSearchBackend {
    pub fn new(
        index: Arc<dyn SearchIndex>,
        local_fs: Arc<dyn FileSystem>,
        tags: Arc<dyn TagStoreSource>,
        toggle: SearchIndexToggle,
    ) -> Self {
        Self {
            index,
            local_fs,
            tags,
            toggle,
        }
    }
}

impl SearchBackendProvider for EverythingSearchBackend {
    /// **The settings switch is not looked at here.** It is looked at in one place, at listing time
    /// (`SearchStrategy::Index`), and there it takes effect on tabs that stay open, in both
    /// directions, off → on and on → off. If it were looked at here, a tab opened while it was off
    /// would be fixed to the file system of the scan backend, and would not use the index even
    /// after it is turned back on.
    fn supports(&self, base: &VirtualPath, query: &SearchQuery) -> bool {
        matches!(base, VirtualPath::Physical(p) if p.is_absolute())
            && self.index.supports_query(query)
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
                    "everything search backend supports only absolute local folders: {}",
                    base.to_string_lossy()
                ),
            )));
        }
        let roots = crate::infrastructure::search_filesystem::local_search_roots(base, query)?;
        Ok(Arc::new(
            SearchFileSystem::with_index(
                self.local_fs.clone(),
                base.clone(),
                query.clone(),
                self.index.clone(),
                self.toggle.clone(),
            )
            .with_tag_store(self.tags.tag_store())
            .with_roots(roots),
        ))
    }
}

#[cfg(test)]
mod tests;
