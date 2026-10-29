//! The provider registry of search (`search://`) backends (#886).
//!
//! Stops hard-coding the execution of a `search://{base}?q=...` search into the single local
//! recursive-scan implementation
//! ([`SearchFileSystem`](crate::infrastructure::search_filesystem::SearchFileSystem)), and makes it
//! replaceable with the same shape as
//! [`ArchiveProvider`](crate::domain::archive_provider::ArchiveProvider): "one provider + one
//! registry line". Cloud-base search (#652), the Recycle Bin (#1586) and Everything (#651, via
//! [`SearchIndex`]) are plugged in as this implementation. Content search (#800) is not a separate
//! backend but an additional condition of the default scan.
//!
//! A backend declares the "base scheme it supports" and the "query conditions it supports" with
//! [`SearchBackendProvider::supports`] (capability declaration). The registry picks the first
//! backend that supports it by **first match** in registration order, and if none supports it, the
//! caller turns it into an explicit error. The default is the current recursive-scan backend,
//! which accepts any absolute local folder as the base.

use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::ListingSink;
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A provider of a search backend.
///
/// Each backend (recursive scan / Everything / content search / cloud …) implements this trait and
/// is registered in the registry that resolves the search scheme (`build_search_backends`). Adding
/// a new backend is completed with one implementation + one registration line.
///
/// The registry evaluates by **first match**, so put the more specialized backends first and the
/// generic fallback last.
pub trait SearchBackendProvider: Send + Sync {
    /// Whether this backend can handle the pair of base `base` and condition `query` (capability
    /// declaration).
    ///
    /// Both the "base scheme it supports" (the kind and absoluteness of `base`) and the "query
    /// conditions it supports" (the content of `query`) are judged here. The first backend that
    /// returns true is chosen.
    ///
    /// **It must not look at the authentication state.** If a cloud that is not signed in were made
    /// "unsupported", it would fall to the route where no backend matches (= "search is not
    /// available in this location"), which is a different explanation from the "please sign in"
    /// shown when the folder is opened directly. Authentication appears as the same error as
    /// ordinary navigation at the point where [`create`](Self::create) resolves the base file
    /// system.
    fn supports(&self, base: &VirtualPath, query: &SearchQuery) -> bool;

    /// Creates the search-result `FileSystem` for the base `base` and the condition `query`.
    /// The caller calls it only when [`supports`](Self::supports) is true.
    fn create(
        &self,
        base: &VirtualPath,
        query: &SearchQuery,
    ) -> Result<Arc<dyn FileSystem>, AppError>;
}

/// An external search index (Everything, #651).
///
/// It has the same shape as [`SearchableFileSystem`](crate::domain::file_system::SearchableFileSystem)
/// ("whether it can take it on" and "search and stream into a sink"), but **it is not a file
/// system** — the result rows are boundary paths of the local file system, and open, delete and
/// copy are delegated to the local file system. The index only answers quickly "which rows match
/// the condition" and does not hold the substance of the rows.
///
/// The judgment is split into two stages because the calling threads differ.
///
/// - [`supports_query`](Self::supports_query) is **static** and does not touch the external
///   process. It is called from `SearchBackendProvider::supports` (UI thread, first match of the
///   registry).
/// - [`covers`](Self::covers) and [`search`](Self::search) **make round trips with the external
///   process**. They are called only from the enumeration worker
///   (`SearchFileSystem::list_directory`). Everything's reply arrives at our own window via
///   `WM_COPYDATA`, so a message pump is needed, and running it on the UI thread would end up
///   dispatching unrelated messages too.
pub trait SearchIndex: Send + Sync {
    /// Whether the condition `query` can be expressed **exactly** in the index's syntax (a
    /// condition that cannot be expressed is not silently dropped; false is returned).
    ///
    /// If false, the registry moves on to the next backend (recursive scan). The base is not
    /// looked at — whether the base is in the index cannot be known without asking the external
    /// process, and that is the job of [`covers`](Self::covers).
    fn supports_query(&self, query: &SearchQuery) -> bool;

    /// Whether the index can answer right now for this base `base` (an absolute path at the file
    /// system boundary).
    ///
    /// False in any of these cases: the external process is not running, the base is not in the
    /// index (a drive or network path outside the index), or there is no reply by the deadline. The
    /// caller falls straight to the recursive scan — **the absence of an index does not change the
    /// result, only the speed**.
    ///
    /// When `cancel` is set, it may return false without waiting (the caller's scan returns
    /// `OperationCancelled` right after). The round trip to the external process can take several
    /// seconds until the deadline, so without looking here the cancellation would not take effect
    /// during that time.
    fn covers(&self, base: &Path, cancel: Option<&AtomicBool>) -> bool;

    /// Searches under `base` with the index and streams the matching rows into `sink`.
    ///
    /// The contract is the same as [`SearchableFileSystem::search`]: push page by page and watch
    /// for cancellation; the `path` of a row is an absolute path that can be handed to the local
    /// file system as is; `relative_dir` is the location as seen from the base (`None` directly
    /// under the origin). The final judgment of metadata conditions is done by the caller, so it is
    /// enough to narrow down as far as the index can. The caller calls it only when
    /// [`covers`](Self::covers) is true.
    ///
    /// If the reply breaks off midway, return `Err`. Rows have already been streamed, so the caller
    /// shows it as an error instead of falling back to a scan (falling back would show the same
    /// rows twice).
    ///
    /// [`SearchableFileSystem::search`]: crate::domain::file_system::SearchableFileSystem::search
    fn search(
        &self,
        base: &Path,
        query: &SearchQuery,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError>;
}

/// A shared switch for whether to use the external index (Everything) (#651).
///
/// Built like [`ExportFormatCell`](crate::domain::google_export::ExportFormatCell): it is written
/// with [`set`](Self::set) at startup and when settings are applied, and the search file system
/// reads it with [`is_enabled`](Self::is_enabled) at every enumeration
/// (`SearchStrategy::Index`) — it is not read in `EverythingSearchBackend::supports` (so that it
/// takes effect on tabs that are already open, in both the off → on and on → off directions). The
/// registry of search backends is built per tab, so **this handle** is passed instead of a value,
/// so that a settings change reaches all tabs without rebuilding.
///
/// [`Clone`] duplicates the handle that points at the same switch, not the value. The default is
/// **enabled**.
#[derive(Debug, Clone)]
pub struct SearchIndexToggle(Arc<AtomicBool>);

impl Default for SearchIndexToggle {
    fn default() -> Self {
        Self::new(true)
    }
}

impl SearchIndexToggle {
    pub fn new(enabled: bool) -> Self {
        Self(Arc::new(AtomicBool::new(enabled)))
    }

    pub fn is_enabled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// Called when settings are applied.
    pub fn set(&self, enabled: bool) {
        self.0.store(enabled, Ordering::Relaxed);
    }
}
