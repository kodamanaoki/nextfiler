//! Makes resolution from a scheme (`VirtualPath` variant) to a `FileSystem` a registration-based
//! `SchemeProvider` registry (#691).
//!
//! Formerly `resolve()` of [`FileSystemRouter`](super::FileSystemRouter) handled all the
//! `VirtualPath` variants with one giant match, and the string-comparison guard clauses of pseudo
//! roots and the lazy-creation blocks of clouds were scattered as copies in various places. The
//! "first-match dispatch with `Vec<Arc<dyn _>>` + `supports()`" already proven by the archive
//! [`ArchiveProvider`](crate::domain::archive_provider::ArchiveProvider) is applied horizontally,
//! so that adding a scheme is completed with "one provider + registry registration".
//!
//! The vector built by [`build_scheme_providers`] is evaluated by **first match**, so
//! [`LocalSchemeProvider`], which "accepts any `Physical`", must always be placed last among those
//! that accept `Physical`. Pseudo roots (a `Physical` containing `://`, such as `onedrive-root://`)
//! are claimed before it. [`UnsupportedSchemeProvider`] is placed **right before** it, and stops a
//! `scheme://` that has passed through all the pseudo roots as unsupported (#1302). The order is
//! the very role of these two, so a new `Physical` provider must always be inserted before these
//! two. Only search ([`SearchSchemeProvider`]) and tag aggregation ([`TagQuerySchemeProvider`])
//! need other providers to resolve their targets, so they are pushed last, after those are in place
//! (#652 / #1318). They match only `VirtualPath::Search` / `VirtualPath::TagQuery`, so even behind
//! the catch-all no mix-up occurs.

use super::{CloudFileSystems, is_section_root, section_spec_for};
use crate::application::auth_service::AuthService;
use crate::application::auth_services::AuthServices;
use crate::domain::FileSystem;
use crate::domain::archive_provider::{
    ArchiveFileSystemFactory, ArchiveProvider, is_archive_extension,
};
use crate::domain::auth::ServiceType;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::fs_resolver::LocationFileSystemResolver;
use crate::domain::search_backend::SearchBackendProvider;
use crate::domain::tag::TagId;
use crate::domain::virtual_path::{VirtualPath, unc_server_root, url_scheme};
use crate::infrastructure::box_filesystem::BoxFileSystem;
use crate::infrastructure::dropbox_filesystem::DropboxFileSystem;
use crate::infrastructure::ftp_filesystem::FtpConnections;
use crate::infrastructure::google_drive_filesystem::google_drive_filesystem;
use crate::infrastructure::mega_filesystem::MegaConnections;
use crate::infrastructure::onedrive_filesystem::{OneDriveFileSystem, OneDriveType};
use crate::infrastructure::onedrive_root_filesystem::{ONEDRIVE_ROOT_PATH, OneDriveRootFileSystem};
use crate::infrastructure::pcloud_filesystem::PCloudFileSystem;
use crate::infrastructure::s3_filesystem::S3Connections;
use crate::infrastructure::seafile_filesystem::SeafileConnections;
use crate::infrastructure::search_filesystem::build_search_backends;
use crate::infrastructure::server_share_filesystem::ServerShareFileSystem;
use crate::infrastructure::sftp_filesystem::SftpConnections;
use crate::infrastructure::sharepoint_filesystem::SharePointFileSystem;
use crate::infrastructure::sharepoint_root_filesystem::{
    SHAREPOINT_ROOT_PATH, SHAREPOINT_SITE_PREFIX, SharePointRootFileSystem,
};
use crate::infrastructure::tag_aggregate_filesystem::TagAggregateFileSystem;
use crate::infrastructure::webdav_filesystem::WebDavConnections;
use crate::infrastructure::wpd_filesystem::WpdDevices;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The context other than the resolution target path that is needed for FS resolution.
///
/// Used to pass the current FS and the current path for the reuse judgment of the archive FS (the
/// FS is not rebuilt on a move within the same archive).
///
/// **At a time when it is not anywhere yet (creation of a `Navigator`), `current` is `None`.** If
/// this is filled with "resolution target = current location", the reuse condition that looks only
/// at the path becomes true, and the current FS, which is not the FS of that archive (at creation
/// time `local_fs`), is returned as is (#1199). **An unresolved stand-in (`UnresolvedFileSystem`)
/// does not come here either** (#1802). If an FS that cannot be resolved yet is passed as "the FS
/// of the current location", the reuse condition below returns it instead of the real FS. The place
/// that drops it is the one spot of [`FileSystemRouter::resolve_in`](super::FileSystemRouter).
pub(super) struct ResolveContext<'a> {
    /// The pair of the current location (FS and path). `None` when there is no current location, as
    /// at creation time.
    pub current: Option<(&'a Arc<dyn FileSystem>, &'a VirtualPath)>,
}

/// A provider responsible for FS resolution of a specific scheme (`VirtualPath` variant).
///
/// A registration-based dispatch of the same kind as [`ArchiveProvider`]. Adding a new scheme is
/// completed with one implementation of this trait and registration in [`build_scheme_providers`].
pub(super) trait SchemeProvider: Send + Sync {
    /// Whether this provider can resolve this path.
    fn supports(&self, path: &VirtualPath) -> bool;

    /// Returns the `FileSystem` for a path. The caller calls it only when `supports` is true.
    fn resolve(
        &self,
        path: &VirtualPath,
        ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError>;

    /// Returns the FS of the place `path` points to, but does not check that `path` itself exists
    /// (#2138). The default is the same as [`resolve`](Self::resolve) — only providers that have an
    /// existence gatekeeper (archive, shell) override it.
    ///
    /// The overriding side **delegates both `resolve` and `resolve_unverified` to the inherent
    /// method** (the form of `ArchiveSchemeProvider::fs_and_internal_path`). If the composition
    /// calls the trait's `resolve_unverified` from `resolve`, the moment the override is dropped it
    /// calls back and forth with this default, recurses infinitely, and the whole test binary dies
    /// with a stack overflow.
    fn resolve_unverified(
        &self,
        path: &VirtualPath,
        ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        self.resolve(path, ctx)
    }

    /// Whether the item `path` points to is **actually an archive file** (#1199).
    ///
    /// Used when decomposing an argv / IPC path, to check against the real thing whether "it is
    /// fine to enter beyond this component as an archive". **It cannot be decided by the extension
    /// alone** — on the physical side there can be a directory named `foo.zip`, and inside a ZIP
    /// there can be a directory `assets.zip/`. The list route looks at `entry.is_dir` before the
    /// extension, so unless this is aligned it takes the form "opens from the list but cannot be
    /// opened only from argv".
    ///
    /// The default is `false` (a scheme with no items that can be entered as an archive).
    fn is_archive_file(&self, _path: &VirtualPath) -> bool {
        false
    }
}

/// Whether `item` is a "file that can be entered as an archive". The point is **not to overtake a
/// directory with the extension**, and it is aligned with the same order as the `FileType`
/// determination of `ArchiveFileSystem::list_directory` / `local_filesystem` (directory check ->
/// extension).
///
/// It does not look directly at the `FileType` of `get_item` because `ArchiveFileSystem::get_item`
/// returns only `Directory` / `File` (it is the enumeration side that returns `Archive`).
fn is_enterable_archive_item(item: &crate::domain::FileItem) -> bool {
    item.file_type != crate::domain::FileType::Directory && is_archive_extension(&item.name)
}

/// Determines whether a OneDrive URL is personal (Consumer). Personal: `onedrive.live.com` /
/// `1drv.ms` (personal short share links). Everything else is business.
fn is_personal_onedrive_url(url: &str) -> bool {
    url.contains("onedrive.live.com") || url.contains("1drv.ms")
}

// --- Physical / pseudo root family -----------------------------------------------

/// An ordinary local physical path. It is a **catch-all** that accepts any `Physical`, so it is
/// placed at the end of the registry (pseudo roots are claimed at an earlier stage).
struct LocalSchemeProvider {
    local_fs: Arc<dyn FileSystem>,
}

impl SchemeProvider for LocalSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Physical(_))
    }

    fn resolve(
        &self,
        _path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        Ok(self.local_fs.clone())
    }

    /// Whether it is a local archive **file** that exists. False if it does not exist or is a
    /// directory.
    ///
    /// A path on a host the reachability check finds unreachable is not looked up (#3171). The
    /// callers are on the UI thread (argv / IPC, the startup folder, the address bar and the Go to
    /// Location dialog, among others), and `FindFirstFileW` on such a UNC blocks for about 21
    /// seconds the first time — the window did not appear, or the running one stopped responding,
    /// until it timed out. For a launch argument the verdict is usually already cached (the argv
    /// classification probes these arguments, and a second instance hands its verdict over);
    /// a caller that does not go through that classification (the startup folder, IPC
    /// `ShowItemProperties`) pays at most the probe budget instead. The path is then left
    /// physical, and its listing fails at once with `NetworkUnreachable` on the worker.
    fn is_archive_file(&self, path: &VirtualPath) -> bool {
        let VirtualPath::Physical(p) = path else {
            return false;
        };
        if crate::infrastructure::network_reachability::unreachable_host(p).is_some() {
            return false;
        }
        self.local_fs
            .get_item(p)
            .is_ok_and(|item| is_enterable_archive_item(&item))
    }
}

/// A `Physical` that has the shape of a URL with a scheme but **was accepted by no real scheme**
/// (#1302). It is placed **one before** [`LocalSchemeProvider`].
///
/// `VirtualPath::from_string` drops a string that matches none of the known schemes into
/// `Physical(the input as is)`. Without this, the catch-all local FS would accept it, and
/// `dropbox://home` would be rejected by the Win32 file name rules (`:` is a forbidden character)
/// and become "Invalid file name" (`無効なファイル名です`) — **a message that says not a word about the input
/// being a URL**, and that does not go away by fixing the spelling.
///
/// The point is not to hold a list of known schemes here. The registry is first-match, so pseudo
/// roots (`onedrive-root://` / `sharepoint-root://` / `sharepoint-site://` / section headings) are
/// all already claimed earlier, and **the moment it reaches this position, being unsupported is
/// decided by the structure**. Holding a list would create double management every time a pseudo
/// root is added, and a failure to follow would become a regression of "saying unsupported although
/// it is supported".
///
/// The exception is the not-signed-in placeholders of OneDrive (`onedrive-personal://` /
/// `onedrive-business://`), which do not reach the router because the presentation layer
/// diverts them to the sign-in flow before navigation.
struct UnsupportedSchemeProvider;

/// Chooses the [`AppError`] for an unsupported input (#1302).
///
/// **The judgment is separated from the message.** `fl!` returns the key name as is in a test
/// environment where i18n is uninitialized, so if only the message were returned, mixing up the
/// branches could not be told apart beyond "it was a different string" (the same reason as
/// `SearchUnsupportedReason` of #652).
///
/// `http` / `https` are separated because **https itself is supported**. The URLs of SharePoint /
/// OneDrive / Dropbox arrive with this scheme, so "This scheme is not supported: https://"
/// (`このスキームには対応していません: https://`) is contrary to fact. For the side where support is decided not by
/// the scheme but by the host, the whole URL is shown to tell them apart.
fn unsupported_location_error(input: &str) -> AppError {
    match url_scheme(input) {
        Some(scheme)
            if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") =>
        {
            AppError::UnsupportedUrl(input.to_string())
        }
        Some(scheme) => AppError::UnsupportedScheme(format!("{scheme}://")),
        // It is called only when `supports()` is true, so it does not come here. There is no value
        // in panicking, so it is returned as a generic invalid path.
        None => AppError::InvalidPath(input.to_string().into()),
    }
}

impl SchemeProvider for UnsupportedSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Physical(p) if url_scheme(&p.to_string_lossy()).is_some())
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        // Judge from **the same string** that `supports()` looked at (the content of the
        // `PathBuf`). `VirtualPath::to_string_lossy()` is `to_canonical_url()`, which has a route
        // that writes `Physical` out percent-encoded as `file://...` (returned raw only when it
        // hits `contains("://")`, a separate rule). Reading that one, although what was accepted is
        // `dropbox://home`, the message could say `file://`.
        let VirtualPath::Physical(p) = path else {
            return Err(AppError::InvalidPath(path.to_string_lossy().into()));
        };
        Err(unsupported_location_error(&p.to_string_lossy()))
    }
}

/// The OneDrive top node (`onedrive-root://`). Enumerates the synthetic view that bundles Personal
/// / Business with a read-only pseudo FS (#608). It enumerates always including the placeholders
/// regardless of the authentication state, so it is built every time.
struct OneDriveRootSchemeProvider {
    onedrive_personal_auth_service: Option<Arc<AuthService>>,
    onedrive_business_auth_service: Option<Arc<AuthService>>,
}

impl SchemeProvider for OneDriveRootSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Physical(p) if p.to_string_lossy() == ONEDRIVE_ROOT_PATH)
    }

    fn resolve(
        &self,
        _path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        Ok(Arc::new(OneDriveRootFileSystem::new(
            self.onedrive_personal_auth_service.clone(),
            self.onedrive_business_auth_service.clone(),
        )))
    }
}

/// The SharePoint top node (`sharepoint-root://`) / site node (`sharepoint-site://{url}`).
/// Enumerates the synthetic view that bundles bookmarked sites / libraries with a read-only pseudo
/// FS (#609). Bookmarks can change from time to time, so it is built every time.
struct SharePointRootSchemeProvider {
    cloud_fs: Arc<CloudFileSystems>,
}

impl SchemeProvider for SharePointRootSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Physical(p) if {
            let s = p.to_string_lossy();
            s == SHAREPOINT_ROOT_PATH || s.starts_with(SHAREPOINT_SITE_PREFIX)
        })
    }

    fn resolve(
        &self,
        _path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        Ok(Arc::new(SharePointRootFileSystem::new(
            self.cloud_fs.registered_folder_manager(),
        )))
    }
}

/// The synthetic views of the "Drives", "Cloud Drives", and "Pinned" section headings (#656 /
/// #657). The composition can change from time to time, so it is built every time with `make_fs` of
/// the `section_spec` registry (the wiring is gathered in section_spec, #664).
struct SectionSchemeProvider {
    local_fs: Arc<dyn FileSystem>,
    cloud_fs: Arc<CloudFileSystems>,
}

impl SchemeProvider for SectionSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Physical(p) if is_section_root(&p.to_string_lossy()))
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let VirtualPath::Physical(p) = path else {
            return Err(AppError::InvalidPath(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!("Not a section root: {}", path.to_string_lossy()),
            )));
        };
        let spec = section_spec_for(&p.to_string_lossy())
            .expect("supports() guard guarantees a matching section spec");
        Ok((spec.make_fs)(&self.local_fs, &self.cloud_fs))
    }
}

/// The share list of a server-only UNC (`\\HOST`) (#1489).
///
/// Rust's `std::path` does not regard `\\HOST` as a UNC, and dropping it into
/// [`LocalSchemeProvider`] becomes `FindFirstFileW("\\HOST\*")`, which cannot enumerate the shares.
/// `\\HOST\share` and below are outside the judgment (`unc_server_root` is `None`), so they flow to
/// the local FS.
struct ServerSharesSchemeProvider {
    fs: Arc<dyn FileSystem>,
}

impl SchemeProvider for ServerSharesSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Physical(p) if unc_server_root(p).is_some())
    }

    fn resolve(
        &self,
        _path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        Ok(self.fs.clone())
    }
}

/// A [`LocationFileSystemResolver`] that resolves a location to an FS that can read it (#652 /
/// #1318).
///
/// There are three users — the backend of `search://` (the origin once), the aggregation FS of
/// `tag://{id}` (per item), and tag cleanup (per assignment key, on a background thread, #2138).
/// All of them just "go back to the registry and resolve", so one implementation is enough.
///
/// What it holds is the list **excluding the providers of the synthetic views themselves (search,
/// tag)**. These synthetic views are never a partner of resolution — the base of `search://` never
/// becomes `search://` (the re-search of the Omnibar inherits the base), and the assignment key of
/// a tag is the canonical URL of the real entity, so it does not become `tag://`. By not including
/// itself, **it is structurally guaranteed that resolution does not cycle** (if it were included, a
/// `tags.toml` with a hand-typed `tag://t1` as an assignment key would recurse infinitely).
///
/// The context of the current location ([`ResolveContext::current`]) is not passed. The target is
/// restored from the URL regardless of the current location, so there is no ground for applying a
/// context-dependent optimization such as the reuse of the archive FS (for the same reason as
/// #1199, the resolution target itself must not be passed as the current location).
struct SchemeLocationResolver {
    providers: Vec<Arc<dyn SchemeProvider>>,
}

impl SchemeLocationResolver {
    /// [`resolve_location`](LocationFileSystemResolver::resolve_location) /
    /// [`resolve_location_unverified`](LocationFileSystemResolver::resolve_location_unverified) is
    /// the common body of. After finding the provider by first match, it branches by `verified` to
    /// resolution with or without the gatekeeper (the traversal loop is one).
    fn resolve_with(
        &self,
        location: &VirtualPath,
        verified: bool,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let ctx = ResolveContext { current: None };
        let provider = self
            .providers
            .iter()
            .find(|provider| provider.supports(location))
            .ok_or_else(|| {
                AppError::InvalidPath(ErrorDetail::with_diagnostic(
                    "error-detail-location-mismatch",
                    format!(
                        "No scheme provider for location: {}",
                        location.to_string_lossy()
                    ),
                ))
            })?;
        if verified {
            provider.resolve(location, &ctx)
        } else {
            provider.resolve_unverified(location, &ctx)
        }
    }
}

impl LocationFileSystemResolver for SchemeLocationResolver {
    fn resolve_location(&self, location: &VirtualPath) -> Result<Arc<dyn FileSystem>, AppError> {
        self.resolve_with(location, true)
    }

    fn resolve_location_unverified(
        &self,
        location: &VirtualPath,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        self.resolve_with(location, false)
    }
}

/// A search result location (`search://{base}?q={term}...`, #482). Chooses a backend from the
/// [`SearchBackendProvider`] registry according to the base and the query conditions, and returns
/// the pseudo FS of its search results (#886). The state differs per query, so it is built every
/// time. The default is the recursive-traversal backend that traverses an absolute local folder,
/// and cloud folders (#652), connection-type folders (#1388), and the Recycle Bin (#1586) are taken
/// by dedicated backends. A combination with no corresponding backend becomes an explicit error
/// with the reason attached.
struct SearchSchemeProvider {
    /// The registered registry of search backends (evaluated by first match).
    backends: Vec<Arc<dyn SearchBackendProvider>>,
}

impl SchemeProvider for SearchSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Search { .. })
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let VirtualPath::Search { base, query } = path else {
            return Err(AppError::InvalidPath(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!("Not a search path: {}", path.to_string_lossy()),
            )));
        };
        // Choose the first-match backend by the capability declaration (`supports`) of the base
        // scheme and query conditions. The old "absolute local only" judgment has been moved to
        // `supports` of the recursive-traversal backend (#886).
        for backend in &self.backends {
            if backend.supports(base, query) {
                return backend.create(base, query);
            }
        }
        // No backend accepted the base itself (a relative path, an archive, etc.).
        //
        // "The condition cannot be used" (content search on a cloud base, etc.) **does not come
        // here**. Whether a condition is usable cannot be known without asking the capability
        // declaration of the base FS, and resolving it needs authentication — since `supports` must
        // not look at the authentication state, the backend accepts the whole base and returns
        // [`AppError::SearchUnsupported`] from inside `create`. This division of labor keeps the
        // judgment point at one, and re-guessing the reason here would become double management
        // with the implementation's declaration and drift.
        //
        // **The place is not included in the message.** This notification appears as a toast
        // (`Recoverable`), but the toast at that time was a single line of 320 logical px wide with
        // end ellipsis (`DT_SINGLELINE | DT_END_ELLIPSIS`), and inserting a long URL such as a
        // cloud share link made even the essential reason disappear through the ellipsis (confirmed
        // in the app. In #2772 the toast came to wrap, but a long URL eats up lines, so the
        // decision is not changed). The user is standing at that place now, so there is little
        // value in repeating the place.
        Err(AppError::SearchUnsupported(ErrorDetail::key(
            "search-unsupported-base",
        )))
    }
}

/// The cross-cutting aggregation location of a tag (`tag://{id}`, #1318). Returns a
/// [`TagAggregateFileSystem`] that bundles the assignment table and the per-item FS resolution
/// port.
///
/// What each tag looks at differs, so it is **built at every resolution** (treated the same as
/// `search://`). It matches only [`VirtualPath::TagQuery`], so even if pushed behind the catch-all
/// ([`LocalSchemeProvider`]) no mix-up occurs.
///
/// The assignment table (`tag_manager`) is not injected only in configurations where the tag
/// feature is not wired (tests, headless), and in that case **the "Tags" children do not appear in
/// the tree in the first place**, so normally it is not reached. It can be reached by a hand-typed
/// `tag://t1`, so it is stopped with an explicit error.
struct TagQuerySchemeProvider {
    cloud_fs: Arc<CloudFileSystems>,
    /// The port that looks up the source FS for each item of the aggregation. It is built with a
    /// list that **does not include this provider itself**, so a cycle where resolution returns to
    /// itself does not occur structurally.
    resolver: Arc<dyn LocationFileSystemResolver>,
}

impl SchemeProvider for TagQuerySchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::TagQuery { .. })
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let VirtualPath::TagQuery { id } = path else {
            return Err(AppError::InvalidPath(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!("Not a tag path: {}", path.to_string_lossy()),
            )));
        };
        let Some(store) = self.cloud_fs.tag_manager() else {
            return Err(AppError::InvalidPath(ErrorDetail::key_with(
                "error-detail-tags-unavailable",
                vec![("path", path.to_string_lossy().to_string())],
            )));
        };
        Ok(Arc::new(TagAggregateFileSystem::new(
            store,
            TagId::new(id.clone()),
            self.resolver.clone(),
        )))
    }
}

/// A shell namespace (a virtual folder in the `::{GUID}` form).
struct ShellSchemeProvider {
    shell_fs: Arc<dyn FileSystem>,
}

impl SchemeProvider for ShellSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Shell(_))
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let (fs, s) = self.fs_and_shell_path(path)?;
        let p = PathBuf::from(s);
        if !fs.exists(&p) {
            return Err(AppError::PathNotFound(s.to_string()));
        }
        Ok(fs)
    }

    /// It has no existence gatekeeper (#2138). It only returns `shell_fs` and does not check
    /// whether `s` exists.
    fn resolve_unverified(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        self.fs_and_shell_path(path).map(|(fs, _)| fs)
    }
}

impl ShellSchemeProvider {
    /// Decomposition of the variant and obtaining the FS. The common body of `resolve` /
    /// `resolve_unverified`; the gatekeeper (`exists`) is not here.
    fn fs_and_shell_path<'p>(
        &self,
        path: &'p VirtualPath,
    ) -> Result<(Arc<dyn FileSystem>, &'p str), AppError> {
        let VirtualPath::Shell(s) = path else {
            return Err(AppError::InvalidPath(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!("Not a shell path: {}", path.to_string_lossy()),
            )));
        };
        Ok((self.shell_fs.clone(), s.as_str()))
    }
}

// --- Archive family ---------------------------------------------------------

/// The upper limit of a file that can be opened as a nested archive (bytes, #1094).
///
/// When entering an archive inside an archive, the provider requires the inner archive to be a
/// `Seek`-capable entity, so it is written out to a temporary file. Without an upper limit, a
/// single high-compression-ratio entry could make it consume an arbitrary amount of memory and
/// temporary disk. It is reached by navigation operations (Enter / double-click), so it can be
/// stepped on even without a malicious archive.
///
/// It differs in nature from the limit of preview and link resolution (#1091). That one needs "only
/// the first N bytes", so the limit can be small, but this one **needs the whole inner archive**,
/// so the limit becomes the temporary memory peak as is. 256 MiB is a compromise between enough
/// room to open practical nested archives and a size acceptable as a temporary allocation.
const MAX_NESTED_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;

/// A path inside a compressed archive (physical or nested). On a move within the same archive,
/// `ctx.current_fs` is reused and the FS is not rebuilt.
struct ArchiveSchemeProvider {
    providers: Vec<Arc<dyn ArchiveProvider>>,
    archive_fs_factory: Box<dyn ArchiveFileSystemFactory>,
}

impl ArchiveSchemeProvider {
    /// Generates a `FileSystem` that opens an archive file (physical or nested) and handles its
    /// contents. If `archive_file` is an `Archive` (nested = an archive inside an archive), the
    /// parent archive is opened recursively, the inner archive is extracted to a temporary file,
    /// and then handed to the provider.
    fn open_archive_fs(&self, archive_file: &VirtualPath) -> Result<Arc<dyn FileSystem>, AppError> {
        self.open_archive_fs_bounded(archive_file, MAX_NESTED_ARCHIVE_BYTES)
    }

    /// The body of [`open_archive_fs`](Self::open_archive_fs). Takes the limit per level of inner
    /// archive as an argument (so that tests can drive it at a realistic size. The production
    /// entrance is always [`MAX_NESTED_ARCHIVE_BYTES`]). The limit applies independently at each
    /// level of nesting.
    fn open_archive_fs_bounded(
        &self,
        archive_file: &VirtualPath,
        limit: u64,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match archive_file {
            VirtualPath::Physical(p) => {
                let provider = self.find_archive_provider(p)?;
                // For opening a physical archive directly, the physical path itself is the identity
                // (#1972).
                Ok(self
                    .archive_fs_factory
                    .create(p.clone(), provider, Vec::new(), None))
            }
            VirtualPath::Archive {
                archive_path,
                internal_path,
            } => {
                check_usable_internal_path(internal_path)?;
                // Recursively obtain the content FS of the parent archive and read out the bytes of
                // the inner archive.
                let parent_fs = self.open_archive_fs_bounded(archive_path, limit)?;
                // Read up to the limit + 1 byte (#1094). `open_read()` + `take()` on the reading
                // side is not a defense: `ArchiveFileSystem::open_read()` expands the whole entry
                // into a `Vec<u8>` with `read_entry()` and then returns a `Cursor`, so by the time
                // it returns, the whole amount is already in memory. `open_read_bounded()`
                // delegates to `read_entry_bounded()` and suppresses the expanded amount itself
                // (#1091). This is inside `router.resolve` on the UI thread and there is no token
                // (#2108).
                let mut reader = match parent_fs.open_read_bounded(internal_path, limit + 1, None) {
                    Ok(reader) => reader,
                    // A format that cannot be read sequentially (RAR) cannot extract only the head,
                    // so the provider rejects an excess first by the declared size. It does not
                    // reach the `written > limit` below, so the message is aligned to the same one
                    // here (without aligning, only RAR would get a different message).
                    Err(AppError::ArchiveEntryTooLarge(_)) => {
                        return Err(nested_too_large_error(internal_path, limit));
                    }
                    Err(error) => return Err(error),
                };
                // The provider needs Seek, so the inner archive is extracted to a real file. This
                // is a tar/gz family that chooses the decoder by extension, so the original file
                // name is kept and written out inside a temporary directory.
                let file_name = internal_path.file_name().ok_or_else(|| {
                    AppError::ArchiveError(ErrorDetail::key_with(
                        "error-detail-nested-archive-name",
                        vec![("path", internal_path.display().to_string())],
                    ))
                })?;
                let (temp_dir, file_path, written) =
                    spill_to_temp(&mut reader, file_name, limit + 1)?;
                // Able to write limit + 1 byte = there is more = over the limit. Give up entering.
                // `temp_dir` is dropped at this point and disappears together with the half-written
                // temporary file.
                if written > limit {
                    drop(temp_dir);
                    return Err(nested_too_large_error(internal_path, limit));
                }
                // The provider choice is decided by the file name (extension) of the inner archive.
                let provider = self.find_archive_provider(&file_path)?;
                // **The identity of an archive is not the temporary path** (#1972). `file_path`
                // changes every time it is opened, so looking up the per-archive key there would
                // never hit the key that was entered. The identity can be passed here — this is the
                // only point that holds `archive_file`.
                Ok(self.archive_fs_factory.create(
                    file_path,
                    provider,
                    vec![temp_dir],
                    crate::application::archive_password::identity_of(archive_file),
                ))
            }
            other => Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!("Not an archive path: {}", other.to_string_lossy()),
            ))),
        }
    }

    /// Decomposition of the variant and obtaining the archive's FS (with the reuse judgment). The
    /// common body of `resolve` / `resolve_unverified`; the existence gatekeeper for
    /// `internal_path` is not here.
    fn fs_and_internal_path<'p>(
        &self,
        path: &'p VirtualPath,
        ctx: &ResolveContext,
    ) -> Result<(Arc<dyn FileSystem>, &'p Path), AppError> {
        let VirtualPath::Archive {
            archive_path,
            internal_path,
        } = path
        else {
            return Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!("Not an archive path: {}", path.to_string_lossy()),
            )));
        };
        check_usable_internal_path(internal_path)?;

        // When moving within the same archive, the FS is not regenerated. The premise is that
        // **there is a current location**; if there is none (at creation time), it is always
        // reopened. Treating no current location as "the same path" would reuse an FS that is not
        // the FS of that archive (#1199).
        let reusable = ctx.current.and_then(|(fs, path)| {
            matches!(path, VirtualPath::Archive { archive_path: cur, .. } if cur == archive_path)
                .then(|| fs.clone())
        });

        let fs = match reusable {
            Some(fs) => fs,
            None => self.open_archive_fs(archive_path)?,
        };
        Ok((fs, internal_path.as_path()))
    }

    /// Chooses the `ArchiveProvider` corresponding to the extension.
    fn find_archive_provider(&self, path: &Path) -> Result<Arc<dyn ArchiveProvider>, AppError> {
        self.providers
            .iter()
            .find(|p| p.supports(path))
            .cloned()
            .ok_or_else(|| {
                AppError::ArchiveError(ErrorDetail::key_with(
                    "error-detail-archive-provider-missing",
                    vec![("path", path.display().to_string())],
                ))
            })
    }
}

impl SchemeProvider for ArchiveSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Archive { .. })
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        let (fs, internal_path) = self.fs_and_internal_path(path, ctx)?;

        // Only "certainly absent" becomes `PathNotFound` (#2127). A failure of the reader (an `Io`
        // that used up the resumes on a momentary NAS drop) and "a key is needed"
        // (`ArchivePasswordRequired`) are raised with their reason. If folded into a `bool`
        // `exists`, a momentary drop turned into "path not found", and for a child path of a
        // header-encrypted 7z the route that asks for the key (#1397) disappeared along with it.
        if !fs.try_exists(internal_path)? {
            return Err(AppError::PathNotFound(internal_path.display().to_string()));
        }
        Ok(fs)
    }

    /// It has no existence gatekeeper (#2138). It only does the reuse judgment of the same archive
    /// and `open_archive_fs`, and does not check that `internal_path` exists — when the caller does
    /// its own `try_exists`, as in tag cleanup, the archive need not be opened twice.
    fn resolve_unverified(
        &self,
        path: &VirtualPath,
        ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        self.fs_and_internal_path(path, ctx).map(|(fs, _)| fs)
    }

    /// Whether the in-archive entry is a **file that can be entered as a nested archive** (#1199).
    ///
    /// For the judgment, the parent archive is opened and the kind of the entry is looked up. A
    /// directory named `assets.zip/` can exist inside a ZIP, so promoting to nesting by the
    /// extension alone would disagree with the list route (which looks at `entry.is_dir` first).
    fn is_archive_file(&self, path: &VirtualPath) -> bool {
        let VirtualPath::Archive {
            archive_path,
            internal_path,
        } = path
        else {
            return false;
        };
        let Ok(fs) = self.open_archive_fs(archive_path) else {
            return false;
        };
        fs.get_item(internal_path)
            .is_ok_and(|item| is_enterable_archive_item(&item))
    }
}

// --- Cloud family (generic) ---------------------------------------------------

type Matcher = Box<dyn Fn(&VirtualPath) -> bool + Send + Sync>;
type SlotGet = Box<dyn Fn(&CloudFileSystems) -> Option<Arc<dyn FileSystem>> + Send + Sync>;
type SlotSet = Box<dyn Fn(&CloudFileSystems, Option<Arc<dyn FileSystem>>) + Send + Sync>;
type MakeCloudFs = Box<dyn Fn(Arc<AuthService>) -> Arc<dyn FileSystem> + Send + Sync>;
type MakeError = Box<dyn Fn() -> AppError + Send + Sync>;

/// A lazy-creation provider common to cloud FSs.
///
/// The resolution of the same kind, "if the slot is not filled and authenticated, create it and set
/// it, and finally return the slot", is gathered into one implementation by injecting slot get/set,
/// FS creation, and error creation as closures. [`build_scheme_providers`] builds 6 instances of
/// SharePoint / Google Drive / Dropbox / Box / OneDrive (Personal/Business). OneDrive tells
/// Personal / Business apart by the URL.
struct CloudSchemeProvider {
    matches: Matcher,
    cloud_fs: Arc<CloudFileSystems>,
    auth_service: Option<Arc<AuthService>>,
    get_slot: SlotGet,
    set_slot: SlotSet,
    make_fs: MakeCloudFs,
    not_configured: MakeError,
}

impl SchemeProvider for CloudSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        (self.matches)(path)
    }

    fn resolve(
        &self,
        _path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        if (self.get_slot)(&self.cloud_fs).is_none()
            && let Some(auth) = self.auth_service.as_ref()
            && auth.is_authenticated()?
        {
            let fs = (self.make_fs)(auth.clone());
            (self.set_slot)(&self.cloud_fs, Some(fs));
        }
        (self.get_slot)(&self.cloud_fs).ok_or_else(|| (self.not_configured)())
    }
}

// --- Registry construction ---------------------------------------------------

/// Resolves SFTP (`sftp://`) via the connection holder ([`SftpConnections`]).
///
/// Looks up the [`FileSystem`] of the endpoint (host, port) from the holder. If not connected (the
/// profile / credentials are not saved), it returns [`AppError::ConnectionNotRegistered`], and the
/// UI layer (navigation) guides to the connection dialog. The user name of the address must match
/// the saved connection's (an address without one uses the saved one, #3337). Establishing the
/// russh connection, pooling, and TOFU are handled by the holder and the provider.
struct SftpSchemeProvider {
    connections: Arc<SftpConnections>,
}

impl SchemeProvider for SftpSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        path.is_sftp()
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match path {
            VirtualPath::Sftp {
                host, port, user, ..
            } => self.connections.resolve(host, *port, user),
            other => Err(AppError::InvalidPath(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!("not an sftp path: {}", other.to_string_lossy()),
            ))),
        }
    }
}

/// Resolves FTP / FTPS (`ftp://` / `ftps://`) via the connection holder ([`FtpConnections`]).
///
/// Looks up the [`FileSystem`] of the endpoint (secure, host, port) from the holder. If not
/// connected (the profile / credentials are not saved), it returns
/// [`AppError::ConnectionNotRegistered`], and the UI layer (navigation) guides to the connection
/// dialog. The user name of the address must match the saved connection's (an address without one
/// uses the saved one, #3337). Establishing the suppaftp connection, pooling, and certificate TOFU
/// are handled by the holder and the provider.
struct FtpSchemeProvider {
    connections: Arc<FtpConnections>,
}

impl SchemeProvider for FtpSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        path.is_ftp()
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match path {
            VirtualPath::Ftp {
                host,
                port,
                user,
                secure,
                ..
            } => self.connections.resolve(host, *port, user, *secure),
            other => Err(AppError::InvalidPath(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!("not an ftp path: {}", other.to_string_lossy()),
            ))),
        }
    }
}

/// Resolves WebDAV (`webdav://` / `davs://`) via the connection holder ([`WebDavConnections`]).
///
/// Looks up the [`FileSystem`] of the endpoint (secure, host, port) from the holder. If not
/// connected (the profile is not saved), it returns [`AppError::ConnectionNotRegistered`], and the
/// UI layer (navigation) guides to the connection dialog. The user name of the address must match
/// the saved connection's (an address without one uses the saved one, #3337). Reuse of the HTTP
/// connection and certificate TOFU are handled by the holder and the client.
struct WebDavSchemeProvider {
    connections: Arc<WebDavConnections>,
}

impl SchemeProvider for WebDavSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        path.is_webdav()
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match path {
            VirtualPath::WebDav {
                host,
                port,
                user,
                secure,
                ..
            } => self.connections.resolve(host, *port, user, *secure),
            other => Err(AppError::InvalidPath(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!("not a webdav path: {}", other.to_string_lossy()),
            ))),
        }
    }
}

/// Resolves S3 / S3-compatible (`s3://` / `s3http://`) via the connection holder
/// ([`S3Connections`]).
///
/// Looks up the [`FileSystem`] of the endpoint (secure, host, port, access key ID) from the holder.
/// Unlike WebDAV, **the access key ID is also included in the identity** (because using the same
/// endpoint with several accounts is normal for S3). If not connected, it returns
/// [`AppError::ConnectionNotRegistered`], and the UI layer guides to the connection dialog.
struct S3SchemeProvider {
    connections: Arc<S3Connections>,
}

impl SchemeProvider for S3SchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        path.is_s3()
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match path {
            VirtualPath::S3 {
                host,
                port,
                user,
                secure,
                ..
            } => self.connections.resolve(host, *port, user, *secure),
            other => Err(AppError::InvalidPath(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!("not an s3 path: {}", other.to_string_lossy()),
            ))),
        }
    }
}

/// Resolves Seafile (`seafile://` / `seafilehttp://`) via the connection holder
/// ([`SeafileConnections`]).
///
/// Looks up the [`FileSystem`] of the endpoint (secure, host, port, user) from the holder. As with
/// S3, the user is also included in the identity. If not connected, it returns
/// [`AppError::ConnectionNotRegistered`], and the UI layer guides to the connection dialog.
struct SeafileSchemeProvider {
    connections: Arc<SeafileConnections>,
}

impl SchemeProvider for SeafileSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        path.is_seafile()
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match path {
            VirtualPath::Seafile {
                host,
                port,
                user,
                secure,
                ..
            } => self.connections.resolve(host, *port, user, *secure),
            other => Err(AppError::InvalidPath(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!("not a seafile path: {}", other.to_string_lossy()),
            ))),
        }
    }
}

/// Resolves MEGA (`mega://`) via the connection holder ([`MegaConnections`]) (#2536).
///
/// The host is fixed, so it looks up the [`FileSystem`] of the user name (`user`) from the holder.
/// If the user name is empty, it is the one if there is a single registration, and ambiguous
/// ([`AppError::ConnectionAmbiguous`]) if there are several. If not connected, it returns
/// [`AppError::ConnectionNotRegistered`], and the UI layer guides to the connection dialog.
struct MegaSchemeProvider {
    connections: Arc<MegaConnections>,
}

impl SchemeProvider for MegaSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        path.is_mega()
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match path {
            VirtualPath::Mega { user, .. } => Ok(self.connections.resolve(user)?),
            other => Err(AppError::InvalidPath(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!("not a mega path: {}", other.to_string_lossy()),
            ))),
        }
    }
}

/// Resolves WPD (`wpd://`, MTP/PTP devices) via the device holder ([`WpdDevices`]) (#1401).
///
/// Looks up a connected device by device name (case-insensitive). Enumerating devices only reads
/// the OS PnP list and does not communicate with the devices. If it is not connected, it is
/// [`AppError::DeviceNotConnected`] (it does not guide to the connection dialog).
struct WpdSchemeProvider {
    devices: Arc<WpdDevices>,
}

impl SchemeProvider for WpdSchemeProvider {
    fn supports(&self, path: &VirtualPath) -> bool {
        path.is_wpd()
    }

    fn resolve(
        &self,
        path: &VirtualPath,
        _ctx: &ResolveContext,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        match path {
            VirtualPath::Wpd { device, .. } => self.devices.resolve(device),
            other => Err(AppError::InvalidPath(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!("not a wpd path: {}", other.to_string_lossy()),
            ))),
        }
    }
}

/// Builds the registered vector of scheme resolution providers.
///
/// Evaluation is by **first match**. Pseudo roots (special strings of `Physical`) come first, and
/// [`LocalSchemeProvider`], which accepts any `Physical`, is placed **last among those that accept
/// `Physical`**. Non-`Physical` variants (Search / Archive / Shell / cloud) do not collide with
/// each other, so their order is free.
///
/// Search ([`SearchSchemeProvider`]) and tag aggregation ([`TagQuerySchemeProvider`]) are assembled
/// **after the other providers are in place** (#652 / #1318). When the search origin is a cloud
/// folder, traversal needs that service's FS, and tag aggregation needs the source FS for each
/// item. The other providers hold both resolutions, so they are passed as a
/// [`SchemeLocationResolver`]. **Those two themselves are not included in that list**, so
/// resolution does not cycle.
///
/// The `AuthService` of each cloud is looked up from the [`AuthServices`] registry by
/// [`ServiceType`] (formerly: six `Option<Arc<AuthService>>` arguments).
///
/// In addition to the provider list, the return value includes the location resolution port that
/// can be passed as a [`LocationFileSystemResolver`] (`SchemeLocationResolver` itself, #2138). It
/// is so that the caller (`FileSystemRouter`) can hand it to uses that look it up from a background
/// thread, like tag cleanup.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_scheme_providers(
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
    archive_providers: Vec<Arc<dyn ArchiveProvider>>,
) -> (
    Vec<Arc<dyn SchemeProvider>>,
    Arc<dyn LocationFileSystemResolver>,
) {
    let search_local_fs = local_fs.clone();
    // Tag aggregation looks up the assignment table from `CloudFileSystems`. The
    // `CloudSchemeProvider` below moves `cloud_fs` last, so a clone is taken here.
    let tag_cloud_fs = cloud_fs.clone();
    let mut providers: Vec<Arc<dyn SchemeProvider>> = vec![
        // -- Pseudo roots (special strings of Physical). Claimed before Local --
        Arc::new(OneDriveRootSchemeProvider {
            onedrive_personal_auth_service: auth_services.get(ServiceType::OneDrivePersonal),
            onedrive_business_auth_service: auth_services.get(ServiceType::OneDriveBusiness),
        }),
        Arc::new(SharePointRootSchemeProvider {
            cloud_fs: cloud_fs.clone(),
        }),
        Arc::new(SectionSchemeProvider {
            local_fs: local_fs.clone(),
            cloud_fs: cloud_fs.clone(),
        }),
        // `\\HOST` (a server-only UNC). Claimed before Local (#1489).
        Arc::new(ServerSharesSchemeProvider {
            fs: Arc::new(ServerShareFileSystem::new()),
        }),
        // -- Non-Physical variants --
        Arc::new(ArchiveSchemeProvider {
            providers: archive_providers,
            archive_fs_factory,
        }),
        Arc::new(ShellSchemeProvider { shell_fs }),
        // -- SFTP / FTP / WebDAV / S3 / Seafile / MEGA (remote connections, lazily created per
        // endpoint) --
        Arc::new(SftpSchemeProvider {
            connections: sftp_connections,
        }),
        Arc::new(FtpSchemeProvider {
            connections: ftp_connections,
        }),
        Arc::new(WebDavSchemeProvider {
            connections: webdav_connections,
        }),
        Arc::new(S3SchemeProvider {
            connections: s3_connections,
        }),
        Arc::new(SeafileSchemeProvider {
            connections: seafile_connections,
        }),
        Arc::new(MegaSchemeProvider {
            connections: mega_connections,
        }),
        // -- WPD (MTP/PTP devices. Has no saved connection; enumerates at every resolution and
        // looks up by name) --
        Arc::new(WpdSchemeProvider {
            devices: wpd_devices,
        }),
        // -- Cloud (lazy creation, 7 instances of the generic implementation) --
        Arc::new(CloudSchemeProvider {
            matches: Box::new(|p| matches!(p, VirtualPath::SharePoint { .. })),
            cloud_fs: cloud_fs.clone(),
            auth_service: auth_services.get(ServiceType::SharePoint),
            get_slot: Box::new(|c| c.sharepoint()),
            set_slot: Box::new(|c, fs| c.set_sharepoint(fs)),
            make_fs: Box::new(|auth| Arc::new(SharePointFileSystem::new(auth))),
            not_configured: Box::new(|| {
                let service = "SharePoint".to_string();
                AppError::SharePointError(ErrorDetail::key_with(
                    "error-detail-service-not-signed-in",
                    vec![("service", service)],
                ))
            }),
        }),
        Arc::new(CloudSchemeProvider {
            matches: Box::new(|p| matches!(p, VirtualPath::GoogleDrive { .. })),
            cloud_fs: cloud_fs.clone(),
            auth_service: auth_services.get(ServiceType::GoogleDrive),
            get_slot: Box::new(|c| c.google_drive()),
            set_slot: Box::new(|c, fs| c.set_google_drive(fs)),
            // The export formats (#1885) are received from the **same cell** that `cloud_fs` holds.
            // If only this route of lazy creation were fixed to the default, behavior would split
            // from the FS created right after sign-in.
            make_fs: {
                let export_formats = cloud_fs.google_export_formats();
                Box::new(move |auth| {
                    Arc::new(google_drive_filesystem(auth, export_formats.clone()))
                })
            },
            not_configured: Box::new(|| {
                let service = "Google Drive".to_string();
                AppError::GoogleDriveError(ErrorDetail::key_with(
                    "error-detail-service-not-signed-in",
                    vec![("service", service)],
                ))
            }),
        }),
        Arc::new(CloudSchemeProvider {
            matches: Box::new(|p| matches!(p, VirtualPath::Dropbox { .. })),
            cloud_fs: cloud_fs.clone(),
            auth_service: auth_services.get(ServiceType::Dropbox),
            get_slot: Box::new(|c| c.dropbox()),
            set_slot: Box::new(|c, fs| c.set_dropbox(fs)),
            make_fs: Box::new(|auth| Arc::new(DropboxFileSystem::new(auth))),
            not_configured: Box::new(|| {
                let service = "Dropbox".to_string();
                AppError::DropboxError(ErrorDetail::key_with(
                    "error-detail-service-not-signed-in",
                    vec![("service", service)],
                ))
            }),
        }),
        Arc::new(CloudSchemeProvider {
            matches: Box::new(|p| matches!(p, VirtualPath::Box { .. })),
            cloud_fs: cloud_fs.clone(),
            auth_service: auth_services.get(ServiceType::Box),
            get_slot: Box::new(|c| c.box_storage()),
            set_slot: Box::new(|c, fs| c.set_box_storage(fs)),
            make_fs: Box::new(|auth| Arc::new(BoxFileSystem::new(auth))),
            not_configured: Box::new(|| {
                let service = "Box".to_string();
                AppError::BoxError(ErrorDetail::key_with(
                    "error-detail-service-not-signed-in",
                    vec![("service", service)],
                ))
            }),
        }),
        Arc::new(CloudSchemeProvider {
            matches: Box::new(|p| matches!(p, VirtualPath::PCloud { .. })),
            cloud_fs: cloud_fs.clone(),
            auth_service: auth_services.get(ServiceType::PCloud),
            get_slot: Box::new(|c| c.pcloud()),
            set_slot: Box::new(|c, fs| c.set_pcloud(fs)),
            make_fs: Box::new(|auth| Arc::new(PCloudFileSystem::new(auth))),
            not_configured: Box::new(|| {
                let service = "pCloud".to_string();
                AppError::PCloudError(ErrorDetail::key_with(
                    "error-detail-service-not-signed-in",
                    vec![("service", service)],
                ))
            }),
        }),
        // OneDrive Personal / Business tell the same `OneDrive` variant apart by URL.
        Arc::new(CloudSchemeProvider {
            matches: Box::new(
                |p| matches!(p, VirtualPath::OneDrive { url } if is_personal_onedrive_url(url)),
            ),
            cloud_fs: cloud_fs.clone(),
            auth_service: auth_services.get(ServiceType::OneDrivePersonal),
            get_slot: Box::new(|c| c.onedrive_personal()),
            set_slot: Box::new(|c, fs| c.set_onedrive_personal(fs)),
            make_fs: Box::new(|auth| {
                Arc::new(OneDriveFileSystem::new(auth, OneDriveType::Personal))
            }),
            not_configured: Box::new(|| {
                let service = "OneDrive Personal".to_string();
                AppError::OneDriveError(ErrorDetail::key_with(
                    "error-detail-service-not-signed-in",
                    vec![("service", service)],
                ))
            }),
        }),
        Arc::new(CloudSchemeProvider {
            matches: Box::new(
                |p| matches!(p, VirtualPath::OneDrive { url } if !is_personal_onedrive_url(url)),
            ),
            cloud_fs,
            auth_service: auth_services.get(ServiceType::OneDriveBusiness),
            get_slot: Box::new(|c| c.onedrive_business()),
            set_slot: Box::new(|c, fs| c.set_onedrive_business(fs)),
            make_fs: Box::new(|auth| {
                Arc::new(OneDriveFileSystem::new(auth, OneDriveType::Business))
            }),
            not_configured: Box::new(|| {
                let service = "OneDrive for Business".to_string();
                AppError::OneDriveError(ErrorDetail::key_with(
                    "error-detail-service-not-signed-in",
                    vec![("service", service)],
                ))
            }),
        }),
        // -- Unsupported scheme (#1302). A `scheme://` that has passed through all the pseudo roots
        //    is stopped here before it falls to the local FS. **Always right before
        //    LocalSchemeProvider** (placed after it, it would be claimed by the catch-all and
        //    nothing would happen) --
        Arc::new(UnsupportedSchemeProvider),
        // -- Catch-all (any Physical). Always placed last among those that accept Physical --
        Arc::new(LocalSchemeProvider { local_fs }),
    ];

    // Search and tag aggregation use the list built above for resolving their targets. They match
    // only `VirtualPath::Search` / `VirtualPath::TagQuery`, so even pushed after
    // `LocalSchemeProvider` they do not interfere with the catch-all convention. **These two do not
    // enter the resolver's list**, so a synthetic view never returns resolution to itself.
    let location_resolver = Arc::new(SchemeLocationResolver {
        providers: providers.clone(),
    });
    providers.push(Arc::new(SearchSchemeProvider {
        backends: build_search_backends(
            search_local_fs,
            location_resolver.clone(),
            // The `tag:` matching target (#1319). The assignment table is inserted midway through
            // startup, so the container is passed rather than the value (`CloudFileSystems`
            // implements `TagStoreSource`).
            tag_cloud_fs.clone(),
            tag_cloud_fs.everything_search(),
        ),
    }));
    let location_resolver_for_router: Arc<dyn LocationFileSystemResolver> =
        location_resolver.clone();
    providers.push(Arc::new(TagQuerySchemeProvider {
        cloud_fs: tag_cloud_fs,
        resolver: location_resolver,
    }));
    (providers, location_resolver_for_router)
}

/// An error that conveys that an inner archive cannot be entered because it exceeds the limit
/// (#1094).
///
/// There are two routes by which an excess is detected (reading to the end found limit + 1 bytes /
/// the provider rejected it first by the declared size), but from the user's view it is the same
/// event, so the message is gathered in one place.
fn nested_too_large_error(internal_path: &Path, limit: u64) -> AppError {
    let limit_mb = (limit / (1024 * 1024)) as usize;
    AppError::ArchiveError(ErrorDetail::key_with(
        "archive-nested-too-large",
        vec![
            ("limit", limit_mb.to_string()),
            ("name", internal_path.display().to_string()),
        ],
    ))
}

/// Writes the read stream **up to `max_bytes` bytes** into a temporary directory under the name
/// `file_name`, and returns `(directory guard, written file path, number of bytes written)`.
///
/// Many archive providers require a `Seek`-capable real file, and the tar/gz family decides the
/// decoder from the path's extension, so the original file name (extension) must be kept.
/// `tempfile::NamedTempFile` mixes a random string into the name and cannot keep the extension, so
/// a temporary directory is created and the file is written into it under the original name as is.
///
/// `max_bytes` is a limit on **temporary disk consumption** (#1094). The caller passes the result
/// of `open_read_bounded()` with the limit passed, so normally it is not cut off here, but even if
/// an FS that does not keep the contract is mixed in, the writing too applies it independently so
/// as not to create exposure on the disk side.
///
/// `file_name` comes from inside an archive and is not trusted (#3212). `Path::file_name()` parses
/// a prefix only at the start of a path, so `d/C:evil.zip` yields `C:evil.zip`, and joining that
/// replaces the whole temporary path with the current directory of drive C. The name is reduced to
/// a plain leaf by [`temp_leaf_name`] first, and the joined path is checked to sit directly in the
/// temporary directory before anything is created.
fn spill_to_temp(
    reader: impl Read,
    file_name: &std::ffi::OsStr,
    max_bytes: u64,
) -> Result<(tempfile::TempDir, PathBuf, u64), AppError> {
    let temp_file_error = |message: String| {
        AppError::ArchiveError(ErrorDetail::key_with(
            "error-detail-temp-file-create-failed",
            vec![("message", message)],
        ))
    };
    let dir = tempfile::tempdir().map_err(|e| {
        AppError::ArchiveError(ErrorDetail::key_with(
            "error-detail-temp-dir-create-failed",
            vec![("message", e.to_string())],
        ))
    })?;
    let file_path = dir.path().join(temp_leaf_name(file_name));
    if file_path.parent() != Some(dir.path()) {
        return Err(temp_file_error(format!(
            "The name does not stay inside the temporary folder: {}",
            file_name.to_string_lossy()
        )));
    }
    let mut out = std::fs::File::create(&file_path).map_err(|e| temp_file_error(e.to_string()))?;
    let written = std::io::copy(&mut reader.take(max_bytes), &mut out).map_err(|e| {
        AppError::ArchiveError(ErrorDetail::Localized {
            key: "error-detail-nested-archive-extract-failed",
            args: vec![("message", AppError::from_io(e).as_detail())],
        })
    })?;
    Ok((dir, file_path, written))
}

/// Refuses an archive-internal path that names an entry Windows cannot spell (#3212).
///
/// An archive may hold `d/C:x`, but an internal path is a Windows `Path`: any later `Path::join`
/// or `push` reads a leading letter and `:` as a drive prefix and a new root, and replaces the
/// whole path with `C:x` — a different entry. `VirtualPath::join` / `normalize` keep the parent
/// for such a name (#3250), but a location is handed on to code that joins and pushes freely, and
/// the entry cannot be extracted or copied either, so the location is refused with the reason.
///
/// **Only a component that parses as a drive prefix is refused.** Any other `:` (`File::Spec.3pm`,
/// `2024-01-01T10:00:00` in a tar made on Linux) survives `join` and `normalize()` and is looked
/// up by its spelling, so browsing it keeps working; what cannot be written locally is handled
/// where something is written (`spill_to_temp`, extraction, copying).
fn check_usable_internal_path(internal_path: &Path) -> Result<(), AppError> {
    use std::path::Component;

    let unusable = internal_path.components().any(|c| match c {
        Component::Prefix(_) => true,
        // `d/C:x` spelled whole (as a URL gives it): `C:x` is a `Normal` here, but the next
        // rebuild by `push` would read it as a prefix.
        Component::Normal(part) => matches!(
            Path::new(part).components().next(),
            Some(Component::Prefix(_))
        ),
        _ => false,
    });
    if unusable {
        return Err(unusable_internal_name_error(internal_path));
    }
    Ok(())
}

/// The error of [`check_usable_internal_path`].
fn unusable_internal_name_error(internal_path: &Path) -> AppError {
    AppError::ArchiveError(ErrorDetail::key_with(
        "error-detail-name-forbidden-chars",
        vec![("name", internal_path.display().to_string())],
    ))
}

/// Turns a name taken from inside an archive into a single plain file-name component (#3212).
///
/// Separators, the drive / stream separator `:`, the other characters Windows does not allow in a
/// file name, and control characters become `_`. Nothing else changes: the length and the
/// extension are kept as they are, because the provider for the spilled file is chosen by its
/// extension (`diff_temp::sanitize_file_name` is not used for that reason — it shortens long names
/// down to the last extension only, which turns `….tar.gz` into `….gz`).
///
/// A reserved device name (`LPT1.zip`, `COM1.7z`) gets `_` in front, so that the write goes to a
/// file in the temporary folder rather than to the device; the extension is still kept.
fn temp_leaf_name(name: &std::ffi::OsStr) -> std::ffi::OsString {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let mut units: Vec<u16> = name
        .encode_wide()
        .map(|unit| match unit {
            0..=0x1f
            | 0x7f
            | 0x5c // '\'
            | 0x2f // '/'
            | 0x3a // ':'
            | 0x3c // '<'
            | 0x3e // '>'
            | 0x22 // '"'
            | 0x7c // '|'
            | 0x3f // '?'
            | 0x2a /* '*' */ => u16::from(b'_'),
            unit => unit,
        })
        .collect();
    if crate::domain::file_name::is_reserved_device_name(&String::from_utf16_lossy(&units)) {
        units.insert(0, u16::from(b'_'));
    }
    std::ffi::OsString::from_wide(&units)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::archive_provider::ArchiveEntry;
    use crate::tests::mocks::{CallLog, MockFileSystem};
    use std::sync::Mutex;

    /// The limit of the inner archive used in tests. Using the production value (256 MiB) in tests
    /// makes the allocation unrealistic, so a small value is passed directly to
    /// `open_archive_fs_bounded`. That the production entrance passes the production value is
    /// pinned separately by [`production_entry_point_passes_the_configured_limit`].
    const TEST_LIMIT: u64 = 64;

    /// Whether it is an error conveying an excess of the limit (the form made by
    /// [`nested_too_large_error`]).
    ///
    /// The `Display` of `ErrorDetail` **writes the key and arguments as they are** (it does not
    /// consult the loader), so it is checked by the identity of the key rather than the translated
    /// text. Going through [`ErrorDetail::key`] instead of writing the key string directly is to
    /// tell it apart from the form "comparing the resolved result with the key" (#1663) — that one
    /// occasionally fails depending on the initialization order of i18n.
    fn is_nested_too_large(err: &AppError) -> bool {
        let key = ErrorDetail::key("archive-nested-too-large").to_string();
        matches!(err, AppError::ArchiveError(m) if m.to_string().starts_with(&key))
    }

    // --- Separating unsupported schemes / URLs (#1302) --------------------------

    /// Probes the **dispatch** between the side that shows only the scheme part and the side that
    /// shows the whole URL.
    ///
    /// It is checked by type rather than by message because `fl!` returns the key name in a test
    /// environment where i18n is uninitialized. A string comparison can only say "it was a
    /// different string" and cannot pin which one was chosen.
    #[test]
    fn http_and_https_are_explained_as_urls_not_as_schemes() {
        // https is used by SharePoint / OneDrive / Dropbox, so the scheme cannot be blamed.
        for input in [
            "https://example.com/docs",
            "http://example.com/",
            "HTTPS://Example.com/",
        ] {
            assert!(
                matches!(unsupported_location_error(input), AppError::UnsupportedUrl(u) if u == input),
                "input={input}"
            );
        }
        // Anything else is an unsupported scheme itself. What is inserted is the scheme part
        // including `://`.
        for (input, scheme) in [
            ("dropbox://home", "dropbox://"),
            ("foo://bar", "foo://"),
            ("ms-excel://ofe/open", "ms-excel://"),
        ] {
            assert!(
                matches!(unsupported_location_error(input), AppError::UnsupportedScheme(s) if s == scheme),
                "input={input}"
            );
        }
    }

    /// A dropbox.com URL that is not a place that can be opened **reaches here** and stops at "This
    /// URL cannot be opened" (`この URL は開けません`) (#1800 / #1806).
    ///
    /// Formerly the entrance (`VirtualPath::from_string`) turned `https://www.dropbox.com/`
    /// unconditionally into `VirtualPath::Dropbox`, so it did not reach here, and the FS silently
    /// enumerated the root of the account. **Narrowing the entrance alone does not decide "where
    /// the rejected ones go"**, so it is checked with the real resolution that the landing place is
    /// `UnsupportedUrl` (the side that does not blame the scheme).
    ///
    /// A share link got a resolution route in #1806 and **does not come here** (the contrast below
    /// holds that down).
    #[test]
    fn a_dropbox_page_without_a_location_falls_through_to_the_unsupported_url_error() {
        let ctx = ResolveContext { current: None };
        for input in [
            "https://www.dropbox.com/login",
            "https://www.dropbox.com/h",
            // Even under `/scl/`, anything other than `fi` / `fo` is not a share link (Paper etc.).
            "https://www.dropbox.com/scl/pr/abc123/paper",
            // Next to `/home`.
            "https://www.dropbox.com/homework/x",
        ] {
            let path = VirtualPath::from_string(input);
            assert!(
                UnsupportedSchemeProvider.supports(&path),
                "a URL that is not a place that can be opened should reach here without being claimed as Dropbox: {input}"
            );
            let err = UnsupportedSchemeProvider
                .resolve(&path, &ctx)
                .err()
                .expect("it should be rejected as unsupported");
            assert!(
                matches!(&err, AppError::UnsupportedUrl(u) if u == input),
                "input={input}, err={err:?}"
            );
        }

        // Contrast. Anything under `/home` and share links do not come here (they are claimed as
        // Dropbox).
        for input in [
            "https://www.dropbox.com/home/Work",
            "https://www.dropbox.com/scl/fo/def456/AAA?rlkey=k",
            "https://www.dropbox.com/s/xyz789/notes.txt?dl=0",
        ] {
            assert!(
                !UnsupportedSchemeProvider.supports(&VirtualPath::from_string(input)),
                "a supported place must not be made unsupported: {input}"
            );
        }
    }

    /// An input that does not satisfy `supports()` (not even the shape of a URL) does not claim to
    /// be an unsupported scheme. It is a route that is never reached, but if it claimed so, it
    /// could produce a meaningless message such as "Scheme `C:\Users` is not supported" (in
    /// Japanese, `スキームには対応していません` with `C:\Users` in front).
    #[test]
    fn non_url_input_does_not_claim_an_unsupported_scheme() {
        assert!(matches!(
            unsupported_location_error(r"C:\Users"),
            AppError::InvalidPath(_)
        ));
    }

    /// A minimal provider that handles only the extension `zip`. `open_archive_fs` only "chooses"
    /// the provider and does not read the content, so the reading side is not called.
    struct ZipOnlyProvider;

    impl ArchiveProvider for ZipOnlyProvider {
        fn supported_extensions(&self) -> &[&str] {
            &["zip"]
        }
        fn list_entries(
            &self,
            _: &Path,
            _: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<ArchiveEntry>, AppError> {
            unimplemented!("open_archive_fs does not enumerate")
        }
        fn list_directory(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<ArchiveEntry>, AppError> {
            unimplemented!("open_archive_fs does not enumerate")
        }
        fn exists(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<bool, AppError> {
            unimplemented!("open_archive_fs does not check existence")
        }
        fn read_entry(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Vec<u8>, AppError> {
            unimplemented!("reading is handled by the FileSystem side (MockFileSystem)")
        }
    }

    /// A factory that returns a `MockFileSystem` in place of the `ArchiveFileSystem` to be created,
    /// and leaves a record of the creation.
    ///
    /// The point of this type is that it **holds** the temporary directory guard; if dropped, the
    /// temporary file written on success disappears before the test reads it (in production too,
    /// the same guard holds the lifetime of the FS).
    #[derive(Clone)]
    struct RecordingFactory {
        fs: Arc<MockFileSystem>,
        created: Arc<Mutex<Vec<CreatedFs>>>,
    }

    /// A record of one call of `ArchiveFileSystemFactory::create` (the archive path, the temporary
    /// directory guard, and the archive identity).
    type CreatedFs = (
        PathBuf,
        Vec<tempfile::TempDir>,
        Option<crate::domain::archive_identity::ArchiveIdentity>,
    );

    impl ArchiveFileSystemFactory for RecordingFactory {
        fn create(
            &self,
            archive_path: PathBuf,
            _provider: Arc<dyn ArchiveProvider>,
            temp_guards: Vec<tempfile::TempDir>,
            identity: Option<crate::domain::archive_identity::ArchiveIdentity>,
        ) -> Arc<dyn FileSystem> {
            self.created
                .lock()
                .unwrap()
                .push((archive_path, temp_guards, identity));
            self.fs.clone()
        }

        fn clone_box(&self) -> Box<dyn ArchiveFileSystemFactory> {
            Box::new(self.clone())
        }
    }

    /// Builds a configuration with in-archive entry name -> its content.
    ///
    /// The factory returns the same `MockFileSystem` at every level, so regardless of the number of
    /// nesting levels, the content can be looked up by entry name.
    fn setup(entries: &[(&str, Vec<u8>)]) -> (ArchiveSchemeProvider, RecordingFactory) {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        for (name, bytes) in entries {
            fs.set_read_data(PathBuf::from(name), bytes.clone());
        }
        let factory = RecordingFactory {
            fs,
            created: Arc::new(Mutex::new(Vec::new())),
        };
        let provider = ArchiveSchemeProvider {
            providers: vec![Arc::new(ZipOnlyProvider)],
            archive_fs_factory: Box::new(factory.clone()),
        };
        (provider, factory)
    }

    /// A configuration that only points to `inner.zip` inside `outer.zip` (one level of nesting).
    fn setup_one_level(inner_bytes: Vec<u8>) -> (ArchiveSchemeProvider, RecordingFactory) {
        setup(&[("inner.zip", inner_bytes)])
    }

    fn nested_zip_path() -> VirtualPath {
        VirtualPath::from_archive(PathBuf::from("outer.zip"), PathBuf::from("inner.zip"))
    }

    /// The inner archive is read from the **entrance with a limit** (#1094).
    ///
    /// The verification is done at **the boundary of the call**, not by the number of bytes read.
    /// The contract of `ArchiveFileSystem::open_read()` is to expand the whole entry into a
    /// `Vec<u8>` with `read_entry()` and then return a `Cursor`, so once it goes through there, the
    /// whole amount is in memory no matter how much is truncated afterwards.
    #[test]
    fn nested_archive_is_read_through_the_bounded_entry_point() {
        let (provider, factory) = setup_one_level(vec![b'a'; 8]);

        provider
            .open_archive_fs_bounded(&nested_zip_path(), TEST_LIMIT)
            .expect("it is within the limit, so it should open");

        let calls = factory.fs.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            vec![CallLog::OpenReadBounded(
                PathBuf::from("inner.zip"),
                TEST_LIMIT + 1
            )],
            "it must not go through open_read() without a limit, and the limit is passed as \"+1 for excess detection\""
        );
    }

    /// It does not enter an inner archive that exceeds the limit, and returns an error (#1094).
    #[test]
    fn nested_archive_over_the_limit_is_rejected() {
        // Able to read limit + 1 byte = there is more is the condition of the excess judgment.
        let (provider, factory) = setup_one_level(vec![b'a'; TEST_LIMIT as usize + 1]);

        let Err(err) = provider.open_archive_fs_bounded(&nested_zip_path(), TEST_LIMIT) else {
            panic!("an excess of the limit must not be allowed to enter");
        };

        assert!(
            is_nested_too_large(&err),
            "it should be an error from which an excess of the limit is recognized: {err:?}"
        );
        // The FS of the parent (outer.zip) is created, but the FS of the inner archive is not.
        let created = factory.created.lock().unwrap();
        assert_eq!(
            created.len(),
            1,
            "the FS of the inner archive must not be created: {created:?}"
        );
        assert_eq!(created[0].0, PathBuf::from("outer.zip"));
    }

    /// An inner archive of exactly the limit size can be opened. It does not re-read, and writes
    /// the bytes read with the limit as they are into the temporary file (#1094).
    #[test]
    fn nested_archive_at_the_limit_is_accepted_and_read_once() {
        let bytes = vec![b'z'; TEST_LIMIT as usize];
        let (provider, factory) = setup_one_level(bytes.clone());

        provider
            .open_archive_fs_bounded(&nested_zip_path(), TEST_LIMIT)
            .expect("it should open at exactly the limit");

        assert_eq!(
            factory.fs.calls.lock().unwrap().len(),
            1,
            "it must not re-read after the limit judgment"
        );

        let created = factory.created.lock().unwrap();
        assert_eq!(created.len(), 2, "two FSs, outer and inner, are created");
        let (inner_path, guards, identity) = &created[1];
        assert_eq!(
            inner_path.file_name().unwrap(),
            std::ffi::OsStr::new("inner.zip"),
            "it is written out under a name that keeps the original extension for provider selection"
        );
        assert_eq!(
            guards.len(),
            1,
            "the guard of the temporary directory is passed to the FS"
        );
        // The inner archive has no physical path. The key for looking up a per-archive value (key
        // #1972) is not the `inner_path` that changes every time it is opened but **the identity
        // with the archive chain flattened**.
        let identity = identity
            .as_ref()
            .expect("the identity of the inner archive was not passed to the generator");
        assert_eq!(identity.root(), Path::new("outer.zip"));
        assert_eq!(identity.inside(), [std::ffi::OsString::from("inner.zip")]);
        let (outer_path, _, outer_identity) = &created[0];
        assert_eq!(outer_path, Path::new("outer.zip"));
        assert!(
            outer_identity.is_none(),
            "for opening a physical archive directly, the physical path itself is the identity, and no alias is needed"
        );
        assert_eq!(
            std::fs::read(inner_path).expect("the temporary file should be readable"),
            bytes
        );
    }

    /// The production entrance passes [`MAX_NESTED_ARCHIVE_BYTES`] (#1094).
    ///
    /// The limit itself is verified with a small value for tests, so whether the production value
    /// is actually wired is pinned separately here.
    #[test]
    fn production_entry_point_passes_the_configured_limit() {
        let (provider, factory) = setup_one_level(vec![b'a'; 4]);

        provider
            .open_archive_fs(&nested_zip_path())
            .expect("4 bytes is within the production limit");

        assert_eq!(
            *factory.fs.calls.lock().unwrap(),
            vec![CallLog::OpenReadBounded(
                PathBuf::from("inner.zip"),
                MAX_NESTED_ARCHIVE_BYTES + 1
            )]
        );
    }

    /// An excess of the limit for a format that cannot be read sequentially (RAR) also gets the
    /// same message (#1094).
    ///
    /// The RAR provider cannot extract only the head, so it returns
    /// [`AppError::ArchiveEntryTooLarge`] first by the declared size. If this were passed through,
    /// it would not reach the judgment after writing, and only RAR would get a different message
    /// that is not i18n'd.
    #[test]
    fn provider_side_limit_rejection_yields_the_same_message() {
        /// An FS whose bounded read always fails with "excess of the limit" (a reproduction of the
        /// RAR provider).
        struct TooLargeFs;

        impl FileSystem for TooLargeFs {
            fn list_directory(
                &self,
                _: &Path,
                _: &mut dyn crate::domain::file_system::ListingSink,
                _: Option<&std::sync::atomic::AtomicBool>,
            ) -> Result<(), AppError> {
                Ok(())
            }
            fn exists(&self, _: &Path) -> bool {
                true
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                Ok(Vec::new())
            }
            fn get_item(&self, _: &Path) -> Result<crate::domain::FileItem, AppError> {
                unimplemented!("not looked up on this route")
            }
            fn open_read_bounded(
                &self,
                path: &Path,
                _: u64,
                _: Option<&std::sync::atomic::AtomicBool>,
            ) -> Result<Box<dyn Read + Send>, AppError> {
                Err(AppError::ArchiveEntryTooLarge(path.display().to_string()))
            }
        }

        let provider = ArchiveSchemeProvider {
            providers: vec![Arc::new(ZipOnlyProvider)],
            archive_fs_factory: Box::new(FixedFactory(Arc::new(TooLargeFs))),
        };

        let Err(err) = provider.open_archive_fs_bounded(&nested_zip_path(), TEST_LIMIT) else {
            panic!("an excess of the limit must not be allowed to enter");
        };

        assert!(
            is_nested_too_large(&err),
            "a rejection on the provider side should also be aligned to the same message: {err:?}"
        );
    }

    /// The limit applies **at each level** of nesting (#1094).
    ///
    /// `open_archive_fs_bounded` recurses, so if passing the limit around is botched, only the
    /// inner level slips through. A test with only one level cannot detect that omission.
    #[test]
    fn the_limit_applies_to_every_nesting_level() {
        let (provider, factory) =
            setup(&[("mid.zip", vec![b'm'; 8]), ("inner.zip", vec![b'i'; 8])]);
        // A two-level nesting of outer.zip / mid.zip / inner.zip.
        let path = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::from_archive(
                PathBuf::from("outer.zip"),
                PathBuf::from("mid.zip"),
            )),
            internal_path: PathBuf::from("inner.zip"),
        };

        provider
            .open_archive_fs_bounded(&path, TEST_LIMIT)
            .expect("both levels are within the limit, so it opens");

        assert_eq!(
            *factory.fs.calls.lock().unwrap(),
            vec![
                CallLog::OpenReadBounded(PathBuf::from("mid.zip"), TEST_LIMIT + 1),
                CallLog::OpenReadBounded(PathBuf::from("inner.zip"), TEST_LIMIT + 1),
            ],
            "from outer to inner, every level is read with the same limit"
        );
    }

    /// `spill_to_temp` cuts off the write to temporary disk independently (#1094).
    ///
    /// The limit also applies on the reading side (`open_read_bounded`), but it is made to apply
    /// twice so that no disk-side exposure remains when an FS that does not keep the contract is
    /// mixed in.
    #[test]
    fn spill_to_temp_caps_the_bytes_written_to_disk() {
        let source = [b'x'; 100];

        let (dir, path, written) =
            spill_to_temp(&source[..], std::ffi::OsStr::new("inner.zip"), 10)
                .expect("it should be writable");

        assert_eq!(written, 10);
        assert_eq!(std::fs::read(&path).unwrap(), vec![b'x'; 10]);
        assert!(path.starts_with(dir.path()));
    }

    /// A drive-relative name (`C:…`) that **only this test run uses**, and where a regression
    /// would put a file named by it: the current directory of drive C.
    ///
    /// The name carries the process ID and the time, and is confirmed absent before the test
    /// acts, so a file found there afterwards was created by this run — and removing it can never
    /// touch a file that someone else owns (nothing is removed beforehand).
    fn owned_drive_relative_name(tag: &str) -> (String, PathBuf) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("C:nf3212-{tag}-{}-{nanos}.zip", std::process::id());
        let target = std::path::absolute(&name).unwrap();
        assert!(
            !target.exists(),
            "the name owned by this run already exists: {target:?}"
        );
        (name, target)
    }

    /// Whether the regression wrote `target`; if it did, the file (created by this run, see
    /// [`owned_drive_relative_name`]) is removed again.
    fn took_stray_file(target: &Path) -> bool {
        let escaped = target.exists();
        if escaped {
            let _ = std::fs::remove_file(target);
        }
        escaped
    }

    /// **A drive-relative name stays inside the temporary directory** (#3212).
    ///
    /// `Path::join` with `C:x.zip` replaces the whole temporary path, so without reducing the name
    /// to a plain leaf the file lands in the current directory of drive C. The extension has to
    /// survive, because the provider is chosen by it.
    #[test]
    fn spill_to_temp_keeps_a_drive_relative_name_inside_the_temp_dir() {
        let (name, escape_target) = owned_drive_relative_name("spill");
        let spilled = spill_to_temp(&b"x"[..], std::ffi::OsStr::new(&name), 10);
        let escaped = took_stray_file(&escape_target);
        let (dir, path, _) = spilled.expect("it should be writable");

        assert!(
            !escaped,
            "the spilled file was written to {escape_target:?}"
        );
        assert_eq!(
            path.parent(),
            Some(dir.path()),
            "the spilled file left the temporary directory: {path:?}"
        );
        assert_eq!(path.extension(), Some(std::ffi::OsStr::new("zip")));
        assert!(path.is_file());
    }

    /// Only the characters that change where the name points (or that Windows rejects) are
    /// replaced; the rest of the name, including a long double extension, is kept (#3212).
    #[test]
    fn temp_leaf_name_replaces_only_unsafe_characters() {
        let name = |s: &str| temp_leaf_name(std::ffi::OsStr::new(s));

        assert_eq!(name("C:evil.zip"), "C_evil.zip");
        assert_eq!(name("a.txt:stream"), "a.txt_stream");
        assert_eq!(name("a\\b/c<>\"|?*\u{1}.7z"), "a_b_c_______.7z");
        let long = format!("{}.tar.gz", "n".repeat(200));
        assert_eq!(name(&long), long.as_str());
        assert_eq!(
            name("LPT1.zip"),
            "_LPT1.zip",
            "a device name must not reach the device"
        );
        assert_eq!(name("com1.tar.gz"), "_com1.tar.gz");
        assert_eq!(name("CONSOLE.zip"), "CONSOLE.zip");
    }

    /// A minimal FS with a fixed existence-check answer (for probing the branches of `resolve`).
    struct ProbeFs(fn() -> Result<bool, AppError>);

    impl FileSystem for ProbeFs {
        fn list_directory(
            &self,
            _: &Path,
            _: &mut dyn crate::domain::file_system::ListingSink,
            _: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            unimplemented!("resolve does not enumerate")
        }
        fn exists(&self, path: &Path) -> bool {
            self.try_exists(path).unwrap_or(false)
        }
        fn try_exists(&self, _: &Path) -> Result<bool, AppError> {
            (self.0)()
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &Path) -> Result<crate::domain::FileItem, AppError> {
            unimplemented!("resolve does not look up items")
        }
    }

    /// A factory that merely returns the same FS for any archive (shared by the branches of
    /// `resolve` and the route of exceeding the limit).
    #[derive(Clone)]
    struct FixedFactory(Arc<dyn FileSystem>);

    impl ArchiveFileSystemFactory for FixedFactory {
        fn create(
            &self,
            _: PathBuf,
            _: Arc<dyn ArchiveProvider>,
            _: Vec<tempfile::TempDir>,
            _: Option<crate::domain::archive_identity::ArchiveIdentity>,
        ) -> Arc<dyn FileSystem> {
            self.0.clone()
        }
        fn clone_box(&self) -> Box<dyn ArchiveFileSystemFactory> {
            Box::new(self.clone())
        }
    }

    /// Returns the result of resolving `archive.zip/sub` in a form without the FS's content (only
    /// the `Err` is looked at).
    fn resolve_sub_with(probe: fn() -> Result<bool, AppError>) -> Result<(), AppError> {
        let provider = ArchiveSchemeProvider {
            providers: vec![Arc::new(ZipOnlyProvider)],
            archive_fs_factory: Box::new(FixedFactory(Arc::new(ProbeFs(probe)))),
        };
        let path = VirtualPath::from_archive(PathBuf::from("archive.zip"), PathBuf::from("sub"));
        provider
            .resolve(&path, &ResolveContext { current: None })
            .map(|_| ())
    }

    /// **"Could not read" is not made `PathNotFound`** (#2127). Both an `Io` where the reader used
    /// up its resumes and `ArchivePasswordRequired`, which needs a key, rise to the caller with
    /// their reason. When folded with a `bool` `exists`, a momentary NAS drop turned into "path not
    /// found", and for a child path of a header-encrypted 7z the route that asks for the key
    /// (#1397) did not hold. It fails under the mutation that turns `try_exists` back into `exists`
    /// and the mutation that crushes `Err` into `PathNotFound`.
    #[test]
    fn archive_resolve_reports_a_read_failure_instead_of_path_not_found() {
        let err = resolve_sub_with(|| Err(AppError::Io(std::io::Error::from_raw_os_error(59))))
            .expect_err("it was resolved although the reader is failing");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(59)),
            "returned with something other than Io(59): {err:?}"
        );

        let err = resolve_sub_with(|| Err(AppError::ArchivePasswordRequired("archive.zip".into())))
            .expect_err("it was resolved although a key is needed");
        assert!(
            matches!(err, AppError::ArchivePasswordRequired(_)),
            "returned with something other than ArchivePasswordRequired: {err:?}"
        );

        // Contrast: only "certainly absent" is `PathNotFound`, and if present the FS is returned.
        let err = resolve_sub_with(|| Ok(false)).expect_err("it was resolved although absent");
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
        resolve_sub_with(|| Ok(true)).expect("it cannot be resolved although present");
    }

    /// `resolve_unverified` does not check existence inside the archive (#2138). Even for a path
    /// pointing to a nonexistent entry it returns `Ok`, and there is not a single existence check
    /// (`CallLog::Exists`. `MockFileSystem` records both `exists` and `try_exists` with this) — on
    /// the premise that tag cleanup looks up `try_exists` on its own. The contrasting `resolve`
    /// becomes `PathNotFound` with the same input, and does one existence check for the gatekeeper.
    /// The mutation that removes the `resolve_unverified` override of `ArchiveSchemeProvider`
    /// (falling to the default `resolve`) turns the `resolve_unverified` side red.
    #[test]
    fn archive_resolve_unverified_returns_fs_without_probing() {
        let (provider, factory) = setup(&[]);
        let path =
            VirtualPath::from_archive(PathBuf::from("C:/x/a.zip"), PathBuf::from("gone.txt"));
        let ctx = ResolveContext { current: None };

        let fs = provider
            .resolve_unverified(&path, &ctx)
            .expect("resolve_unverified does not check existence, so it should be Ok");
        assert!(Arc::ptr_eq(
            &fs,
            &(factory.fs.clone() as Arc<dyn FileSystem>)
        ));
        assert!(
            factory
                .fs
                .get_calls()
                .iter()
                .all(|call| !matches!(call, CallLog::Exists(_))),
            "resolve_unverified must not call exists: {:?}",
            factory.fs.get_calls()
        );

        // Contrast: `resolve` is caught by the gatekeeper with the same input, and is
        // `PathNotFound` and calls `exists` once.
        let err = provider
            .resolve(&path, &ctx)
            .err()
            .expect("gone.txt is absent, so resolve should fail");
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
        let exists_calls = factory
            .fs
            .get_calls()
            .into_iter()
            .filter(|call| matches!(call, CallLog::Exists(_)))
            .count();
        assert_eq!(
            exists_calls, 1,
            "the gatekeeper of resolve calls exists only once"
        );
    }

    /// `ShellSchemeProvider::resolve_unverified` has no existence gatekeeper (#2138).
    #[test]
    fn shell_resolve_unverified_skips_existence_gate() {
        let provider = ShellSchemeProvider {
            shell_fs: Arc::new(MockFileSystem::new(vec![])),
        };
        let path = VirtualPath::Shell("::{missing}".to_string());
        let ctx = ResolveContext { current: None };

        provider
            .resolve_unverified(&path, &ctx)
            .expect("resolve_unverified does not check existence, so it should be Ok");
        let err = provider
            .resolve(&path, &ctx)
            .err()
            .expect("a nonexistent shell path should be rejected by resolve");
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// [`SchemeLocationResolver::resolve_location_unverified`] finds the provider and delegates to
    /// `resolve_unverified` (#2138). It turns red under the mutation that delegates to
    /// `resolve_location` (swapping the dispatch of `resolve_unverified` for `resolve`).
    #[test]
    fn location_resolver_unverified_reaches_the_provider() {
        let (provider, factory) = setup(&[]);
        let resolver = SchemeLocationResolver {
            providers: vec![Arc::new(provider)],
        };
        let path =
            VirtualPath::from_archive(PathBuf::from("C:/x/a.zip"), PathBuf::from("gone.txt"));

        resolver
            .resolve_location_unverified(&path)
            .expect("resolve_location_unverified does not check existence, so it should be Ok");
        assert!(
            factory
                .fs
                .get_calls()
                .iter()
                .all(|call| !matches!(call, CallLog::Exists(_))),
            "resolve_location_unverified must not call exists: {:?}",
            factory.fs.get_calls()
        );

        let err = resolver
            .resolve_location(&path)
            .err()
            .expect("gone.txt is absent, so resolve_location should fail");
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// Even with N assignment keys pointing to the same archive, the archive FS is created only
    /// once (#2146). Before sharing it was 4 times.
    ///
    /// If it reverts to the mutation where `TagAggregateFileSystem` looks up `resolver` directly
    /// without going through `ScopedLocationResolver`, `a.zip` alone becomes 3 times (once each for
    /// `x.txt` / `y.txt` / `z.txt`).
    #[test]
    fn tag_listing_creates_one_archive_fs_per_archive() {
        use crate::application::tag_manager::TagManager;
        use crate::domain::file_system::collect_directory;
        use crate::domain::tag::{TagColor, TagStore};
        use crate::infrastructure::tag_aggregate_filesystem::TagAggregateFileSystem;

        let (provider, factory) = setup(&[]);
        let resolver: Arc<dyn LocationFileSystemResolver> = Arc::new(SchemeLocationResolver {
            providers: vec![Arc::new(provider)],
        });
        let store = Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        for name in ["x.txt", "y.txt", "z.txt"] {
            let key = VirtualPath::from_archive(PathBuf::from(r"C:\x\a.zip"), PathBuf::from(name))
                .to_canonical_url();
            store.assign(&key, &tag);
        }
        let b_key = VirtualPath::from_archive(PathBuf::from(r"C:\x\b.zip"), PathBuf::from("w.txt"))
            .to_canonical_url();
        store.assign(&b_key, &tag);

        let fs = TagAggregateFileSystem::new(store, tag.clone(), resolver);
        // It is fine if fetching the entity (get_item) fails and there are 0 rows — what is
        // measured here is the number of creations.
        let _ = collect_directory(&fs, Path::new(&format!("tag://{tag}")));

        let created = factory.created.lock().unwrap();
        let created_paths: Vec<&PathBuf> = created.iter().map(|(p, _, _)| p).collect();
        assert_eq!(
            created.len(),
            2,
            "it should be once each for a.zip and b.zip: {created_paths:?}"
        );
        assert!(
            created_paths.contains(&&PathBuf::from(r"C:\x\a.zip")),
            "{created_paths:?}"
        );
        assert!(
            created_paths.contains(&&PathBuf::from(r"C:\x\b.zip")),
            "{created_paths:?}"
        );
    }

    /// Even if keys pointing to a nested archive are resolved several times in one traversal scope,
    /// the archive FS (parent and inner each) is created only once (#2146). Without sharing, the
    /// parent was opened for each item and the inner was written to a temporary file, so it was 4
    /// times (outer + inner each for `x.txt` / `y.txt`).
    ///
    /// That the traversing side (tag cleanup `collect_missing_keys`) goes through this scope is
    /// pinned by `sweep_counts_confirmed_missing_archive_entry_and_keeps_the_rest` on the
    /// presentation side. Here only the combination of the real `SchemeLocationResolver` and
    /// `ScopedLocationResolver` is measured (a test of application does not call a function of
    /// presentation).
    #[test]
    fn scoped_resolution_creates_one_archive_fs_per_nested_archive() {
        use crate::domain::fs_resolver::ScopedLocationResolver;

        let (provider, factory) = setup_one_level(vec![b'a'; 8]);
        let resolver = SchemeLocationResolver {
            providers: vec![Arc::new(provider)],
        };
        let mut scope = ScopedLocationResolver::new(&resolver);

        for name in ["x.txt", "y.txt"] {
            scope
                .resolve_unverified(&VirtualPath::Archive {
                    archive_path: Box::new(nested_zip_path()),
                    internal_path: PathBuf::from(name),
                })
                .expect("a nested archive within the limit should open");
        }

        let created = factory.created.lock().unwrap();
        assert_eq!(
            created.len(),
            2,
            "it should be outer.zip once and inner once: {:?}",
            created.iter().map(|(p, _, _)| p).collect::<Vec<_>>()
        );
        assert_eq!(
            created[0].0,
            PathBuf::from("outer.zip"),
            "the parent first, once"
        );
    }

    /// Whether the key reaches a nested encrypted archive (#1972).
    ///
    /// **It is passed through with real materials, the real provider, and the real generator.**
    /// Asking a mock generator only "whether the identity was passed" does not test at all whether
    /// the destination actually finds the key with that value — without swapping either the side
    /// that sets the alias or the side that looks it up, it is passed in one line from `resolve` to
    /// the listing.
    mod nested_password {
        use super::*;
        use crate::application::archive_password::ArchivePassword;
        use crate::domain::file_system::collect_directory;

        /// Makes a 7z with `secret.txt` as its single entry, **encrypted including the header**.
        ///
        /// It is header-encrypted (7-Zip's `-mhe=on`) because it is the form where **even the
        /// listing cannot be shown without the key** = it becomes `ArchivePasswordRequired` at the
        /// moment of entering. With content-only encryption, the listing would pass, and whether
        /// the key has arrived could not be measured by the listing.
        fn make_header_encrypted_7z(path: &Path, password: &str) {
            use sevenz_rust2::encoder_options::AesEncoderOptions;
            use sevenz_rust2::{ArchiveWriter, EncoderMethod, Password};

            let source = path.parent().unwrap().join("secret.txt");
            std::fs::write(&source, b"Top Secret").unwrap();

            let mut writer = ArchiveWriter::create(path).unwrap();
            writer.set_encrypt_header(true);
            writer.set_content_methods(vec![
                AesEncoderOptions::new(Password::new(password)).into(),
                EncoderMethod::LZMA2.into(),
            ]);
            writer
                .push_archive_entry(
                    sevenz_rust2::ArchiveEntry::from_path(&source, "secret.txt".to_string()),
                    Some(std::fs::File::open(&source).unwrap()),
                )
                .unwrap();
            writer.finish().unwrap();
            std::fs::remove_file(&source).unwrap();

            // Check of the premise: is it in a form that cannot be opened without the key?
            assert!(
                sevenz_rust2::ArchiveReader::open(path, Password::empty()).is_err(),
                "it is not header-encrypted (the material is not the form to be tried)"
            );
        }

        /// Makes a ZIP that merely contains `inner` uncompressed (the outer has no key).
        fn make_zip_containing(path: &Path, inner: &Path) {
            use std::io::Write;
            use zip::write::SimpleFileOptions;

            let file = std::fs::File::create(path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file(
                    inner.file_name().unwrap().to_string_lossy().into_owned(),
                    SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
                )
                .unwrap();
            writer.write_all(&std::fs::read(inner).unwrap()).unwrap();
            writer.finish().unwrap();
        }

        /// The material where `outer.zip` (no key) contains only one `inner.7z` (header-encrypted).
        ///
        /// The physical `inner.7z` is **deleted**. If left, it would be unclear whether the key is
        /// found by the physical path or by the identity.
        fn nested_fixture(dir: &Path) -> PathBuf {
            let inner = dir.join("inner.7z");
            make_header_encrypted_7z(&inner, "hunter2");
            let outer = dir.join("outer.zip");
            make_zip_containing(&outer, &inner);
            std::fs::remove_file(&inner).unwrap();
            outer
        }

        /// **It goes through the same wiring as production.** If the provider and generator were
        /// reassembled on our own here, not a single test would fail even if the wiring on the
        /// `main` side (distributing the same `Arc` to both) broke.
        fn provider_with(store: &Arc<ArchivePassword>) -> ArchiveSchemeProvider {
            let (providers, archive_fs_factory) =
                crate::infrastructure::archive_wiring::archive_wiring(
                    Arc::new(crate::application::archive_encoding::ArchiveEncoding::default()),
                    store.clone(),
                );
            ArchiveSchemeProvider {
                providers,
                archive_fs_factory,
            }
        }

        /// The `inner.7z` inside `outer.zip` itself (= the path pointing to the inner archive).
        fn inner_archive(outer: &Path) -> VirtualPath {
            VirtualPath::from_archive(outer.to_path_buf(), PathBuf::from("inner.7z"))
        }

        /// The root of `inner.7z` (the state of being inside the inner archive).
        fn inner_root(outer: &Path) -> VirtualPath {
            VirtualPath::Archive {
                archive_path: Box::new(inner_archive(outer)),
                internal_path: PathBuf::new(),
            }
        }

        fn list_inner(
            provider: &ArchiveSchemeProvider,
            outer: &Path,
        ) -> Result<Vec<crate::domain::FileItem>, AppError> {
            let path = inner_root(outer);
            let fs = provider.resolve(&path, &ResolveContext { current: None })?;
            collect_directory(fs.as_ref(), Path::new(""))
        }

        /// Premise: if no key has been deposited at all, it fails with "a key is needed" (the
        /// material is effective).
        #[test]
        fn without_a_key_the_inner_archive_reports_that_one_is_required() {
            let dir = tempfile::tempdir().unwrap();
            let outer = nested_fixture(dir.path());
            let store = Arc::new(ArchivePassword::new());

            assert!(
                matches!(
                    list_inner(&provider_with(&store), &outer),
                    Err(AppError::ArchivePasswordRequired(_))
                ),
                "not even the fact that a key is needed was conveyed (the material is not the form to be tried)"
            );
        }

        /// **A key deposited under the identity reaches the provider** (the main point of #1972).
        ///
        /// The route to reach it is "identity -> alias of the temporary path -> lookup by the
        /// provider", and if any one place is cut, it is the same as having no key.
        #[test]
        fn a_key_stored_under_the_inner_archive_identity_opens_it() {
            let dir = tempfile::tempdir().unwrap();
            let outer = nested_fixture(dir.path());
            let store = Arc::new(ArchivePassword::new());
            let identity =
                crate::application::archive_password::identity_of(&inner_archive(&outer))
                    .expect("the identity of the nested archive");
            store.set(&identity, Some("hunter2".to_string()));

            let items = list_inner(&provider_with(&store), &outer)
                .expect("it should open with the deposited key");

            assert!(
                items.iter().any(|item| item.name == "secret.txt"),
                "the key arrived but the content did not appear: {:?}",
                items.iter().map(|i| &i.name).collect::<Vec<_>>()
            );
        }

        /// **It also works when reopened.** The temporary path changes every time it is opened, so
        /// an implementation that merely happened to hit on the first time (copying the key to the
        /// temporary path, etc.) fails here.
        #[test]
        fn the_key_still_works_when_the_inner_archive_is_opened_again() {
            let dir = tempfile::tempdir().unwrap();
            let outer = nested_fixture(dir.path());
            let store = Arc::new(ArchivePassword::new());
            let identity =
                crate::application::archive_password::identity_of(&inner_archive(&outer)).unwrap();
            store.set(&identity, Some("hunter2".to_string()));

            let provider = provider_with(&store);
            list_inner(&provider, &outer).expect("first time");
            list_inner(&provider, &outer)
                .expect("second time (reopened with a different temporary path)");
        }

        /// **It does not open with a key deposited under the outermost shell.** An inner archive
        /// can have a key different from the outer's, so if the root physical archive were the key,
        /// the outer key and the inner key would be folded into the same archive.
        #[test]
        fn a_key_stored_under_the_outermost_archive_does_not_open_the_inner_one() {
            let dir = tempfile::tempdir().unwrap();
            let outer = nested_fixture(dir.path());
            let store = Arc::new(ArchivePassword::new());
            store.set(
                &crate::domain::archive_identity::ArchiveIdentity::physical(outer.clone()),
                Some("hunter2".to_string()),
            );

            assert!(
                matches!(
                    list_inner(&provider_with(&store), &outer),
                    Err(AppError::ArchivePasswordRequired(_))
                ),
                "the inner archive was opened with the outermost key (the key folds the archives)"
            );
        }

        /// Makes a ZIP containing `inner.7z` (plain) **as an AES-encrypted entry**.
        ///
        /// An entry-encrypted ZIP **holds names and sizes in plain text in the central directory**,
        /// so the listing passes without a key. The key is needed only when reading the content —
        /// that is, the form "the listing of `outer.zip` was visible, and it is asked only when
        /// trying to enter `inner.7z`".
        fn make_encrypted_zip_containing(path: &Path, inner: &Path, password: &str) {
            use std::io::Write;
            use zip::write::SimpleFileOptions;

            let file = std::fs::File::create(path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file(
                    inner.file_name().unwrap().to_string_lossy().into_owned(),
                    SimpleFileOptions::default()
                        .with_aes_encryption(zip::AesMode::Aes256, password),
                )
                .unwrap();
            writer.write_all(&std::fs::read(inner).unwrap()).unwrap();
            writer.finish().unwrap();

            // Check of the premise: the listing appears without the key (if it does not, this
            // material is not the form to be measured).
            let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
            assert!(archive.by_index_raw(0).unwrap().encrypted());
        }

        /// The material where a plain `inner.7z` is put inside `outer.zip`, which needs a key.
        fn outer_encrypted_fixture(dir: &Path) -> PathBuf {
            let inner = dir.join("inner.7z");
            {
                use sevenz_rust2::ArchiveWriter;
                let source = dir.join("plain.txt");
                std::fs::write(&source, b"plain").unwrap();
                let mut writer = ArchiveWriter::create(&inner).unwrap();
                writer
                    .push_archive_entry(
                        sevenz_rust2::ArchiveEntry::from_path(&source, "plain.txt".to_string()),
                        Some(std::fs::File::open(&source).unwrap()),
                    )
                    .unwrap();
                writer.finish().unwrap();
                std::fs::remove_file(&source).unwrap();
            }
            let outer = dir.join("outer.zip");
            make_encrypted_zip_containing(&outer, &inner, "hunter2");
            std::fs::remove_file(&inner).unwrap();
            outer
        }

        /// **If the outer one demanded the key, the failure names that outer one** (the boundary
        /// measured in #1972).
        ///
        /// The merge point that asks for the key (`begin_password_prompt`) uses the identity of the
        /// archive it tried to open as the key. That suffices because **the failure that reaches
        /// there is always that of the innermost archive** — in the form where the outer one
        /// demands the key (an archive inside an entry-encrypted ZIP), `resolve` itself fails,
        /// navigation falls to the message box of `show_navigation_error`, and does not take the
        /// route of the prompt (confirmed in the app on 2026-09-03. main behaves the same = not a
        /// difference made by #1972). Here that boundary is pinned together with the material — if
        /// the route where the outer one demands the key is to be connected to the prompt, the way
        /// of deciding the key must be reviewed together.
        #[test]
        fn a_password_required_by_the_outer_archive_names_the_outer_archive() {
            let dir = tempfile::tempdir().unwrap();
            let outer = outer_encrypted_fixture(dir.path());
            let store = Arc::new(ArchivePassword::new());

            let Err(error) = list_inner(&provider_with(&store), &outer) else {
                panic!("it opened although there is no outer key");
            };
            assert!(
                matches!(
                    error.root_cause(),
                    AppError::ArchivePasswordRequired(name) if name == "outer.zip"
                ),
                "it is not recognized that the archive that demanded the key is the outer one: {error:?}"
            );
        }

        /// With the key deposited under the outer one, it opens even the inner archive beyond (do
        /// not break it with #1972).
        #[test]
        fn a_key_stored_for_the_outer_archive_opens_the_inner_one() {
            let dir = tempfile::tempdir().unwrap();
            let outer = outer_encrypted_fixture(dir.path());
            let store = Arc::new(ArchivePassword::new());
            store.set(
                &crate::domain::archive_identity::ArchiveIdentity::physical(outer.clone()),
                Some("hunter2".to_string()),
            );

            let items = list_inner(&provider_with(&store), &outer)
                .expect("with the outer key it should open even the inner one");
            assert!(items.iter().any(|item| item.name == "plain.txt"));
        }

        /// **The alias disappears together with the FS.** The temporary path never appears again,
        /// so there is no reason to leave it.
        #[test]
        fn the_alias_is_gone_once_the_archive_file_system_is_dropped() {
            let dir = tempfile::tempdir().unwrap();
            let outer = nested_fixture(dir.path());
            let store = Arc::new(ArchivePassword::new());
            let provider = provider_with(&store);

            let fs = provider
                .open_archive_fs(&inner_archive(&outer))
                .expect("the FS itself can be created even without a key");
            assert_eq!(
                store.alias_count(),
                1,
                "the alias of the inner archive has not been set"
            );

            drop(fs);
            assert_eq!(
                store.alias_count(),
                0,
                "the alias remains although the FS is gone"
            );
        }
    }

    /// An entry whose name Windows cannot spell (`d/C:x`, `d/ab:c`) is refused with that reason
    /// instead of being reached through a path that lost its parent, and nothing is written
    /// outside the temporary folder on the way (#3212). Driven through the production wiring with
    /// real archives, so that the route — the join from the listing row, the bounded read, the
    /// spill and the provider chosen by extension — is the one the app takes.
    mod unusable_entry_names {
        use super::*;
        use crate::application::archive_password::ArchivePassword;
        use crate::domain::file_system::collect_directory;
        use std::io::{Read, Write};
        use zip::write::SimpleFileOptions;

        fn provider() -> ArchiveSchemeProvider {
            let (providers, archive_fs_factory) =
                crate::infrastructure::archive_wiring::archive_wiring(
                    Arc::new(crate::application::archive_encoding::ArchiveEncoding::default()),
                    Arc::new(ArchivePassword::new()),
                );
            ArchiveSchemeProvider {
                providers,
                archive_fs_factory,
            }
        }

        /// `outer.zip` in `dir`, holding the given entries; `inner.zip`-style bodies are a zip
        /// with `hello.txt`.
        fn outer_with(dir: &Path, names: &[&str]) -> PathBuf {
            let inner = zip_bytes(&[("hello.txt", b"hello")]);
            let entries: Vec<(&str, &[u8])> =
                names.iter().map(|n| (*n, inner.as_slice())).collect();
            let outer = dir.join("outer.zip");
            std::fs::write(&outer, zip_bytes(&entries)).unwrap();
            outer
        }

        /// The root of the archive `archive` (the state of being inside it).
        fn root_of(archive: VirtualPath) -> VirtualPath {
            VirtualPath::Archive {
                archive_path: Box::new(archive),
                internal_path: PathBuf::new(),
            }
        }

        /// Resolves `path` and lists its root.
        fn list_root(
            provider: &ArchiveSchemeProvider,
            path: &VirtualPath,
        ) -> Result<Vec<crate::domain::FileItem>, AppError> {
            provider
                .resolve(path, &ResolveContext { current: None })
                .and_then(|fs| collect_directory(fs.as_ref(), Path::new("")))
        }

        fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            for (name, body) in entries {
                writer
                    .start_file(
                        *name,
                        SimpleFileOptions::default()
                            .compression_method(zip::CompressionMethod::Stored),
                    )
                    .unwrap();
                writer.write_all(body).unwrap();
            }
            writer.finish().unwrap().into_inner()
        }

        /// The route the app takes: a row named `C:…` is joined onto the current folder `d`. The
        /// join keeps `d` (#3250; `Path::join` alone would drop it), and the result must be the
        /// refusal naming the entry — not "entry not found" — with nothing written on the way.
        #[test]
        fn a_nested_archive_entered_from_its_row_is_refused_with_its_name() {
            let (leaf, escape_target) = owned_drive_relative_name("row");
            let dir = tempfile::tempdir().unwrap();
            let outer = outer_with(dir.path(), &[&format!("d/{leaf}")]);
            let row = VirtualPath::from_archive(outer, PathBuf::from("d"))
                .join(&leaf)
                .unwrap();
            let VirtualPath::Archive { internal_path, .. } = &row else {
                unreachable!()
            };
            let spelled = internal_path.clone();
            assert_eq!(spelled, PathBuf::from(format!(r"d\{leaf}")));

            let listed = list_root(&provider(), &root_of(row));
            let escaped = took_stray_file(&escape_target);

            assert!(
                !escaped,
                "the inner archive was written outside the temporary folder"
            );
            assert_eq!(
                format!("{:?}", listed.map(|_| ())),
                format!("{:?}", Err::<(), _>(unusable_internal_name_error(&spelled))),
            );
        }

        /// **A file named like `C:x.txt` in an archive folder is never read as the root entry of
        /// the same name** (#3250, the completion test of the Issue).
        ///
        /// The row is joined onto its folder — the merge point every key and location built from a
        /// row goes through — and the result is used both ways the app uses an archive path: as a
        /// location (resolved, which refuses the name as #3212 does) and as an entry of the
        /// archive's file system (read by its spelling, which finds the entry in `d`). Neither may
        /// return the root entry's contents.
        #[test]
        fn a_drive_like_file_joined_under_a_folder_never_reads_the_root_entry() {
            let dir = tempfile::tempdir().unwrap();
            let outer = dir.path().join("drive.zip");
            std::fs::write(
                &outer,
                zip_bytes(&[
                    ("C:x.txt", b"ROOT-ENTRY"),
                    ("d/a.txt", b"plain"),
                    ("d/C:x.txt", b"INNER-ENTRY"),
                ]),
            )
            .unwrap();
            let archive = VirtualPath::Physical(outer.clone());
            let folder = VirtualPath::from_archive(outer, PathBuf::from("d"));
            let row = folder.join("C:x.txt").unwrap();

            // As a location: refused with the forbidden-characters reason, naming the entry.
            match provider().resolve(&row, &ResolveContext { current: None }) {
                Err(error) => assert_eq!(
                    format!("{error:?}"),
                    format!(
                        "{:?}",
                        unusable_internal_name_error(Path::new(r"d\C:x.txt"))
                    )
                ),
                Ok(_) => panic!("the drive-like name was accepted as a location"),
            }

            // As an entry of the archive's file system: the one in `d`.
            let fs = provider().open_archive_fs(&archive).unwrap();
            let mut body = String::new();
            fs.open_read(&row.to_fs_path())
                .expect("the entry in `d` should be readable by its spelling")
                .read_to_string(&mut body)
                .unwrap();
            assert_ne!(body, "ROOT-ENTRY", "the root entry was read instead");
            assert_eq!(body, "INNER-ENTRY");
        }

        /// At the archive root the drive-like name is the first component of the internal path.
        /// Navigation normalizes every location before it is resolved, and that normalization
        /// added a root separator after `C:` (`C:\nf….zip`), so the refusal named an entry the
        /// archive does not hold (#3292). It must name the row as spelled.
        #[test]
        fn a_nested_archive_at_the_root_is_refused_with_its_spelling() {
            let (leaf, escape_target) = owned_drive_relative_name("root");
            let dir = tempfile::tempdir().unwrap();
            let outer = outer_with(dir.path(), &[&leaf]);
            let row = VirtualPath::from_archive(outer, PathBuf::new())
                .join(&leaf)
                .unwrap();
            let entered = crate::application::navigator::PathResolver::normalize(&row, row.clone());

            let listed = list_root(&provider(), &root_of(entered));
            let escaped = took_stray_file(&escape_target);

            assert!(
                !escaped,
                "the inner archive was written outside the temporary folder"
            );
            assert_eq!(
                format!("{:?}", listed.map(|_| ())),
                format!(
                    "{:?}",
                    Err::<(), _>(unusable_internal_name_error(Path::new(&leaf)))
                ),
            );
        }

        /// Spelled with its whole path (`d/C:…`, as a URL would give it) the entry is refused the
        /// same way, before anything is read or spilled.
        #[test]
        fn a_nested_archive_spelled_with_its_full_path_is_refused_too() {
            let (leaf, escape_target) = owned_drive_relative_name("full");
            let dir = tempfile::tempdir().unwrap();
            let full = format!("d/{leaf}");
            let outer = outer_with(dir.path(), &[&full]);
            let archive = VirtualPath::from_archive(outer, PathBuf::from(&full));

            let listed = list_root(&provider(), &root_of(archive));
            let escaped = took_stray_file(&escape_target);

            assert!(
                !escaped,
                "the inner archive was written outside the temporary folder"
            );
            assert_eq!(
                format!("{:?}", listed.map(|_| ())),
                format!(
                    "{:?}",
                    Err::<(), _>(unusable_internal_name_error(Path::new(&full)))
                ),
            );
        }

        /// A `:` that is not a drive prefix (`File::Spec`, a time-named folder of a tar made on
        /// Linux) survives the join and is looked up by its spelling, so the folder stays
        /// browsable — the refusal is only for what loses its parent.
        #[test]
        fn a_folder_with_a_colon_that_is_not_a_drive_prefix_still_opens() {
            let dir = tempfile::tempdir().unwrap();
            let outer = outer_with(dir.path(), &["d/10:30/inner.zip"]);
            let folder = VirtualPath::from_archive(outer, PathBuf::from("d"))
                .join("10:30")
                .unwrap();

            let fs = provider()
                .resolve(&folder, &ResolveContext { current: None })
                .expect("the folder should open");
            let VirtualPath::Archive { internal_path, .. } = &folder else {
                unreachable!()
            };
            let items = collect_directory(fs.as_ref(), internal_path).unwrap();
            assert!(
                items.iter().any(|item| item.name == "inner.zip"),
                "the folder's content did not appear: {:?}",
                items.iter().map(|i| &i.name).collect::<Vec<_>>()
            );
        }

        /// A nested archive with such a `:` opens too: its temporary copy is written under a
        /// name with the `:` replaced (`File::Spec.zip` as a Windows name is a stream of `File`
        /// and cannot be created).
        #[test]
        fn a_nested_archive_with_a_colon_that_is_not_a_drive_prefix_opens() {
            let dir = tempfile::tempdir().unwrap();
            let outer = outer_with(dir.path(), &["d/File::Spec.zip"]);
            let row = VirtualPath::from_archive(outer, PathBuf::from("d"))
                .join("File::Spec.zip")
                .unwrap();

            let items =
                list_root(&provider(), &root_of(row)).expect("the inner archive should open");
            assert!(
                items.iter().any(|item| item.name == "hello.txt"),
                "the inner archive's content did not appear: {:?}",
                items.iter().map(|i| &i.name).collect::<Vec<_>>()
            );
        }
    }
}
