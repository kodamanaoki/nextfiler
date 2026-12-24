mod ancestry;
mod cloud_file_systems;
mod filesystem_router;
mod item_location;
mod navigation_history;
mod path_resolver;
mod scheme_provider;
mod scheme_registry;
mod sharing_url_resolver;

pub use ancestry::ancestor_chain;
pub use cloud_file_systems::CloudFileSystems;
pub use filesystem_router::FileSystemRouter;
pub use item_location::{
    canonical_url_of, child_location_of, flat_id_scheme, identity_key_of, is_cross_fs_listing,
    is_key_at_or_under, is_synthetic_listing, item_canonical_url, item_identity_key,
    location_identity_key, names_by_identity, natively_moved_identity_key, rebase_identity_key,
    relanded_flat_id_key, relanded_handle_key, renamed_identity_key, row_location_of,
    scope_witness, search_hit_parent, transferred_identity_key,
};
pub use navigation_history::NavigationHistory;
pub use path_resolver::{AnchorRefusal, PathResolver};
pub use scheme_registry::{
    CloudServiceSpec, SchemeDescriptor, SchemeKind, SectionSpec, build_cloud_children,
    cloud_services, descriptor_for, descriptor_for_service, descriptor_for_vpath, is_real_location,
    is_section_root, root_vpath_for, root_vpath_for_service, scheme_descriptors, section_spec_for,
    section_specs, service_display_label, service_enabled, service_svg_id, svg_res_id_for_service,
};
pub use sharing_url_resolver::SharingUrlResolver;

use crate::application::auth_services::AuthServices;
use crate::application::visibility_filter::{VisibilityFilter, VisibilitySource};
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::error::AppError;
use crate::domain::file_system::{ListingSink, collect_directory};
use crate::domain::fs_resolver::LocationFileSystemResolver;
use crate::domain::virtual_path::VirtualPath;
use crate::domain::{FileItem, FileSystem};
use crate::infrastructure::ftp_filesystem::FtpConnections;
use crate::infrastructure::mega_filesystem::MegaConnections;
use crate::infrastructure::s3_filesystem::S3Connections;
use crate::infrastructure::seafile_filesystem::SeafileConnections;
use crate::infrastructure::sftp_filesystem::SftpConnections;
use crate::infrastructure::unresolved_filesystem::UnresolvedFileSystem;
use crate::infrastructure::webdav_filesystem::WebDavConnections;
use crate::infrastructure::wpd_filesystem::WpdDevices;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// The kind of navigation. Decides the history operation in `commit_navigation`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NavKind {
    /// A transition to a new path. Pushes onto the history on success.
    Push,
    /// Goes back one step in the history. Commits the index on success.
    Back,
    /// Goes forward one step in the history. Commits the index on success.
    Forward,
    /// Moves to an arbitrary position of the history (an index into the stack) (#1389). On success
    /// it commits the index to that position. It is not a `Push`, so history beyond the current
    /// position is not truncated.
    Jump(usize),
    /// Re-enumeration of the current path (refresh). Does not change the history.
    Replace,
    /// The first enumeration of a new tab (#2013). Path normalization is the same as `Push`, and
    /// the history **replaces** (does not push) the one current entry that
    /// [`Tab::new`](crate::presentation::windows::window_state::tab::Tab::new) placed provisionally
    /// with the settled path.
    ///
    /// With `Push`, the same place would overlap the one provisional entry, and "Back" would be
    /// enabled from the moment the tab opens. With `Replace`, it would not go through
    /// `canonicalize_path` / `resolve_virtual_path` / sharing-link resolution (#772), and the
    /// spelling that arrived from IPC (argv) would stay as the current location as it is. It is
    /// neither, so the kind is separate.
    Settle,
}

/// A request assembled lightly on the UI thread before the enumeration runs.
///
/// It goes as far as resolving `fs` but does not change the Navigator's state. It is moved to a
/// worker thread of the Concurrent lane, so all fields are `Send`.
pub struct NavigationRequest {
    pub path: VirtualPath,
    pub fs: Arc<dyn FileSystem>,
    pub kind: NavKind,
    /// The name of the item to focus after the enumeration completes (the original folder name for
    /// `go_up`, etc.).
    pub target_name: Option<String>,
    /// The material for looking up the hidden-files display (#835) and the always-hidden patterns
    /// (#1457). The UI side (`request_navigation`) collects and sets it, and
    /// [`Navigator::list_for_request`] settles it with the **path being enumerated** (for Push /
    /// Settle, after it has been corrected to the real spelling) (#2265).
    pub visibility: VisibilitySource,
    /// The location came from a launch argument / IPC whose sender could not tell a folder from a
    /// file (#3147). Honored only for [`NavKind::Settle`]: the worker asks the FS what the target
    /// is, and if it is a file, lists the parent and focuses the file instead
    /// ([`Navigator::file_argument_target`]). Every other request leaves it `false`, so ordinary
    /// navigation pays no extra round trip.
    pub file_opens_parent: bool,
}

/// The information for settling the navigator state after the enumeration succeeds
/// (`PreparedListing` minus the items). Carries the settled path, the FS, the kind and the name of
/// the item to focus.
///
/// Used both when the enumeration completes (`commit_navigation`) and when the first batch of
/// streaming arrives (`begin_navigation`, #557). Settling the navigator at the first batch prevents
/// the split-brain in which `current_path` is left behind at the origin of the transition for the
/// few seconds before the enumeration completes.
#[derive(Clone)]
pub struct NavCommit {
    pub path: VirtualPath,
    pub fs: Arc<dyn FileSystem>,
    pub kind: NavKind,
    /// The name of the item to focus after the enumeration completes (the original folder name for
    /// `go_up`, etc.).
    pub target_name: Option<String>,
}

/// Where a launch argument naming a file opens instead (#3147): its parent, with the file focused
/// ([`Navigator::file_argument_target`]).
#[derive(Debug, Clone, PartialEq)]
pub struct FileArgumentTarget {
    /// The folder to list.
    pub parent: VirtualPath,
    /// The display name of the file (`FileItem.name`), the fallback match.
    pub name: String,
    /// The file's `FileItem.path` as the file system reports it, matched first, so a second item of
    /// the same display name (MEGA) is not focused instead.
    pub item_path: std::path::PathBuf,
}

/// The result of the completed enumeration and post-processing. Passed to `commit_navigation` on
/// the UI thread.
pub struct PreparedListing {
    pub path: VirtualPath,
    pub fs: Arc<dyn FileSystem>,
    pub items: Vec<FileItem>,
    pub kind: NavKind,
    /// The name of the item to focus after the enumeration completes (the original folder name for
    /// `go_up`, etc.).
    pub target_name: Option<String>,
    /// The path of the item to focus, matched before `target_name` (#3147). Set only when a
    /// launch argument naming a file was redirected to its parent
    /// ([`Navigator::file_argument_target`]): a file system such as MEGA can hold two items of the
    /// same display name in one folder, and the name alone would focus the first of them.
    pub target_path: Option<std::path::PathBuf>,
    /// Under **which natural-order mode** (#1357) `items` was sorted. `None` is a synthetic listing
    /// with fixed placement (`preserves_listing_order()`) that is not sorted by name = it **must
    /// not be re-sorted**.
    ///
    /// The UI thread skips the re-sort only when `Some(mode)` matches the setting at that time
    /// (`presorted`, #540 Phase 2b). If the natural order is switched in the settings dialog
    /// between the worker sorting and the UI receiving, a model would be built whose order and
    /// collation keys disagree and the premise of the binary search of the differential insertion
    /// would break, so the mode is carried along and matched.
    pub sorted_natural: Option<bool>,
}

/// The [`ListingSink`] for `list_for_request`. Forwards each batch to the `on_batch` hook while
/// accumulating all of them in `items`. Used for the final `PreparedListing.items` (#533).
///
/// The first batch carries the commit information [`NavCommit`] so that the UI side can call
/// `begin_navigation` at the time of arrival (#557).
struct StreamingSink<'a> {
    items: Vec<FileItem>,
    on_batch: Option<&'a dyn Fn(Vec<FileItem>, Option<NavCommit>)>,
    /// The commit information put on the first batch. Taken once, and `None` afterwards.
    commit: Option<NavCommit>,
    /// The FS used for sharing-link resolution of the first-batch commit (#772). A sharing link
    /// (/:f:/s/ etc.) is push_batch'ed after `list_directory` has filled `sharing_url_cache`, so
    /// resolving at this point gives the canonical URL (resolving before the enumeration falls back
    /// to the raw URL).
    fs: &'a Arc<dyn FileSystem>,
    /// The hidden-files display (#835) and the always-hidden patterns (#1457). The targets are
    /// excluded from each batch and then passed to both the incremental display hook and the
    /// accumulated `items`. This makes the live display during streaming and the final `items` at
    /// completion the same (filtered) order.
    visibility: VisibilityFilter,
}

impl ListingSink for StreamingSink<'_> {
    fn push_batch(&mut self, batch: Vec<FileItem>) {
        let mut batch = batch;
        batch.retain(|item| self.visibility.admits(item));
        if let Some(cb) = self.on_batch {
            // The commit information of the first batch. A sharing link is already cached at this
            // point, so it is resolved to the canonical URL. A no-op for non-sharing paths (#772).
            let commit = self.commit.take().map(|mut c| {
                c.path = SharingUrlResolver::resolve(c.path, self.fs);
                c
            });
            cb(batch.clone(), commit);
        }
        self.items.extend(batch);
    }

    fn visibility(&self) -> Option<&VisibilityFilter> {
        Some(&self.visibility)
    }
}

/// The [`ListingSink`] for [`Navigator::list_current_visible`]. Excludes the targets from each
/// batch and then accumulates, and also passes the rule to the FS via [`ListingSink::visibility`]
/// (#2338).
struct VisibleSink {
    items: Vec<FileItem>,
    visibility: VisibilityFilter,
}

impl ListingSink for VisibleSink {
    fn push_batch(&mut self, mut batch: Vec<FileItem>) {
        batch.retain(|item| self.visibility.admits(item));
        self.items.extend(batch);
    }

    fn visibility(&self) -> Option<&VisibilityFilter> {
        Some(&self.visibility)
    }
}

pub struct Navigator {
    router: FileSystemRouter,
    history: NavigationHistory,
    current_fs: Arc<dyn FileSystem>,
    current_path: VirtualPath,
}

/// Fills in a place whose scheme resolution failed (#1802).
///
/// A tab always has some `FileSystem`, so a container that represents "could not be resolved" is
/// needed. **It is not filled with the local FS**——that is the last resort for not crashing and not
/// the right answer, and that tab alone would get different names and operations (see the module
/// description of [`UnresolvedFileSystem`]).
///
/// It is used in only three places: `Navigator::new`, [`Navigator::relocate_without_listing`], and
/// [`Navigator::prepare_refresh`], which re-resolves on every re-enumeration. The `prepare_*`
/// family can return a resolution failure to the caller as an `Err` as it is, so no stand-in is
/// needed.
fn unresolved_fs(cause: AppError) -> Arc<dyn FileSystem> {
    Arc::new(UnresolvedFileSystem::new(cause))
}

/// Corrects a Physical path to the actual spelling on the file system (case, expansion of 8.3 short
/// names). Example: even if the user types `c:\home`, it becomes `C:\home`. Anything other than
/// Physical is returned as it is.
///
/// Call it **before the enumeration** and enumerate with the corrected path (#2260). The path of an
/// item is built as the `join(name)` of the directory passed to the enumeration, so if only the
/// current path were corrected and the enumeration done with the spelling as typed, the spelling of
/// the items and the current path would disagree for that one listing. The equality of
/// `VirtualPath::Physical` is case-sensitive, so the mark restoration on F5
/// (`SelectionRestore::checked_paths`) missed every item and the marks silently disappeared
/// (confirmed in the real app).
/// Whether a failed [`Navigator::file_argument_target`] lookup means the listing of the same
/// location would fail the same way (#3147): the file system, the device or the account could not
/// be reached, not "this item has no entry of its own".
///
/// The list is deliberately closed. A failure missing from it only costs the second attempt it
/// cost before this was added, while a failure wrongly on it would stop a folder whose
/// listing would have worked.
fn fails_the_listing_too(err: &AppError) -> bool {
    use std::io::ErrorKind;
    match err.root_cause() {
        AppError::Io(e) => matches!(
            e.kind(),
            ErrorKind::TimedOut
                | ErrorKind::ConnectionRefused
                | ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::NotConnected
                | ErrorKind::HostUnreachable
                | ErrorKind::NetworkUnreachable
        ),
        AppError::NetworkUnreachable { .. }
        | AppError::AuthenticationError(_)
        | AppError::AuthenticationCancelled
        | AppError::Unauthorized
        | AppError::AuthorizationScopeInsufficient(_)
        | AppError::CredentialsNotConfigured(_)
        | AppError::ConnectionNotRegistered(_)
        | AppError::ConnectionAmbiguous { .. }
        | AppError::DeviceNotConnected(_)
        | AppError::DeviceUnresponsive(_)
        | AppError::FileSystemRetired(_) => true,
        _ => false,
    }
}

fn canonical_physical(fs: &dyn FileSystem, path: VirtualPath) -> VirtualPath {
    match path {
        VirtualPath::Physical(p) => VirtualPath::Physical(fs.canonicalize_path(&p)),
        other => other,
    }
}

impl Navigator {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        local_fs: Arc<dyn FileSystem>,
        shell_fs: Arc<dyn FileSystem>,
        cloud_fs: Arc<CloudFileSystems>,
        auth_services: Arc<AuthServices>,
        sftp_connections: Arc<SftpConnections>,
        ftp_connections: Arc<FtpConnections>,
        webdav_connections: Arc<WebDavConnections>,
        s3_connections: Arc<S3Connections>,
        seafile_connections: Arc<SeafileConnections>,
        mega_connections: Arc<MegaConnections>,
        wpd_devices: Arc<WpdDevices>,
        archive_fs_factory: Box<dyn ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn ArchiveProvider>>,
        start_path: VirtualPath,
    ) -> Self {
        let initial_path = start_path;
        let router = FileSystemRouter::new(
            local_fs.clone(),
            shell_fs,
            cloud_fs,
            auth_services,
            sftp_connections,
            ftp_connections,
            webdav_connections,
            s3_connections,
            seafile_connections,
            mega_connections,
            wpd_devices,
            archive_fs_factory,
            providers,
        );
        // At creation it is "not anywhere yet". If `initial_path` were passed as the current
        // location, the reuse condition of an archive's FS (do not rebuild if the current location
        // is the same archive) would hold on the path alone, and `local_fs`, which is not yet that
        // archive's FS, would be returned as it is (#1199).
        //
        // When it cannot be resolved, **do not fill with the local FS** (#1802). A cloud /
        // connection tab that was open at the last exit may be restored before sign-in or
        // connection. Filling with the local FS would make that tab alone look at a different
        // place, with different names and operations (see the module description of
        // [`UnresolvedFileSystem`]).
        let initial_fs = router
            .resolve_initial(&initial_path)
            .unwrap_or_else(unresolved_fs);
        Self {
            router,
            history: NavigationHistory::new(initial_path.clone()),
            current_fs: initial_fs,
            current_path: initial_path,
        }
    }

    pub fn get_current_path(&self) -> &VirtualPath {
        &self.current_path
    }

    /// The common processing that goes as far as FS resolution (the merge point of
    /// `prepare_set_path` / `set_path`, #2299).
    ///
    /// For a Shell place that resolves to a real folder (`shell:Downloads` etc.), it asks the
    /// resolved FS for [`FileSystem::filesystem_location`], and if `Some`, normalizes to `Physical`
    /// and runs `router.resolve` once more——opening it as `ShellFileSystem` (neither readable nor
    /// writable) would not make sync, comparison or writing work. The root of a namespace
    /// (`shell:Desktop` etc.) is not covered, because `filesystem_location` returns `None` for it
    /// (for details see
    /// [`shell_location_filesystem_path`](crate::infrastructure::shell_filesystem::shell_location_filesystem_path)).
    ///
    /// Among the Shell places that do not resolve to a real folder, an alias of `shell:` that
    /// points to a namespace place (`shell:RecycleBinFolder` etc.) is aligned to the `Shell` of the
    /// canonical parsing name (`::{645FF040-…}`) returned by [`FileSystem::namespace_parsing_name`]
    /// (#2416). The decision of the Recycle Bin context ([`VirtualPath::is_recycle_bin`]) matches
    /// by parsing name, so when opened under the alias the list was the same but restore, deletion
    /// inside the Recycle Bin and search based at the Recycle Bin did not work. If the decision
    /// side accepted the alias, the other consumers that key on the path (per-folder view settings,
    /// the tree's selection sync) would be left with the identity still split.
    ///
    /// If it was not a Shell, or it is a Shell that needs neither normalization, the resolved FS is
    /// returned as it is. The normalization of a `Physical` path to its actual spelling (case,
    /// expansion of 8.3 short names, #2260) is handled separately by [`canonical_physical`]——the
    /// caller calls it following each of their own conventions (`set_path` just before the
    /// enumeration, and the asynchronous enumeration through `prepare_set_path` in
    /// `list_for_request`).
    ///
    /// The Recycle Bin internal-representation guard (`is_recycle_bin_internal`) is not looked at
    /// here. `prepare_set_path` looks at it before and after normalization. The synchronous
    /// `set_path` never looked at it in the first place (the guard of #1672 is only on the
    /// asynchronous route, and this change did not add it either).
    fn resolve_location(
        &self,
        path: VirtualPath,
    ) -> Result<(VirtualPath, Arc<dyn FileSystem>), AppError> {
        let fs = self
            .router
            .resolve(&path, &self.current_fs, &self.current_path)?;
        if let VirtualPath::Shell(parsing_name) = &path {
            let parsing_name = Path::new(parsing_name);
            if let Some(location) = fs.filesystem_location(parsing_name) {
                let physical = VirtualPath::Physical(location);
                let physical_fs =
                    self.router
                        .resolve(&physical, &self.current_fs, &self.current_path)?;
                return Ok((physical, physical_fs));
            }
            // An alias of a namespace place (`shell:RecycleBinFolder` etc.) is aligned to the
            // canonical parsing name (#2416). Left as an alias, the decisions that match by parsing
            // name (`is_recycle_bin` etc.) would be false.
            if let Some(canonical) = fs.namespace_parsing_name(parsing_name) {
                let shell = VirtualPath::Shell(canonical.to_string_lossy().into_owned());
                let shell_fs = self
                    .router
                    .resolve(&shell, &self.current_fs, &self.current_path)?;
                return Ok((shell, shell_fs));
            }
        }
        Ok((path, fs))
    }

    pub fn get_history(&self) -> (&[VirtualPath], usize) {
        self.history.as_slice_with_index()
    }

    pub fn get_current_fs(&self) -> Arc<dyn FileSystem> {
        self.current_fs.clone()
    }

    /// Resets the current location to `path` **without enumerating** (#1593).
    ///
    /// Used to set aside, on the spot, a **background tab** that had a disabled connection or a
    /// cloud that was signed out of open. A background tab is not displayed, so running the
    /// enumeration here would be wasteful (`refresh_pane` enumerates it when it is switched to).
    /// The point is **to let go of the `Arc<dyn FileSystem>` that was held here**; unless that is
    /// done, the background tab keeps holding the connection that should have been let go of until
    /// it is switched to.
    ///
    /// The FS of the destination is re-resolved with [`FileSystemRouter::resolve_initial`]. It is
    /// not `resolve`, which takes the current location, because **the current location is no longer
    /// valid**——that would hand the very FS that should be set aside to a route that may return the
    /// current FS, like the reuse condition of an archive (the same shape as #1199). If it cannot
    /// be resolved, a stand-in that carries the reason is put in (the same last resort as
    /// `Navigator::new`. #1802).
    ///
    /// The history is pushed as in an ordinary transition. **The original place is not removed from
    /// the history**, in order to match the behavior of setting aside the active tab
    /// (`navigate_to_path`). Going back runs the resolution again: if it was deleted, it goes to
    /// the connection dialog, and if it was only disconnected, it reconnects with the saved
    /// settings——both as the user intended.
    pub fn relocate_without_listing(&mut self, path: VirtualPath) {
        let fs = self
            .router
            .resolve_initial(&path)
            .unwrap_or_else(unresolved_fs);
        self.current_fs = fs;
        self.current_path = path.clone();
        self.history.push(path);
    }

    /// Re-resolves the FS of the current location and swaps it **if a different instance from the
    /// one held is returned** (#2877). Returns `true` if swapped.
    ///
    /// When it reconnects to the same endpoint (fixing only the credentials in connection
    /// management editing), the holder retires the old instance and caches the new one. The tab
    /// keeps holding the old `Arc`, so the re-enumeration
    /// ([`prepare_refresh`](Self::prepare_refresh) uses the held FS as it is) cannot recover. It is
    /// re-attached to the new instance here.
    ///
    /// Unlike [`relocate_without_listing`](Self::relocate_without_listing), it **moves neither the
    /// current location nor the history** ——the place has not changed, only how it is connected. If
    /// it cannot be resolved, nothing is done (seeing the failure of the held FS as it is is more
    /// correct than replacing it with a stand-in and losing the reason). The re-resolution is
    /// `resolve_initial` (do not pass the old FS to a route that may reuse the current FS. #1199).
    ///
    /// "Already the current instance" is judged by [`is_same_filesystem`], which looks through a
    /// delegation wrapper. A search result is rebuilt on every resolution, so comparing the
    /// wrapper itself would always report a change and make every caller redo the search scan —
    /// even after a reconnection that kept the cached instance (#3058; such a reconnection is
    /// posted to every window). What matters is whether the base it walks was replaced.
    ///
    /// [`is_same_filesystem`]: crate::domain::file_system::is_same_filesystem
    pub fn rebind_current_fs(&mut self) -> bool {
        let Ok(fs) = self.router.resolve_initial(&self.current_path) else {
            return false;
        };
        if crate::domain::file_system::is_same_filesystem(fs.as_ref(), self.current_fs.as_ref()) {
            return false;
        }
        self.current_fs = fs;
        true
    }

    /// Whether `fs` is still the instance `path` resolves to now — the same comparison as
    /// [`rebind_current_fs`](Self::rebind_current_fs), for a listing in flight (#3058). `false`
    /// if `path` cannot be resolved.
    pub fn is_current_instance(&self, path: &VirtualPath, fs: &dyn FileSystem) -> bool {
        self.router.resolve_initial(path).is_ok_and(|current| {
            crate::domain::file_system::is_same_filesystem(current.as_ref(), fs)
        })
    }

    /// Applies `f` to the current location and each entry of the history and replaces those for
    /// which it returns `Some` (#2886). Returns `true` if even one changed.
    ///
    /// Makes the displayed user of the reconnected endpoint follow. The place (host, port, path on
    /// the server) does not change, so neither the `FileSystem` nor the history position is moved
    /// (`current_fs` is not touched).
    pub fn rewrite_paths(
        &mut self,
        mut f: impl FnMut(&VirtualPath) -> Option<VirtualPath>,
    ) -> bool {
        let history_changed = self.history.rewrite_entries(&mut f);
        let current_changed = match f(&self.current_path) {
            Some(new) => {
                self.current_path = new;
                true
            }
            None => false,
        };
        history_changed || current_changed
    }

    /// Resets only the history (the stack and the current position) (#1993). Returns `true` if it
    /// could be reset.
    ///
    /// **It moves neither the current location nor the `FileSystem`, and does not enumerate.**
    /// Therefore a history whose `history[index]` does not match the current location is **not
    /// accepted and `false` is returned**——if it were set, the later "Back" would jump to a place
    /// unrelated to the current location. Moreover, the symptom shows only from the second step of
    /// the history on, so looking right after the injection does not reveal it.
    ///
    /// The point is **not to make the match a promise of the caller**. Tab duplication takes both
    /// the location and the history from a single source tab, so it holds structurally, but the
    /// fields of [`TabSeed`] that carry that material are `pub` and can be built directly from a
    /// struct literal, so the type cannot prevent it (the same shape as "a `pub` field is not a
    /// merge point" in #1992). When the number of callers grows, this leaves no form that breaks
    /// while compiling and passing tests.
    ///
    /// [`TabSeed`]: crate::presentation::windows::window_state::TabSeed
    ///
    /// Its predecessor `restore_history` moved the current location to `history[index]` and then
    /// called `apply_path`, inside which a **synchronous enumeration** (`list_current`) ran. It was
    /// never called from production, so it had not surfaced, but called from the UI thread it would
    /// block for tens of seconds as it is (measured on a NAS). Duplication is exactly that
    /// UI-thread route, so the enumeration is left to the normal asynchronous lane and not held
    /// here.
    #[must_use]
    pub fn adopt_history(&mut self, history: Vec<VirtualPath>, index: usize) -> bool {
        if history.get(index) != Some(&self.current_path) {
            return false;
        }
        self.history.restore(history, index)
    }

    pub fn set_path(&mut self, path: VirtualPath) -> Result<Vec<FileItem>, AppError> {
        let path = PathResolver::normalize(&self.current_path, path);

        // Normalize a Shell place that resolves to a real folder to Physical (#2299. For the reason
        // see `resolve_location`).
        let (path, next_fs) = self.resolve_location(path)?;

        // Correct a Physical path to its real spelling before enumerating (#2260. For the reason
        // see `canonical_physical`).
        let path = canonical_physical(next_fs.as_ref(), path);

        // Try whether the listing can be obtained for that path
        let items = collect_directory(next_fs.as_ref(), &path.to_fs_path())?;

        // Update the state only on success
        self.current_fs = next_fs;

        // When navigating by a sharing link (/:f:/s/, /:f:/g/ etc.), swap in the resolved canonical
        // URL. This is because storing the sharing link as it is in current_path would make
        // parent() misparse it.
        let path = SharingUrlResolver::resolve(path, &self.current_fs);

        // For a single-segment GoogleDrive path (typed directly into the address bar, etc.),
        // complement the parent folder information with the API so that go_up() works.
        let path = self.current_fs.resolve_virtual_path(path);

        self.history.push(path.clone());
        self.current_path = path;

        Ok(items)
    }

    // ─── prepare / list / commit for asynchronous navigation ────────────────── The synchronous
    // processing such as set_path split into "FS resolution (prepare, UI thread, state unchanged)",
    // "enumeration + post-processing (list, worker thread)" and "state commit (commit, UI thread on
    // completion)". list_for_request is an associated function that does not take `&self` and runs
    // on the Concurrent lane.

    /// Assembles the request equivalent to set_path. Does not call `list_directory` and does not
    /// change the state.
    ///
    /// # The Recycle Bin's internal representation is stopped here (#1672)
    ///
    /// Opening an item in the Recycle Bin makes the destination `C:\$Recycle.Bin\{SID}\$R…`
    /// (measured in #1564). This is "where deleted items are kept" and not a place to show the
    /// user, and if the content is a dangling symbolic link, the enumeration fails with
    /// `ERROR_PATH_NOT_FOUND` and it even becomes an error.
    ///
    /// **It is blocked here, not at each entry point.** Production transitions gather in
    /// `navigate_to_path` (for the list of callers see the #2299 section below), and activation of
    /// the file list, spring transitions, `IDM_FILE_OPEN`, the command palette, **the tree's
    /// selection** and **typing directly into the address bar** all gather there. Handling each
    /// entry point would leak when entry points are added (the same shape as #1274). The decision
    /// rests on the single basis [`VirtualPath::is_recycle_bin_internal`].
    ///
    /// It is looked at **after** `normalize` in order to judge by the actual destination after an
    /// input containing `..` has been resolved. It is rejected **before** the FS resolution
    /// (`router.resolve`) so that no FS is fetched for a place already known to be unopenable.
    ///
    /// # A Shell place that resolves to a real folder is normalized to Physical (#2299)
    ///
    /// `shell:Downloads` / `shell:SendTo` / `shell:Personal` etc. resolve to real folders, but
    /// without normalization the current location would stay `VirtualPath::Shell` and be opened
    /// with `ShellFileSystem` (neither readable nor writable), and sync, comparison and writing
    /// would not work. The decision and conversion are left to the shared
    /// [`Self::resolve_location`] (the arrangement of a `Physical` path into its real spelling,
    /// which is not limited to Shell, is done separately by `set_path` / `list_for_request` with
    /// `canonical_physical`).
    ///
    /// In the same place, a `shell:` alias of a namespace place (`shell:RecycleBinFolder` etc.) is
    /// also aligned to the canonical parsing name (`::{645FF040-…}`) (#2416. For the reason see
    /// [`Self::resolve_location`]). The "Back, forward and reload do not normalize" below applies
    /// to this the same way. If the first enumeration of a new tab that received an alias (argv
    /// etc.) fails, the current location and the history are left as the alias, and a later reload
    /// opens it as the alias.
    ///
    /// The Recycle Bin internal-representation guard (`is_recycle_bin_internal`) is looked at both
    /// **before** normalization (the raw input) and **after** (the real path after
    /// conversion)——there should be no route where the destination takes the
    /// `C:\$Recycle.Bin\{SID}\$R…` form, but if there were, it should be gathered here for the same
    /// reason.
    ///
    /// **In production, this function is reached through `navigate_to_path` /
    /// `navigate_to_path_as_fallback` (both in navigation_controller), and `prepare_settle` /
    /// `prepare_go_up` (which call it from here).** Back, forward, history jump and reload
    /// (`prepare_go_back` / `prepare_go_forward` / `prepare_go_history` / `prepare_refresh`) do not
    /// normalize—— because if the value pushed onto the history and the resolution result of the
    /// current location, which may be normalized, drift apart, the invariant of
    /// [`Self::adopt_history`] that "`history[index]` matches the current location" breaks. The
    /// history pushed through this function is already normalized, so the back / forward side can
    /// simply carry it (a `shell:` history saved in an old setting is opened as Shell).
    ///
    /// The target is all Shell places with `SFGAO_FILESYSTEM` set except the namespace root (the
    /// desktop), and is not limited to the `shell:` form. `shell:Fonts` / `shell:History` also
    /// become listings of a real folder (fonts per file, not per family)——the choice was made to
    /// show real files, as a file manager.
    pub fn prepare_set_path(&mut self, path: VirtualPath) -> Result<NavigationRequest, AppError> {
        let path = PathResolver::normalize(&self.current_path, path);
        if path.is_recycle_bin_internal() {
            return Err(AppError::RecycleBinItemNotOpenable);
        }
        let (path, fs) = self.resolve_location(path)?;
        if path.is_recycle_bin_internal() {
            return Err(AppError::RecycleBinItemNotOpenable);
        }
        Ok(NavigationRequest {
            path,
            fs,
            kind: NavKind::Push,
            target_name: None,
            // The default is hidden with no patterns. The UI-side request_navigation overrides it
            // with the destination folder's settings (#835 / #1457).
            visibility: VisibilitySource::default(),
            file_opens_parent: false,
        })
    }

    /// Assembles the request for the first enumeration of a new tab (#2013). Calls
    /// `prepare_set_path` with the current location and changes only the kind to
    /// [`NavKind::Settle`].
    ///
    /// It **takes no argument** so as not to create a route that "arrives" at a place other than
    /// the one `Tab::new` pointed to. If the destination differs from the current location, the
    /// `Settle` behavior of "replacing the one provisional entry" would be tampering with the
    /// history.
    ///
    /// The Recycle Bin's internal representation (#1672) is stopped by `prepare_set_path` here
    /// too——the same error at the same place as when it went through `navigate_to_path`.
    pub fn prepare_settle(&mut self) -> Result<NavigationRequest, AppError> {
        let mut req = self.prepare_set_path(self.current_path.clone())?;
        req.kind = NavKind::Settle;
        Ok(req)
    }

    /// Assembles the request equivalent to go_up. If there is a parent, Push (focusing the original
    /// folder name); if not, re-enumerate the current path.
    pub fn prepare_go_up(&mut self) -> Result<NavigationRequest, AppError> {
        if let Some(parent) = self.current_path.parent() {
            // A UNC share root (`\\server\share`) has `None` for `file_name()` (#2107), but in the
            // listing of the parent `\\server` it is a row of the share name, so after going up,
            // return to that row (#1489).
            let current_name = self
                .current_path
                .file_name()
                .or_else(|| match &self.current_path {
                    VirtualPath::Physical(p) => {
                        crate::domain::virtual_path::unc_share_parts(p).map(|(_, share)| share)
                    }
                    _ => None,
                });
            let mut req = self.prepare_set_path(parent)?;
            req.target_name = current_name;
            Ok(req)
        } else {
            Ok(self.prepare_refresh())
        }
    }

    /// Assembles the request equivalent to go_back. The history is only peeked and the index is not
    /// changed.
    pub fn prepare_go_back(&mut self) -> Result<NavigationRequest, AppError> {
        if let Some(path) = self.history.peek_back() {
            let path = path.clone();
            let fs = self
                .router
                .resolve(&path, &self.current_fs, &self.current_path)?;
            Ok(NavigationRequest {
                path,
                fs,
                kind: NavKind::Back,
                target_name: None,
                visibility: VisibilitySource::default(),
                file_opens_parent: false,
            })
        } else {
            Ok(self.prepare_refresh())
        }
    }

    /// Assembles the request equivalent to go_forward. The history is only peeked and the index is
    /// not changed.
    pub fn prepare_go_forward(&mut self) -> Result<NavigationRequest, AppError> {
        if let Some(path) = self.history.peek_forward() {
            let path = path.clone();
            let fs = self
                .router
                .resolve(&path, &self.current_fs, &self.current_path)?;
            Ok(NavigationRequest {
                path,
                fs,
                kind: NavKind::Forward,
                target_name: None,
                visibility: VisibilitySource::default(),
                file_opens_parent: false,
            })
        } else {
            Ok(self.prepare_refresh())
        }
    }

    /// Assembles the request to jump to an arbitrary position of the history (an index into the
    /// stack). The history is only peeked and the index is not changed (#1389). If the index is the
    /// same as the current position or out of range, it falls back to `prepare_refresh`.
    pub fn prepare_go_history(&mut self, index: usize) -> Result<NavigationRequest, AppError> {
        let current_index = self.history.as_slice_with_index().1;
        if index != current_index
            && let Some(path) = self.history.peek_at(index)
        {
            let path = path.clone();
            let fs = self
                .router
                .resolve(&path, &self.current_fs, &self.current_path)?;
            return Ok(NavigationRequest {
                path,
                fs,
                kind: NavKind::Jump(index),
                target_name: None,
                visibility: VisibilitySource::default(),
                file_opens_parent: false,
            });
        }
        Ok(self.prepare_refresh())
    }

    /// Assembles the request to re-enumerate with the current fs/path (the history is not changed).
    ///
    /// # A place carried over unresolved is re-resolved here (#1802)
    ///
    /// If what is held is a stand-in ([`UnresolvedFileSystem`]), the FS of the current location is
    /// resolved again. **A tab passes through here on every switch** (`activate_tab` →
    /// `refresh_pane` → `navigate_refresh`), so without re-resolving, an unresolved tab would stay
    /// unresolved forever—— even after signing in or connecting, it would not recover until the
    /// user leaves that tab and comes back.
    ///
    /// If it still cannot be resolved after re-resolving, **the stand-in is rebuilt with the new
    /// reason**. If reused, a tab filled with "not signed in" would keep stating the old reason
    /// even after the situation changes from signing out to the connection being deleted.
    ///
    /// The resolved FS is not written to `current_fs` here (`&self`) in order to match the
    /// convention that settling comes after the enumeration passes (`begin_navigation` /
    /// `commit_navigation`). If the enumeration fails, the tab keeps holding the stand-in and
    /// re-resolves again at the next re-enumeration.
    ///
    /// [`UnresolvedFileSystem`]: crate::infrastructure::unresolved_filesystem::UnresolvedFileSystem
    pub fn prepare_refresh(&self) -> NavigationRequest {
        let fs = if self.current_fs.unresolved_cause().is_some() {
            self.router
                .resolve_initial(&self.current_path)
                .unwrap_or_else(unresolved_fs)
        } else {
            self.current_fs.clone()
        };
        NavigationRequest {
            path: self.current_path.clone(),
            fs,
            kind: NavKind::Replace,
            target_name: None,
            visibility: VisibilitySource::default(),
            file_opens_parent: false,
        }
    }

    /// Runs the enumeration and (only on Push) the path post-processing on a worker thread. Does
    /// not take `&self`.
    ///
    /// `cancel` is a token for canceling the enumeration scan midway. If a new navigation arrives
    /// during the scan of a huge directory, the job side sets this token, and `list_directory`
    /// returns `OperationCancelled` at a batch boundary and stops.
    ///
    /// `on_batch` is a hook called on every batch arrival (#533). Used for incremental append
    /// notifications to the UI. Even with `Some`, the final full `Vec` still goes into
    /// `PreparedListing.items` as before. The commit information [`NavCommit`] is passed as `Some`
    /// in the second argument of the first batch (#557).
    pub fn list_for_request(
        req: &NavigationRequest,
        cancel: Option<&AtomicBool>,
        on_batch: Option<&dyn Fn(Vec<FileItem>, Option<NavCommit>)>,
    ) -> Result<PreparedListing, AppError> {
        // A server that does not respond fails here, before going on to the OS query (a UNC to an
        // unreachable IP blocks for about 21 seconds the first time) (#1376). Normalization
        // (`canonical_physical`) also involves real I/O, so it is placed before that. When it
        // cannot be determined (Unknown) or is reachable, it proceeds as before.
        if let VirtualPath::Physical(p) = &req.path
            && let Some(server) = crate::infrastructure::network_reachability::unreachable_host(p)
        {
            return Err(AppError::NetworkUnreachable { server });
        }
        // Finish normalizing the settled path before the enumeration and assemble the commit
        // information bundled with the first batch (#557). The enumeration is done with the path
        // corrected to its real spelling (`listing_path`) (#2260). Only Push and Settle (the first
        // enumeration of a new tab, #2013) normalize the path the same way as set_path.
        // Back/Forward/Replace use the normalized path of the history / current as it is (the
        // existing apply_path / list_current behavior).
        //
        // Only the resolution of a sharing link (/:f:/s/ etc.) to its canonical URL is done after
        // the enumeration. The resolution reads `sharing_url_cache`, but what fills the cache is
        // `list_directory`, so resolving here would fall back to the raw URL (#772).
        // `NavCommit.path` of the first batch is resolved in `StreamingSink::push_batch`, and
        // `PreparedListing.path` at completion is resolved after the enumeration, each separately
        // (canonicalize / resolve_virtual_path are dedicated to Physical / GoogleDrive and do not
        // depend on the cache, so they are done before the enumeration as before).
        //
        // `resolve_virtual_path` is not applied to `listing_path` because the parent completion of
        // GoogleDrive would even change the form of the path passed to the enumeration. Only the
        // correction of the real spelling is brought into the enumeration.
        //
        // A launch argument the sender could not classify (#3147) is checked here, on the worker:
        // if it names a file, the parent is listed instead and the file is focused, the same
        // result as `IpcCommand::ShowItems`. The check costs one round trip, so only a flagged
        // first listing of a new tab pays it. A lookup slow enough for the user to move elsewhere
        // must not go on to a listing nobody waits for.
        let redirect = if req.file_opens_parent && req.kind == NavKind::Settle {
            let redirect = Self::file_argument_target(&req.path, &req.fs)?;
            if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
                return Err(AppError::OperationCancelled);
            }
            redirect
        } else {
            None
        };
        let (requested, target_name, target_path) = match redirect {
            Some(target) => (target.parent, Some(target.name), Some(target.item_path)),
            None => (req.path.clone(), req.target_name.clone(), None),
        };
        let settles = matches!(req.kind, NavKind::Push | NavKind::Settle);
        let listing_path = if settles {
            canonical_physical(req.fs.as_ref(), requested)
        } else {
            requested
        };
        let path = if settles {
            req.fs.resolve_virtual_path(listing_path.clone())
        } else {
            listing_path.clone()
        };
        let commit = NavCommit {
            path: path.clone(),
            fs: req.fs.clone(),
            kind: req.kind,
            target_name: target_name.clone(),
        };

        let mut sink = StreamingSink {
            items: Vec::new(),
            on_batch,
            commit: Some(commit),
            fs: &req.fs,
            // The per-folder settings are looked up by the enumerated path (#2265). Looking them up
            // by the input spelling before the correction would, for an input differing in case,
            // lose the per-folder settings for that one listing.
            visibility: req.visibility.resolve(&listing_path),
        };
        req.fs
            .list_directory(&listing_path.to_fs_path(), &mut sink, cancel)?;
        // Resolve the sharing link to the canonical URL (after `list_directory` has filled the
        // cache). A no-op for non-sharing paths. It resolves with the same fs and the same cache as
        // the first-batch commit, so `begin_navigation` and `commit_navigation` get the same value
        // (#772 / #557).
        let path = SharingUrlResolver::resolve(path, &req.fs);
        let mut items = sink.items;
        // Finish the sort into display order **on the worker thread** (#540 Phase 2b / Design A).
        // Formerly `sort_in_display_order` was done in `apply_items_to_pane` on the UI thread, so
        // for a huge directory (on the order of a million items) the settled sort blocked the UI
        // for several hundred milliseconds. Sort here, return `PreparedListing.items` already
        // sorted, and the UI side skips the re-sort (`presorted`). The streaming display stays a
        // live display in arrival order, and on completion it is swapped for this sorted full set.
        // A synthetic listing with fixed placement (the cloud section cloud://, #656) keeps the FS
        // order. The natural-order mode (#1357) used for the sort is returned together. The UI side
        // skips the re-sort only when this matches the setting at the time of receipt.
        let sorted_natural = (!req.fs.preserves_listing_order())
            .then(|| crate::application::item_model::sort_in_display_order(&mut items));

        Ok(PreparedListing {
            path,
            fs: req.fs.clone(),
            items,
            kind: req.kind,
            target_name,
            target_path,
            sorted_natural,
        })
    }

    /// For a launch argument whose kind is unknown (#3147), returns `(parent, file name)` when it
    /// names a file, and `None` to open it as a location as before.
    ///
    /// The sender of `IpcCommand::ShowFolders` has no FS for a `scheme://` argument and cannot ask a
    /// remote whether it is a folder, so a remote file used to be listed as a directory (an empty
    /// folder on WPD / Google Drive, an error on SFTP / MEGA). This asks the FS once, **on the
    /// worker** — a slow or unreachable remote must not stall the UI thread.
    ///
    /// It redirects only on a definite answer: the item is a file (`File` / `Archive`). A folder,
    /// a symbolic link or shell item whose kind is not settled, and a lookup that fails for a
    /// reason about the item keep the path — the listing then decides, as before, rather than this
    /// guess hiding its error (some locations, such as an archive root, have no item of their own
    /// to look up). A search result is a location, not an item (its `file_name()` is the query).
    /// The parent and name are taken from the
    /// [`resolve_virtual_path`](FileSystem::resolve_virtual_path) form, so a Google Drive argument
    /// whose ancestor chain is completed there still has a parent to open.
    ///
    /// # A failure to reach the file system is the listing's failure (`Err`)
    ///
    /// A connection, device or sign-in failure ([`fails_the_listing_too`]) is returned as is: the
    /// listing would only repeat it. Repeating it doubled the wait on an unreachable server (each
    /// connection attempt of a connection file system runs to its own timeout) and sent a wrong
    /// saved password to the server twice.
    pub fn file_argument_target(
        path: &VirtualPath,
        fs: &Arc<dyn FileSystem>,
    ) -> Result<Option<FileArgumentTarget>, AppError> {
        use crate::domain::file_system::FileType;
        if matches!(path, VirtualPath::Search { .. }) {
            return Ok(None);
        }
        let listing_path = canonical_physical(fs.as_ref(), path.clone());
        let item = match fs.location_item(&listing_path.to_fs_path()) {
            Ok(item) => item,
            Err(e) if fails_the_listing_too(&e) => return Err(e),
            Err(_) => return Ok(None),
        };
        if !matches!(item.file_type, FileType::File | FileType::Archive) {
            return Ok(None);
        }
        let resolved = fs.resolve_virtual_path(listing_path);
        let Some(parent) = resolved.parent() else {
            return Ok(None);
        };
        // The parent must still be a location of the same kind, which `fs` can list. A Google
        // Drive item whose chain could not be completed is a single segment, and its `parent()` is
        // the `cloud://` section heading — another file system, which `fs` cannot list.
        if std::mem::discriminant(&parent) != std::mem::discriminant(&resolved) {
            return Ok(None);
        }
        // The row is found by the name the listing shows (`FileItem.name`), so the name comes
        // from the item, not from the path: the last segment of a `mega://` path is a node handle,
        // not the display name, and selecting by it would miss the row.
        let name = Some(item.name)
            .filter(|name| !name.is_empty())
            .or_else(|| resolved.file_name());
        Ok(name.map(|name| FileArgumentTarget {
            parent,
            name,
            item_path: item.path,
        }))
    }

    /// Settles the navigator state (`current_fs` / `current_path` / history).
    ///
    /// Called from the UI thread on arrival of the first streaming batch, and advances
    /// `current_path` to the destination without waiting for the enumeration to complete (#557).
    /// The settled path was already normalized before the enumeration (`list_for_request`), so it
    /// has the same value as `commit_navigation` at completion.
    pub fn begin_navigation(&mut self, commit: NavCommit) {
        self.current_fs = commit.fs;
        self.current_path = commit.path.clone();
        match commit.kind {
            NavKind::Push => self.history.push(commit.path),
            NavKind::Back => self.history.commit_back(),
            NavKind::Forward => self.history.commit_forward(),
            NavKind::Jump(index) => self.history.commit_jump(index),
            NavKind::Replace => {}
            NavKind::Settle => self.history.replace_current(commit.path),
        }
    }

    /// Settles the state on the UI thread after the enumeration succeeds, and returns the items for
    /// drawing.
    ///
    /// If `begin_navigation` has already been done by streaming, the UI side does not call this and
    /// uses `PreparedListing.items` directly (to avoid a double history push, #557).
    pub fn commit_navigation(&mut self, prepared: PreparedListing) -> Vec<FileItem> {
        let PreparedListing {
            path,
            fs,
            items,
            kind,
            target_name,
            target_path: _,
            // The mode used for the sort (#1357) is used by the UI side to decide the `presorted`
            // of `apply_items_to_pane`, and has nothing to do with committing the navigator state.
            sorted_natural: _,
        } = prepared;
        self.begin_navigation(NavCommit {
            path,
            fs,
            kind,
            target_name,
        });
        items
    }

    pub fn list_current(&self) -> Result<Vec<FileItem>, AppError> {
        collect_directory(self.current_fs.as_ref(), &self.current_path.to_fs_path())
    }

    /// For the synchronous enumeration at startup (`apply_initial_listing`). Like `StreamingSink`,
    /// it puts the rule on the sink and also narrows the descent of a recursive enumeration
    /// (#2338).
    pub fn list_current_visible(
        &self,
        visibility: VisibilityFilter,
    ) -> Result<Vec<FileItem>, AppError> {
        let mut sink = VisibleSink {
            items: Vec::new(),
            visibility,
        };
        self.current_fs
            .list_directory(&self.current_path.to_fs_path(), &mut sink, None)?;
        Ok(sink.items)
    }

    pub fn go_up(&mut self) -> Result<Vec<FileItem>, AppError> {
        if let Some(parent) = self.current_path.parent() {
            self.set_path(parent)
        } else {
            Ok(self.list_current()?)
        }
    }

    /// Returns the display name of this place (the tab caption).
    ///
    /// A single path of **FS → domain → address bar notation**, with no per-variant branching
    /// (#1791).
    ///
    /// - If the FS can answer, that is correct. A shell (COM-derived names such as `ごみ箱`, "Recycle
    ///   Bin"), a search (`検索: report type:image`, where `検索` means "Search"), and a tag aggregate
    ///   (a tag name held by the definition table) are names that cannot be told from the path;
    ///   only the FS can supply them. A known folder of a real path (`Downloads` → `ダウンロード`,
    ///   "Downloads") is also answered by the local FS (#2320).
    /// - For an FS that returns `None` = where **the spelling of the boundary path is not the
    ///   display name**, the domain's [`VirtualPath::file_name()`] is correct. It already holds the
    ///   answer for every variant, from the decoded segments of the URL-based clouds and the
    ///   segment display names of the flat-ID clouds (Google Drive / Box), to the server root (host
    ///   name) of the connection file systems.
    ///
    /// This used to be made of early returns for "if Google Drive" and "if Box" and a final **allow
    /// list** "if SharePoint or OneDrive, decode". Dropbox was on neither, so while the address bar
    /// and breadcrumb showed `日本語` ("Japanese"), only the tab showed `%E6%97%A5%E6%9C%AC%E8%AA%9E`
    /// (#1791). The same hole would open each time a service was added, so it was moved to a form
    /// with no decision of its own.
    pub fn get_display_name(&self) -> String {
        let path = self.current_path.to_fs_path();
        // An empty string does not count as "answered". A tab with no name loses track of its
        // place, so send it on to the next supplier.
        let non_empty = |n: String| (!n.is_empty()).then_some(n);
        self.current_fs
            .get_display_name(&path)
            .and_then(non_empty)
            .or_else(|| self.current_path.file_name().and_then(non_empty))
            .unwrap_or_else(|| self.current_path.address_bar_path())
    }

    pub fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.router.local_fs().list_drives()
    }

    pub fn go_back(&mut self) -> Result<Vec<FileItem>, AppError> {
        if let Some(path) = self.history.back() {
            let path = path.clone();
            self.apply_path(path)
        } else {
            self.list_current()
        }
    }

    pub fn go_forward(&mut self) -> Result<Vec<FileItem>, AppError> {
        if let Some(path) = self.history.forward() {
            let path = path.clone();
            self.apply_path(path)
        } else {
            self.list_current()
        }
    }

    pub fn can_go_back(&self) -> bool {
        self.history.can_back()
    }

    pub fn can_go_forward(&self) -> bool {
        self.history.can_forward()
    }

    fn apply_path(&mut self, path: VirtualPath) -> Result<Vec<FileItem>, AppError> {
        self.current_fs = self
            .router
            .resolve(&path, &self.current_fs, &self.current_path)?;
        self.current_path = path;
        self.list_current()
    }

    /// Returns the `FileSystem` implementation corresponding to the path. Used from the
    /// presentation layer for resolving the destination FS of file operations (copy, move), etc.
    pub fn resolve_fs(&mut self, path: &VirtualPath) -> Result<Arc<dyn FileSystem>, AppError> {
        self.router
            .resolve(path, &self.current_fs, &self.current_path)
    }

    /// A resolver per location (#2138). Used, like the tag sweep, to leave the UI thread and look
    /// up the FS per assigned key. It is `Send + Sync`, so it can be taken out to a background
    /// thread.
    pub fn location_resolver(&self) -> Arc<dyn LocationFileSystemResolver> {
        self.router.location_resolver()
    }

    /// Whether the item `path` points to is **an archive file as an entity** (#1199).
    ///
    /// A predicate handed to the presentation layer, which splits an argv / IPC path with
    /// [`VirtualPath::from_physical_resolving_archives`], so that it can check by the entity
    /// whether "it is acceptable to enter beyond this component as an archive". The decision itself
    /// is held by the router (the provider per scheme).
    pub fn is_archive_file(&self, path: &VirtualPath) -> bool {
        self.router.is_archive_file(path)
    }
}

#[cfg(test)]
impl Navigator {
    /// Swaps the Consumer OneDrive FS for a mock (test only).
    ///
    /// `pub(crate)` because it is also used from presentation-layer tests (per-item FS resolution
    /// of a synthetic list, #1644). It is the only means to make `https://onedrive.live.com/…`
    /// resolve as a "real cloud", and without it, "a cloud pin can be transferred" cannot be
    /// checked in a unit test.
    pub(crate) fn inject_onedrive_personal_fs(&mut self, fs: Arc<dyn FileSystem>) {
        self.router.inject_onedrive_personal_fs(fs);
    }

    fn inject_onedrive_business_fs(&mut self, fs: Arc<dyn FileSystem>) {
        self.router.inject_onedrive_business_fs(fs);
    }

    /// Swaps the Dropbox FS for a mock (test only). The only means to create the same state as
    /// "signed in", used to see that a tab restored unresolved recovers on re-enumeration (#1802).
    fn inject_dropbox_fs(&mut self, fs: Arc<dyn FileSystem>) {
        self.router.inject_dropbox_fs(fs);
    }

    pub fn set_current_path_for_test(&mut self, path: VirtualPath) {
        self.current_path = path;
    }

    /// Swaps the current FS. A test seam (#1306) to pin the behavior of the UI that branches on
    /// capabilities (`as_watchable` etc.) on both sides, "watchable / not watchable".
    pub fn set_current_fs_for_test(&mut self, fs: Arc<dyn FileSystem>) {
        self.current_fs = fs;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use crate::tests::mocks::{MockArchiveProvider, MockFactory, MockFileSystem};

    fn make_navigator(
        fs: Arc<dyn FileSystem>,
        start_path: &str,
        providers: Vec<Arc<dyn ArchiveProvider>>,
    ) -> Navigator {
        Navigator::new(
            fs.clone(),
            fs,
            Arc::new(CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            providers,
            VirtualPath::from_physical(PathBuf::from(start_path)),
        )
    }

    /// Does not transition to the Recycle Bin's internal representation (#1672). The point is that
    /// **it stops here whatever the entry point**; activation of the file list, the tree's
    /// selection and typing directly into the address bar all gather in this function.
    ///
    /// It is rejected before the FS resolution, so even if `$Recycle.Bin` is not registered in
    /// `MockFileSystem`, the result is the dedicated error and not "cannot be resolved" (= a raw
    /// I/O error does not appear in the message).
    #[test]
    fn prepare_set_path_refuses_the_recycle_bin_internal_representation() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
        let mut nav = make_navigator(fs, "C:\\dir", vec![]);

        // Child paths that the list / tree holds (the form measured in #1564).
        let err = nav
            .prepare_set_path(VirtualPath::from_physical(PathBuf::from(
                r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA",
            )))
            .err()
            .expect("an item in the Recycle Bin cannot be opened");
        assert!(
            matches!(err, AppError::RecycleBinItemNotOpenable),
            "it must stop with the dedicated error (got {err:?})"
        );

        // The shell-subordinate form that `current.join(name)` builds (a relative name typed
        // directly into the address bar).
        let err = nav
            .prepare_set_path(VirtualPath::from_shell(format!(
                r"{}\DeletedFolder",
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME
            )))
            .err()
            .expect("a parsing name under it is treated the same");
        assert!(
            matches!(err, AppError::RecycleBinItemNotOpenable),
            "the shell-subordinate form also reaches the same conclusion (got {err:?})"
        );

        // The state is not changed (it is a function that only assembles a request, so even on
        // rejection the current does not move).
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::from_physical(PathBuf::from("C:\\dir"))
        );
    }

    /// **The Recycle Bin itself can be opened.** If the guard were widened to "does the parsing
    /// name contain a GUID", the routes that open the Recycle Bin (the tree node,
    /// `IDM_GO_RECYCLE_BIN`, the jump list) would all die.
    #[test]
    fn prepare_set_path_still_accepts_the_recycle_bin_itself() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
        let mut nav = make_navigator(fs, "C:\\dir", vec![]);

        // Mock cannot enumerate the shell namespace, so it is not necessarily Ok. What is checked
        // is "that it does not fail **at this guard**"——if it fails, it must be for another reason.
        let refused = nav
            .prepare_set_path(VirtualPath::from_shell(
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
            ))
            .err();
        assert!(
            !matches!(refused, Some(AppError::RecycleBinItemNotOpenable)),
            "the Recycle Bin itself must not be blocked here (got {refused:?})"
        );
    }

    /// **A same-named folder the user created can be opened** (PR#1685 review P2). The real Recycle
    /// Bin exists only directly under the volume root, and `$Recycle.Bin` can be created as an
    /// ordinary directory name.
    #[test]
    fn prepare_set_path_accepts_a_same_named_folder_that_is_not_at_a_volume_root() {
        let dir = r"C:\work\$Recycle.Bin";
        let fs = Arc::new(MockFileSystem::new(vec![dir]));
        let mut nav = make_navigator(fs, "C:\\work", vec![]);

        nav.prepare_set_path(VirtualPath::from_physical(PathBuf::from(dir)))
            .expect("a folder not directly under a volume is an ordinary folder");
    }

    /// A Shell place that resolves to a real folder is normalized to `Physical` (#2299). A
    /// transition so that sync, comparison and writing are not blocked by `ShellFileSystem`
    /// (neither readable nor writable).
    #[test]
    fn prepare_set_path_normalizes_a_filesystem_shell_location_to_physical() {
        let fs = Arc::new(
            MockFileSystem::new(vec![
                "C:\\dir",
                "shell:Downloads",
                "C:\\Users\\u\\Downloads",
            ])
            .with_filesystem_location("shell:Downloads", "C:\\Users\\u\\Downloads"),
        );
        let mut nav = make_navigator(fs, "C:\\dir", vec![]);

        let req = nav
            .prepare_set_path(VirtualPath::from_shell("shell:Downloads".to_string()))
            .expect("a Shell place that resolves to a real folder can be opened");
        assert_eq!(
            req.path,
            VirtualPath::from_physical(PathBuf::from("C:\\Users\\u\\Downloads")),
            "it should be normalized to Physical (got {:?})",
            req.path
        );
    }

    /// A Shell place that does not resolve to a real folder (a namespace root, etc.) is not
    /// normalized (#2299).
    #[test]
    fn prepare_set_path_keeps_a_shell_location_without_a_filesystem_path() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir", "shell:Desktop"]));
        let mut nav = make_navigator(fs, "C:\\dir", vec![]);

        let req = nav
            .prepare_set_path(VirtualPath::from_shell("shell:Desktop".to_string()))
            .expect("without a registration it is opened as Shell");
        assert_eq!(
            req.path,
            VirtualPath::from_shell("shell:Desktop".to_string()),
            "an unregistered Shell place must not be normalized (got {:?})",
            req.path
        );
    }

    /// `prepare_settle` (the first enumeration of a new tab) and the synchronous `set_path` also do
    /// the same normalization to Physical as `prepare_set_path` (#2299). If a merge point is
    /// missed, it fails here.
    #[test]
    fn prepare_settle_and_set_path_normalize_the_same_way() {
        let expected = VirtualPath::from_physical(PathBuf::from("C:\\Users\\u\\Downloads"));

        let fs = Arc::new(
            MockFileSystem::new(vec!["shell:Downloads", "C:\\Users\\u\\Downloads"])
                .with_filesystem_location("shell:Downloads", "C:\\Users\\u\\Downloads"),
        );
        let mut settled = make_navigator(fs.clone(), "C:\\dir", vec![]);
        settled.set_current_path_for_test(VirtualPath::from_shell("shell:Downloads".to_string()));
        let req = settled
            .prepare_settle()
            .expect("a current location that resolves to a real folder can be opened");
        assert_eq!(
            req.path, expected,
            "prepare_settle also normalizes to Physical"
        );

        let mut synced = make_navigator(fs, "C:\\dir", vec![]);
        synced
            .set_path(VirtualPath::from_shell("shell:Downloads".to_string()))
            .expect("the synchronous set_path can open it too");
        assert_eq!(
            synced.get_current_path(),
            &expected,
            "the synchronous set_path also normalizes to Physical"
        );
    }

    /// If the destination is the Recycle Bin's internal representation (`$Recycle.Bin\S-…` directly
    /// under a volume), it is stopped with the dedicated error even after normalization (#2299).
    #[test]
    fn prepare_set_path_refuses_a_filesystem_shell_location_resolving_into_the_recycle_bin() {
        let fs = Arc::new(
            MockFileSystem::new(vec!["C:\\dir", "shell:SomeContainer"]).with_filesystem_location(
                "shell:SomeContainer",
                r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA",
            ),
        );
        let mut nav = make_navigator(fs, "C:\\dir", vec![]);

        let err = nav
            .prepare_set_path(VirtualPath::from_shell("shell:SomeContainer".to_string()))
            .err()
            .expect("a place that resolves to the Recycle Bin's internal representation cannot be opened");
        assert!(
            matches!(err, AppError::RecycleBinItemNotOpenable),
            "it must stop with the dedicated error even for the real path after conversion (got {err:?})"
        );
    }

    /// Back (the route that carries the history) does not normalize (#2299). Normalizing would make
    /// `history[index]` and the current location drift apart, and "current location = the current
    /// position of the history" that `adopt_history` of tab duplication relies on would break. A
    /// `shell:` history saved in an old setting remains in this form.
    #[test]
    fn prepare_go_back_carries_a_shell_history_entry_as_is() {
        let fs = Arc::new(
            MockFileSystem::new(vec![
                "C:\\dir",
                "shell:Downloads",
                "C:\\Users\\u\\Downloads",
            ])
            .with_filesystem_location("shell:Downloads", "C:\\Users\\u\\Downloads"),
        );
        let mut nav = make_navigator(fs, "C:\\dir", vec![]);
        let shell = VirtualPath::from_shell("shell:Downloads".to_string());
        assert!(nav.adopt_history(
            vec![
                shell.clone(),
                VirtualPath::from_physical(PathBuf::from("C:\\dir"))
            ],
            1
        ));

        let req = nav.prepare_go_back().expect("can go back");
        assert_eq!(req.path, shell, "the history value is carried as it is");
    }

    /// A mock for creating a current location that opened an alias of the Recycle Bin
    /// (`shell:RecycleBinFolder`) (#2416).
    fn recycle_bin_alias_fs() -> Arc<MockFileSystem> {
        use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;
        Arc::new(
            MockFileSystem::new(vec![
                "C:\\dir",
                "shell:RecycleBinFolder",
                RECYCLE_BIN_PARSING_NAME,
            ])
            .with_namespace_parsing_name("shell:RecycleBinFolder", RECYCLE_BIN_PARSING_NAME),
        )
    }

    /// A `shell:` alias of a namespace place is aligned to the canonical parsing name (#2416).
    /// Opened as the alias, the list is the Recycle Bin but `is_recycle_bin` is false, and restore,
    /// deletion inside the Recycle Bin and base-point search do not work.
    #[test]
    fn prepare_set_path_normalizes_a_namespace_alias_to_its_parsing_name() {
        let mut nav = make_navigator(recycle_bin_alias_fs(), "C:\\dir", vec![]);

        let req = nav
            .prepare_set_path(VirtualPath::from_shell(
                "shell:RecycleBinFolder".to_string(),
            ))
            .expect("an alias of the Recycle Bin can be opened");
        assert_eq!(
            req.path,
            VirtualPath::from_shell(
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string()
            ),
            "it should be aligned to the canonical parsing name (got {:?})",
            req.path
        );
        assert!(
            req.path.is_recycle_bin(),
            "it is judged to be in the Recycle Bin context"
        );
    }

    /// `prepare_settle` (the first enumeration of a new tab) and the synchronous `set_path` also
    /// align the alias to the same parsing name (#2416). If there is a merge point that does not go
    /// through `resolve_location`, it fails here.
    #[test]
    fn prepare_settle_and_set_path_normalize_a_namespace_alias_the_same_way() {
        let expected = VirtualPath::from_shell(
            crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
        );

        let mut settled = make_navigator(recycle_bin_alias_fs(), "C:\\dir", vec![]);
        settled.set_current_path_for_test(VirtualPath::from_shell(
            "shell:RecycleBinFolder".to_string(),
        ));
        let req = settled
            .prepare_settle()
            .expect("a current location given as an alias can be opened");
        assert_eq!(
            req.path, expected,
            "prepare_settle also aligns to the parsing name"
        );

        let mut synced = make_navigator(recycle_bin_alias_fs(), "C:\\dir", vec![]);
        synced
            .set_path(VirtualPath::from_shell(
                "shell:RecycleBinFolder".to_string(),
            ))
            .expect("the synchronous set_path can open it too");
        assert_eq!(
            synced.get_current_path(),
            &expected,
            "the synchronous set_path also aligns to the parsing name"
        );
    }

    /// Back (the route that carries the history) does not normalize an alias either (#2416. The
    /// same `adopt_history` invariant as #2299). An alias that remained in the history without
    /// passing through normalization (a tab whose first enumeration failed, etc.) is carried in
    /// this form——pinned as a known remainder.
    #[test]
    fn prepare_go_back_carries_a_namespace_alias_history_entry_as_is() {
        let mut nav = make_navigator(recycle_bin_alias_fs(), "C:\\dir", vec![]);
        let alias = VirtualPath::from_shell("shell:RecycleBinFolder".to_string());
        assert!(nav.adopt_history(
            vec![
                alias.clone(),
                VirtualPath::from_physical(PathBuf::from("C:\\dir"))
            ],
            1
        ));

        let req = nav.prepare_go_back().expect("can go back");
        assert_eq!(req.path, alias, "the history value is carried as it is");
    }

    #[test]
    fn test_navigator_new() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
        let nav = make_navigator(fs, "C:\\", vec![]);

        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\"))
        );
    }

    #[test]
    fn test_navigator_set_path_success() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test", "C:\\test\\subdir"]));
        let mut nav = make_navigator(fs, "C:\\test", vec![]);

        let result = nav.set_path(VirtualPath::from_physical(PathBuf::from(
            "C:\\test\\subdir",
        )));
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test\\subdir"))
        );
    }

    #[test]
    fn test_navigator_set_path_nonexistent() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
        let mut nav = make_navigator(fs, "C:\\test", vec![]);

        let result = nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\nonexistent")));
        assert!(result.is_err());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    #[test]
    fn test_navigator_go_up() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\subdir", "C:\\test"]));
        let mut nav = make_navigator(fs, "C:\\test\\subdir", vec![]);

        let result = nav.go_up();
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    /// #1489: "Up" from a general UNC share root (`\\server\share`) is an ordinary move up (Push)
    /// to that server `\\server` (the list of shares), and returns the focus to the row of the
    /// original share. In #2107 it was a re-enumeration with no parent.
    #[test]
    fn go_up_at_a_unc_share_root_goes_to_its_server() {
        let fs = Arc::new(MockFileSystem::new(vec![r"\\server\share"]));
        let mut nav = make_navigator(fs, r"\\server\share", vec![]);

        let req = nav.prepare_go_up().expect("moving up does not fail");
        assert_eq!(
            req.path,
            VirtualPath::Physical(PathBuf::from(r"\\server")),
            "the parent of a share root is the server"
        );
        assert_eq!(req.kind, NavKind::Push, "an ordinary move up (not Replace)");
        assert_eq!(
            req.target_name.as_deref(),
            Some("share"),
            "focus the row of the original share in the server's list"
        );
    }

    #[test]
    fn test_navigator_list_drives() {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let nav = make_navigator(fs, "C:\\", vec![]);

        let drives = nav.list_drives().expect("Failed to list drives");
        assert_eq!(drives, vec!["C:\\"]);
    }

    #[test]
    fn test_navigator_list_current() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
        let nav = make_navigator(fs, "C:\\test", vec![]);

        let items = nav.list_current().expect("Failed to list current");
        // MockFileSystem returns 1 dummy file "dummy.txt"
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "dummy.txt");
    }

    #[test]
    fn test_navigator_history_navigation() {
        let fs = Arc::new(MockFileSystem::new(vec![
            "C:\\a", "C:\\b", "C:\\c", "C:\\d",
        ]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);

        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();
        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\c")))
            .unwrap();

        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\c")
        );
        assert!(nav.can_go_back());
        assert!(!nav.can_go_forward());

        // Go back to B
        nav.go_back().unwrap();
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\b")
        );
        assert!(nav.can_go_back());
        assert!(nav.can_go_forward());

        // Go back to A
        nav.go_back().unwrap();
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\a")
        );
        assert!(!nav.can_go_back());
        assert!(nav.can_go_forward());

        // Go forward to B
        nav.go_forward().unwrap();
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\b")
        );

        // New path from B should truncate forward history (C)
        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\d")))
            .unwrap();
        assert!(!nav.can_go_forward());

        nav.go_back().unwrap();
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\b")
        );
        // C should be gone, next forward should be D
        nav.go_forward().unwrap();
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\d")
        );
    }

    // ─── Early commit at the first streaming batch (#557) ──────────────────────────

    /// `NavCommit` is bundled only with the first batch of `list_for_request`, and the early commit
    /// by `begin_navigation` → omission of `commit_navigation` at completion must not become a
    /// double push.
    #[test]
    fn test_streaming_first_batch_commit_no_double_push() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);

        let req = nav
            .prepare_set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();

        // Enumerate, and capture the NavCommit passed with the first batch.
        let captured: std::cell::RefCell<Vec<Option<NavCommit>>> =
            std::cell::RefCell::new(Vec::new());
        let on_batch =
            |_items: Vec<FileItem>, commit: Option<NavCommit>| captured.borrow_mut().push(commit);
        let prepared = Navigator::list_for_request(&req, None, Some(&on_batch)).unwrap();

        // NavCommit is carried only on the first batch.
        let captured = captured.into_inner();
        assert!(!captured.is_empty());
        assert!(captured[0].is_some(), "the first batch has no NavCommit");
        assert!(
            captured[1..].iter().all(Option::is_none),
            "a later batch carries a NavCommit"
        );

        // The early commit equivalent to the first batch. current_path advances to the destination
        // B.
        nav.begin_navigation(captured.into_iter().next().unwrap().unwrap());
        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\b")
        );
        let (_, idx_after_begin) = nav.get_history();

        // At completion it is already committed early, so commit_navigation is not called (the UI
        // side's early-commit route). Confirm that the history index has not advanced from a double
        // push.
        let _ = prepared; // items are for drawing. Here only the consistency of the history is verified.
        let (history, idx) = nav.get_history();
        assert_eq!(idx, idx_after_begin);
        assert_eq!(
            history.last().unwrap().as_physical_path().unwrap(),
            &PathBuf::from("C:\\b")
        );
        assert!(!nav.can_go_forward());
    }

    /// After the early commit (Back), the history index also correctly goes back one step.
    #[test]
    fn test_streaming_first_batch_commit_back() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);
        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();
        assert!(nav.can_go_back());

        let req = nav.prepare_go_back().unwrap();
        let prepared = Navigator::list_for_request(&req, None, None).unwrap();
        nav.begin_navigation(NavCommit {
            path: prepared.path,
            fs: prepared.fs,
            kind: prepared.kind,
            target_name: prepared.target_name,
        });

        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\a")
        );
        assert!(!nav.can_go_back());
        assert!(nav.can_go_forward());
    }

    // ─── Jump to an arbitrary position of the history (#1389) ────────────────────────────────

    /// `prepare_go_history` returns `Jump`, and even when committed, unlike `Push`, it does not
    /// truncate the later history (`can_go_forward` stays enabled and the stack length is
    /// unchanged).
    #[test]
    fn prepare_go_history_yields_jump_and_commit_keeps_forward_entries() {
        let fs = Arc::new(MockFileSystem::new(vec![
            "C:\\a", "C:\\b", "C:\\c", "C:\\d",
        ]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);
        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();
        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\c")))
            .unwrap();
        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\d")))
            .unwrap();

        let req = nav.prepare_go_history(0).unwrap();
        assert_eq!(req.kind, NavKind::Jump(0));

        let prepared = Navigator::list_for_request(&req, None, None).unwrap();
        nav.begin_navigation(NavCommit {
            path: prepared.path,
            fs: prepared.fs,
            kind: prepared.kind,
            target_name: prepared.target_name,
        });

        assert_eq!(
            nav.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\a")
        );
        assert!(!nav.can_go_back());
        assert!(nav.can_go_forward());
        assert_eq!(nav.get_history().0.len(), 4);
    }

    /// `prepare_go_history` with the same index as the current position, or out of range, falls
    /// back to `prepare_refresh` (`Replace`) (the same treatment as the `None` branch of
    /// `prepare_go_back`).
    #[test]
    fn prepare_go_history_to_current_or_out_of_range_falls_back_to_refresh() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);
        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();

        let req = nav.prepare_go_history(1).unwrap();
        assert_eq!(req.kind, NavKind::Replace);

        let req = nav.prepare_go_history(9).unwrap();
        assert_eq!(req.kind, NavKind::Replace);
    }

    // ─── First enumeration of a new tab (#2013) ────────────────────────────────────────

    /// The first enumeration of a new tab (`Settle`) replaces the one entry `Tab::new` placed
    /// provisionally and does not enable "Back". As a contrast, running the same flow with `Push`
    /// (`prepare_set_path`) overlaps the same place twice ——that is the symptom of #2013, and a
    /// regression that turns `Settle` back into `Push` fails here.
    #[test]
    fn settle_replaces_the_provisional_entry_instead_of_pushing() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a"]));
        let expected = VirtualPath::from_physical(PathBuf::from("C:\\a"));

        // Contrast: with Push it becomes [C:\a, C:\a] and can go back.
        let mut pushed = make_navigator(fs.clone(), "C:\\a", vec![]);
        let req = pushed.prepare_set_path(expected.clone()).unwrap();
        let prepared = Navigator::list_for_request(&req, None, None).unwrap();
        pushed.commit_navigation(prepared);
        assert!(
            pushed.can_go_back(),
            "the contrast does not hold (the same place does not overlap with Push)"
        );

        let mut nav = make_navigator(fs, "C:\\a", vec![]);
        let req = nav.prepare_settle().unwrap();
        assert_eq!(req.kind, NavKind::Settle);

        // Commit early with the NavCommit of the first batch (the production route of streaming).
        let captured: std::cell::RefCell<Vec<Option<NavCommit>>> =
            std::cell::RefCell::new(Vec::new());
        let on_batch =
            |_items: Vec<FileItem>, commit: Option<NavCommit>| captured.borrow_mut().push(commit);
        let _ = Navigator::list_for_request(&req, None, Some(&on_batch)).unwrap();
        let first_commit = captured
            .into_inner()
            .into_iter()
            .next()
            .flatten()
            .expect("the first batch has no NavCommit");
        nav.begin_navigation(first_commit);

        assert_eq!(nav.get_current_path(), &expected);
        assert!(
            !nav.can_go_back(),
            "a new tab right after opening must not have a place to go back to"
        );
        assert!(!nav.can_go_forward());
        let (history, index) = nav.get_history();
        assert_eq!(history, &[expected]);
        assert_eq!(index, 0);
    }

    /// `Settle` normalizes the path just like `Push` (`Replace` passes it through). A condition so
    /// that the spelling that arrived from IPC (argv) does not remain as the current location; a
    /// regression that turns `Settle` into `Replace` fails here.
    #[test]
    fn settle_normalizes_the_path_like_push() {
        use std::path::Path;

        /// An FS whose `canonicalize_path` always returns the real spelling (uppercase).
        struct UpperCaseFs;
        impl FileSystem for UpperCaseFs {
            fn list_directory(
                &self,
                _path: &Path,
                sink: &mut dyn ListingSink,
                _cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                sink.push_batch(vec![]);
                Ok(())
            }
            fn canonicalize_path(&self, path: &Path) -> PathBuf {
                PathBuf::from(path.to_string_lossy().to_uppercase())
            }
            fn exists(&self, _: &Path) -> bool {
                true
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                Ok(vec![])
            }
            fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
                unimplemented!()
            }
        }

        let fs: Arc<dyn FileSystem> = Arc::new(UpperCaseFs);
        let typed = VirtualPath::from_physical(PathBuf::from("c:\\home"));
        let canonical = VirtualPath::from_physical(PathBuf::from("C:\\HOME"));
        let request = |kind: NavKind| NavigationRequest {
            path: typed.clone(),
            fs: fs.clone(),
            kind,
            target_name: None,
            visibility: VisibilitySource::default(),
            file_opens_parent: false,
        };

        // Contrast: Replace does not normalize.
        let prepared = Navigator::list_for_request(&request(NavKind::Replace), None, None).unwrap();
        assert_eq!(
            prepared.path, typed,
            "the contrast does not hold (Replace normalized)"
        );

        // With Settle, both PreparedListing.path at completion and NavCommit.path of the first
        // batch are post-normalization.
        let captured: std::cell::RefCell<Vec<Option<NavCommit>>> =
            std::cell::RefCell::new(Vec::new());
        let on_batch =
            |_items: Vec<FileItem>, commit: Option<NavCommit>| captured.borrow_mut().push(commit);
        let prepared =
            Navigator::list_for_request(&request(NavKind::Settle), None, Some(&on_batch)).unwrap();
        assert_eq!(
            prepared.path, canonical,
            "Settle did not go through normalization"
        );
        let first_commit = captured
            .into_inner()
            .into_iter()
            .next()
            .flatten()
            .expect("the first batch has no NavCommit");
        assert_eq!(
            first_commit.path, canonical,
            "the settled path of the first batch is still pre-normalization"
        );
    }

    /// An FS that has only one folder, whose real spelling is `C:\tmp\Src` (#2260).
    /// `canonicalize_path` corrects this folder to the real spelling regardless of case, and
    /// `list_directory` **records the path it was given** and builds the item paths with
    /// `dir.join(name)` like a real FS. The contents are an ordinary `a.txt` and a hidden-attribute
    /// `h.txt` (#2265).
    struct ActualCaseFs {
        listed: std::sync::Mutex<Vec<PathBuf>>,
    }
    impl ActualCaseFs {
        const ACTUAL: &'static str = r"C:\tmp\Src";
        /// The 8.3 short name of `ACTUAL`. A spelling that does not match `ACTUAL` even when case
        /// is folded (since #2302 made the matching of per-location settings fold case, it is used
        /// as a contrast to see whether the correction is needed).
        const SHORT: &'static str = r"C:\tmp\SRC~1";
        fn new() -> Self {
            Self {
                listed: std::sync::Mutex::new(Vec::new()),
            }
        }
        fn listed(&self) -> Vec<PathBuf> {
            self.listed.lock().unwrap().clone()
        }
    }
    impl FileSystem for ActualCaseFs {
        fn list_directory(
            &self,
            path: &std::path::Path,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.listed.lock().unwrap().push(path.to_path_buf());
            let item = |name: &str, attrs: u32| {
                FileItem::new(
                    name.into(),
                    path.join(name),
                    crate::domain::file_system::FileType::File,
                    0,
                    None,
                    attrs,
                )
            };
            // 0x2 = FILE_ATTRIBUTE_HIDDEN
            sink.push_batch(vec![item("a.txt", 0), item("h.txt", 0x2)]);
            Ok(())
        }
        fn canonicalize_path(&self, path: &std::path::Path) -> PathBuf {
            let s = path.to_string_lossy();
            if s.eq_ignore_ascii_case(Self::ACTUAL) || s.eq_ignore_ascii_case(Self::SHORT) {
                PathBuf::from(Self::ACTUAL)
            } else {
                path.to_path_buf()
            }
        }
        fn exists(&self, _: &std::path::Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &std::path::Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
    }

    /// Push / Settle **enumerate with the path corrected to the real spelling** (#2260). If
    /// enumerated with the spelling as typed, the item paths would disagree with the current path
    /// in case for that one listing, and the mark restoration on F5 would miss every item
    /// (confirmed in the real app).
    ///
    /// Fails when: a regression passes `req.path` (as typed) to the enumeration. The parent of the
    /// items and the settled path do not match.
    #[test]
    fn push_and_settle_list_with_the_canonical_path() {
        let typed = VirtualPath::from_physical(PathBuf::from(r"C:\TMP\SRC"));
        let actual = PathBuf::from(ActualCaseFs::ACTUAL);
        for kind in [NavKind::Push, NavKind::Settle] {
            let fs = Arc::new(ActualCaseFs::new());
            let req = NavigationRequest {
                path: typed.clone(),
                fs: fs.clone(),
                kind,
                target_name: None,
                visibility: VisibilitySource::default(),
                file_opens_parent: false,
            };
            let captured: std::cell::RefCell<Vec<(Vec<FileItem>, Option<NavCommit>)>> =
                std::cell::RefCell::new(Vec::new());
            let on_batch = |items: Vec<FileItem>, commit: Option<NavCommit>| {
                captured.borrow_mut().push((items, commit))
            };
            let prepared = Navigator::list_for_request(&req, None, Some(&on_batch)).unwrap();

            assert_eq!(
                fs.listed(),
                vec![actual.clone()],
                "{kind:?}: the enumeration used the spelling as typed"
            );
            assert_eq!(prepared.path, VirtualPath::Physical(actual.clone()));
            for item in &prepared.items {
                assert_eq!(
                    item.path.parent(),
                    Some(actual.as_path()),
                    "{kind:?}: the item paths at completion disagree with the current path"
                );
            }
            // The first batch of the incremental display has the same spelling (it reaches the list
            // first).
            let (first_items, first_commit) = captured.into_inner().into_iter().next().unwrap();
            assert_eq!(
                first_commit.expect("the first batch has no NavCommit").path,
                VirtualPath::Physical(actual.clone())
            );
            assert_eq!(first_items[0].path, actual.join("a.txt"), "{kind:?}");
        }

        // Contrast: Replace enumerates the current path (assumed to be normalized) as it is.
        let fs = Arc::new(ActualCaseFs::new());
        let req = NavigationRequest {
            path: typed.clone(),
            fs: fs.clone(),
            kind: NavKind::Replace,
            target_name: None,
            visibility: VisibilitySource::default(),
            file_opens_parent: false,
        };
        Navigator::list_for_request(&req, None, None).unwrap();
        assert_eq!(
            fs.listed(),
            vec![PathBuf::from(r"C:\TMP\SRC")],
            "the contrast does not hold (Replace normalized)"
        );
    }

    /// A share judged unreachable does not proceed to the enumeration and fails immediately with
    /// `NetworkUnreachable` (#1376). When it cannot be judged (Unknown), it enumerates as before.
    #[test]
    fn list_for_request_fails_fast_when_unreachable() {
        use crate::infrastructure::network_reachability::{Reachability, with_probe_override};
        let unc = r"\\10.255.255.1\share";
        for kind in [NavKind::Push, NavKind::Replace, NavKind::Settle] {
            let fs = Arc::new(MockFileSystem::new(vec![unc]));
            let req = NavigationRequest {
                path: VirtualPath::from_physical(PathBuf::from(unc)),
                fs: fs.clone(),
                kind,
                target_name: None,
                visibility: VisibilitySource::default(),
                file_opens_parent: false,
            };
            let err = with_probe_override(
                |_| Reachability::Unreachable,
                || Navigator::list_for_request(&req, None, None),
            )
            .err()
            .expect("it fails if unreachable");
            assert!(
                matches!(&err, AppError::NetworkUnreachable { server } if server == "10.255.255.1"),
                "{kind:?}: {err:?}"
            );
            assert!(
                fs.get_calls().is_empty(),
                "{kind:?}: it must not proceed to the enumeration"
            );

            // Contrast: Unknown is enumerated as before.
            with_probe_override(
                |_| Reachability::Unknown,
                || Navigator::list_for_request(&req, None, None),
            )
            .unwrap();
            assert!(
                fs.get_calls()
                    .contains(&crate::tests::mocks::CallLog::ListDirectory(PathBuf::from(
                        unc
                    ))),
                "{kind:?}: it is enumerated for Unknown"
            );
        }
    }

    /// Settings that hold `show_hidden = true` of `folder_views` only for the folder of `url`.
    fn config_showing_hidden_in(url: &str) -> Arc<crate::domain::config::AppConfig> {
        let mut config = crate::domain::config::AppConfig::default();
        config.set_folder_show_hidden(url.to_string(), true);
        Arc::new(config)
    }

    /// Push / Settle look up the per-folder "show hidden files" **with the path corrected to the
    /// real spelling** (#2265). Looking up with the spelling as typed would, although the spelling
    /// is corrected and settled, lose the settings for that one listing (in the real app
    /// `C:\TMP\NFCS60` → 1 item, 2 items after F5).
    ///
    /// The input is made an 8.3 short name. Since #2302 the matching of `folder_views` folds case,
    /// so this regression no longer surfaces with an input differing only in case. A short name
    /// does not match the real spelling even when folded.
    ///
    /// Fails when: a regression settles the filter with `req.path` (as typed). Look at both the
    /// final `items` and the incremental batch (the incremental batch reaches the list first).
    #[test]
    fn push_and_settle_resolve_folder_show_hidden_with_the_canonical_path() {
        let typed = VirtualPath::from_physical(PathBuf::from(ActualCaseFs::SHORT));
        let actual_url =
            VirtualPath::from_physical(PathBuf::from(ActualCaseFs::ACTUAL)).to_canonical_url();
        assert!(
            !crate::domain::virtual_path::same_location(&typed.to_canonical_url(), &actual_url),
            "precondition: the settings cannot be looked up with the URL in the typed spelling"
        );
        let source = VisibilitySource {
            config: Some(config_showing_hidden_in(&actual_url)),
            ..Default::default()
        };
        let names = |items: &[FileItem]| items.iter().map(|i| i.name.clone()).collect::<Vec<_>>();

        for kind in [NavKind::Push, NavKind::Settle] {
            let req = NavigationRequest {
                path: typed.clone(),
                fs: Arc::new(ActualCaseFs::new()),
                kind,
                target_name: None,
                visibility: source.clone(),
                file_opens_parent: false,
            };
            let streamed: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
            let on_batch = |items: Vec<FileItem>, _c: Option<NavCommit>| {
                streamed.borrow_mut().extend(names(&items));
            };
            let prepared = Navigator::list_for_request(&req, None, Some(&on_batch)).unwrap();
            assert_eq!(
                names(&prepared.items),
                vec!["a.txt", "h.txt"],
                "{kind:?}: the per-folder settings were lost in the list at completion"
            );
            assert_eq!(
                streamed.into_inner(),
                vec!["a.txt", "h.txt"],
                "{kind:?}: the per-folder settings were lost in the incremental batch"
            );
        }

        // Contrast: Replace does not correct the spelling, so the settings cannot be looked up with
        // the spelling as typed.
        let req = NavigationRequest {
            path: typed.clone(),
            fs: Arc::new(ActualCaseFs::new()),
            kind: NavKind::Replace,
            target_name: None,
            visibility: source,
            file_opens_parent: false,
        };
        let prepared = Navigator::list_for_request(&req, None, None).unwrap();
        assert_eq!(
            names(&prepared.items),
            vec!["a.txt"],
            "the contrast does not hold (the settings could be looked up with Replace)"
        );
    }

    /// The synchronous `set_path` also enumerates with the path corrected to the real spelling
    /// (#2260). The failing condition is the same as above.
    #[test]
    fn set_path_lists_with_the_canonical_path() {
        let fs = Arc::new(ActualCaseFs::new());
        let mut nav = make_navigator(fs.clone(), r"C:\tmp", vec![]);
        let actual = PathBuf::from(ActualCaseFs::ACTUAL);

        let items = nav
            .set_path(VirtualPath::from_physical(PathBuf::from(r"C:\TMP\SRC")))
            .unwrap();

        assert_eq!(
            fs.listed(),
            vec![actual.clone()],
            "the enumeration used the spelling as typed"
        );
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(actual.clone())
        );
        assert_eq!(items[0].path, actual.join("a.txt"));
    }

    /// If `cancel` is set midway through the enumeration scan, `list_for_request` must not produce
    /// the settled result (`PreparedListing`) and must abort by returning `OperationCancelled`
    /// (#557 / #533).
    ///
    /// The first batch reaches `on_batch` (it may be displayed incrementally in the UI), but no
    /// settled result is returned. Discarding that "first batch that arrived earlier" as the late
    /// arrival of the old job is the `job_id` guard of the presentation layer (see the tests on the
    /// `pane_controller` side), and this test, as the stage before it, guarantees that "the worker
    /// does not settle a partial state".
    #[test]
    fn test_list_for_request_cancel_mid_listing_yields_no_prepared() {
        use crate::domain::file_system::FileType;
        use std::path::Path;
        use std::sync::atomic::Ordering;

        // A minimal FS that aborts on the cancel check right after pushing the first batch. It
        // imitates the behavior in which a real FS's `list_directory` detects cancellation at a
        // batch boundary and returns `OperationCancelled` (`MockFileSystem` ignores cancel, so this
        // is prepared separately).
        struct CancelMidListingFs {
            first_batch: Vec<FileItem>,
        }
        impl FileSystem for CancelMidListingFs {
            fn list_directory(
                &self,
                _path: &Path,
                sink: &mut dyn ListingSink,
                cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                // Let the first batch arrive (equivalent to the incremental display).
                sink.push_batch(self.first_batch.clone());
                // Detect cancellation at the batch boundary → abort without enumerating the rest.
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return Err(AppError::OperationCancelled);
                }
                Ok(())
            }
            fn exists(&self, _: &Path) -> bool {
                true
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                Ok(vec![])
            }
            fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
                unimplemented!()
            }
        }

        let first_batch = vec![FileItem::new(
            "early.txt".into(),
            PathBuf::from("C:\\big\\early.txt"),
            FileType::File,
            0,
            None,
            0,
        )];
        let fs: Arc<dyn FileSystem> = Arc::new(CancelMidListingFs {
            first_batch: first_batch.clone(),
        });
        // With the Replace kind, avoid the normalization route of Push and enumerate `req.path` as
        // it is.
        let req = NavigationRequest {
            path: VirtualPath::from_physical(PathBuf::from("C:\\big")),
            fs: fs.clone(),
            kind: NavKind::Replace,
            target_name: None,
            visibility: VisibilitySource::default(),
            file_opens_parent: false,
        };

        // Already canceled before the enumeration started (the situation where the old job was
        // canceled by a new navigation).
        let cancel = AtomicBool::new(true);
        let captured: std::cell::RefCell<Vec<Vec<FileItem>>> = std::cell::RefCell::new(Vec::new());
        let on_batch =
            |items: Vec<FileItem>, _commit: Option<NavCommit>| captured.borrow_mut().push(items);

        let result = Navigator::list_for_request(&req, Some(&cancel), Some(&on_batch));

        // No settled result is produced (aborts without leaving a partial state).
        assert!(
            matches!(result, Err(AppError::OperationCancelled)),
            "it should return OperationCancelled on cancel"
        );
        // The first batch had reached on_batch (= it was aborted midway through the enumeration).
        let captured = captured.into_inner();
        assert_eq!(captured.len(), 1, "only the first batch should arrive");
        let names: Vec<_> = captured[0].iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["early.txt"]);
    }

    /// `list_for_request` must return items already passed through `sort_in_display_order` on the
    /// worker side (#540 Phase 2b / Design A). To skip the re-sort on the UI thread, the sort must
    /// be guaranteed here.
    #[test]
    fn test_list_for_request_returns_sorted_items() {
        use crate::domain::file_system::FileType;
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
        // Prepare an unsorted (directories and files mixed) enumeration result in the
        // FindFirstFileW style.
        let unsorted = vec![
            FileItem::new(
                "zebra.txt".into(),
                PathBuf::from("C:\\dir\\zebra.txt"),
                FileType::File,
                0,
                None,
                0,
            ),
            FileItem::new(
                "Apple.txt".into(),
                PathBuf::from("C:\\dir\\Apple.txt"),
                FileType::File,
                0,
                None,
                0,
            ),
            FileItem::new(
                "sub".into(),
                PathBuf::from("C:\\dir\\sub"),
                FileType::Directory,
                0,
                None,
                0,
            ),
        ];
        fs.set_directory_listing(PathBuf::from("C:\\dir"), unsorted);

        let mut nav = make_navigator(fs, "C:\\dir", vec![]);
        let req = nav
            .prepare_set_path(VirtualPath::from_physical(PathBuf::from("C:\\dir")))
            .unwrap();
        let prepared = Navigator::list_for_request(&req, None, None).unwrap();
        let names: Vec<_> = prepared.items.iter().map(|i| i.name.clone()).collect();
        // Directories first → file names in case-insensitive ascending order.
        assert_eq!(names, vec!["sub", "Apple.txt", "zebra.txt"]);
    }

    /// Brings back the natural-order mode (#1357) used for the sort in
    /// `PreparedListing.sorted_natural`.
    ///
    /// The setting can be switched between the worker sorting here and the UI building the model,
    /// so the UI side matches this value against the setting at the time of receipt to decide
    /// whether a re-sort is needed. Unless the value is "the mode actually used for the sort", the
    /// matching does not hold.
    #[test]
    fn test_list_for_request_reports_the_natural_sort_mode_it_used() {
        use crate::application::name_sort::NaturalSortGuard;
        use crate::domain::file_system::FileType;
        let mk = |name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(format!("C:\\dir\\{name}")),
                FileType::File,
                0,
                None,
                0,
            )
        };
        for natural in [false, true] {
            let _guard = NaturalSortGuard::set(natural);
            let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
            fs.set_directory_listing(
                PathBuf::from("C:\\dir"),
                vec![mk("img10.png"), mk("img2.png"), mk("img1.png")],
            );
            let mut nav = make_navigator(fs, "C:\\dir", vec![]);
            let req = nav
                .prepare_set_path(VirtualPath::from_physical(PathBuf::from("C:\\dir")))
                .unwrap();
            let prepared = Navigator::list_for_request(&req, None, None).unwrap();
            assert_eq!(prepared.sorted_natural, Some(natural));
            let names: Vec<_> = prepared.items.iter().map(|i| i.name.clone()).collect();
            let expected = if natural {
                vec!["img1.png", "img2.png", "img10.png"]
            } else {
                vec!["img1.png", "img10.png", "img2.png"]
            };
            assert_eq!(names, expected, "natural={natural}");
        }
    }

    /// `StreamingSink` must exclude / show hidden files (`FILE_ATTRIBUTE_HIDDEN == 0x2`) reflecting
    /// the per-folder `show_hidden` of `NavigationRequest.visibility` (#835). It also confirms that
    /// the filter matches in both the final `items` and the incremental streaming batch.
    #[test]
    fn test_list_for_request_filters_hidden_by_show_hidden_flag() {
        use crate::domain::file_system::FileType;
        const HIDDEN: u32 = 0x2;
        let mk = |name: &str, attrs: u32| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(format!("C:\\dir\\{name}")),
                FileType::File,
                0,
                None,
                attrs,
            )
        };
        let make_fs = || {
            let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
            fs.set_directory_listing(
                PathBuf::from("C:\\dir"),
                vec![mk("visible.txt", 0), mk("secret.txt", HIDDEN)],
            );
            fs
        };

        // No setting (show_hidden = false): hidden items are dropped from both the final items and
        // the incremental batch.
        {
            let mut nav = make_navigator(make_fs(), "C:\\dir", vec![]);
            let req = nav
                .prepare_set_path(VirtualPath::from_physical(PathBuf::from("C:\\dir")))
                .unwrap();
            let streamed: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
            let on_batch = |items: Vec<FileItem>, _c: Option<NavCommit>| {
                streamed
                    .borrow_mut()
                    .extend(items.into_iter().map(|i| i.name));
            };
            let prepared = Navigator::list_for_request(&req, None, Some(&on_batch)).unwrap();
            let names: Vec<_> = prepared.items.iter().map(|i| i.name.clone()).collect();
            assert!(names.contains(&"visible.txt".to_string()));
            assert!(
                !names.contains(&"secret.txt".to_string()),
                "when hidden, hidden items are excluded from the final items"
            );
            let streamed = streamed.into_inner();
            assert!(streamed.contains(&"visible.txt".to_string()));
            assert!(
                !streamed.contains(&"secret.txt".to_string()),
                "when hidden, hidden items are also excluded from the incremental batch"
            );
        }

        // Per-folder show_hidden = true: hidden items are shown too.
        {
            let mut nav = make_navigator(make_fs(), "C:\\dir", vec![]);
            let mut req = nav
                .prepare_set_path(VirtualPath::from_physical(PathBuf::from("C:\\dir")))
                .unwrap();
            let url = VirtualPath::from_physical(PathBuf::from("C:\\dir")).to_canonical_url();
            req.visibility.config = Some(config_showing_hidden_in(&url));
            let prepared = Navigator::list_for_request(&req, None, None).unwrap();
            let names: Vec<_> = prepared.items.iter().map(|i| i.name.clone()).collect();
            assert!(names.contains(&"visible.txt".to_string()));
            assert!(
                names.contains(&"secret.txt".to_string()),
                "when shown, hidden items are included too"
            );
        }
    }

    /// `NavigationRequest.visibility.hide` (#1457) must drop matching items from both the final
    /// `items` and the incremental batch. The same shape as
    /// `test_list_for_request_filters_hidden_by_show_hidden_flag`, verifying the always-hidden
    /// patterns instead of the hidden attribute.
    #[test]
    fn test_list_for_request_hides_global_patterns_in_batches_and_final_items() {
        use crate::domain::file_system::FileType;
        use crate::domain::name_matcher::NameMatcher;
        let mk = |name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(format!("C:\\dir\\{name}")),
                FileType::File,
                0,
                None,
                0,
            )
        };
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
        fs.set_directory_listing(
            PathBuf::from("C:\\dir"),
            vec![mk("visible.txt"), mk("Thumbs.db"), mk("desktop.ini")],
        );

        let mut nav = make_navigator(fs, "C:\\dir", vec![]);
        let mut req = nav
            .prepare_set_path(VirtualPath::from_physical(PathBuf::from("C:\\dir")))
            .unwrap();
        req.visibility.hide = Some(Arc::new(
            NameMatcher::parse_masks("thumbs.db;desktop.ini").unwrap(),
        ));
        let streamed: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
        let on_batch = |items: Vec<FileItem>, _c: Option<NavCommit>| {
            streamed
                .borrow_mut()
                .extend(items.into_iter().map(|i| i.name));
        };
        let prepared = Navigator::list_for_request(&req, None, Some(&on_batch)).unwrap();
        let names: Vec<_> = prepared.items.iter().map(|i| i.name.clone()).collect();
        assert_eq!(names, vec!["visible.txt".to_string()]);
        let streamed = streamed.into_inner();
        assert_eq!(streamed, vec!["visible.txt".to_string()]);
    }

    /// An FS that records `sink.visibility()`. A mock for confirming that a recursive enumeration
    /// that narrows the descent (search, flattening, #2338) can fetch it inside `list_directory`.
    struct VisibilityRecordingFs {
        recorded: std::sync::Mutex<Option<bool>>,
        items: Vec<FileItem>,
    }
    impl FileSystem for VisibilityRecordingFs {
        fn list_directory(
            &self,
            _path: &Path,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            *self.recorded.lock().unwrap() = Some(sink.visibility().is_some());
            sink.push_batch(self.items.clone());
            Ok(())
        }
        fn exists(&self, _: &Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
    }

    /// The `StreamingSink` that `list_for_request` builds returns the rule from
    /// `sink.visibility()`.
    ///
    /// Fails when: `StreamingSink::visibility` is forgotten and stays at the default `None` ——a
    /// recursive enumeration (search, flattening, #2338) can no longer obtain, from the FS side,
    /// the rule that narrows the descent.
    #[test]
    fn list_for_request_hands_the_visibility_to_the_sink() {
        use crate::domain::file_system::FileType;
        const HIDDEN: u32 = 0x2;
        let mk = |name: &str, attrs: u32| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(format!("C:\\dir\\{name}")),
                FileType::File,
                0,
                None,
                attrs,
            )
        };
        let recording = Arc::new(VisibilityRecordingFs {
            recorded: std::sync::Mutex::new(None),
            items: vec![mk("visible.txt", 0), mk("secret.txt", HIDDEN)],
        });
        let fs: Arc<dyn FileSystem> = recording.clone();
        let mut nav = make_navigator(fs, "C:\\dir", vec![]);
        let req = nav
            .prepare_set_path(VirtualPath::from_physical(PathBuf::from("C:\\dir")))
            .unwrap();

        let prepared = Navigator::list_for_request(&req, None, None).unwrap();

        assert_eq!(
            *recording.recorded.lock().unwrap(),
            Some(true),
            "sink.visibility() should return the rule, not None"
        );
        let names: Vec<_> = prepared.items.iter().map(|i| i.name.clone()).collect();
        assert!(names.contains(&"visible.txt".to_string()));
        assert!(
            !names.contains(&"secret.txt".to_string()),
            "with the default show_hidden=false, hidden items are dropped"
        );
    }

    /// `list_current_visible` also passes the rule to the FS through the sink, like
    /// `list_for_request`, and drops hidden-attribute rows from the result too.
    ///
    /// Fails when: `list_current_visible` enumerates with something like a `VecSink` that passes no
    /// rule, or omits the retain of `admits` and hidden rows remain.
    #[test]
    fn list_current_visible_hands_the_visibility_and_filters_rows() {
        use crate::domain::file_system::FileType;
        const HIDDEN: u32 = 0x2;
        let mk = |name: &str, attrs: u32| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(format!("C:\\dir\\{name}")),
                FileType::File,
                0,
                None,
                attrs,
            )
        };
        let recording = Arc::new(VisibilityRecordingFs {
            recorded: std::sync::Mutex::new(None),
            items: vec![mk("visible.txt", 0), mk("secret.txt", HIDDEN)],
        });
        let fs: Arc<dyn FileSystem> = recording.clone();
        let nav = make_navigator(fs, "C:\\dir", vec![]);

        let items = nav
            .list_current_visible(VisibilityFilter::default())
            .unwrap();

        assert_eq!(
            *recording.recorded.lock().unwrap(),
            Some(true),
            "sink.visibility() should return the rule, not None"
        );
        let names: Vec<_> = items.iter().map(|i| i.name.clone()).collect();
        assert!(names.contains(&"visible.txt".to_string()));
        assert!(
            !names.contains(&"secret.txt".to_string()),
            "with the default show_hidden=false, hidden items are dropped"
        );
    }

    /// On a Push of a sharing link (/:f:/s/ etc.), it is resolved to the canonical URL after
    /// `list_directory` has filled the cache, and both the first-batch `NavCommit.path` (the #557
    /// early-commit route) and `PreparedListing.path` (the commit route at completion) become the
    /// canonical URL, not the raw URL (#772). Before the fix it was resolved before the
    /// enumeration, so the cache was empty → it fell back to the raw URL, and the ID was shown in
    /// the address bar / tab.
    #[test]
    fn test_list_for_request_sharing_url_resolved_after_listing() {
        use crate::domain::file_system::FileType;
        use std::path::Path;
        use std::sync::atomic::Ordering;

        const SHARING_URL: &str = "https://contoso.sharepoint.com/:f:/s/Team/abc123";
        const CANONICAL_URL: &str =
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports";

        // An FS whose `resolve_canonical_path` returns a resolution "only after `list_directory` is
        // called". It imitates the behavior in which the real Graph FS fills the cache with
        // `list_sharing_url_async` and then does push_batch (`MockFileSystem` has no sharing-link
        // resolution, so this is prepared separately).
        struct SharingUrlFs {
            listed: AtomicBool,
        }
        impl FileSystem for SharingUrlFs {
            fn list_directory(
                &self,
                _path: &Path,
                sink: &mut dyn ListingSink,
                _cancel: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                // The enumeration fills the cache → from then on resolve_canonical_path returns
                // Some.
                self.listed.store(true, Ordering::SeqCst);
                sink.push_batch(vec![FileItem::new(
                    "child".into(),
                    PathBuf::from(format!("{}/child", CANONICAL_URL)),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )]);
                Ok(())
            }
            fn resolve_canonical_path(&self, path: &Path) -> Option<PathBuf> {
                if self.listed.load(Ordering::SeqCst) && path.to_string_lossy() == SHARING_URL {
                    Some(PathBuf::from(CANONICAL_URL))
                } else {
                    None
                }
            }
            fn exists(&self, _: &Path) -> bool {
                true
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                Ok(vec![])
            }
            fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
                unimplemented!()
            }
        }

        let fs: Arc<dyn FileSystem> = Arc::new(SharingUrlFs {
            listed: AtomicBool::new(false),
        });
        let req = NavigationRequest {
            path: VirtualPath::SharePoint {
                url: SHARING_URL.to_string(),
            },
            fs: fs.clone(),
            kind: NavKind::Push,
            target_name: None,
            visibility: VisibilitySource::default(),
            file_opens_parent: false,
        };

        // Capture the NavCommit of the first batch.
        let captured: std::cell::RefCell<Vec<Option<NavCommit>>> =
            std::cell::RefCell::new(Vec::new());
        let on_batch =
            |_items: Vec<FileItem>, commit: Option<NavCommit>| captured.borrow_mut().push(commit);
        let prepared = Navigator::list_for_request(&req, None, Some(&on_batch)).unwrap();

        let expected = VirtualPath::from_string(CANONICAL_URL);

        // The commit_navigation route at completion (non-streaming) gives the canonical URL.
        assert_eq!(
            prepared.path, expected,
            "PreparedListing.path is still the raw sharing URL (ID display bug)"
        );

        // The first-batch NavCommit.path (the #557 begin_navigation early-commit route) is also the
        // canonical URL.
        let captured = captured.into_inner();
        let first_commit = captured
            .first()
            .and_then(|c| c.clone())
            .expect("the first batch has no NavCommit");
        assert_eq!(
            first_commit.path, expected,
            "the first-batch NavCommit.path is still the raw sharing URL (ID display bug)"
        );
    }

    // --- Additional edge case tests ---

    #[test]
    fn test_enter_archive_transitions() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test", "C:\\test\\data.zip"]));
        let mut nav = make_navigator(
            fs,
            "C:\\test",
            vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>],
        );

        // 1. Move into the archive (root)
        let archive_path = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\test\\data.zip"))),
            internal_path: PathBuf::from(""),
        };

        let result = nav.set_path(archive_path.clone());
        assert!(result.is_ok());
        assert_eq!(nav.get_current_path(), &archive_path);

        // 2. Return from the archive to the physical parent directory (go_up)
        // C:\test\data.zip (Archive Root) -> C:\test (Physical)
        let result = nav.go_up();
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    #[test]
    fn test_history_navigation_edge_cases() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a"]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);

        // Back / forward in the initial state
        assert!(!nav.can_go_back());
        assert!(!nav.can_go_forward());

        let result = nav.go_back();
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\a"))
        );

        let result = nav.go_forward();
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\a"))
        );
    }

    #[test]
    fn test_set_path_nonexistent_archive_internal() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\data.zip"]));
        let mut nav = make_navigator(
            fs,
            "C:\\test",
            vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>],
        );

        let archive_path = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\test\\data.zip"))),
            internal_path: PathBuf::from("nonexistent_folder"),
        };

        let result = nav.set_path(archive_path);
        assert!(result.is_err());
        // Confirm that the path has not been changed
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    /// **A tab that reconnected to the same endpoint holds the new instance without moving the
    /// location or the history** (#2877).
    ///
    /// The holder retires the old instance on re-registration, so if it keeps holding it, every
    /// re-enumeration becomes `FileSystemRetired`. Unlike `relocate_without_listing`, it does not
    /// push onto the history——pushing would make "Back" step on the same place one extra time, and
    /// would also truncate the forward history.
    #[test]
    fn test_rebind_current_fs_takes_the_current_instance_without_touching_history() {
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let sftp_connections = SftpConnections::for_test();
        let mut nav = Navigator::new(
            local_fs.clone(),
            local_fs.clone(),
            Arc::new(CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            sftp_connections.clone(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            Vec::new(),
            VirtualPath::Physical(PathBuf::from("C:\\")),
        );
        let place = VirtualPath::from_string("sftp://nas.local/home/alice");
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        nav.set_current_path_for_test(place.clone());
        nav.set_current_fs_for_test(retired.clone());
        let (history_before, index_before) = {
            let (stack, index) = nav.get_history();
            (stack.to_vec(), index)
        };
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        sftp_connections.inject_for_test("nas.local", 22, current.clone());

        assert!(
            nav.rebind_current_fs(),
            "swap when a different instance is returned"
        );

        assert!(Arc::ptr_eq(&nav.get_current_fs(), &current));
        assert_eq!(nav.get_current_path(), &place, "the place is not moved");
        let (stack, index) = nav.get_history();
        assert_eq!(
            (stack, index),
            (history_before.as_slice(), index_before),
            "the history is not moved"
        );
        assert!(
            !nav.rebind_current_fs(),
            "do nothing if it already holds the current instance"
        );
    }

    /// Even when the current location and the history are rewritten, the `FileSystem` and the
    /// history position do not move (#2886).
    #[test]
    fn test_rewrite_paths_rewrites_current_and_history_without_touching_the_fs() {
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let mut nav = Navigator::new(
            local_fs.clone(),
            local_fs.clone(),
            Arc::new(CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            Vec::new(),
            VirtualPath::Physical(PathBuf::from("C:\\")),
        );
        let before = VirtualPath::from_string("sftp://alice@nas.local/home/alice");
        let earlier = VirtualPath::from_string("sftp://alice@nas.local/");
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        nav.set_current_path_for_test(before.clone());
        nav.set_current_fs_for_test(fs.clone());
        assert!(nav.adopt_history(vec![earlier, before], 1));

        assert!(nav.rewrite_paths(|p| p.with_connection_user("bob")));

        let expected = VirtualPath::from_string("sftp://bob@nas.local/home/alice");
        assert_eq!(nav.get_current_path(), &expected);
        let (stack, index) = nav.get_history();
        assert_eq!(index, 1);
        assert_eq!(stack.len(), 2);
        assert_eq!(&stack[index], nav.get_current_path());
        assert_eq!(stack[0], VirtualPath::from_string("sftp://bob@nas.local/"));
        assert!(
            Arc::ptr_eq(&nav.get_current_fs(), &fs),
            "the FS is not moved"
        );
        assert!(
            !nav.rewrite_paths(|p| p.with_connection_user("bob")),
            "nothing changes if it is already the same user"
        );
    }

    /// **A tab created with an archive as its start path has the archive FS from the start**
    /// (#1199).
    ///
    /// "The start path itself" was passed as the current location to the resolution at creation, so
    /// the reuse condition of the archive's FS held on the path alone, and `local_fs` became
    /// `current_fs` as it was. That tab afterwards looked inside the archive with the local FS, and
    /// the following `set_path` (which a new tab always goes through) also reused `local_fs` under
    /// the same reuse condition and failed——the reality behind passing an archive-internal path
    /// from argv giving `アーカイブ内にパスが存在しません` ("the path does not exist in the archive").
    #[test]
    fn test_new_with_archive_start_path_resolves_archive_fs() {
        let local_fs: Arc<dyn FileSystem> =
            Arc::new(MockFileSystem::new(vec!["C:\\test\\data.zip"]));
        let start_path = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\test\\data.zip"))),
            internal_path: PathBuf::new(),
        };
        let mut nav = Navigator::new(
            local_fs.clone(),
            local_fs.clone(),
            Arc::new(CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>],
            start_path.clone(),
        );

        assert!(
            !Arc::ptr_eq(&nav.get_current_fs(), &local_fs),
            "it must not look inside the archive with the local FS"
        );
        // A new tab does `set_path` to the same path right after creation (`open_path_in_new_tab`).
        // If this fails, no list appears and an error dialog results.
        assert!(
            nav.set_path(start_path).is_ok(),
            "set_path to the same path right after creation should also succeed"
        );
    }

    #[test]
    fn test_enter_archive_no_provider() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\data.unknown"]));
        let mut nav = make_navigator(
            fs,
            "C:\\test",
            vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>],
        );

        let archive_path = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(
                "C:\\test\\data.unknown",
            ))),
            internal_path: PathBuf::from(""),
        };

        let result = nav.set_path(archive_path);
        assert!(result.is_err());
        assert!(
            result.unwrap_err().to_string().contains(
                &crate::domain::error::ErrorDetail::key("error-detail-archive-provider-missing")
                    .to_string()
            )
        );
    }

    #[test]
    fn test_navigator_normalization() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test", "C:\\test\\subdir"]));
        let mut nav = make_navigator(fs, "C:\\test", vec![]);

        // Use a path with ".."
        let p = VirtualPath::Physical(PathBuf::from("C:\\test\\subdir\\.."));
        let result = nav.set_path(p);
        assert!(result.is_ok());

        // The current path should be normalized to "C:\test"
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\test"))
        );
    }

    #[test]
    fn test_navigator_root_relative_resolution() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\test"]));
        let mut nav = make_navigator(fs, "C:\\test", vec![]);

        // Navigate using root-relative path "\"
        let p = VirtualPath::Physical(PathBuf::from("\\"));
        let result = nav.set_path(p);
        assert!(result.is_ok());

        // Should be resolved to "C:\"
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\"))
        );
    }

    /// Receives only the history and **does not move the current location** (#1993). Its
    /// predecessor `restore_history` moved the current location to `history[index]` and then even
    /// ran a synchronous enumeration.
    ///
    /// The current position of the history to be set is made the same as the current location
    /// (`C:\b`)——duplication is called from the side where that invariant holds, so pinning a
    /// broken form would loosen the convention to fit the test.
    #[test]
    fn adopt_history_takes_the_stack_without_moving_the_current_path() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b", "C:\\c"]));
        let mut nav = make_navigator(fs, "C:\\b", vec![]);

        let history = vec![
            VirtualPath::from_physical(PathBuf::from("C:\\a")),
            VirtualPath::from_physical(PathBuf::from("C:\\b")),
            VirtualPath::from_physical(PathBuf::from("C:\\c")),
        ];
        assert!(nav.adopt_history(history, 1));

        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Physical(PathBuf::from("C:\\b")),
            "the current location is left as it is"
        );
        let (hist, idx) = nav.get_history();
        assert_eq!(hist.len(), 3);
        assert_eq!(idx, 1);
        // Look as far as that the forward destination (`C:\c`) remains. If crushed by `push`, only
        // the back side would break.
        assert!(nav.can_go_back());
        assert!(nav.can_go_forward());
    }

    #[test]
    fn test_sharepoint_not_authenticated() {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let mut nav = make_navigator(fs, "C:\\", vec![]);

        let result = nav.set_path(VirtualPath::SharePoint {
            url: "example|Documents|subfolder".to_string(),
        });
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), AppError::SharePointError(_)));
    }

    #[test]
    fn test_shell_path_not_found() {
        let local_fs = Arc::new(MockFileSystem::new(vec![]));
        let shell_fs = Arc::new(MockFileSystem::new(vec![]));
        let mut nav = Navigator::new(
            local_fs,
            shell_fs,
            Arc::new(CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            vec![],
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );

        let result = nav.set_path(VirtualPath::Shell("::{unknown-guid}".to_string()));
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), AppError::PathNotFound(_)));
    }

    #[test]
    fn test_shell_path_found() {
        let local_fs = Arc::new(MockFileSystem::new(vec![]));
        let shell_guid = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
        let shell_fs = Arc::new(MockFileSystem::new(vec![shell_guid]));
        let mut nav = Navigator::new(
            local_fs,
            shell_fs,
            Arc::new(CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            vec![],
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );

        let result = nav.set_path(VirtualPath::Shell(shell_guid.to_string()));
        assert!(result.is_ok());
        assert_eq!(
            nav.get_current_path(),
            &VirtualPath::Shell(shell_guid.to_string())
        );
    }

    #[test]
    fn test_go_back_when_list_fails() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut nav = make_navigator(fs.clone(), "C:\\a", vec![]);

        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();

        fs.set_error(PathBuf::from("C:\\a"), "simulated list error".to_string());

        let result = nav.go_back();
        assert!(result.is_err());
    }

    #[test]
    fn test_go_forward_when_list_fails() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut nav = make_navigator(fs.clone(), "C:\\a", vec![]);

        nav.set_path(VirtualPath::from_physical(PathBuf::from("C:\\b")))
            .unwrap();
        nav.go_back().unwrap();

        fs.set_error(PathBuf::from("C:\\b"), "simulated list error".to_string());

        let result = nav.go_forward();
        assert!(result.is_err());
    }

    #[test]
    fn adopt_history_rejects_out_of_range_index() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a"]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);

        let initial_path = nav.get_current_path().clone();
        let (initial_hist, initial_idx) = nav.get_history();
        let initial_hist = initial_hist.to_vec();

        assert!(!nav.adopt_history(vec![VirtualPath::from_physical(PathBuf::from("C:\\b"))], 5));

        assert_eq!(nav.get_current_path(), &initial_path);
        let (hist, idx) = nav.get_history();
        assert_eq!(hist, initial_hist.as_slice());
        assert_eq!(idx, initial_idx);
    }

    /// A history that disagrees with the current location is not accepted (#1993).
    ///
    /// If set, the later "Back" would jump to a place unrelated to the current location, but the
    /// symptom shows only from the second step of the history on, so a test that looks at the state
    /// right after duplication would not catch it. The entrance is closed here.
    #[test]
    fn adopt_history_rejects_a_stack_whose_position_is_not_the_current_path() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);

        let initial_path = nav.get_current_path().clone();
        let (initial_hist, initial_idx) = nav.get_history();
        let initial_hist = initial_hist.to_vec();

        // `index` is within range, but the position it points to is `C:\b`, not the current
        // location (`C:\a`).
        assert!(!nav.adopt_history(
            vec![
                VirtualPath::from_physical(PathBuf::from("C:\\a")),
                VirtualPath::from_physical(PathBuf::from("C:\\b")),
            ],
            1,
        ));

        assert_eq!(nav.get_current_path(), &initial_path);
        let (hist, idx) = nav.get_history();
        assert_eq!(hist, initial_hist.as_slice());
        assert_eq!(idx, initial_idx);
    }

    #[test]
    fn adopt_history_rejects_empty_history() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\a"]));
        let mut nav = make_navigator(fs, "C:\\a", vec![]);

        let initial_path = nav.get_current_path().clone();
        let (initial_hist, initial_idx) = nav.get_history();
        let initial_hist = initial_hist.to_vec();

        assert!(!nav.adopt_history(vec![], 0));

        assert_eq!(nav.get_current_path(), &initial_path);
        let (hist, idx) = nav.get_history();
        assert_eq!(hist, initial_hist.as_slice());
        assert_eq!(idx, initial_idx);
    }

    // ─── OneDrive navigation tests (Issue #71) ──────────────────────────

    fn make_onedrive_nav() -> Navigator {
        make_navigator(Arc::new(MockFileSystem::new(vec!["C:\\"])), "C:\\", vec![])
    }

    #[test]
    fn test_resolve_fs_onedrive_personal() {
        let personal_fs = Arc::new(MockFileSystem::new(vec![]));
        let personal_url = "https://onedrive.live.com/root";

        let listing_path = PathBuf::from(personal_url);
        use crate::domain::file_system::{FileItem, FileType};
        personal_fs.set_directory_listing(
            listing_path,
            vec![FileItem::new(
                "doc.txt".to_string(),
                PathBuf::from(format!("{}/doc.txt", personal_url)),
                FileType::File,
                100,
                None,
                0,
            )],
        );

        let mut nav = make_onedrive_nav();
        nav.inject_onedrive_personal_fs(personal_fs.clone());

        let path = VirtualPath::from_string(personal_url);
        assert!(matches!(path, VirtualPath::OneDrive { .. }));

        let result = nav.set_path(path);
        assert!(
            result.is_ok(),
            "the transition to Consumer OneDrive should succeed: {:?}",
            result
        );
        assert!(
            matches!(nav.get_current_path(), VirtualPath::OneDrive { .. }),
            "current_path should be OneDrive"
        );
    }

    #[test]
    fn test_resolve_fs_onedrive_personal_1drv_ms() {
        let personal_fs = Arc::new(MockFileSystem::new(vec![]));
        let sharing_url = "https://1drv.ms/f/c/351b05e83ae50a44/IgBECuU66AUbIIA1mgAAAAAAAe9dUUUP2AT_UFnPFiUliZY?e=kOJj2V";

        personal_fs.set_directory_listing(PathBuf::from(sharing_url), vec![]);

        let mut nav = make_onedrive_nav();
        nav.inject_onedrive_personal_fs(personal_fs.clone());

        let path = VirtualPath::from_string(sharing_url);
        assert!(matches!(path, VirtualPath::OneDrive { .. }));

        let result = nav.set_path(path);
        assert!(
            result.is_ok(),
            "a 1drv.ms sharing link should be routed to the personal FS: {:?}",
            result
        );
    }

    #[test]
    fn test_resolve_fs_onedrive_business() {
        let business_fs = Arc::new(MockFileSystem::new(vec![]));
        let business_url = "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents";

        let listing_path = PathBuf::from(business_url);
        use crate::domain::file_system::{FileItem, FileType};
        business_fs.set_directory_listing(
            listing_path,
            vec![FileItem::new(
                "report.xlsx".to_string(),
                PathBuf::from(format!("{}/report.xlsx", business_url)),
                FileType::File,
                200,
                None,
                0,
            )],
        );

        let mut nav = make_onedrive_nav();
        nav.inject_onedrive_business_fs(business_fs.clone());

        let path = VirtualPath::from_string(business_url);
        assert!(matches!(path, VirtualPath::OneDrive { .. }));

        let result = nav.set_path(path);
        assert!(
            result.is_ok(),
            "the transition to Business OneDrive should succeed: {:?}",
            result
        );
        assert!(
            matches!(nav.get_current_path(), VirtualPath::OneDrive { .. }),
            "current_path should be OneDrive"
        );
    }

    #[test]
    fn test_set_path_onedrive_switches_fs() {
        let personal_fs = Arc::new(MockFileSystem::new(vec![]));
        let personal_url = "https://onedrive.live.com/root";

        personal_fs.set_directory_listing(PathBuf::from(personal_url), vec![]);

        let mut nav = make_onedrive_nav();
        nav.inject_onedrive_personal_fs(personal_fs.clone());

        nav.set_path(VirtualPath::from_string(personal_url))
            .unwrap();

        let current_fs = nav.get_current_fs();
        let personal_dyn: Arc<dyn FileSystem> = personal_fs.clone();
        assert!(
            Arc::ptr_eq(&current_fs, &personal_dyn),
            "after set_path, the injected OneDrive FS instance should be current_fs"
        );
    }

    #[test]
    fn test_list_directory_onedrive() {
        use crate::domain::file_system::{FileItem, FileType};

        let personal_fs = Arc::new(MockFileSystem::new(vec![]));
        let personal_url = "https://onedrive.live.com/root";

        let expected_items = vec![
            FileItem::new(
                "photo.jpg".to_string(),
                PathBuf::from(format!("{}/photo.jpg", personal_url)),
                FileType::File,
                500,
                None,
                0,
            ),
            FileItem::new(
                "backup".to_string(),
                PathBuf::from(format!("{}/backup", personal_url)),
                FileType::Directory,
                0,
                None,
                0,
            ),
        ];
        personal_fs.set_directory_listing(PathBuf::from(personal_url), expected_items.clone());

        let mut nav = make_onedrive_nav();
        nav.inject_onedrive_personal_fs(personal_fs);

        nav.set_path(VirtualPath::from_string(personal_url))
            .unwrap();

        let items = nav.list_current().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "photo.jpg");
        assert_eq!(items[1].name, "backup");
    }

    // ─── Tab name (`Navigator::get_display_name`) — #1791 ──────────────────────────

    /// An FS that does not answer a display name. In the same position as the base of the URL /
    /// ID-based clouds (`RestCloudFileSystem` / `GraphFileSystem`), the spelling of the boundary
    /// path is not the display name, so it returns `None`.
    struct NamelessFs;
    impl FileSystem for NamelessFs {
        fn list_directory(
            &self,
            _: &std::path::Path,
            _: &mut dyn ListingSink,
            _: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            Ok(())
        }
        fn exists(&self, _: &std::path::Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &std::path::Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
        fn get_display_name(&self, _: &std::path::Path) -> Option<String> {
            None
        }
    }

    /// An FS that answers the display name itself. In the same position as a shell (COM-derived
    /// `ごみ箱`, "Recycle Bin"), a search and a tag aggregate, the only side that can supply **a name
    /// that cannot be told from the path**.
    struct NamedFs(&'static str);
    impl FileSystem for NamedFs {
        fn list_directory(
            &self,
            _: &std::path::Path,
            _: &mut dyn ListingSink,
            _: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            Ok(())
        }
        fn exists(&self, _: &std::path::Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &std::path::Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
        fn get_display_name(&self, _: &std::path::Path) -> Option<String> {
            Some(self.0.to_string())
        }
    }

    /// Builds a Navigator with `fs` as the current FS and `path` as the current location. The tab
    /// name is decided by these two alone, so the composition itself is examined without going
    /// through an enumeration.
    fn navigator_showing(fs: Arc<dyn FileSystem>, path: VirtualPath) -> Navigator {
        let mut nav = make_navigator(Arc::new(MockFileSystem::new(vec!["C:\\"])), "C:\\", vec![]);
        nav.current_fs = fs;
        nav.current_path = path;
        nav
    }

    /// The core of #1791. The FS boundary path of Dropbox has percent-encoded segments, so taking
    /// the name from it makes only the tab `%E6%97%A5%E6%9C%AC%E8%AA%9E`. Confirms that the **same
    /// spelling** as the address bar and breadcrumb comes out.
    #[test]
    fn dropbox_tab_name_is_decoded_like_the_address_bar() {
        for (url, expected) in [
            (
                "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E",
                "日本語",
            ),
            ("https://www.dropbox.com/home/My%20Work", "My Work"),
            ("https://www.dropbox.com/home", "Dropbox"),
        ] {
            let path = VirtualPath::Dropbox {
                url: url.to_string(),
            };
            let nav = navigator_showing(Arc::new(NamelessFs), path);
            assert_eq!(nav.get_display_name(), expected, "url = {url}");
        }
    }

    /// Looks at the same composition with the **real Dropbox FS**, not a mock (a mock that is
    /// kinder would pass). `get_display_name` does not hit the API, so neither network nor token is
    /// needed.
    #[test]
    fn dropbox_tab_name_is_decoded_with_the_real_filesystem() {
        use crate::domain::auth::ServiceType;
        use crate::infrastructure::dropbox_filesystem::DropboxFileSystem;
        use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;

        let fs: Arc<dyn FileSystem> = Arc::new(DropboxFileSystem::new(auth_service_with_token(
            "dummy_token",
            ServiceType::Dropbox,
        )));
        let nav = navigator_showing(
            fs,
            VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E".to_string(),
            },
        );
        assert_eq!(nav.get_display_name(), "日本語");
    }

    /// A regression test for removing the per-variant allow list. OneDrive / SharePoint were
    /// already decoded (only they were on the `match`), so this looks at the spelling not changing
    /// with the real Graph FS.
    #[test]
    fn onedrive_tab_name_stays_decoded_with_the_real_filesystem() {
        use crate::domain::auth::ServiceType;
        use crate::infrastructure::onedrive_filesystem::{OneDriveFileSystem, OneDriveType};
        use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;

        let fs: Arc<dyn FileSystem> = Arc::new(OneDriveFileSystem::new(
            auth_service_with_token("dummy_token", ServiceType::OneDrivePersonal),
            OneDriveType::Personal,
        ));
        let nav = navigator_showing(
            fs,
            VirtualPath::OneDrive {
                url: "https://onedrive.live.com/root/Shared%20Documents".to_string(),
            },
        );
        assert_eq!(nav.get_display_name(), "Shared Documents");
    }

    /// If the FS can answer the name, that is correct. The shell's `ごみ箱` ("Recycle Bin") cannot be
    /// derived from the path.
    #[test]
    fn the_filesystem_answer_wins_over_the_path() {
        let nav = navigator_showing(
            Arc::new(NamedFs("ごみ箱")),
            VirtualPath::Shell(crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string()),
        );
        assert_eq!(nav.get_display_name(), "ごみ箱");
    }

    /// An empty string does not count as "answered" (a tab with no name loses track of its place).
    /// Send it on to the next supplier.
    #[test]
    fn an_empty_filesystem_answer_falls_through_to_the_path() {
        let nav = navigator_showing(
            Arc::new(NamedFs("")),
            VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E".to_string(),
            },
        );
        assert_eq!(nav.get_display_name(), "日本語");
    }

    /// For a flat-ID cloud, `to_fs_path()` returns only a bare id, so the name comes from the
    /// segment side. Previously the two early returns at the top of Navigator took charge of this
    /// (removed in #1791).
    #[test]
    fn flat_id_cloud_tab_names_come_from_the_segments() {
        for (url, expected) in [
            ("gdrive://root:Google%20Drive/abc123:写真", "写真"),
            ("gdrive://", "Google Drive"),
            ("box://0:Box/98765:資料", "資料"),
            ("box://", "Box"),
            ("pcloud://d0:pCloud/d98765:資料", "資料"),
            ("pcloud://", "pCloud"),
        ] {
            let nav = navigator_showing(Arc::new(NamelessFs), VirtualPath::from_string(url));
            assert_eq!(nav.get_display_name(), expected, "url = {url}");
        }
    }

    /// Flat-ID clouds are also looked at with the **real FS**. Previously the Navigator's early
    /// return bypassed the FS, so the form came to lean on the FS staying silent (returning
    /// `None`); that part is pinned here ——now that the bypass is gone, if the FS returns a bare
    /// id, the tab name turns into `abc123`.
    #[test]
    fn google_drive_tab_name_comes_from_the_segments_with_the_real_filesystem() {
        use crate::domain::auth::ServiceType;
        use crate::infrastructure::google_drive_filesystem::GoogleDriveFileSystem;
        use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;

        let fs: Arc<dyn FileSystem> = Arc::new(GoogleDriveFileSystem::new(
            auth_service_with_token("dummy_token", ServiceType::GoogleDrive),
        ));
        let nav = navigator_showing(
            fs,
            VirtualPath::from_string("gdrive://root:Google%20Drive/abc123:写真"),
        );
        assert_eq!(nav.get_display_name(), "写真");
    }

    /// A state that has lost the whole id chain (`segments` is empty) is treated as the root (same
    /// as `is_root()`). `file_name()` returns `None` here, so what produces the name is the last
    /// address bar notation (`address_bar_path()` folds an empty join into the root label). Pins
    /// that it gives the same result as the `unwrap_or_else("Google Drive")` that the Navigator's
    /// early return used to hold.
    #[test]
    fn flat_id_cloud_root_label_survives_empty_segments() {
        let gd = navigator_showing(
            Arc::new(NamelessFs),
            VirtualPath::GoogleDrive {
                segments: Vec::new(),
            },
        );
        assert_eq!(gd.get_display_name(), "Google Drive");

        let bx = navigator_showing(
            Arc::new(NamelessFs),
            VirtualPath::Box {
                segments: Vec::new(),
            },
        );
        assert_eq!(bx.get_display_name(), "Box");
    }

    /// The tab name when an archive is opened is the archive's file name (`data.zip`). What the
    /// archive FS receives is the **internal path**, which is empty at the root, so it cannot
    /// produce a name (`Path::new("").file_name()` is `None`). Previously it went straight from
    /// there to the address bar notation, so the tab showed the full path `C:\test\data.zip`. It
    /// now matches the end of the breadcrumb (`VirtualPath::file_name()`).
    #[test]
    fn archive_root_tab_name_is_the_archive_file_name() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test", "C:\\test\\data.zip"]));
        let mut nav = make_navigator(
            fs,
            "C:\\test",
            vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>],
        );

        nav.set_path(VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\test\\data.zip"))),
            internal_path: PathBuf::from(""),
        })
        .unwrap();

        assert_eq!(nav.get_display_name(), "data.zip");
    }

    /// The server root (`/`) of a connection file system has `None` from `Path::file_name()`, so
    /// previously the whole URL became the tab name. As a by-product of falling through to the
    /// domain, the host name comes out (#1791).
    #[test]
    fn connection_filesystem_server_root_shows_the_host() {
        let path = VirtualPath::from_string("sftp://alice@example.com:22/");
        assert!(matches!(path, VirtualPath::Sftp { .. }), "path = {path:?}");
        let nav = navigator_showing(Arc::new(NamelessFs), path);
        assert_eq!(nav.get_display_name(), "example.com");
    }

    /// Only when neither the FS nor the path can produce a name does it fall to the address bar
    /// notation. The name of a tag aggregate is the job of an FS that can look at the definition
    /// table, and the path holds only the stable id (`t1`).
    #[test]
    fn without_any_name_the_tab_falls_back_to_the_address_bar_spelling() {
        let path = VirtualPath::TagQuery { id: "t1".into() };
        let nav = navigator_showing(Arc::new(NamelessFs), path);
        assert_eq!(nav.get_display_name(), "tag://t1");
    }

    // ─── Tabs restored before sign-in / connection — #1802 ──────────────────────────

    /// Creates a tab with the place that was open at the last exit as the start path (the same form
    /// as the restoration of `left_tabs`). With neither authentication nor a connection profile,
    /// every cloud / connection file system fails to resolve.
    fn restored_tab(start: VirtualPath, local_fs: Arc<dyn FileSystem>) -> Navigator {
        restored_tab_with(start, local_fs, vec![])
    }

    fn restored_tab_with(
        start: VirtualPath,
        local_fs: Arc<dyn FileSystem>,
        providers: Vec<Arc<dyn ArchiveProvider>>,
    ) -> Navigator {
        Navigator::new(
            local_fs.clone(),
            local_fs,
            Arc::new(CloudFileSystems::new()),
            Arc::new(AuthServices::new()),
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            Box::new(MockFactory),
            providers,
            start,
        )
    }

    fn dropbox_japanese() -> VirtualPath {
        VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home/%E6%97%A5%E6%9C%AC%E8%AA%9E".to_string(),
        }
    }

    /// The core of #1802. **A cloud not signed in and a connection file system not connected must
    /// not be restored while holding the local FS.**
    ///
    /// If what is held is `local_fs`, that tab alone looks at a different place——the tab name
    /// becomes the spelling of the boundary path (`%E6%97%A5%E6%9C%AC%E8%AA%9E`), and the
    /// enumeration takes the URL as a local path and fails on the Win32 forbidden character (`:`).
    /// The real harm is that it becomes an **error that mentions neither "not signed in" nor "the
    /// input was a URL"**, so three things are looked at as a set: that the FS is not a different
    /// one, that the name has the same spelling as the address bar, and that the reason for the
    /// failure belongs to that scheme.
    ///
    /// Clouds (URL-based / flat-ID-based) and connection file systems are lined up because **the
    /// resolution failure is a single route** (the `Err` of `SchemeProvider::resolve`). Pins across
    /// kinds that the fix is not of the shape where fixing only one leaves the others behind.
    #[test]
    fn a_tab_restored_before_login_does_not_grab_the_local_filesystem() {
        struct Case {
            label: &'static str,
            start: VirtualPath,
            expected_name: &'static str,
            is_expected_cause: fn(&AppError) -> bool,
        }
        let cases = vec![
            Case {
                label: "URL-based cloud (Dropbox)",
                start: dropbox_japanese(),
                expected_name: "日本語",
                is_expected_cause: |e| matches!(e, AppError::DropboxError(_)),
            },
            Case {
                label: "flat-id cloud (Google Drive)",
                start: VirtualPath::from_string("gdrive://root:Google%20Drive/abc123:写真"),
                expected_name: "写真",
                is_expected_cause: |e| matches!(e, AppError::GoogleDriveError(_)),
            },
            Case {
                label: "connection file system (SFTP)",
                start: VirtualPath::Sftp {
                    host: "nas.local".to_string(),
                    port: 22,
                    user: "alice".to_string(),
                    path: "/home/alice/docs".to_string(),
                },
                expected_name: "docs",
                is_expected_cause: |e| matches!(e, AppError::ConnectionNotRegistered(_)),
            },
        ];

        for Case {
            label,
            start,
            expected_name,
            is_expected_cause,
        } in cases
        {
            let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
            let nav = restored_tab(start, local_fs.clone());

            assert!(
                !Arc::ptr_eq(&nav.get_current_fs(), &local_fs),
                "{label}: restored while still holding the local FS"
            );
            assert!(
                nav.get_current_fs().unresolved_cause().is_some(),
                "{label}: the FS itself does not reveal that it is unresolved"
            );
            assert_eq!(
                nav.get_display_name(),
                expected_name,
                "{label}: the tab name has a different spelling from the address bar and breadcrumb"
            );

            let err = nav
                .list_current()
                .expect_err("an unresolved place cannot be enumerated");
            assert!(
                matches!(err, AppError::Unresolved(_)),
                "{label}: the type does not show that no resolution took place: {err:?}"
            );
            assert!(
                is_expected_cause(err.root_cause()),
                "{label}: the reason does not lead to the user's next step: {:?}",
                err.root_cause()
            );
        }
    }

    /// **Switching tabs re-resolves.** `activate_tab` → `refresh_pane` → `navigate_refresh` pass
    /// through [`Navigator::prepare_refresh`], so without re-resolving here an unresolved tab would
    /// stay unresolved forever——even after signing in, that tab would not recover.
    #[test]
    fn refreshing_reresolves_a_tab_that_was_restored_before_login() {
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut nav = restored_tab(dropbox_japanese(), local_fs.clone());

        // If still not signed in, the re-enumeration request also carries the stand-in, not the
        // local FS.
        let before = nav.prepare_refresh();
        assert!(
            before.fs.unresolved_cause().is_some(),
            "the re-enumeration of a still-unresolved tab carries the local FS"
        );

        // The equivalent of signing in (an FS enters the slot).
        let dropbox: Arc<dyn FileSystem> = Arc::new(NamelessFs);
        nav.inject_dropbox_fs(dropbox.clone());

        let after = nav.prepare_refresh();
        assert!(
            Arc::ptr_eq(&after.fs, &dropbox),
            "the re-enumeration after signing in did not re-resolve the real FS"
        );
    }

    /// Re-resolution is done **only when unresolved**.
    ///
    /// **Look with an archive.** For the local FS, `LocalSchemeProvider` returns the same `Arc`, so
    /// even re-resolving every time would preserve identity and this rule could not be measured (it
    /// would pass through as a gatekeeper). An archive has a reuse condition of "do not rebuild if
    /// the current location is the same archive", while `resolve_initial` does not pass the current
    /// location (#1199), so **it always reopens**——an implementation that re-resolves even a
    /// resolved FS would reopen the archive on every re-enumeration.
    #[test]
    fn refreshing_keeps_a_resolved_filesystem_as_is() {
        let local_fs: Arc<dyn FileSystem> =
            Arc::new(MockFileSystem::new(vec!["C:\\test\\data.zip"]));
        let start = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\test\\data.zip"))),
            internal_path: PathBuf::new(),
        };
        let nav = restored_tab_with(
            start,
            local_fs,
            vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>],
        );
        let held = nav.get_current_fs();
        assert!(
            held.unresolved_cause().is_none(),
            "precondition: the archive is resolved"
        );

        assert!(
            Arc::ptr_eq(&nav.prepare_refresh().fs, &held),
            "the resolved FS is rebuilt on every re-enumeration"
        );
    }

    /// **The retry after asking for a key can enumerate with the actual archive FS, not the
    /// stand-in** (PR#1807 review P2).
    ///
    /// A tab that had an archive requiring a key open is restored while holding the stand-in,
    /// because `resolve` returns `ArchivePasswordRequired`. The #1397 prompt can be shown from
    /// there, but the retry after the input (`navigate_to_path` → `prepare_set_path` →
    /// `router.resolve`) **passes the FS of the current location**, so the reuse condition pointing
    /// at the same archive held and the stand-in was returned. The stand-in's `exists()` is always
    /// false, so it became `PathNotFound`, and **even entering the correct password could not
    /// reopen it**. What is pinned is not just that the prompt appears but that the request after
    /// it holds a real FS and can enumerate.
    #[test]
    fn retrying_from_an_unresolved_archive_tab_reaches_the_real_filesystem() {
        use crate::infrastructure::unresolved_filesystem::UnresolvedFileSystem;

        let local_fs: Arc<dyn FileSystem> =
            Arc::new(MockFileSystem::new(vec!["C:\\test\\data.zip"]));
        let inside = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\test\\data.zip"))),
            internal_path: PathBuf::new(),
        };
        let mut nav = restored_tab_with(
            inside.clone(),
            local_fs,
            vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>],
        );
        // Place the state "a key was required and it could not be resolved" as the current
        // location.
        nav.set_current_fs_for_test(Arc::new(UnresolvedFileSystem::new(
            AppError::ArchivePasswordRequired("data.zip".to_string()),
        )));

        let req = nav
            .prepare_set_path(inside)
            .expect("the retry after depositing the key should resolve");

        assert!(
            req.fs.unresolved_cause().is_none(),
            "the retry still holds the stand-in (even entering the correct key cannot open it)"
        );
        assert!(
            Navigator::list_for_request(&req, None, None).is_ok(),
            "it holds the real FS but cannot enumerate"
        );
    }

    /// Setting aside a background tab (#1593) also goes through the same last resort. If, when the
    /// destination cannot be resolved, it fell back to the local FS, the tab that was supposed to
    /// be set aside would end up in the same state as `Navigator::new`.
    #[test]
    fn relocating_to_an_unresolvable_place_does_not_fall_back_to_the_local_filesystem() {
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut nav = make_navigator(local_fs.clone(), "C:\\", vec![]);

        nav.relocate_without_listing(dropbox_japanese());

        assert!(
            !Arc::ptr_eq(&nav.get_current_fs(), &local_fs),
            "when the set-aside destination cannot be resolved, it falls back to the local FS"
        );
        assert!(nav.get_current_fs().unresolved_cause().is_some());
        assert_eq!(nav.get_display_name(), "日本語");
    }

    /// An FS that answers `get_item` from a fixed table of kinds (a missing entry fails), records
    /// every `get_item` and `list_directory` path, and lists one `child.txt` in any directory
    /// (#3147).
    struct KindTableFs {
        kinds: std::collections::HashMap<PathBuf, crate::domain::file_system::FileType>,
        looked_up: std::sync::Mutex<Vec<PathBuf>>,
        listed: std::sync::Mutex<Vec<PathBuf>>,
        /// When set, `get_item` fails as an unreachable server does (a connect timeout).
        unreachable: bool,
        /// The display name `get_item` reports; `None` uses the last path segment.
        item_name: Option<String>,
        /// When set, `location_item` answers "directory" whatever `get_item` says (an S3 object
        /// that shares its name with a prefix).
        location_is_dir: bool,
    }
    impl KindTableFs {
        fn new(kinds: &[(&VirtualPath, crate::domain::file_system::FileType)]) -> Self {
            Self {
                kinds: kinds.iter().map(|(p, k)| (p.to_fs_path(), *k)).collect(),
                looked_up: std::sync::Mutex::new(Vec::new()),
                listed: std::sync::Mutex::new(Vec::new()),
                unreachable: false,
                item_name: None,
                location_is_dir: false,
            }
        }
    }
    impl FileSystem for KindTableFs {
        fn list_directory(
            &self,
            path: &std::path::Path,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.listed.lock().unwrap().push(path.to_path_buf());
            sink.push_batch(vec![FileItem::new(
                "child.txt".into(),
                path.join("child.txt"),
                crate::domain::file_system::FileType::File,
                0,
                None,
                0,
            )]);
            Ok(())
        }
        fn exists(&self, _: &std::path::Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, path: &std::path::Path) -> Result<FileItem, AppError> {
            self.looked_up.lock().unwrap().push(path.to_path_buf());
            if self.unreachable {
                return Err(AppError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "connect timed out",
                )));
            }
            let kind = self
                .kinds
                .get(path)
                .copied()
                .ok_or_else(|| AppError::PathNotFound(path.display().to_string()))?;
            let name = self.item_name.clone().unwrap_or_else(|| {
                path.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
            Ok(FileItem::new(name, path.to_path_buf(), kind, 0, None, 0))
        }
        fn location_item(&self, path: &std::path::Path) -> Result<FileItem, AppError> {
            let item = self.get_item(path)?;
            if self.location_is_dir {
                return Ok(FileItem::new(
                    item.name,
                    item.path,
                    crate::domain::file_system::FileType::Directory,
                    0,
                    None,
                    0,
                ));
            }
            Ok(item)
        }
    }

    const REMOTE_DIR: &str = "sftp://user@host:22/srv/data";
    const REMOTE_FILE: &str = "sftp://user@host:22/srv/data/f.txt";

    fn flagged_request(
        path: &VirtualPath,
        fs: Arc<dyn FileSystem>,
        kind: NavKind,
        file_opens_parent: bool,
    ) -> NavigationRequest {
        NavigationRequest {
            path: path.clone(),
            fs,
            kind,
            target_name: None,
            visibility: VisibilitySource::default(),
            file_opens_parent,
        }
    }

    /// A launch argument that names a remote file resolves to its parent and its name (#3147).
    ///
    /// Fails when: the decision stops redirecting files — a remote file is then listed as a
    /// directory again (an empty folder on WPD / Google Drive).
    #[test]
    fn file_argument_target_redirects_a_file_to_parent_and_name() {
        use crate::domain::file_system::FileType;
        let file = VirtualPath::from_string(REMOTE_FILE);
        for kind in [FileType::File, FileType::Archive] {
            let fs: Arc<dyn FileSystem> = Arc::new(KindTableFs::new(&[(&file, kind)]));
            assert_eq!(
                Navigator::file_argument_target(&file, &fs).unwrap(),
                Some(FileArgumentTarget {
                    parent: VirtualPath::from_string(REMOTE_DIR),
                    name: "f.txt".to_string(),
                    item_path: file.to_fs_path(),
                }),
                "{kind:?}"
            );
        }
    }

    /// The name to focus is the item's display name, not the path's last segment (#3147, PR#3157
    /// review). A `mega://` path ends in a node handle, while the listing's rows carry the display
    /// name.
    ///
    /// Fails when: the name is taken from the path again — the parent opens but the row is not
    /// found, and the cursor falls back to the first row.
    #[test]
    fn file_argument_target_focuses_the_display_name_of_the_item() {
        use crate::domain::file_system::FileType;
        let file = VirtualPath::from_string(REMOTE_FILE);
        let mut table = KindTableFs::new(&[(&file, FileType::File)]);
        table.item_name = Some("Display name.txt".to_string());
        let fs: Arc<dyn FileSystem> = Arc::new(table);
        assert_eq!(
            Navigator::file_argument_target(&file, &fs).unwrap(),
            Some(FileArgumentTarget {
                parent: VirtualPath::from_string(REMOTE_DIR),
                name: "Display name.txt".to_string(),
                item_path: file.to_fs_path(),
            })
        );
    }

    /// The decision asks `location_item`, not `get_item` (#3147, PR#3157 review): an S3 object
    /// that shares its name with a prefix is a file to `get_item` but opens as the folder.
    ///
    /// Fails when: the decision goes back to `get_item` — `/bucket/foo` with keys under `foo/`
    /// redirects to `/bucket`, and the folder's contents can no longer be opened by argument.
    #[test]
    fn file_argument_target_asks_location_item() {
        use crate::domain::file_system::FileType;
        let path = VirtualPath::from_string(REMOTE_FILE);
        let mut table = KindTableFs::new(&[(&path, FileType::File)]);
        table.location_is_dir = true;
        let fs: Arc<dyn FileSystem> = Arc::new(table);
        assert_eq!(Navigator::file_argument_target(&path, &fs).unwrap(), None);
    }

    /// A local physical path takes the same decision on the real `LocalFileSystem` (#3153): a
    /// `--new-window` argument is not checked with `is_dir` by the sender, so a local file reaches
    /// this lookup too and must open its parent with the file focused, while a folder stays.
    ///
    /// Fails when: the local file system does not answer `location_item` with a file kind (the
    /// file is listed as a folder again), or the parent / name is not the physical one.
    #[test]
    fn file_argument_target_redirects_a_local_file() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("a.txt");
        std::fs::write(&file_path, b"x").unwrap();
        let fs: Arc<dyn FileSystem> =
            Arc::new(crate::infrastructure::local_filesystem::LocalFileSystem::new());

        let target =
            Navigator::file_argument_target(&VirtualPath::from_physical(file_path.clone()), &fs)
                .unwrap()
                .expect("a local file should be redirected");
        assert_eq!(
            target.parent,
            VirtualPath::from_physical(fs.canonicalize_path(dir.path()))
        );
        assert_eq!(target.name, "a.txt");

        assert_eq!(
            Navigator::file_argument_target(
                &VirtualPath::from_physical(dir.path().to_path_buf()),
                &fs
            )
            .unwrap(),
            None,
            "a local folder stays a location"
        );
    }

    /// A folder, a kind that is not settled as a file, a failed lookup, and a file whose parent is
    /// another kind of location all keep the argument as a location (#3147). A search location is
    /// never looked up.
    ///
    /// Fails when: the decision redirects on anything but a definite file — a folder argument
    /// would open its parent, and a failed lookup would hide the listing's own error.
    #[test]
    fn file_argument_target_keeps_directories_and_errors() {
        use crate::domain::file_system::FileType;
        let path = VirtualPath::from_string(REMOTE_DIR);
        for kind in [
            FileType::Directory,
            FileType::Symlink,
            FileType::Unknown,
            FileType::ShellNamespace,
        ] {
            let fs: Arc<dyn FileSystem> = Arc::new(KindTableFs::new(&[(&path, kind)]));
            assert_eq!(
                Navigator::file_argument_target(&path, &fs).unwrap(),
                None,
                "{kind:?}"
            );
        }
        let failing: Arc<dyn FileSystem> = Arc::new(KindTableFs::new(&[]));
        assert_eq!(
            Navigator::file_argument_target(&path, &failing).unwrap(),
            None
        );

        // A Google Drive file whose ancestor chain was not completed: its parent is the `cloud://`
        // section, which the Drive file system cannot list.
        let orphan = VirtualPath::from_string("gdrive://1a2B3c4D5e");
        let fs: Arc<dyn FileSystem> = Arc::new(KindTableFs::new(&[(&orphan, FileType::File)]));
        assert_eq!(Navigator::file_argument_target(&orphan, &fs).unwrap(), None);

        let search = VirtualPath::from_string("search://file:///C:/dir?q=foo");
        let fs = Arc::new(KindTableFs::new(&[]));
        let dyn_fs: Arc<dyn FileSystem> = fs.clone();
        assert_eq!(
            Navigator::file_argument_target(&search, &dyn_fs).unwrap(),
            None
        );
        assert!(fs.looked_up.lock().unwrap().is_empty());
    }

    /// A flagged `Settle` of a remote file lists the parent, settles there, and focuses the file
    /// (#3147).
    ///
    /// Fails when: the worker ignores the flag (the file itself is listed), or it lists the parent
    /// but loses the name to focus (the parent opens with nothing selected).
    #[test]
    fn list_for_request_lists_parent_and_targets_file_when_flagged() {
        let file = VirtualPath::from_string(REMOTE_FILE);
        let dir = VirtualPath::from_string(REMOTE_DIR);
        let fs = Arc::new(KindTableFs::new(&[(
            &file,
            crate::domain::file_system::FileType::File,
        )]));
        let req = flagged_request(&file, fs.clone(), NavKind::Settle, true);

        let prepared = Navigator::list_for_request(&req, None, None).unwrap();

        assert_eq!(*fs.listed.lock().unwrap(), vec![dir.to_fs_path()]);
        assert_eq!(prepared.path, dir);
        assert_eq!(prepared.target_name.as_deref(), Some("f.txt"));
        assert_eq!(prepared.target_path, Some(file.to_fs_path()));
    }

    /// Without the flag, or on any kind but `Settle`, `get_item` is never called (#3147).
    ///
    /// Fails when: the check leaks into ordinary navigation, which would add one remote round trip
    /// to every folder opened.
    #[test]
    fn list_for_request_skips_get_item_without_flag() {
        let dir = VirtualPath::from_string(REMOTE_DIR);
        let cases = [
            (NavKind::Settle, false),
            (NavKind::Push, true),
            (NavKind::Replace, true),
            (NavKind::Back, true),
        ];
        for (kind, flag) in cases {
            let fs = Arc::new(KindTableFs::new(&[]));
            let req = flagged_request(&dir, fs.clone(), kind, flag);
            Navigator::list_for_request(&req, None, None).unwrap();
            assert!(
                fs.looked_up.lock().unwrap().is_empty(),
                "{kind:?} flag={flag}: get_item must not be called"
            );
            assert_eq!(*fs.listed.lock().unwrap(), vec![dir.to_fs_path()]);
        }
    }

    /// When the lookup fails, the flagged `Settle` lists the argument itself, as before (#3147).
    ///
    /// Fails when: a failed lookup is read as "file" (the parent opens for a folder that merely
    /// could not be asked), or it aborts the listing (the listing's own error is never shown).
    #[test]
    fn list_for_request_falls_back_when_get_item_fails() {
        let dir = VirtualPath::from_string(REMOTE_DIR);
        let fs = Arc::new(KindTableFs::new(&[]));
        let req = flagged_request(&dir, fs.clone(), NavKind::Settle, true);

        let prepared = Navigator::list_for_request(&req, None, None).unwrap();

        assert_eq!(*fs.looked_up.lock().unwrap(), vec![dir.to_fs_path()]);
        assert_eq!(*fs.listed.lock().unwrap(), vec![dir.to_fs_path()]);
        assert_eq!(prepared.path, dir);
        assert_eq!(prepared.target_name, None);
        assert_eq!(prepared.target_path, None);
    }

    /// A lookup that cannot reach the server is the listing's failure: it is returned without
    /// listing (#3147).
    ///
    /// Fails when: the failure falls back to the listing — an unreachable server then makes the
    /// user wait for two connect timeouts, and a wrong saved password is sent twice.
    #[test]
    fn list_for_request_returns_a_connection_failure_without_listing() {
        let file = VirtualPath::from_string(REMOTE_FILE);
        let mut table = KindTableFs::new(&[]);
        table.unreachable = true;
        let fs = Arc::new(table);
        let req = flagged_request(&file, fs.clone(), NavKind::Settle, true);

        let err = Navigator::list_for_request(&req, None, None)
            .err()
            .expect("an unreachable server fails the listing");

        assert!(
            matches!(&err, AppError::Io(e) if e.kind() == std::io::ErrorKind::TimedOut),
            "{err:?}"
        );
        assert!(fs.listed.lock().unwrap().is_empty(), "it must not list");
    }

    /// A cancel raised while the lookup ran stops before the listing (#3147).
    ///
    /// Fails when: the worker goes on to list after the user moved elsewhere — on a connection file
    /// system that is one more connection nobody waits for.
    #[test]
    fn list_for_request_stops_after_the_lookup_when_cancelled() {
        let file = VirtualPath::from_string(REMOTE_FILE);
        let fs = Arc::new(KindTableFs::new(&[(
            &file,
            crate::domain::file_system::FileType::File,
        )]));
        let req = flagged_request(&file, fs.clone(), NavKind::Settle, true);
        let cancel = AtomicBool::new(true);

        let err = Navigator::list_for_request(&req, Some(&cancel), None)
            .err()
            .expect("a cancelled request does not complete");

        assert!(matches!(err, AppError::OperationCancelled), "{err:?}");
        assert!(fs.listed.lock().unwrap().is_empty(), "it must not list");
    }
}
