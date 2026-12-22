//! A generic file-system foundation common to the three simple REST services (Dropbox / Box /
//! Google Drive).
//!
//! In these clouds, delete/copy/move is a "count-based sequential loop with one request per
//! item", and even the all-page collection loop and the `ProgressInfo` construction agree
//! (established by the investigation of the parent #689). That common body is gathered into
//! [`RestCloudFileSystem`], and only the provider-specific points are split out into the
//! [`CloudProvider`] trait.
//!
//! - Static dispatch (generic `P: CloudProvider`). It is finally type-erased into
//!   `Arc<dyn FileSystem>`, so the wiring (`make_fs` of `scheme_provider`) is unchanged.
//! - The generic side handles the count-based cancel/progress loop, the all-page collection, the
//!   base fields (`auth_service` / `client` / `base_url`) and `get_token()`.
//! - **Conflict resolution for copy/move within the same account is also the responsibility of
//!   the generic side** (#1153). [`WritableFileSystem::supports_native_transfer`] defaults to
//!   `true`, so the job layer (`job_manager::jobs`) does not resolve it itself on this route and
//!   only passes a `ConflictResolver` to [`copy_items`](WritableFileSystem::copy_items) /
//!   [`move_items`](WritableFileSystem::move_items). Unless an item of the same name at the
//!   destination is detected here and `Overwrite` / `Skip` / `KeepBoth` / `Cancel` is honored,
//!   existing items are destroyed without confirmation (the same division of responsibility as
//!   `GraphFileSystem` / `WebDavFileSystem`).
//! - Each provider brings in its reader/writer through [`open_read`](CloudProvider::open_read) /
//!   [`open_write`](CloudProvider::open_write) (a thin bridge that reuses the common primitive
//!   [`spawn_streaming_download`](crate::infrastructure::cloud_primitives::spawn_streaming_download)).

use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, EmptyDirRemoval, ExportPlan, ExportableFileSystem, FileItem,
    FileSystem, FileType, ItemSubkind, ListingSink, NameEquivalence, NativeCopyOutcome,
    ProgressInfo, SearchableFileSystem, TimestampSupport, TransferDest, TrashRestoreOutcome,
    TrashedItem, WritableFileSystem, exists_from_lookup,
};
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::transfer_utils::check_cancellation;
use std::collections::HashMap;
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

/// The HTTP context passed around to each API method of the provider, for one operation's worth.
///
/// The token is obtained only once per operation and reused in the hot loop (each item of
/// delete/copy/move). `base_url` is the base URL of the API (additional URLs such as Dropbox's
/// content side are held by the provider itself).
/// A source of current access tokens that can be called from another thread (#3079): a route
/// that waits for the server bounds the token request too, so it runs it off the waiting thread.
pub type FreshToken = Arc<dyn Fn() -> Result<String, AppError> + Send + Sync>;

pub struct CloudHttp<'a> {
    pub client: &'a reqwest::Client,
    /// The client of the requests that carry an upload body (#3184).
    pub upload_client: &'a reqwest::Client,
    /// The client of the downloads and the heavy synchronous operations (#3184).
    pub transfer_client: &'a reqwest::Client,
    pub base_url: &'a str,
    pub token: &'a str,
}

/// The minimal interface of the provider-specific points that can be shared among the three
/// simple REST services.
///
/// The all-page collection loop, the count-based cancel/progress loop and the trait bridge are
/// implemented by [`RestCloudFileSystem`], so a provider only has to implement the unit
/// operations of "one page / one item" and a few policies (display names, derivation of the
/// duplicate destination, listing formatting, etc.).
pub trait CloudProvider: Send + Sync + Sized + 'static {
    /// Creates the default provider instance (containing the provider-specific settings).
    fn create() -> Self;

    /// Plugged in once by [`RestCloudFileSystem::new`], so a provider whose server refusal means
    /// "this token is dead" (one whose tokens never have a refresh token) can report it to
    /// [`AuthService::reject_unrenewable`] (#3187). The default does nothing.
    fn attach_auth(&mut self, _auth: &Arc<AuthService>) {}

    /// The base URL of the API (it becomes the base field of [`RestCloudFileSystem`]).
    fn base_url(&self) -> String;

    // ─── Data plane (unit operations of one page / one item) ──────────────────

    /// Fetches one page of the child items of the parent folder.
    ///
    /// If `cursor` is `None` it is the first page, and if `Some` it continues fetching. While the
    /// second element of the return value is `Some(cursor)`, the generic side comes to get the
    /// rest (`None` stops it). The differences among cursor+has_more / offset+total_count /
    /// pageToken are absorbed inside the provider.
    fn list_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent: &'a Path,
        cursor: Option<String>,
    ) -> impl Future<Output = Result<(Vec<FileItem>, Option<String>), AppError>> + Send + 'a;

    /// Whether server-side search (#1301) can take the `query` with `base` as the origin. The
    /// default is `false` (= a provider that does not implement a search API stays with the
    /// recursive traversal).
    ///
    /// **It also looks at `base`** because some providers' ability to search restricted to a
    /// subtree depends on the origin. Google Drive's `q` can only write `'{id}' in parents`
    /// (direct children only) and cannot restrict to a subtree — it holds as "no restriction
    /// needed" only when the origin is the drive root.
    ///
    /// For a condition it cannot express, return false (do not silently drop it). See
    /// [`SearchableFileSystem::supports_search`] for details.
    ///
    /// [`SearchableFileSystem::supports_search`]:
    ///     crate::domain::file_system::SearchableFileSystem::supports_search
    fn supports_search(&self, _base: &Path, _query: &SearchQuery) -> bool {
        false
    }

    /// Fetches one page of search results (#1301). The meaning of the cursor is the same as
    /// [`list_page`](Self::list_page).
    ///
    /// Called only for combinations for which [`supports_search`](Self::supports_search)
    /// returned true. The default is an error meaning "not implemented", and it is never called
    /// as long as `supports_search` is left false.
    fn search_page<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _base: &'a Path,
        _query: &'a SearchQuery,
        _cursor: Option<String>,
    ) -> impl Future<Output = Result<(Vec<FileItem>, Option<String>), AppError>> + Send + 'a {
        async { Err(AppError::Unsupported) }
    }

    /// Fetches the metadata of a single item.
    fn get_metadata<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> impl Future<Output = Result<FileItem, AppError>> + Send + 'a;

    /// Creates a folder named `name` directly under `parent_path` and returns the **real path /
    /// real id** (used as the parent of a cross-file-system copy).
    ///
    /// **The name is passed without being joined** (#1855). The flat-id kinds (Google Drive /
    /// Box) read `parent_path` as the parent id and put `name` into the body as is — splitting a
    /// joined spelling back apart with `Path::file_name()` / `Path::parent()` breaks the parent id
    /// for **names that contain `/` or `\`, which Drive allows**. The path-based kind (Dropbox)
    /// may join it to the parent's API path with `/`, as with [`create_file`](Self::create_file).
    fn create_dir<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        name: &'a str,
    ) -> impl Future<Output = Result<PathBuf, AppError>> + Send + 'a;

    /// Creates an empty file and returns its real path / real id.
    fn create_file<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        base_name: &'a str,
    ) -> impl Future<Output = Result<PathBuf, AppError>> + Send + 'a;

    /// Renames an item.
    ///
    /// `modified` is **the modification time the item had before the rename** (#1845). Some file
    /// systems treat a request carrying a name as an update and advance the modification time to
    /// the current time (measurement 2026-08-23: putting only `name` in Google Drive's
    /// `PATCH /files/{id}` makes `modifiedTime` the current time. Adding `modifiedTime` to the
    /// same body keeps it, and the round trips do not increase either). A rename on local, SFTP,
    /// FTP and WebDAV does not move the modification time, so **it is aligned here so that the
    /// result of the same operation does not split depending on the file system**. A provider
    /// whose [`timestamp_change_support`](Self::timestamp_change_support) is other than `None`
    /// must reflect this value (the same contract as `copy_one` / `move_one`).
    ///
    /// `None` is passed for a provider whose declaration is `None` (the caller skips the round
    /// trip for the source) and when the current value could not be read. **Do not fill it in
    /// with the current time or the like.**
    ///
    /// **It is also passed for folders** (unlike `copy_one` / `move_one`). A rename points at an
    /// existing actual item, so there is no problem of being unable to hold the destination's
    /// real id, and in measurement too, the `PATCH {name}` of a folder likewise advances the date
    /// and time, and adding `modifiedTime` keeps it.
    fn rename<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        target: &'a Path,
        new_name: &'a str,
        modified: Option<SystemTime>,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a;

    /// Whether [`delete_one`](Self::delete_one) permanently deletes without going through the
    /// server-side trash (#862).
    ///
    /// The default is `false` (= it may go to the trash). Only Google Drive's
    /// `DELETE /files/{id}` (which bypasses the trash) can be `true`; Box's
    /// `DELETE /files|folders/{id}` and Dropbox's `files/delete_v2` both go to the trash, so leave
    /// them at the default. This declaration reaches the UI as is, as
    /// [`WritableFileSystem::supports_permanent_delete`].
    ///
    /// [`WritableFileSystem::supports_permanent_delete`]:
    ///     crate::domain::file_system::WritableFileSystem::supports_permanent_delete
    fn deletes_permanently(&self) -> bool {
        false
    }

    /// Whether a normal deletion is sent to the server-side trash by [`trash_one`](Self::trash_one)
    /// and can be put back by [`untrash_one`](Self::untrash_one) (#2712). The default is `false`.
    ///
    /// If true, implement `trash_one` / `untrash_one`. A normal deletion uses `trash_one`, and a
    /// permanent deletion uses [`delete_one`](Self::delete_one).
    fn trashes_restorably(&self) -> bool {
        false
    }

    /// Sends a single item to the server-side trash (#2712). Implemented only by providers for
    /// which [`trashes_restorably`](Self::trashes_restorably) is true.
    ///
    /// `Some(key)` in the return value means "sent to the trash; it can be put back with
    /// [`untrash_one`](Self::untrash_one) using this key", and `None` means "sent to the trash but
    /// there is no key to put it back" (e.g. a Dropbox folder for which no note can be taken;
    /// #2751). Google Drive's ID does not change, so it returns the input path as is as the key.
    fn trash_one<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _path: &'a Path,
    ) -> impl Future<Output = Result<Option<PathBuf>, AppError>> + Send + 'a {
        std::future::ready(Err(
            crate::domain::file_system::unsupported_trash_restore_err(),
        ))
    }

    /// Puts a single item back from the server-side trash to its original place (#2712).
    ///
    /// `src` is the original path before deletion (used to check for a conflict at the original
    /// place before restoring), and `trash` is the key that [`trash_one`](Self::trash_one)
    /// returned.
    ///
    /// `cancel` is the cancellation that a provider making multiple round trips within one item
    /// (a Dropbox folder; #2751) looks at between round trips.
    fn untrash_one<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _src: &'a Path,
        _trash: &'a Path,
        _cancel: Option<&'a AtomicBool>,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a {
        std::future::ready(Err(
            crate::domain::file_system::unsupported_trash_restore_err(),
        ))
    }

    /// Deletes a single item.
    fn delete_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a;

    /// Removes one empty directory (#2029). The contract is the same as
    /// `WritableFileSystem::remove_empty_dir` — **it must be `Err` unless it is empty**. The
    /// default is "does not have it". A provider whose API has only recursive deletion does not
    /// override it (do not write an implementation that calls [`delete_one`](Self::delete_one)
    /// again).
    fn remove_empty_dir<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _path: &'a Path,
    ) -> impl Future<Output = Result<EmptyDirRemoval, AppError>> + Send + 'a {
        std::future::ready(Ok(EmptyDirRemoval::Unsupported))
    }

    /// Whether `remove_empty_dir` has a real primitive (#3404); see
    /// `WritableFileSystem::removes_empty_dirs`.
    fn removes_empty_dirs(&self) -> bool {
        false
    }

    /// Copies a single item under `dest_parent` (renaming it if `new_name` is given).
    ///
    /// `modified` is **the modification time of the source** (#1835). A server-side copy creates
    /// a new object, so unless it is specified the modification time becomes the copy time. A
    /// provider whose [`timestamp_change_support`](Self::timestamp_change_support) is other than
    /// `None` must **reflect this value as the modification time of the copy** — declaring "can
    /// be changed" with [`update_modified_time`] and yet silently getting the transfer time only
    /// on copy is a state where the declaration of the capability and the actual behavior split
    /// (the same form as #1828).
    ///
    /// `None` is passed for a provider whose declaration is `None` (the caller skips the round
    /// trip for the source) and when the source has no modification time / the fetch failed. **Do
    /// not fill it in with the current time or the like.**
    ///
    /// **Whether folders are passed is decided by the declaration of
    /// [`copies_folders`](Self::copies_folders).** To a provider that declares false, only files
    /// are always passed, and `modified` is always the date and time of a file.
    ///
    /// [`update_modified_time`]: Self::update_modified_time
    fn copy_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        modified: Option<SystemTime>,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a;

    /// Whether [`copy_one`](Self::copy_one) accepts folders (default `true`).
    ///
    /// If it returns false, the common layer replaces the copy of a folder with **creating the
    /// container ([`create_dir`](Self::create_dir)) + copying the items beneath it one by one**
    /// (#1844; the bytes stay on the server side). Measurement 2026-08-23: Google Drive's
    /// `POST /files/{id}/copy` rejects a folder with 403 `cannotCopyFile`. Box's
    /// `/folders/{id}/copy` and Dropbox's `files/copy_v2` accept it, so they stay at the default
    /// — **the default is `true`, so not having this body is itself a statement that "it
    /// accepts"**.
    ///
    /// **Move is not involved.** All three accept the move of a folder (for Google Drive, the
    /// PATCH that swaps the parent), so a folder is passed to [`move_one`](Self::move_one) as is.
    /// Lumping them together as "transfer" and replacing both would drop even the route that
    /// works into a form with many round trips.
    fn copies_folders(&self) -> bool {
        true
    }

    /// Moves a single item under `dest_parent` (renaming it if `new_name` is given).
    ///
    /// `new_name` is needed only when moving to a different name for "keep both" (#801). All
    /// three can specify even the name in a move with one request, so do not make it 2 round
    /// trips of move then rename.
    ///
    /// `modified` is **the modification time of the source** (#1835). A move itself is re-linking
    /// an existing object and does not move the date and time, but **a move accompanied by
    /// `new_name` is also a rename** — measurement 2026-08-23: Google Drive advances
    /// `modifiedTime` to the current time with a PATCH carrying `name`. Putting `modifiedTime` in
    /// the same request keeps it without adding round trips, so the contract is the same as
    /// `copy_one` (a provider whose
    /// [`timestamp_change_support`](Self::timestamp_change_support) is other than `None` must
    /// reflect this value).
    ///
    /// **When `new_name` is `None`, `None` is passed.** A move that does not change the name does
    /// not move the date and time, and the round trip to fetch the source is not needed either.
    fn move_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        modified: Option<SystemTime>,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a;

    /// Returns the item named `name` directly under `dir`, if there is one (conflict detection,
    /// #1153).
    ///
    /// In a native transfer (copy/move within the same account), **this is the only conflict
    /// decision point**. Because [`WritableFileSystem::supports_native_transfer`] defaults to
    /// `true`, a copy/move within the same account does not pass through the common layer's
    /// `cross_fs_copy_items` (= the place that asks about conflicts), and unless it is detected
    /// here, an existing item is overwritten / duplicated without confirmation.
    ///
    /// The role is the same as the synchronous [`resolve_existing`](Self::resolve_existing), but
    /// the key point is that this one **can be called from an asynchronous context**. The
    /// implementation of `resolve_existing` uses `block_on_async`, so it cannot be called from
    /// inside the `block_on_async` of `copy_items` (nesting hangs). A provider that has both
    /// should make `resolve_existing` a thin wrapper of this method, keeping the means of
    /// decision to one.
    ///
    /// A provider that cannot tell "does not exist" from "the fetch failed" may lean toward
    /// `Ok(None)` (the same treatment as [`FileSystem::exists`]). `name` is passed as the **real
    /// name** (a human-readable name, not an id, even for the flat-id kinds).
    ///
    /// [`WritableFileSystem::supports_native_transfer`]:
    ///     crate::domain::file_system::WritableFileSystem::supports_native_transfer
    fn find_existing<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        dir: &'a Path,
        name: &'a str,
    ) -> impl Future<Output = Result<Option<FileItem>, AppError>> + Send + 'a;

    /// The name-equivalence rule (the default is case-insensitive).
    ///
    /// The matching of [`find_existing`](Self::find_existing), the free-name check for "keep
    /// both", and the free-name check for the temporary name used for overwriting all share this
    /// declaration (#1153). If they drift apart, one side misses a conflict and fails with the
    /// API's 409 without showing a confirmation. It is also exposed as is as
    /// [`FileSystem::name_equivalence`] (#970).
    ///
    /// Dropbox is fine with the default `IgnoreCase`. Box does not distinguish diacritics either,
    /// so it is `IgnoreCaseAndAccents` (#1162). Google Drive can have names differing only in
    /// case (indeed, completely identical names) coexist in the same folder, so it returns
    /// `Exact`.
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::IgnoreCase
    }

    /// Whether `a` and `b` point at the same item (the default is path equality).
    ///
    /// Used in a "transfer to the same folder" to make sure the item of the same name found at
    /// the destination is not **the transfer source itself** (#1153). Mixing them up would delete
    /// the copy source in the overwrite's "delete the existing and then transfer". The flat-id
    /// kinds can have both the scheme-prefixed form (`box://{id}`) and a bare id mixed together,
    /// so override it.
    fn is_same_item(&self, a: &Path, b: &Path) -> bool {
        a == b
    }

    /// Rewrites the modification time. The default is [`AppError::Unsupported`] (#1846).
    ///
    /// Whether to implement it must be a **pair** with the declaration of
    /// [`timestamp_change_support`](Self::timestamp_change_support) (the same convention that
    /// [`ConnectionProvider`] adopted in #1828). The default is `Err` rather than `Ok(())` so that
    /// a provider that forgot the declaration / raised only the declaration does not return "it
    /// was changed but the value has not changed" — the common layer decides whether to call by
    /// looking at the declaration, so being silently successful when the declaration and the
    /// implementation split is the most confusing.
    ///
    /// **For a provider that stays at the default, not having this body is itself a statement of
    /// "unsupported".** Leaving a request that has no effect on the destination even when sent as
    /// an implementation would produce "it shows success but nothing changes" on the day the
    /// declaration is raised (Box was one step away from that in #1846).
    ///
    /// [`ConnectionProvider`]: crate::domain::connection_provider::ConnectionProvider
    fn update_modified_time<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        _path: &'a Path,
        _mtime: SystemTime,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'a {
        std::future::ready(Err(AppError::Unsupported))
    }

    // ─── I/O (bridge to the provider's thin reader/writer) ────────────────────

    /// Returns a streaming reader for download.
    fn open_read(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError>;

    /// If the item is written out after conversion, its plan (#1874). **An item that can be
    /// carried as is gets `None`**.
    ///
    /// The default is `None` (= no item is converted). Only Google Drive actually returns one,
    /// mapping the native formats (`application/vnd.google-apps.*`) to the `export` format and a
    /// name with an extension. It adds no round trip — the material is only the values that the
    /// listing / `get_item` already returned.
    ///
    /// **Implement it as a pair with [`open_export`](Self::open_export).** A provider that
    /// returns a plan but cannot open it ends up failing after changing the destination's name
    /// (the flip side of #1846's "the declaration and the implementation split"). The default
    /// `open_export` returns `Err` so that such a mix-up is not silently let through.
    fn export_plan(&self, _name: &str, _subkind: Option<ItemSubkind>) -> Option<ExportPlan> {
        None
    }

    /// Opens the body according to the plan that [`export_plan`](Self::export_plan) returned
    /// (#1874).
    ///
    /// The `Option<u64>` in the return value is the actual number of bytes the response claimed
    /// (`Content-Length`). If it cannot be obtained, `None` — **do not fill it in with the
    /// listing's `size`** (for Drive's native formats the orders of magnitude differ).
    ///
    /// `fresh_token` answers a current access token. A route that waits for the server to
    /// prepare the content (Google Vids, #3079) can outlive the token in `http`, whose remaining
    /// lifetime is only guaranteed down to the refresh margin, so it asks for one per request.
    fn open_export(
        &self,
        _http: &CloudHttp<'_>,
        _path: &Path,
        _plan: &ExportPlan,
        _cancelled: &dyn Fn() -> bool,
        _fresh_token: &FreshToken,
    ) -> Result<(Box<dyn Read + Send>, Option<u64>), AppError> {
        Err(AppError::Unsupported)
    }

    /// Returns a writer for upload.
    fn open_write(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError>;

    // ─── Policy hooks (defaults are Dropbox-style = hierarchical-path behavior) ───

    /// The **real name** of the transfer / deletion target. The hierarchical-path kinds use
    /// `path`, and the flat-id kinds use the `names[index]` the caller passed around (or the id
    /// if absent) (#467).
    ///
    /// Besides being the display name of the progress dialog, it is also the key of conflict
    /// detection passed to [`find_existing`](Self::find_existing) (#1153). That the fallback on
    /// routes without `names` is the id for the flat-id kinds is for display, and conflict
    /// detection in that case comes up empty (callers in real operation always pass the real
    /// name).
    fn item_name(&self, path: &Path, names: Option<&[String]>, index: usize) -> String;

    /// The destination folder of a duplicate (`duplicate_item`). The hierarchical path uses
    /// `src.parent()`, and the flat id uses the `dest_dir` the caller passes.
    fn duplicate_parent<'a>(&self, src: &'a Path, dest_dir: &'a Path) -> &'a Path;

    /// Listing formatting after all pages are collected (the default is no formatting). Dropbox
    /// sorts on the client side, folders first and then by name.
    fn finalize_listing(&self, _items: &mut Vec<FileItem>) {}

    /// Whether the actual item (real id) must be created before writing (default `false`). **The
    /// flat-id kinds (Box and Google Drive) are `true`** — for both, spelling `{parent}/{name}`
    /// yields only an invalid id.
    ///
    /// This declaration is used not only for the write procedure but also for deciding **whether
    /// a composed path can point at the destination**
    /// (`transfer_timestamps::dest_addressable_by_path`). If the spelling names only one of them,
    /// the other looks like it is on the "can be pointed at by path" side (the Issue of #1854
    /// started from this doc).
    fn requires_create_before_write(&self) -> bool {
        false
    }

    /// Whether `create_file` can guarantee that it does not change an existing actual item
    /// (default `false`). The meaning is the same as
    /// `WritableFileSystem::supports_exclusive_create`.
    fn supports_exclusive_create(&self) -> bool {
        false
    }

    /// Setting attributes (default `Ok(())` = ignored). A provider that does not support it
    /// returns `Err`.
    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Ok(())
    }

    /// The supported range of timestamp change (#939). The default is
    /// [`TimestampSupport::None`] (unsupported). Google Drive (a PATCH of `modifiedTime`) and Box
    /// (a PUT of `content_modified_at`, #1847) return `ModifiedOnly`. Used to control the
    /// activation of the date-and-time fields of the batch timestamp-change dialog.
    ///
    /// A provider that returns anything other than `None` must implement
    /// [`update_modified_time`](Self::update_modified_time) (#1846).
    /// **The criterion for the decision is not "does the API have an entry for writing" but "does
    /// the value this file system reads as the modification time move"** — even if there is an
    /// entry to write, if it is a different field from the one that is read, nothing changes from
    /// the user's point of view (Box's `content_modified_at` is exactly that; see below).
    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        crate::domain::file_system::TimestampSupport::None
    }

    /// Whether the modification time is **kept on the server side** across server-side copy,
    /// rename and move (default `false`; #1847).
    ///
    /// A provider for which this is `true` is not made to pay the round trip that fetches the
    /// source's modification time ([`RestCloudFileSystem::declared_metadata`]). It is not that
    /// there is nowhere to reflect it even if passed, but that **there is no need to pass it** —
    /// a copy inherits the original value, and the value does not move even with a request
    /// carrying a name, so `None` is passed to [`copy_one`](Self::copy_one) /
    /// [`move_one`](Self::move_one) / [`rename`](Self::rename).
    ///
    /// Note that this is a **separate axis** from
    /// [`timestamp_change_support`](Self::timestamp_change_support). That one is "can the date and
    /// time be changed explicitly", and this one is "does a transfer / rename break the date and
    /// time". For Box the former is `ModifiedOnly` and the latter is `true` (`content_modified_at`
    /// is inherited automatically on copy, and is also kept by `PUT {name}` /
    /// `PUT {parent,name}`; measurement 2026-08-24). For Google Drive the former is `ModifiedOnly`
    /// and the latter is `false` (a PATCH carrying `name` advances `modifiedTime` to the current
    /// time, so the value has to be put into the same body again; #1835 / #1845).
    ///
    /// **If it returns `true`, make it a pair including not carrying the date and time.** If only
    /// the declaration is raised while an implementation that carries it remains, `None` is sent
    /// as a result of skipping the round trip and the date and time disappears.
    fn server_side_ops_preserve_modified_time(&self) -> bool {
        false
    }

    /// Resolves the real id of the overwrite target (default `Ok(None)`). The flat-id kinds
    /// (Box / GD) override it using `fs`'s listing API.
    fn resolve_existing(
        &self,
        _fs: &RestCloudFileSystem<Self>,
        _dir: &Path,
        _name: &str,
    ) -> Result<Option<PathBuf>, AppError> {
        Ok(None)
    }

    /// See
    /// [`WritableFileSystem::resolve_existing_file`](crate::domain::file_system::WritableFileSystem::resolve_existing_file).
    /// Only a service where a file and a folder can share a name overrides it.
    fn resolve_existing_file(
        &self,
        _fs: &RestCloudFileSystem<Self>,
        _dir: &Path,
        _name: &str,
    ) -> Result<Option<PathBuf>, AppError> {
        Ok(None)
    }

    /// Completes the parent information of a `VirtualPath` (the default is pass-through). Box / GD
    /// override it via `fs`.
    fn resolve_virtual_path(
        &self,
        _fs: &RestCloudFileSystem<Self>,
        path: VirtualPath,
    ) -> VirtualPath {
        path
    }

    /// Whether this URL is an **opaque sharing link** (default: does not have the concept of a
    /// sharing link).
    ///
    /// **Call the same single decision as the domain side** (Dropbox uses
    /// [`VirtualPath::is_dropbox_sharing_url`]). Holding a separate one produces a mismatch where
    /// the file system throws a spelling that the domain reads as a "normal item" into sharing-link
    /// resolution (PR #1814 review P2).
    fn is_sharing_url(_url: &str) -> bool {
        false
    }

    /// Resolves a sharing link into the **canonical path** that this file system normally
    /// handles (#1806).
    ///
    /// The default is "cannot resolve". Only a provider for which [`Self::is_sharing_url`] returns
    /// true implements it.
    fn resolve_sharing_url<'a>(
        &'a self,
        _http: &'a CloudHttp<'a>,
        url: &'a str,
    ) -> impl Future<Output = Result<PathBuf, AppError>> + Send + 'a {
        async move { Err(AppError::UnsupportedUrl(url.to_string())) }
    }

    /// The Web URL for showing an item in the default browser (#858).
    ///
    /// The default is "nowhere to open". All three simple REST services implement this, and
    /// connect execution by Enter / double-click to showing it in the browser. None of the three
    /// has a direct link for desktop Office, so
    /// [`WebOpenableFileSystem::document_url`](crate::domain::file_system::WebOpenableFileSystem::document_url)
    /// stays at the default (`Err`), and execution always falls to this one.
    ///
    /// As with `resolve_existing`, a provider that needs an API round trip builds the HTTP
    /// context from `fs` and calls `block_on_async`.
    fn browser_url(
        &self,
        _fs: &RestCloudFileSystem<Self>,
        _path: &Path,
    ) -> Result<String, AppError> {
        Err(AppError::ExternalOpenUnavailable)
    }
}

/// The generic file system common to the three simple REST services. It delegates the
/// provider-specific points to [`CloudProvider`] and single-handedly takes on the page
/// collection loop, the count-based cancel/progress loop and the trait bridge.
pub struct RestCloudFileSystem<P: CloudProvider> {
    provider: P,
    auth_service: Arc<AuthService>,
    client: reqwest::Client,
    /// The client of the requests that carry an upload body (no `read_timeout`, #3184).
    upload_client: reqwest::Client,
    /// The client of the downloads and the heavy operations (connect limit only, #3184).
    transfer_client: reqwest::Client,
    base_url: String,
    /// The mapping from sharing-link URL → resolved canonical path (#1806).
    ///
    /// Only enumeration (the worker thread) fills it, and what reads it is
    /// [`FileSystem::resolve_canonical_path`] — it is a holding so that that function, called
    /// from the UI thread, does not pay a round trip (the same role as
    /// `GraphFileSystem::sharing_url_cache`).
    sharing_url_cache: RwLock<HashMap<String, String>>,
}

impl<P: CloudProvider> RestCloudFileSystem<P> {
    pub fn new(auth_service: Arc<AuthService>) -> Self {
        let mut provider = P::create();
        provider.attach_auth(&auth_service);
        let base_url = provider.base_url();
        Self {
            provider,
            auth_service,
            client: crate::infrastructure::http_client::cloud_api_client(),
            upload_client: crate::infrastructure::http_client::cloud_upload_client(),
            transfer_client: crate::infrastructure::http_client::cloud_transfer_client(),
            base_url,
            sharing_url_cache: RwLock::new(HashMap::new()),
        }
    }

    /// Replaces the base URL for tests (for the mock server).
    /// Used in the file-system-level tests of the flat-id providers (Box / GD).
    #[cfg(test)]
    pub(crate) fn with_base_url(mut self, url: &str) -> Self {
        self.base_url = url.to_string();
        self
    }

    /// Rebuilds both clients with shortened timeouts for tests (#3184).
    #[cfg(test)]
    pub(crate) fn with_http_timeouts(
        mut self,
        connect: std::time::Duration,
        idle: std::time::Duration,
    ) -> Self {
        self.client = crate::infrastructure::http_client::cloud_api_client_with(connect, idle);
        self.upload_client =
            crate::infrastructure::http_client::cloud_upload_client_with(connect, idle);
        self.transfer_client =
            crate::infrastructure::http_client::cloud_transfer_client_with(connect);
        self
    }

    pub(crate) fn get_token(&self) -> Result<String, AppError> {
        self.auth_service.get_access_token()
    }

    /// Plugs in provider-specific material **exactly once, right after construction** (#1885).
    ///
    /// [`CloudProvider::create`] takes no arguments — the material needed differs per provider,
    /// and listing it in the signature on the generic side would sprout arguments even on
    /// providers that do not use them. Once it is put into an `Arc<dyn FileSystem>` it cannot be
    /// touched mutably, so this is the only place it can be handed over.
    pub fn with_provider_setup(mut self, setup: impl FnOnce(&mut P)) -> Self {
        setup(&mut self.provider);
        self
    }

    /// For tests: mutably accesses the provider and swaps its specific fields (Dropbox's content
    /// URL, etc.) to the mock server.
    #[cfg(test)]
    pub(crate) fn provider_mut(&mut self) -> &mut P {
        &mut self.provider
    }

    /// Builds a [`CloudHttp`] for one operation. The caller holds `token`, and its borrow must
    /// outlive the http. It is also used so that a provider overriding `resolve_existing` /
    /// `resolve_virtual_path` can build the context from `fs`.
    pub(crate) fn http<'a>(&'a self, token: &'a str) -> CloudHttp<'a> {
        CloudHttp {
            client: &self.client,
            upload_client: &self.upload_client,
            transfer_client: &self.transfer_client,
            base_url: &self.base_url,
            token,
        }
    }

    /// Collects all pages into one listing and applies the provider's formatting.
    async fn list_all(
        &self,
        path: &Path,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<FileItem>, AppError> {
        let token = self.get_token()?;
        let http = self.http(&token);
        self.list_all_on(&http, path, cancellation_token).await
    }

    /// The body of [`list_all`](Self::list_all). The version that **enumerates with an
    /// already-built [`CloudHttp`]**.
    ///
    /// The hierarchy-preserving copy ([`copy_tree`](Self::copy_tree)) enumerates the contents
    /// from inside an asynchronous context that reuses one operation's worth of token, so
    /// re-obtaining the token here as `list_all` does would run extra fetches in proportion to
    /// tree depth × number of folders.
    ///
    /// **Cancellation is delivered down to the page boundary** (#1844 review P2). Enumerating one
    /// folder is not necessarily one round trip — Drive's `pageSize` is 1,000, so a folder with
    /// many children runs many continuation pages. If the caller (`copy_tree`) only looks once
    /// per child, **it does not return until that one enumeration finishes**, so the "Cancel"
    /// that was pressed gets no response in the progress dialog (the `collect_source_dir_times` of
    /// #1486 passes the token down to the batch boundary for the same reason). It is checked at
    /// the top of the loop, so it also takes effect **before fetching the first page**.
    async fn list_all_on(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<FileItem>, AppError> {
        // Resolving a sharing link is also a round trip, so **check for cancellation before that
        // too**. With only the check at the top of the loop, the contract below that "it also
        // takes effect before fetching the first page" (#1844 review P2) would break for the 2
        // round trips of resolution.
        if Self::is_cancelled(cancellation_token) {
            return Err(AppError::OperationCancelled);
        }
        // Enumerating a sharing link is **swapped for enumerating the canonical path** (#1806).
        // Once resolved, from then on it is exactly the same route as a normal item — the
        // children's paths, `join` / `parent`, download and search hold without a second,
        // sharing-link-only path space.
        let resolved = self.resolve_sharing_path(http, path).await?;
        let path = resolved.as_deref().unwrap_or(path);
        let mut all: Vec<FileItem> = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            if Self::is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            let (items, next) = self.provider.list_page(http, path, cursor.take()).await?;
            all.extend(items);
            match next {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        self.provider.finalize_listing(&mut all);
        Ok(all)
    }

    /// If it is a sharing link, resolves it to the canonical path and records the mapping in the
    /// cache (#1806).
    ///
    /// `None` if it is not a sharing link (= the caller uses the path it received as is).
    async fn resolve_sharing_path(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
    ) -> Result<Option<PathBuf>, AppError> {
        let url = path.to_string_lossy();
        if !P::is_sharing_url(url.as_ref()) {
            return Ok(None);
        }
        let canonical = self
            .provider
            .resolve_sharing_url(http, url.as_ref())
            .await?;
        if let Ok(mut cache) = self.sharing_url_cache.write() {
            cache.insert(url.into_owned(), canonical.to_string_lossy().into_owned());
        }
        Ok(Some(canonical))
    }

    fn is_cancelled(token: Option<&AtomicBool>) -> bool {
        token.map(|t| t.load(Ordering::Relaxed)).unwrap_or(false)
    }

    /// The return value is `(top-level items that could be deleted, result)` (#1764). Items are
    /// deleted one at a time, so **even if it fails midway, everything up to that point is
    /// deleted** — leaving via `?` would not convey the results, and although the actual items
    /// were deleted, nothing would be recorded in the history and the `Z` right after would undo
    /// the previous unrelated operation. It returns paths rather than a count because the
    /// consumers (narrowing the history, tag following) need **which ones were deleted**.
    ///
    /// If `permanent` is false and the provider is [`CloudProvider::trashes_restorably`], it uses
    /// `trash_one` (sent to the trash); otherwise `delete_one` (#2712).
    ///
    /// The second element of the return value is the restore keys in the same order as `deleted`
    /// (what `trash_one` returned). On the `delete_one` route (`permanent`, or a provider that is
    /// not `trashes_restorably`) it is always `None`.
    async fn delete_all(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        permanent: bool,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Vec<PathBuf>, Vec<Option<PathBuf>>, Result<(), AppError>) {
        let mut deleted: Vec<PathBuf> = Vec::new();
        let mut keys: Vec<Option<PathBuf>> = Vec::new();
        let result = async {
            let token = self.get_token()?;
            let http = self.http(&token);
            let total = paths.len();
            for (i, path) in paths.iter().enumerate() {
                if Self::is_cancelled(cancellation_token) {
                    return Err(AppError::OperationCancelled);
                }
                let key = if !permanent && self.provider.trashes_restorably() {
                    self.provider.trash_one(&http, path).await?
                } else {
                    self.provider.delete_one(&http, path).await?;
                    None
                };
                deleted.push(path.clone());
                keys.push(key);
                let name = self.provider.item_name(path, names, i);
                emit_progress(progress_callback, &name, i + 1, total);
            }
            Ok(())
        }
        .await;
        (deleted, keys, result)
    }

    /// The return value is a pair of **the dates and times of the containers reproduced** (#1854)
    /// and the result.
    ///
    /// **Even on failure, it returns what could be collected** (the same form as #1720). Even if
    /// it fails midway, the containers that were finished are already at the destination, so
    /// their dates and times can be aligned up to that point — folding into a `Result` would
    /// leave only the folders of a partially transferred tree at the transfer time.
    #[allow(clippy::too_many_arguments)]
    async fn copy_all(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        conflict: &mut crate::domain::job_ui::ConflictResolver<'_>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> CopyAllOutcome {
        let token = match self.get_token() {
            Ok(token) => token,
            // The token could not be obtained = not a single item has been carried.
            Err(e) => return (Vec::new(), Vec::new(), Err(e)),
        };
        let http = self.http(&token);
        let total = srcs.len();
        let mut ctx = CopyCtx {
            http: &http,
            // The running total of items finished at the destination (#1844). In hierarchy
            // preservation one top-level item creates several items, so it is something other than
            // "which item is being processed" (see the documentation of `emit_progress`).
            progress: CopyProgress {
                callback: progress_callback,
                processed: 0,
                total,
            },
            cancel: cancellation_token,
            reproduced: Vec::new(),
            dir_times: Vec::new(),
            visited: Vec::new(),
            server_copied: Vec::new(),
        };
        let result = async {
            for (i, src) in srcs.iter().enumerate() {
                if Self::is_cancelled(cancellation_token) {
                    return Err(AppError::OperationCancelled);
                }
                let name = self.provider.item_name(src, names, i);
                // The name it goes by at the destination (#1479). **Conflict detection also starts
                // from here** — searching by the source's name would ask about the presence of
                // `a.txt` when placing `2024_a.txt` in a flatten copy.
                let dest_name = crate::domain::file_system::dest_name_at(dest_names, i, &name);
                match self
                    .prepare_transfer(&http, conflict, src, &dest_name, dest)
                    .await?
                {
                    TransferPlan::Skip => continue,
                    TransferPlan::Send(new_name) => {
                        // Even without a "keep both" alias, rename it if the destination name
                        // differs from the source (#1479).
                        let new_name = new_name.or_else(|| {
                            crate::domain::file_system::dest_rename_at(dest_names, i, &name)
                        });
                        self.copy_item(&mut ctx, src, dest, new_name.as_deref(), &name)
                            .await?;
                        ctx.server_copied.push(src.clone());
                    }
                    TransferPlan::Replace { temp, existing } => {
                        // An overwrite is carried under a temporary name and set to the target name
                        // by the rename in cleanup. The **date and time taken before carrying**
                        // has to be brought through to `commit_replace`, so the value that
                        // `copy_item` actually carried is received as is (#1835).
                        let modified = self
                            .copy_item(&mut ctx, src, dest, Some(&temp), &name)
                            .await?;
                        self.commit_replace(&http, dest, &temp, &existing, &dest_name, modified)
                            .await?;
                        ctx.server_copied.push(src.clone());
                    }
                }
            }
            Ok(())
        }
        .await;
        (ctx.dir_times, ctx.server_copied, result)
    }

    /// The copy of one transfer item. For a provider that does not accept folders, the hierarchy
    /// is reproduced here (#1844).
    ///
    /// The return value is **the modification time actually carried to the copy**. The cleanup
    /// of an overwrite ([`commit_replace`]) needs it to carry the same value into the rename
    /// request — without passing it, "the same copy would give a different result depending on
    /// whether the destination has an item of the same name". For a folder it is always `None`
    /// (see below).
    ///
    /// `new_name` is **the name to re-assign** (the alias of "keep both", the temporary name of an
    /// overwrite), and if `None` the request does not change the name. `display_name` is the name
    /// shown in the progress dialog, received separately from `new_name` — an overwrite is
    /// carried under a temporary name (`a.txt.nextfiler-replacing`), so showing the spelling used
    /// for the transfer as is would display a name the user does not recognize.
    ///
    /// [`commit_replace`]: Self::commit_replace
    async fn copy_item(
        &self,
        ctx: &mut CopyCtx<'_>,
        src: &Path,
        dest_parent: &Path,
        new_name: Option<&str>,
        display_name: &str,
    ) -> Result<Option<SystemTime>, AppError> {
        let item = self.copy_source(ctx.http, src).await;
        let is_dir = item.as_ref().is_some_and(FileItem::is_dir);
        if is_dir && !self.provider.copies_folders() {
            self.copy_tree(
                ctx,
                src,
                dest_parent,
                // The name of the container is the **same spelling that conflict detection used**
                // (the alias if `new_name` is present, otherwise the name `item_name` returned).
                // If only here were pulled toward the real name derived from metadata, the name
                // `find_existing` saw and the name actually created would split.
                new_name.unwrap_or(display_name),
                display_name,
                // Not a value to **carry** to the container, but a value noted so that the job
                // layer writes it back later (#1854). Unlike `declared_modified` right below, it
                // does not go through [`needs_source_modified`](Self::needs_source_modified),
                // because what is being asked is different — that one is "do we carry the date
                // and time in the copy request", and this one is "when was this container's
                // source".
                item.as_ref().and_then(|i| i.last_modified),
            )
            .await?;
            return Ok(None);
        }
        // Not carrying a date and time for a folder is the convention of #1835 (the date and time
        // of a transferred folder is the job of #1486's `preserve_dir_timestamps`, and it is
        // intentionally left out because a server-side transfer cannot hold the destination's
        // real id).
        //
        // **This arm is hit by no test** (confirmed by mutation). The only folders that come here
        // are those of a provider with "`copies_folders()` true" and "declares a date and time",
        // and there is no such combination now. It is kept anyway because, for a folder that does
        // not go to the hierarchy reproduction above, **there is no other place that honors this
        // convention** — the same convention on the move side is in `source_modified`, and that
        // one is actually exercised by the "keep both" move of a folder.
        let modified = if is_dir {
            None
        } else {
            item.and_then(|i| i.last_modified)
        };
        self.provider
            .copy_one(ctx.http, src, dest_parent, new_name, modified)
            .await?;
        ctx.progress.advance(display_name);
        Ok(modified)
    }

    /// Reproduces a folder by **creating the container + copying the items beneath it one by
    /// one** (#1844).
    ///
    /// The bytes stay on the server side (the files beneath are duplicated with
    /// [`CloudProvider::copy_one`]), so it is faster than falling to the streaming route. The
    /// modification time of the files beneath **uses the value the enumeration returned as is**,
    /// so the contract of #1835 is met with zero round trips.
    ///
    /// **The created container itself is not given a modification time.** That is a separate
    /// matter handled by #1486's `preserve_dir_timestamps`, and restoring it here without looking
    /// at the setting would create exactly one route where the folder's date and time is restored
    /// even with the setting OFF. Instead of carrying it, `(real id, source's date and time)` is
    /// noted in [`CopyCtx::dir_times`] and **handed to the job layer, which looks at the
    /// setting** (#1854). The container's date and time advances when the items beneath are
    /// written, so even if it were carried right after creation, it would be erased anyway.
    ///
    /// [`CopyCtx::reproduced`] accumulates **the containers created by this operation**. It is
    /// **the termination condition for finishing a copy into one's own subtree**; without it,
    /// when `A` is copied to `A\sub`, the duplicate of `A` just created appears at the moment
    /// `sub` is enumerated and keeps growing without limit (by the app's convention, dropping a
    /// copy into one's own subtree is allowed — the self/child restriction of
    /// `domain::drop_target::evaluate_drop` is move-only). The flat-id kinds cannot hold
    /// containment of paths, so the form of rejecting at the entry point, as S3 does, cannot be
    /// taken. The matching goes through [`CloudProvider::is_same_item`] because `gdrive://{id}`
    /// and bare ids are mixed. The result is **a snapshot at the start**.
    ///
    /// Even if it fails midway, it **does not roll back**. It leaves the containers created and
    /// what could be carried, and returns the error — a deletion meant as cleanup would be an
    /// irreversible loss on a file system that does not go through a trash (Google Drive) (the
    /// same reason `commit_replace` does not delete the existing item until the transfer
    /// succeeds).
    async fn copy_tree(
        &self,
        ctx: &mut CopyCtx<'_>,
        src: &Path,
        dest_parent: &Path,
        dir_name: &str,
        display_name: &str,
        src_modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        // Cancellation is not checked here because **both entry points have just checked it** —
        // the top level at the head of the `copy_all` loop, the recursion in the child loop below.
        // Putting one more at the top would only add an arm that no mutation makes fail (we
        // actually mutated it to `if false &&` and confirmed that all tests stayed green). The
        // window **after** the container is created is checked by `list_all_on` at the page
        // boundary (review P2).
        ctx.visited.push(src.to_path_buf());
        let created = self
            .provider
            .create_dir(ctx.http, dest_parent, dir_name)
            .await?;
        ctx.reproduced.push(created.clone());
        // It is pushed right after the container is created, so **a parent always comes before its
        // children** (descending beneath happens after this).
        if let Some(modified) = src_modified {
            ctx.dir_times.push((created.clone(), modified));
        }
        ctx.progress.advance(display_name);

        for child in self.list_all_on(ctx.http, src, ctx.cancel).await? {
            if Self::is_cancelled(ctx.cancel) {
                return Err(AppError::OperationCancelled);
            }
            if ctx
                .reproduced
                .iter()
                .any(|c| self.provider.is_same_item(c, &child.path))
            {
                continue;
            }
            if child.is_dir() {
                // Skip it if it is about to descend into one's own ancestor (#1869). A shortcut
                // to a folder returns the children of its target, so descending into "a shortcut
                // to A" inside A would **keep creating folders in Drive without end**. The
                // container has already been created, so the entry of the cycle remains as one
                // empty folder for the shortcut.
                if ctx
                    .visited
                    .iter()
                    .any(|seen| self.provider.is_same_item(seen, &child.path))
                {
                    continue;
                }
                Box::pin(self.copy_tree(
                    ctx,
                    &child.path,
                    &created,
                    &child.name,
                    &child.name,
                    // Use the value the enumeration returned as is = no extra round trip to look up
                    // the source again (#1854).
                    child.last_modified,
                ))
                .await?;
                continue;
            }
            self.provider
                .copy_one(
                    ctx.http,
                    &child.path,
                    &created,
                    None,
                    self.declared_modified(&child),
                )
                .await?;
            ctx.progress.advance(&child.name);
        }
        ctx.visited.pop();
        Ok(())
    }

    /// Fetches the source's metadata for a copy (#1835 / #1844).
    ///
    /// There are two reasons to fetch, and **the condition is gathered into this one place** —
    /// scattering one of them to the callers would mean only one gets fixed on the day the
    /// declaration changes.
    ///
    /// 1. The **modification time** to carry over to the copy (#1835). Only for providers whose
    ///    declaration is other than `None`.
    /// 2. **Whether it is a folder** (#1844). For a provider whose
    ///    [`CloudProvider::copies_folders`] is false, the route itself changes depending on
    ///    whether it is a folder, so it is fetched even if no date and time is needed.
    ///
    /// **For now the two conditions line up on the same provider** (Google Drive, the only one
    /// whose `copies_folders()` is false, also declares `ModifiedOnly`), so looking at only one
    /// would not change the behavior. Both are written anyway so as **not to create an implicit
    /// link between declarations** — on the day a provider that makes `copies_folders()` false
    /// does not declare a date and time, the material for routing would silently disappear.
    ///
    /// For either reason it is **best effort**. If it cannot be fetched, it returns `None` and
    /// falls to [`CloudProvider::copy_one`] — it is off the mark to fail the transfer itself on
    /// the grounds that the material is incomplete when the bytes are about to be carried anyway
    /// (aligned with the treatment of `transfer_timestamps::apply_modified`). If it was a folder,
    /// the provider's API simply rejects it, so what breaks is **only the combination that was
    /// already broken**.
    async fn copy_source(&self, http: &CloudHttp<'_>, src: &Path) -> Option<FileItem> {
        // The condition on the date-and-time side is
        // [`needs_source_modified`](Self::needs_source_modified) (#1847). With
        // `accepts_timestamps()`, **even providers whose server keeps the date and time would be
        // made to pay the round trip** — Box has `copies_folders()` at the default `true`, so
        // this is the only decision.
        if !self.provider.copies_folders() || self.needs_source_modified() {
            return self.provider.get_metadata(http, src).await.ok();
        }
        None
    }

    /// Takes the modification time to carry to the copy from an item of a listing already in
    /// hand (#1844).
    ///
    /// No round trip is added (the value the enumeration returned is used as is), but **it is not
    /// passed to a provider that does not need the value** — the decision goes through the single
    /// [`needs_source_modified`](Self::needs_source_modified) (in addition to providers whose
    /// declaration is `None`, providers whose server keeps the date and time are also covered;
    /// #1847).
    fn declared_modified(&self, item: &FileItem) -> Option<SystemTime> {
        if !self.needs_source_modified() {
            return None;
        }
        item.last_modified
    }

    /// Takes the **modification time of the source file** to carry over to the move destination
    /// (#1835).
    ///
    /// A move itself is re-linking an existing object and does not move the date and time, but
    /// **a request carrying a name is also a rename** — the alias of "keep both" and the
    /// temporary name used by an overwrite are this. The streaming route
    /// (`cross_fs_copy_items`) started writing it back in #1827, but a transfer within the same
    /// account does not pass through there.
    ///
    /// **The copy side goes through [`copy_source`](Self::copy_source)** (#1844). That one also
    /// needs "whether it is a folder" in addition to the date and time, so its condition for
    /// looking at the declaration differs from here.
    ///
    /// It is fetched **only when the destination accepts a change of the date and time**. The
    /// decision looks at only the single [`accepts_timestamps`](Self::accepts_timestamps). A
    /// native transfer happens only within the same instance, so the source's and the
    /// destination's declarations are the same. The extra round trip also stays confined to
    /// providers that declared it.
    ///
    /// **Folders are excluded** (returns `None`). The modification time of a transferred folder
    /// is a separate matter handled by #1486's `preserve_dir_timestamps`, and it is
    /// intentionally left out because a server-side transfer cannot hold the destination's real
    /// id.
    ///
    /// **Best effort.** Even if the fetch fails, it returns `None` and the transfer continues —
    /// it is off the mark to fail the transfer itself on the grounds that the date-and-time
    /// material is incomplete when the bytes are about to be carried anyway (aligned with the
    /// treatment of `transfer_timestamps::apply_modified`).
    async fn source_modified(&self, http: &CloudHttp<'_>, src: &Path) -> Option<SystemTime> {
        let item = self.declared_metadata(http, src).await?;
        if item.is_dir() {
            return None;
        }
        item.last_modified
    }

    /// Checks whether one round trip may be paid for the modification time, and if so fetches the
    /// metadata (#1835 / #1845).
    ///
    /// A provider for which the round trip to collect the value would be wasted is turned away
    /// first by [`needs_source_modified`](Self::needs_source_modified). A fetch failure is `None`
    /// (best effort).
    async fn declared_metadata(&self, http: &CloudHttp<'_>, path: &Path) -> Option<FileItem> {
        if !self.needs_source_modified() {
            return None;
        }
        self.provider.get_metadata(http, path).await.ok()
    }

    /// Whether this provider **accepts** rewriting the modification time (#1835 / #1845 / #1844).
    ///
    /// **Make this the only arm that reads [`CloudProvider::timestamp_change_support`].** If the
    /// condition is scattered to the callers at every declaration, they drift apart on the day
    /// only one is fixed. Adding a check of the provider kind such as "is it Google Drive" here
    /// would split the same rule as `transfer_timestamps::dest_accepts_timestamps` into two
    /// places.
    ///
    /// **This is "can it write", not "should the value be collected"** (#1847). Since providers
    /// appeared for which the two do not coincide, the arms that collect the value
    /// ([`declared_metadata`] / [`declared_modified`] / [`copy_source`]) do not look here
    /// directly but go through [`needs_source_modified`].
    ///
    /// [`declared_metadata`]: Self::declared_metadata
    /// [`declared_modified`]: Self::declared_modified
    /// [`copy_source`]: Self::copy_source
    /// [`needs_source_modified`]: Self::needs_source_modified
    fn accepts_timestamps(&self) -> bool {
        self.provider.timestamp_change_support() != TimestampSupport::None
    }

    /// Whether it is **worth collecting** the source's modification time (#1847).
    ///
    /// Note that this is a **separate axis** from [`accepts_timestamps`](Self::accepts_timestamps).
    /// That one is "can the date and time be written", and this one is "is there a need to
    /// prepare the value for a transfer / rename". For a provider where
    /// [`CloudProvider::server_side_ops_preserve_modified_time`] is `true`, the server keeps the
    /// original value, so **it can write but need not collect** — Box, which returns `true`, is
    /// exactly this, and while its declaration stays `ModifiedOnly` it pays not a single round
    /// trip.
    ///
    /// **It must not be folded into the `accepts_timestamps` side.** That one is the declaration
    /// that the cross-file-system write-back (the same rule as
    /// `transfer_timestamps::dest_accepts_timestamps`) looks at, and it has to be `true` for Box
    /// too — the date and time of bytes carried from local can only be written back with
    /// `update_timestamps`, and closing that would make #1827 stop working for Box alone.
    ///
    /// **Every** arm that decides "whether to collect the value" goes through here (the round
    /// trip of [`declared_metadata`], [`declared_modified`], which carries a value already in
    /// hand, and the copy's [`copy_source`]).
    ///
    /// [`declared_metadata`]: Self::declared_metadata
    /// [`declared_modified`]: Self::declared_modified
    /// [`copy_source`]: Self::copy_source
    fn needs_source_modified(&self) -> bool {
        self.accepts_timestamps() && !self.provider.server_side_ops_preserve_modified_time()
    }

    /// Takes the modification time the item currently has, before a rename (#1845).
    ///
    /// Unlike [`source_modified`](Self::source_modified), **folders are also covered**. That one
    /// leaves folders out because a server-side transfer cannot hold the destination's real id,
    /// and a rename points at the existing actual item as is, so it has no such constraint.
    /// Measurement 2026-08-23: the `PATCH {name}` of a folder also advances `modifiedTime` to the
    /// current time, and putting `modifiedTime` in the same body kept it.
    async fn rename_modified(&self, http: &CloudHttp<'_>, target: &Path) -> Option<SystemTime> {
        self.declared_metadata(http, target).await?.last_modified
    }

    /// Goes through [`source_modified`](Self::source_modified) only when moving under another
    /// name (#1835).
    ///
    /// A move that does not change the name is only re-linking an existing object and does not
    /// move the date and time, so the round trip to fetch the source would be wasted. The line
    /// "**pay the cost only for operations that move the date and time**" is made a single place
    /// here rather than buried inside the arms of `move_all`.
    async fn renamed_move_modified(
        &self,
        http: &CloudHttp<'_>,
        src: &Path,
        new_name: &Option<String>,
    ) -> Option<SystemTime> {
        if new_name.is_none() {
            return None;
        }
        self.source_modified(http, src).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn move_all(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        conflict: &mut crate::domain::job_ui::ConflictResolver<'_>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let token = self.get_token()?;
        let http = self.http(&token);
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if Self::is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            let name = self.provider.item_name(src, names, i);
            // The name it goes by at the destination (#1479). The reason is the same as in
            // `copy_all`.
            let dest_name = crate::domain::file_system::dest_name_at(dest_names, i, &name);
            match self
                .prepare_transfer(&http, conflict, src, &dest_name, dest)
                .await?
            {
                TransferPlan::Skip => continue,
                TransferPlan::Send(new_name) => {
                    let new_name = new_name.or_else(|| {
                        crate::domain::file_system::dest_rename_at(dest_names, i, &name)
                    });
                    // **Fetch the source only for a move that changes the name** (#1835). Moving
                    // under another name for "keep both" is also a rename, and as it stands the
                    // date and time would advance to the transfer time. A move that does not
                    // change the name is only re-linking, so the date and time does not move and
                    // there is no reason to pay a round trip. The case where the name changes in
                    // a flatten move (#1479) has the same logic, so it is merged into this
                    // `new_name` decision.
                    let modified = self.renamed_move_modified(&http, src, &new_name).await;
                    self.provider
                        .move_one(&http, src, dest, new_name.as_deref(), modified)
                        .await?;
                }
                TransferPlan::Replace { temp, existing } => {
                    // An overwrite is carried under a temporary name = this is a rename too.
                    // Furthermore the rename in cleanup advances the date and time once more, so
                    // the **value taken before carrying** is brought through to `commit_replace`.
                    let modified = self.source_modified(&http, src).await;
                    self.provider
                        .move_one(&http, src, dest, Some(&temp), modified)
                        .await?;
                    self.commit_replace(&http, dest, &temp, &existing, &dest_name, modified)
                        .await?;
                }
            }
            emit_progress(progress_callback, &name, i + 1, total);
        }
        Ok(())
    }

    // ─── Conflict resolution (#1153) ──────────────────────────────────────────

    /// Detects an item of the same name at the destination and, following the user's choice,
    /// completes **the preparation up to just before the transfer**.
    ///
    /// What the returned [`TransferPlan::Send`] holds is the `new_name` passed to `copy_one` /
    /// `move_one` (`None` keeps the original name). An overwrite returns
    /// [`TransferPlan::Replace`] and **does not touch** the existing item yet (the cleanup is
    /// [`commit_replace`](Self::commit_replace)).
    async fn prepare_transfer(
        &self,
        http: &CloudHttp<'_>,
        conflict: &mut crate::domain::job_ui::ConflictResolver<'_>,
        src: &Path,
        name: &str,
        dest: &Path,
    ) -> Result<TransferPlan, AppError> {
        use crate::domain::job_ui::ConflictResolution;

        let Some(existing) = self.provider.find_existing(http, dest, name).await? else {
            return Ok(TransferPlan::Send(None));
        };
        // If the "existing" item that was found is the transfer source itself, that is a transfer
        // into the same folder = a combination where nothing happens, so skip it. If we asked here
        // and proceeded to overwrite, the cleanup of the overwrite would **delete the copy
        // source** (Google Drive's deletion does not go through the trash, so it cannot be
        // undone).
        //
        // The UI-side no-op guard (`domain::drop_target::is_redundant_transfer`) compares
        // `src.parent()` with the destination, so it lets the flat-id kinds (Box / Google Drive),
        // whose parent cannot be derived from the path, slip through. In other words this is the
        // last bastion.
        if self.provider.is_same_item(src, &existing.path) {
            return Ok(TransferPlan::Skip);
        }
        // Fetched **only when asking** (#801): after an "All …" choice is settled, the round trip for
        // the comparison material would be wasted for every item. It leans toward the empty side so
        // that it can ask with only the name even if the fetch fails.
        let source = if conflict.needs_conflict_info() {
            self.provider.get_metadata(http, src).await.ok()
        } else {
            None
        };
        let info = Self::conflict_info_for(conflict, source.as_ref(), name, &existing);
        match conflict.resolve(&info) {
            ConflictResolution::Overwrite => {
                // None of the three simple REST services has a specification equivalent to Graph's
                // `@microsoft.graph.conflictBehavior=replace` (Dropbox's copy_v2 / move_v2 have
                // only `autorename`, Box's copy gives 409, and Google Drive allows the same name
                // and creates a duplicate). An overwrite is realized in 3 steps: "transfer under a
                // temporary name → delete the existing item → rename to the target name".
                //
                // **Only a file replaces a file** (#3423). With a folder on either side, step 2 would
                // delete an item the answer was not about: a file for a folder that merely has its
                // name, or an existing folder along with its contents (Explorer and the
                // cross-file-system copy merge there). Both stay, the item is listed with the
                // reason, and the transfer goes on (the owner's decision, the same as #3409).
                //
                // A source whose kind cannot be read stops the transfer instead of being taken for
                // a file.
                let source_is_dir = match &source {
                    Some(item) => item.is_dir(),
                    None => self.provider.get_metadata(http, src).await?.is_dir(),
                };
                if source_is_dir || existing.is_dir() {
                    conflict.refuse_overwrite(src, name, source_is_dir, existing.is_dir());
                    return Ok(TransferPlan::Skip);
                }
                Ok(TransferPlan::Replace {
                    temp: self.replacement_name(http, dest, name).await?,
                    existing: existing.path,
                })
            }
            ConflictResolution::KeepBoth => Ok(TransferPlan::Send(Some(
                self.keep_both_name(http, dest, name).await?,
            ))),
            ConflictResolution::Skip => Ok(TransferPlan::Skip),
            ConflictResolution::Cancel => Err(AppError::OperationCancelled),
        }
    }

    /// Builds the comparison material handed to the conflict dialog (#801).
    ///
    /// The destination side has already been obtained by conflict detection, and `source` is what the
    /// caller fetched for the copy source (`None` when it could not). When nothing is asked
    /// ([`ConflictResolver::needs_conflict_info`](crate::domain::job_ui::ConflictResolver::needs_conflict_info)),
    /// only the name is needed.
    fn conflict_info_for(
        conflict: &crate::domain::job_ui::ConflictResolver<'_>,
        source: Option<&FileItem>,
        name: &str,
        existing: &FileItem,
    ) -> crate::domain::job_ui::ConflictInfo {
        use crate::domain::job_ui::{ConflictInfo, ConflictSide};
        if !conflict.needs_conflict_info() {
            return ConflictInfo::named(name);
        }
        ConflictInfo::new(
            name,
            source.map(ConflictSide::of).unwrap_or_default(),
            ConflictSide::of(existing),
        )
        // `find_existing` looks up by folding with the provider's `name_equivalence`, so the
        // actual spelling of `existing` can differ from `name` (Box's `Test.txt` ↔ `tèst.txt`
        // #1186). What gets deleted by an overwrite is `existing`, so its real name is attached.
        .with_dest_name(&existing.name)
    }

    /// Cleanup of an overwrite: sets the new actual item placed under the temporary name to the
    /// target name (#1153).
    ///
    /// **The existing item is deleted only after reaching here** — deleting it before the
    /// transfer would lose only the existing item if the transfer fails because of expired
    /// authentication, a network failure, quota, etc. (Google Drive's deletion does not go
    /// through the trash, so it cannot be undone). Approving an overwrite is not approving "it
    /// may vanish if the transfer fails".
    ///
    /// Even if it fails midway, **an actual item remains at every stage**: if the deletion fails,
    /// both the new and the old remain, and if the rename fails, the new actual item remains
    /// under the temporary name. Either way the error is returned and conveyed to the caller.
    ///
    /// The actual item is looked up again from the temporary name because `copy_one` / `move_one`
    /// do not return the path / id of the product (it cannot be composed for the flat-id kinds).
    /// `temp` is unique at the destination, so no mix-up occurs.
    ///
    /// `modified` is **the modification time of the source** (#1835). The last rename is a
    /// request carrying a name, so without passing it the date and time aligned by the transfer
    /// would be advanced to the current time here — "the same copy would give a different result
    /// depending on whether the destination has an item of the same name".
    /// [`CloudProvider::rename`] carries it in the same request, so no round trip is added
    /// (before #1845 it was 2 round trips, firing `update_modified_time` after the rename).
    ///
    /// **`modified` must be one taken before the transfer.** "It is enough to observe the actual
    /// item sitting right before the rename" **does not hold for a move** — for a move under the
    /// temporary name, `move_one` puts `name` in the same PATCH, so **the date and time is
    /// already gone at the moment the carrying finishes** (measurement: on a real account, an
    /// overwrite move ended up with the transfer time. A mock returns the date and time it wrote
    /// itself, so this discrepancy cannot arise in principle). Do not confuse it with the fact
    /// that a move by itself keeps the date and time (a PATCH that only re-links the parent).
    async fn commit_replace(
        &self,
        http: &CloudHttp<'_>,
        dest: &Path,
        temp: &str,
        existing: &Path,
        name: &str,
        modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let placed = self
            .provider
            .find_existing(http, dest, temp)
            .await?
            .ok_or_else(|| AppError::PathNotFound(temp.to_string()))?;
        self.provider.delete_one(http, existing).await?;
        self.provider
            .rename(http, &placed.path, name, modified)
            .await?;
        Ok(())
    }

    /// Resolves the destination name used for "keep both" (#801).
    ///
    /// The naming rule (`foo.txt` → `foo~1.txt`) uses the single source of
    /// `application::unique_name`, so that the same name comes out as in a cross-file-system
    /// copy.
    async fn keep_both_name(
        &self,
        http: &CloudHttp<'_>,
        dest: &Path,
        name: &str,
    ) -> Result<String, AppError> {
        let taken = self.taken_names(http, dest).await?;
        let equivalence = self.provider.name_equivalence();
        Ok(crate::application::unique_name::resolve_duplicate_name(
            name,
            |candidate| taken.contains(&equivalence.name_key(candidate)),
        ))
    }

    /// Resolves the destination name used temporarily for an overwrite (#1153).
    ///
    /// `foo.txt` → `foo.txt.nextfiler-replacing` (if taken, it goes on to ` (2)` …). It is given
    /// a name from which one can tell what it is even if seen, because if it fails before the
    /// rename it remains under this name.
    async fn replacement_name(
        &self,
        http: &CloudHttp<'_>,
        dest: &Path,
        name: &str,
    ) -> Result<String, AppError> {
        let taken = self.taken_names(http, dest).await?;
        let equivalence = self.provider.name_equivalence();
        Ok(crate::application::unique_name::resolve_unique_name(
            &format!("{}{}", name, REPLACING_SUFFIX),
            |candidate| taken.contains(&equivalence.name_key(candidate)),
        ))
    }

    /// Collects the names directly under the destination folder as a set normalized by the file
    /// system's name-equivalence rule.
    ///
    /// The synchronous `name_exists` cannot be used for the decision (this is an asynchronous
    /// context, and nesting `block_on_async` hangs), so the destination folder is enumerated
    /// exactly once.
    async fn taken_names(
        &self,
        http: &CloudHttp<'_>,
        dir: &Path,
    ) -> Result<std::collections::HashSet<String>, AppError> {
        let equivalence = self.provider.name_equivalence();
        let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut cursor: Option<String> = None;
        loop {
            let (items, next) = self.provider.list_page(http, dir, cursor.take()).await?;
            taken.extend(
                items
                    .into_iter()
                    .map(|item| equivalence.name_key(&item.name)),
            );
            match next {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        Ok(taken)
    }
}

/// The suffix of the name given temporarily for an overwrite
/// ([`RestCloudFileSystem::replacement_name`]).
const REPLACING_SUFFIX: &str = ".nextfiler-replacing";

/// Builds a [`ProgressInfo`] and passes it to the progress callback (count-based, bytes are 0).
///
/// `processed` is **the running total of items finished being processed at the destination**,
/// counted by the caller (#1844). It does not take "which item it is" and add `+ 1` inside
/// because the hierarchy-preserving copy ([`RestCloudFileSystem::copy_tree`]) creates several
/// items within one top-level item — if it were fixed to `index + 1` here, the copy of one folder
/// would stay at `processed_items == 0` to the end, and **the progress dialog would not appear
/// until the end** (the display condition is `processed_items > 0 || total_bytes > 0`, and a
/// server-side transfer has no bytes).
fn emit_progress(
    callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    name: &str,
    processed: usize,
    total: usize,
) {
    if let Some(cb) = callback {
        cb(ProgressInfo {
            total_items: total,
            processed_items: processed,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: name.to_string(),
            byte_scope: ByteProgressScope::Item,
        });
    }
}

/// The coordinates of progress during a copy (#1844).
///
/// `total` stays the top-level count, and `processed` counts **the items created at the
/// destination**. In hierarchy preservation one top-level item creates several items — the
/// container and those beneath it — so `processed` can exceed `total`, but this is the same way
/// of counting that the streaming route already takes (`job_manager::copy_one_item` advances
/// `processed_items` for each file beneath). Knowing the total of the tree beforehand would
/// require enumerating everything beneath one extra time, and that would be the highest cost in
/// a copy within the same account.
struct CopyProgress<'a> {
    callback: Option<&'a (dyn Fn(ProgressInfo) + Send + Sync)>,
    processed: usize,
    total: usize,
}

/// The context for one copy operation (#1844).
///
/// Hierarchy preservation recurses as deep as the tree, so what is passed around is **gathered
/// into one to keep the recursive calls short**.
struct CopyCtx<'a> {
    /// The HTTP context that reuses the token obtained once per operation.
    http: &'a CloudHttp<'a>,
    progress: CopyProgress<'a>,
    cancel: Option<&'a AtomicBool>,
    /// The containers created by this operation (the termination condition of
    /// [`RestCloudFileSystem::copy_tree`]).
    ///
    /// **It keeps accumulating across top-level items.** What goes in here is only the actual
    /// items this operation newly created, and items that existed before the transfer started
    /// never match — that is, the rule "carry a snapshot at the start" is kept as is even when
    /// the selection has several items.
    reproduced: Vec<PathBuf>,
    /// The `(real id, source's modification time)` of the containers created (#1854). **A parent
    /// always comes before its children** (because the container is created before descending
    /// beneath).
    ///
    /// It only accumulates and **does not write back here**. What writes back is the job layer,
    /// which looks at the setting `file_operations.preserve_dir_timestamps`, and this value is
    /// handed there as [`NativeCopyOutcome::reproduced_dir_times`]. No round trip is added — it
    /// uses the metadata that was fetched anyway to create the container and the values returned
    /// by the enumeration of the items beneath.
    ///
    /// [`NativeCopyOutcome::reproduced_dir_times`]:
    ///     crate::domain::file_system::NativeCopyOutcome::reproduced_dir_times
    dir_times: Vec<(PathBuf, SystemTime)>,
    /// **The ancestors of the route currently being descended** (the cycle guard of
    /// [`RestCloudFileSystem::copy_tree`], #1869).
    ///
    /// [`reproduced`](Self::reproduced) is not enough. What goes in that one is only the actual
    /// items *this operation created*, and **a cycle that already exists** — the form where
    /// folder A contains a shortcut pointing at A — matches none of them. The flat-id kinds
    /// cannot hold containment, so they cannot reject at the entry point "whether the destination
    /// is beneath the source" as S3 does (#1844). So the ancestors are noted and, **if it is
    /// about to descend into one's own ancestor**, it is skipped.
    ///
    /// **Pop it when the descent is finished** (a stack). If "the places descended into even once
    /// in this operation" were left piled up, it would also skip branches that are not cycles —
    /// when under A there are Z (with Y further beneath) and a shortcut to Z, by the time the
    /// shortcut side is descended into, Y is already on the list and **the contents are missing
    /// entirely**. The result of skipping is merely "not copied" and **is not an error**, so it
    /// goes missing silently.
    ///
    /// An arm that returns `?` midway does not pop. Beyond that the operation itself ends (the
    /// `copy_all` loop also leaves via `?`), so no one looks at the note even if it remains.
    visited: Vec<PathBuf>,
    /// The sources of the top-level items that were actually sent (items skipped due to a
    /// conflict do not go in; #1387). Even if it becomes `Err` midway, what was done up to then
    /// is kept and returned.
    server_copied: Vec<PathBuf>,
}

/// The return value of [`RestCloudFileSystem::copy_all`]. The `(real id, source's date and time)`
/// of the containers reproduced, the sources of the top-level items actually sent, and the result.
type CopyAllOutcome = (
    Vec<(PathBuf, SystemTime)>,
    Vec<PathBuf>,
    Result<(), AppError>,
);

impl CopyProgress<'_> {
    /// Advances by one item and reports.
    fn advance(&mut self, name: &str) {
        self.processed += 1;
        emit_progress(self.callback, name, self.processed, self.total);
    }
}

/// How to send one transfer after looking at the same name at the destination (the conclusion of
/// [`RestCloudFileSystem::prepare_transfer`]).
enum TransferPlan {
    /// It may be transferred. `Some(name)` is the alias decided with "keep both" (#801).
    Send(Option<String>),
    /// Overwrite. First transfer under the name `temp`, and on success delete `existing` with
    /// [`commit_replace`](RestCloudFileSystem::commit_replace) and rename to the target name.
    /// **At this point the existing item has not been touched yet** (#1153).
    Replace { temp: String, existing: PathBuf },
    /// Leave this item (`Skip`, or an overwrite refused because a folder is involved, #3423).
    Skip,
}

// ─── FileSystem trait implementation ──────────────────────────────────────────

impl<P: CloudProvider> FileSystem for RestCloudFileSystem<P> {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        // Before the access token, whose refresh is a request too, and again whatever the outcome: a
        // canceled listing hands nothing on, and its failure (the timeout of a server that stopped
        // answering, for example) is not an error to show (#3474).
        check_cancellation(cancel)?;
        let listed = block_on_async(self.list_all(path, cancel));
        check_cancellation(cancel)?;
        sink.push_batch(listed??);
        Ok(())
    }

    /// Sharing link → resolved canonical path (#1806). **It only consults the cache and makes no
    /// round trip.**
    ///
    /// The caller is `SharingUrlResolver` — the confirmation point of navigation, which runs on
    /// the UI thread. If the API were hit here, the network would stall the UI on every "Up" or
    /// history move (#881 / #1192). Only enumeration ([`Self::resolve_sharing_path`]) fills the
    /// cache, and it is not filled when the listing fails — in that case the value stays as the
    /// sharing link, but `parent()` / `join()` treat it as an opaque locator, so nothing breaks
    /// (#1796 / #1808).
    fn resolve_canonical_path(&self, path: &Path) -> Option<PathBuf> {
        let url = path.to_string_lossy();
        if !P::is_sharing_url(url.as_ref()) {
            return None;
        }
        self.sharing_url_cache
            .read()
            .ok()
            .and_then(|cache| cache.get(url.as_ref()).map(PathBuf::from))
    }

    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    /// Does not fold a `get_metadata` failure into "does not exist" (#2139). "Does not exist" is
    /// mapped to `PathNotFound` by each provider (Google Drive: the 404 of `fetch_drive_file` and
    /// the in-trash `trashed: true` of `get_metadata` (#2165); Dropbox: 409 `path/not_found`; Box:
    /// the 404 `item_not_found` of every family), so only that gives `Ok(false)`.
    /// A token-fetch failure, a network drop and expired authentication are raised as `Err` as
    /// they are.
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        exists_from_lookup(block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            self.provider.get_metadata(&http, path).await
        })?)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// **The spelling of a boundary path is not a display name**, so it declares that it cannot
    /// give a name (#1791).
    ///
    /// The paths this foundation receives are of 2 kinds, and neither is in a showable form —
    /// the flat-ID clouds (Google Drive / Box) have the **bare id** that `to_fs_path()` returns,
    /// and the hierarchical-URL cloud (Dropbox) has a URL whose segments are each
    /// **percent-encoded**. The trait's default implementation (`Path::file_name()`) returns
    /// either as is, and the tab shows `%E6%97%A5%E6%9C%AC%E8%AA%9E` or `0`.
    ///
    /// It is the domain side that holds the real name, and `VirtualPath::file_name()` can already
    /// return both the display names of the id chain and the decoded segments. Returning `None`
    /// and **dropping the caller down to that** closes off, at once, every service that rides on
    /// this foundation (including those to be added from now on).
    fn get_display_name(&self, _path: &Path) -> Option<String> {
        None
    }

    /// The name-equivalence rule exposes the provider's declaration as is (#970 / #1153). Conflict
    /// detection and unique-name resolution also look at the same declaration, so the decision
    /// never disagrees with this.
    fn name_equivalence(&self) -> NameEquivalence {
        self.provider.name_equivalence()
    }

    /// The same ID can be spelled with and without the scheme. No round trip.
    fn aliases_same_entry(&self, a: &Path, b: &Path) -> Result<bool, AppError> {
        Ok(self.provider.is_same_item(a, b))
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            self.provider.get_metadata(&http, path).await
        })?
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
        let token = self.get_token()?;
        let http = self.http(&token);
        self.provider.open_read(&http, path)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    /// Supports converted export of items that have no body bytes (#1874). Whether to actually
    /// convert is decided per item by the provider's [`CloudProvider::export_plan`], and
    /// Dropbox / Box always return `None` (= every item is carried as is).
    ///
    /// The declaration of the capability is not split per provider so as **not to create a second
    /// spelling that returns the same answer** (#1842). "Might this file system convert?" is
    /// merely the answer gathered from "does this item have a plan?" over all items, and the
    /// latter is the single source.
    fn as_exportable(&self) -> Option<&dyn crate::domain::file_system::ExportableFileSystem> {
        Some(self)
    }

    /// Supports server-side search (#1301). Whether it actually takes it depends on the
    /// provider's [`CloudProvider::supports_search`], and if false the caller falls to the
    /// recursive traversal.
    fn as_searchable(&self) -> Option<&dyn SearchableFileSystem> {
        Some(self)
    }

    /// Instead of being directly executable in the OS shell, supports external open via the
    /// browser (#858). Whether a URL can actually be produced depends on the provider's
    /// [`CloudProvider::browser_url`], and if it cannot, a notice that "there is nowhere to open"
    /// is given at execution time.
    fn as_web_openable(&self) -> Option<&dyn crate::domain::file_system::WebOpenableFileSystem> {
        Some(self)
    }

    fn resolve_virtual_path(&self, path: VirtualPath) -> VirtualPath {
        self.provider.resolve_virtual_path(self, path)
    }
}

// ─── WebOpenableFileSystem trait implementation (#858) ────────────────────────

impl<P: CloudProvider> crate::domain::file_system::WebOpenableFileSystem
    for RestCloudFileSystem<P>
{
    fn browser_url(&self, path: &Path) -> Result<String, AppError> {
        self.provider.browser_url(self, path)
    }
}

// ─── ExportableFileSystem trait implementation (#1874) ────────────────────────

impl<P: CloudProvider> ExportableFileSystem for RestCloudFileSystem<P> {
    /// A pure mapping with no round trip. It does not even take a token — `export_plan` is
    /// called by `copy_one_item` for every file, so touching authentication here would put that
    /// wait **even on files that are not subject to conversion**.
    fn export_plan(&self, name: &str, subkind: Option<ItemSubkind>) -> Option<ExportPlan> {
        self.provider.export_plan(name, subkind)
    }

    fn open_export(
        &self,
        path: &Path,
        plan: &ExportPlan,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Box<dyn Read + Send>, Option<u64>), AppError> {
        // A route that waits for the server (Google Vids, #3079) takes **every** token from
        // `fresh_token` inside its own bounded wait — a refresh due right at the start would
        // otherwise hold the call past its cancellation (PR#3189 review P2). Its `http` carries
        // no token; the provider must not send one from it.
        let token = match plan.route {
            crate::domain::file_system::ExportRoute::Export => self.get_token()?,
            crate::domain::file_system::ExportRoute::Download => String::new(),
        };
        let http = self.http(&token);
        // The same source as `get_token`, owned so that it can run on another thread.
        let auth = self.auth_service.clone();
        let fresh_token: FreshToken = Arc::new(move || auth.get_access_token());
        self.provider
            .open_export(&http, path, plan, cancelled, &fresh_token)
    }
}

// ─── SearchableFileSystem trait implementation (#1301) ────────────────────────

impl<P: CloudProvider> SearchableFileSystem for RestCloudFileSystem<P> {
    fn supports_search(&self, base: &Path, query: &SearchQuery) -> bool {
        // The empty-folder condition (#941) cannot be decided without looking at the recursive
        // structure beneath, and no service's search API can express it. Reject it here, before
        // the provider's declaration.
        !query.empty_folders && self.provider.supports_search(base, query)
    }

    /// Streams to the `sink` each time one page is fetched, and checks for cancellation.
    ///
    /// The difference from [`list_all`](RestCloudFileSystem::list_all), which accumulates all
    /// pages before returning, is that search is "a long enumeration whose end is unknown".
    /// Incremental display and cancellation at page boundaries are properties the recursive
    /// traversal (#652) already has, and we cannot afford to lose them by moving to the server
    /// side.
    ///
    /// `block_on_async` is run per page because `ListingSink` is not `Send` and cannot be carried
    /// into an asynchronous block. The token is also re-obtained per page, but `get_token()` only
    /// returns the cached token, so no round trip is added.
    fn search(
        &self,
        base: &Path,
        query: &SearchQuery,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let mut cursor: Option<String> = None;
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(AppError::OperationCancelled);
            }
            let (items, next) = block_on_async(async {
                let token = self.get_token()?;
                let http = self.http(&token);
                self.provider.search_page(&http, base, query, cursor).await
            })??;

            if !items.is_empty() {
                sink.push_batch(items);
            }
            match next {
                Some(c) => cursor = Some(c),
                None => return Ok(()),
            }
        }
    }
}

// ─── WritableFileSystem trait implementation ──────────────────────────────────

impl<P: CloudProvider> WritableFileSystem for RestCloudFileSystem<P> {
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            self.provider.create_dir(&http, parent_path, name).await
        })?
    }

    fn requires_create_before_write(&self) -> bool {
        self.provider.requires_create_before_write()
    }

    fn supports_exclusive_create(&self) -> bool {
        self.provider.supports_exclusive_create()
    }

    fn resolve_existing(&self, dir: &Path, name: &str) -> Result<Option<PathBuf>, AppError> {
        self.provider.resolve_existing(self, dir, name)
    }

    fn resolve_existing_file(&self, dir: &Path, name: &str) -> Result<Option<PathBuf>, AppError> {
        self.provider.resolve_existing_file(self, dir, name)
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            self.provider
                .create_file(&http, parent_path, base_name)
                .await
        })?
    }

    /// A rename does not move the modification time (#1845).
    ///
    /// A rename on local, SFTP, FTP and WebDAV does not change the modification time, yet some
    /// file systems treat a request carrying a name as an update (measurement 2026-08-23: Google
    /// Drive). **The result of the same F2 splitting depending on the file system** is aligned by
    /// taking the current value first and carrying it in the same request.
    ///
    /// The extra round trip applies only to providers whose
    /// [`CloudProvider::timestamp_change_support`] is other than `None` (the decision is the
    /// single [`rename_modified`](Self::rename_modified)). Even if the current value cannot be
    /// read, the rename itself goes through — not being able to change the name is the bigger
    /// loss for the user.
    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            let modified = self.rename_modified(&http, target).await;
            self.provider
                .rename(&http, target, new_name, modified)
                .await
        })?
    }

    /// Whether permanent deletion is possible depends on the provider's deletion API (#862). The
    /// declaration is delegated to the provider.
    fn supports_permanent_delete(&self) -> bool {
        self.provider.deletes_permanently()
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        // Only a provider that is `trashes_restorably` can return restore keys (a key can differ
        // from the original path). Others return an empty Vec (not subject to Undo).
        let (outcome, result) =
            self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token);
        result.map(|()| outcome.trashed)
    }

    /// Even on failure, returns the results of what could be deleted (#1764). Only a provider that
    /// is `trashes_restorably` can hold the material for restoring (the path inside the trash;
    /// #2712; a key can differ from the original path). Others have only the mark of "did it
    /// disappear" — even that is needed because if the actual items that moved to the server-side
    /// trash dropped out of the history, the `Z` right after would undo the previous unrelated
    /// operation.
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        match block_on_async(self.delete_all(
            paths,
            names,
            false,
            progress_callback,
            cancellation_token,
        )) {
            // The runtime could not be started = not a single item has been deleted.
            Err(e) => (DeleteOutcome::none(), Err(e)),
            Ok((deleted, keys, result)) => {
                // Carry the material only when every item that could be deleted has a key. If even
                // one has no key, make the whole deletion a record that cannot be undone — if only
                // part of the material were carried, `undo_controller::build_delete_record` would
                // drop the keyless item from the record, and an item that cannot be restored would
                // silently vanish from the history.
                let all_keyed = self.provider.trashes_restorably()
                    && keys.len() == deleted.len()
                    && keys.iter().all(Option::is_some);
                let outcome = if all_keyed {
                    let trashed = deleted
                        .iter()
                        .zip(keys)
                        .filter_map(|(p, key)| {
                            key.map(|trash| TrashedItem {
                                src: p.clone(),
                                trash,
                            })
                        })
                        .collect();
                    DeleteOutcome::from_progress(paths, deleted, false, trashed, &result)
                } else {
                    DeleteOutcome::without_material(paths, deleted, false, &result)
                };
                (outcome, result)
            }
        }
    }

    /// Calls `delete_all` directly with `permanent = true` (#1764 / #2712).
    ///
    /// The default implementation delegates to the non-partial version, so it **drops partial
    /// results** — that part of the items disappeared midway through `Shift+Delete` is not
    /// recorded in the history, and the `Z` right after undoes the previous unrelated operation.
    /// It must not delegate to `delete_items_partial` (for a provider that sends to the trash it
    /// would turn into a trash). The gate for whether permanent deletion has been declared is
    /// passed here, as in the default.
    fn delete_items_permanently_partial(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        if !self.supports_permanent_delete() {
            return (
                DeleteOutcome::none(),
                Err(crate::domain::file_system::unsupported_permanent_delete_err()),
            );
        }
        match block_on_async(self.delete_all(
            paths,
            names,
            true,
            progress_callback,
            cancellation_token,
        )) {
            Err(e) => (DeleteOutcome::none(), Err(e)),
            Ok((deleted, _keys, result)) => (
                DeleteOutcome::without_material(paths, deleted, false, &result),
                result,
            ),
        }
    }

    /// The default delegates to `delete_items`, so for a provider that sends to the trash it
    /// would turn into a trash. Returns the result of [`Self::delete_items_permanently_partial`]
    /// (#2712).
    fn delete_items_permanently(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.delete_items_permanently_partial(
            paths,
            names,
            owner,
            progress_callback,
            cancellation_token,
        )
        .1
    }

    fn supports_trash_restore(&self) -> bool {
        self.provider.trashes_restorably()
    }

    /// Restores each item with `untrash_one`. Even on failure it continues with the rest and
    /// returns the first failure (#2712).
    fn restore_trashed(
        &self,
        items: &[TrashedItem],
        names: Option<&[String]>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (TrashRestoreOutcome, Result<(), AppError>) {
        let run = async {
            let token = self.get_token()?;
            let http = self.http(&token);
            let total = items.len();
            let mut outcome = TrashRestoreOutcome::default();
            let mut first_err: Option<AppError> = None;
            for (i, item) in items.iter().enumerate() {
                if Self::is_cancelled(cancellation_token) {
                    first_err.get_or_insert(AppError::OperationCancelled);
                    break;
                }
                // The results are returned by key (`trash`), because the matching of the history is
                // done by key.
                match self
                    .provider
                    .untrash_one(&http, &item.src, &item.trash, cancellation_token)
                    .await
                {
                    Ok(()) => outcome.restored.push(item.trash.clone()),
                    // An item that is not in the trash either is settled as "can no longer be
                    // restored" (it does not block the history; #2712).
                    Err(e @ AppError::PathNotFound(_)) => {
                        outcome.gone.push(item.trash.clone());
                        first_err.get_or_insert(e);
                    }
                    Err(e) => {
                        first_err.get_or_insert(e);
                    }
                }
                // The default display name is derived from the original path (a key may be in ID
                // form).
                let name = self.provider.item_name(&item.src, names, i);
                emit_progress(progress_callback, &name, i + 1, total);
            }
            Ok::<_, AppError>((outcome, first_err))
        };
        match block_on_async(run) {
            Err(e) | Ok(Err(e)) => (TrashRestoreOutcome::default(), Err(e)),
            Ok(Ok((outcome, first_err))) => (outcome, first_err.map_or(Ok(()), Err)),
        }
    }

    /// Server-side copy within the same account. For the handling of `conflict`, see
    /// [`prepare_transfer`](RestCloudFileSystem::prepare_transfer) (#1153).
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        // A cloud cannot capture the real destinations, so it returns an empty Vec (not subject
        // to Undo). The dates and times of the reproduced containers (#1854) are also discarded
        // here — what the job layer calls is
        // [`copy_items_partial`](Self::copy_items_partial), and that one is the real thing.
        block_on_async(self.copy_all(
            srcs,
            names,
            dest_names,
            dest,
            conflict,
            progress_callback,
            cancellation_token,
        ))?
        .2
        .map(|()| Vec::new())
    }

    /// Returns the dates and times of the reproduced containers even on failure (#1854). The job
    /// layer calls this one.
    ///
    /// `dests` stays empty — being unable to capture the real destinations is the same as the
    /// non-partial version, and this is material for Undo (#560), a separate matter from writing
    /// back dates and times. **Even if one side is empty, the other can be returned.**
    fn copy_items_partial(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
        _collect_verify_pairs: bool,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        match block_on_async(self.copy_all(
            srcs,
            names,
            dest_names,
            dest,
            conflict,
            progress_callback,
            cancellation_token,
        )) {
            // The runtime could not be started = not a single item has been carried.
            Err(e) => (NativeCopyOutcome::default(), Err(e)),
            Ok((reproduced_dir_times, server_copied, result)) => (
                NativeCopyOutcome {
                    dests: Vec::new(),
                    reproduced_dir_times,
                    // A server-side transfer does not return the outcome of each item (#1904).
                    // Empty means "could not be obtained", not "all were carried" — the `Err` of
                    // `copy_all` is the only channel that tells what happened, and the list never
                    // takes that over.
                    unfinished: Vec::new(),
                    // A copy inside the server cannot name the landing per file (#1387).
                    verify_pairs: None,
                    // Only the items actually sent (skipped items do not go in).
                    server_copied: Some(server_copied),
                    merged_folders: Vec::new(),
                    changed_folders: false,
                    exact_opened: Vec::new(),
                    merged_arrivals: Vec::new(),
                },
                result,
            ),
        }
    }

    /// Server-side move within the same account. Conflict resolution is the same as copy (#1153).
    fn move_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        // A cloud cannot capture the real destinations, so it returns an empty Vec (not subject
        // to Undo).
        block_on_async(self.move_all(
            srcs,
            names,
            dest_names,
            dest,
            conflict,
            progress_callback,
            cancellation_token,
        ))?
        .map(|()| Vec::new())
    }

    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        let parent = self.provider.duplicate_parent(src, dest_dir);
        let outcome = block_on_async(async {
            let token = match self.get_token() {
                Ok(t) => t,
                Err(e) => return (None, Err(e)),
            };
            let http = self.http(&token);
            // A duplicate also creates a new object, like a copy (#1835). A local duplicate keeps
            // the modification time because the shell transfer does, so unless aligned, the same
            // "duplicate" would split depending on the file system.
            //
            // **It goes through the same `copy_item` as `copy_all`** (#1844). If only here called
            // `copy_one` directly, the copy would be fixed for a provider that does not accept
            // folders while only the duplicate still fails — the routes by which a folder reaches
            // `copy_one` are 3: "copy", "the temporary name of an overwrite" and "duplicate", and
            // counted by verb they look like 2.
            //
            // The container for progress is discarded (`duplicate_item` has no callback). A
            // duplicate is the generation of one item, and the count progress is emitted per item
            // by the caller's `DuplicateJob`.
            // The cancellation flag is passed to the recursion of `copy_item` (#2066) — the
            // hierarchy reproduction of a folder can stop between children.
            let mut ctx = CopyCtx {
                http: &http,
                progress: CopyProgress {
                    callback: None,
                    processed: 0,
                    total: 1,
                },
                cancel: cancellation_token,
                reproduced: Vec::new(),
                // A duplicate is outside `preserve_dir_timestamps` (#1486) — even if taken, there
                // is nowhere to hand it.
                dir_times: Vec::new(),
                visited: Vec::new(),
                server_copied: Vec::new(),
            };
            let res = self
                .copy_item(&mut ctx, src, parent, Some(new_name), new_name)
                .await
                .map(|_| ());
            // For a container (folder), `copy_tree` pushes the real id to the head of `reproduced`
            // (a parent always comes before its children), so that is made the merge point.
            // `copy_one` (a file) does not return an id, so only on success is it replaced with a
            // composed path (as before. A composed path cannot be resolved by `exists` on a
            // flat-ID file system — the doc of `resolve_existing` — but the Undo of a duplicate is
            // a send to the Recycle Bin and so local-only, and a cloud record is merely a mark
            // that keeps the order of the history). If it was aborted or failed and there is no
            // container either, nothing was created (#2066 PR#2067 review P1).
            let made = ctx.reproduced.first().cloned().or_else(|| {
                res.is_ok()
                    .then(|| crate::domain::fs_boundary_path::join_child(parent, new_name))
            });
            (made, res)
        });
        match outcome {
            Ok((made, res)) => (made, res),
            Err(e) => (None, Err(e)),
        }
    }

    /// Rewrites only the modification time (`created` / `accessed` are swallowed).
    ///
    /// Whether it is accepted is decided by the provider's declaration
    /// ([`Self::timestamp_change_support`]). For a provider whose declaration is `None`, the
    /// default of [`CloudProvider::update_modified_time`] returns [`AppError::Unsupported`], so
    /// even if a call gets past the gatekeepers at the call entry
    /// (`apply_timestamp_change` / `transfer_timestamps::dest_accepts_timestamps`), **it does not
    /// silently count as successful** (#1846. The same form that #1828 adopted for the
    /// connection file systems).
    fn update_timestamps(
        &self,
        path: &Path,
        _created: Option<SystemTime>,
        modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        if let Some(mtime) = modified {
            block_on_async(async {
                let token = self.get_token()?;
                let http = self.http(&token);
                self.provider.update_modified_time(&http, path, mtime).await
            })??;
        }
        Ok(())
    }

    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.provider.set_attributes(path, attributes)
    }

    fn remove_empty_dir(&self, path: &Path) -> Result<EmptyDirRemoval, AppError> {
        block_on_async(async {
            let token = self.get_token()?;
            let http = self.http(&token);
            self.provider.remove_empty_dir(&http, path).await
        })?
    }

    /// Forwards the provider's declaration (#3404).
    fn removes_empty_dirs(&self) -> bool {
        self.provider.removes_empty_dirs()
    }

    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        // Provider-specific (GD and Box are ModifiedOnly, Dropbox is None; #939 / #1846 / #1847).
        self.provider.timestamp_change_support()
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let token = self.get_token()?;
        let http = self.http(&token);
        self.provider.open_write(
            &http,
            path,
            size_hint,
            progress_callback,
            cancellation_token,
        )
    }
}

/// The common sort used by `finalize_listing` and others: folders first, then by name
/// (case-sensitive).
pub fn sort_folders_first(items: &mut [FileItem]) {
    items.sort_by(|a, b| {
        let a_dir = a.file_type == FileType::Directory;
        let b_dir = b.file_type == FileType::Directory;
        b_dir.cmp(&a_dir).then_with(|| a.name.cmp(&b.name))
    });
}

#[cfg(test)]
mod trash_key_tests;
