//! The WebDAV implementation of `FileSystem` / [`WritableFileSystem`] (#870).
//!
//! The asynchronous reqwest ([`WebDavClient`]) is bridged to the synchronous contract with
//! [`block_on_async`] (the same async→sync approach as the cloud foundation). There is no
//! connection pool because reqwest's internal pool handles the reuse of HTTP connections.
//!
//! # Server-side COPY / MOVE
//!
//! Plain WebDAV has `COPY` / `MOVE` (RFC 4918 §9.8 / §9.9), so copying and moving within the
//! same server can be completed without a download + upload. With both implemented,
//! [`supports_native_transfer`](WritableFileSystem::supports_native_transfer) is made `true` so
//! that it does not fall onto the common layer's cross-FS streaming route (in contrast, FTP has
//! no server-side copy and stayed `false`).
//!
//! The price is that **conflict resolution for a copy/move within the same server becomes the
//! responsibility of this FS**. The job layer (`job_manager::jobs`) does not resolve it itself on
//! the native transfer route and only passes a `ConflictResolver` to `copy_items` /
//! `move_items`, so unless the destination conflict is detected here and
//! `Overwrite` / `Skip` / `Cancel` is respected, an existing file would be overwritten without
//! confirmation (the same division of responsibility as `GraphFileSystem`).
//!
//! # One round trip per item (#960)
//!
//! Deleting, copying, moving, renaming and duplicating are completed with **one request per
//! target**. Previously a `PROPFIND` was added before the real request (a check of whether the
//! target is a collection, and a check of whether the destination exists), but both can be
//! replaced by other means:
//!
//! - **Kind check** → made unnecessary. The trailing `/` is added from the redirect response
//!   (#962), and `Depth` is not sent, leaving it to the RFC default (infinity for a collection).
//! - **Existence check of the destination** → known from the 412 when sent with `Overwrite: F`
//!   (RFC 4918 §9.8.5 / §9.9.4). Only on a conflict is one more round trip added, for the
//!   overwrite resend.
//!
//! Against a remote the latency is multiplied by the number of items, so the difference felt
//! with a large selection is big.
//!
//! [`block_on_async`]: crate::infrastructure::async_utils::block_on_async

use crate::application::unique_name::resolve_duplicate_name;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, FileItem, FileSystem, FileType, ListingSink, NameEquivalence,
    NativeCopyOutcome, ProgressInfo, TransferDest, TrashedItem, WebOpenableFileSystem,
    WritableFileSystem, exists_from_lookup, split_transfer_result,
};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::fs_boundary::debug_assert_server_path;
use crate::infrastructure::webdav_filesystem::client::{
    CopyMoveOutcome, WebDavClient, href_to_server_path, normalize_server_path,
};
use crate::infrastructure::webdav_filesystem::propfind::DavEntry;
use crate::infrastructure::webdav_filesystem::transfer::{WebDavWriter, open_read};
use reqwest::Method;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// The file system representing one WebDAV server.
pub struct WebDavFileSystem {
    client: WebDavClient,
    /// The host name (`host:port`) for display and error messages.
    endpoint: String,
}

impl WebDavFileSystem {
    /// Creates a file system from a built client. It does not connect at this point.
    pub fn new(client: WebDavClient, endpoint: String) -> Self {
        Self { client, endpoint }
    }

    /// Borrows the contained client (used for connection verification and the like).
    pub fn client(&self) -> &WebDavClient {
        &self.client
    }

    /// Gets the metadata of a single item (`PROPFIND Depth: 0`).
    fn stat(&self, path: &Path) -> Result<FileItem, AppError> {
        let server_path = to_server_path(path);
        Ok(to_file_item(&self.stat_entry(&server_path)?, &server_path))
    }

    fn stat_entry(&self, server_path: &str) -> Result<DavEntry, AppError> {
        block_on_async(self.client.propfind(server_path, 0))??
            .into_iter()
            .next()
            .ok_or_else(|| AppError::PathNotFound(format!("{}{}", self.endpoint, server_path)))
    }

    /// Whether the resource is a collection, for a decision that deletes something (#3423). A
    /// response that does not answer `<resourcetype>` is an error: [`stat`](Self::stat) shows such a
    /// resource as a file, which is not a confirmed kind.
    fn confirmed_is_collection(&self, server_path: &str) -> Result<bool, AppError> {
        let entry = self.stat_entry(server_path)?;
        if !entry.has_resource_type {
            return Err(AppError::Io(
                crate::domain::error::ErrorDetail::with_diagnostic(
                    "error-detail-server-response-invalid",
                    format!("PROPFIND without resourcetype: {server_path}"),
                )
                .into_io(std::io::ErrorKind::Other),
            ));
        }
        Ok(entry.is_collection)
    }

    /// Sends `COPY` / `MOVE` once with `Overwrite: F`, and if the destination already exists
    /// (412), resends with overwrite following the decision of the [`ConflictResolver`]. For
    /// `Skip` and for a refused overwrite it is `Ok(false)` (not carried).
    ///
    /// This FS has [`supports_native_transfer`](WritableFileSystem::supports_native_transfer)
    /// `true`, so a copy/move within the same server does not go through the common layer's
    /// streaming route and **this is the only conflict-detection point**. Omitting it would
    /// overwrite an existing file without confirmation (the same division of responsibility as
    /// copy_items / move_items of `GraphFileSystem`).
    ///
    /// The existence of the destination is not checked beforehand with PROPFIND but known from the
    /// 412 of `Overwrite: F` (#960). In the ordinary case without a conflict one round trip is
    /// saved, and only on a conflict is one round trip for the resend added.
    ///
    /// This form depends entirely on **the server honoring `Overwrite: F`**. A server that does not
    /// honor it overwrites the existing destination and returns a 2xx, so the chance to ask the
    /// user disappears altogether. RFC 4918 §10.6 states that "if the destination exists and it is
    /// `Overwrite: F`, the operation **must fail**", and the live verification has also confirmed
    /// that with both wsgidav and Nextcloud (SabreDAV) `Skip` keeps the destination
    /// (`live_copy_conflict_respects_skip_and_overwrite`). If this premise came to be doubted, what
    /// would be cut is not the round trip but the safety, so the decision would be to bring
    /// PROPFIND back.
    ///
    /// **Only a file overwrites a file** (#3423). RFC 4918 §9.8.4 / §9.9.3 has the server delete the
    /// destination first when it gets `Overwrite: T`, whatever it is. Measured with wsgidav: for COPY
    /// and MOVE alike, a folder onto a file, a file onto a folder and a folder onto a folder all lose
    /// the existing item, a folder with its contents. So the kinds of both sides are read right
    /// before the resend, and with a folder on either side both are left as they are and the item is
    /// listed ([`refuse_overwrite`](crate::domain::job_ui::ConflictResolver::refuse_overwrite)). A
    /// kind that cannot be read is an error, so nothing is deleted on a guess.
    ///
    /// `src` is the item as it was submitted. `attempt` is a closure for resending the same transfer
    /// with a different destination and `Overwrite` (the arguments are the absolute server path of the
    /// destination and the value of the `Overwrite` header).
    ///
    /// "Keep both" (#801) uses the same 412. Instead of searching for a free name with PROPFIND, a
    /// candidate name is sent with `Overwrite: F`, and if a 412 comes back it is read as "that name
    /// is taken". The means of judgment is kept to one, and there is also no gap in which someone
    /// else creates the same name between the check and the write.
    ///
    /// [`ConflictResolver`]: crate::domain::job_ui::ConflictResolver
    fn transfer_resolving_conflict(
        &self,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        src: &Path,
        dest_dir: &str,
        name: &str,
        attempt: impl Fn(&str, bool) -> Result<CopyMoveOutcome, AppError>,
    ) -> Result<bool, AppError> {
        let target = join_server_path(dest_dir, name);
        if attempt(&target, false)? == CopyMoveOutcome::Completed {
            return Ok(true);
        }
        // The destination already exists. The decision itself is left to a pure function (so that
        // it can be unit-tested without a network). The PROPFIND for the comparison material runs
        // **only when we get this far** (what #960 cut was the round trips for every item; the 2
        // round trips on a conflict are at a point where the user's answer is awaited right after).
        let src_path = to_server_path(src);
        let info = if conflict.needs_conflict_info() {
            self.conflict_info(&src_path, &target, name)
        } else {
            // Once an "all ..." choice is settled nothing is asked, so even the PROPFIND for the
            // comparison material is omitted.
            crate::domain::job_ui::ConflictInfo::named(name)
        };
        match decide_conflict(conflict, true, &info)? {
            ConflictAction::Skip => Ok(false),
            ConflictAction::Overwrite => {
                let source_is_dir = self.confirmed_is_collection(&src_path)?;
                let dest_is_dir = self.confirmed_is_collection(&target)?;
                if source_is_dir || dest_is_dir {
                    conflict.refuse_overwrite(src, name, source_is_dir, dest_is_dir);
                    return Ok(false);
                }
                attempt(&target, true)?;
                Ok(true)
            }
            ConflictAction::KeepBoth => {
                let mut taken = vec![name.to_string()];
                // The upper limit is a runaway stop. Even against a server that does not honor
                // `Overwrite: F`, here a 412 just keeps coming back, so it would not loop forever,
                // but it is cut off to be safe.
                for _ in 0..KEEP_BOTH_MAX_ATTEMPTS {
                    let candidate = resolve_duplicate_name(name, |c| taken.iter().any(|t| t == c));
                    let candidate_target = join_server_path(dest_dir, &candidate);
                    if attempt(&candidate_target, false)? == CopyMoveOutcome::Completed {
                        return Ok(true);
                    }
                    taken.push(candidate);
                }
                Err(AppError::AlreadyExists(target))
            }
            // `Proceed` is the answer for when "there is no destination", and does not come here
            // after a 412 was received.
            ConflictAction::Proceed => {
                debug_assert!(
                    false,
                    "Proceed was returned although the destination exists"
                );
                Ok(false)
            }
        }
    }

    /// The body of `copy_items`. The sources of the items actually sent (not skipped) are noted in
    /// `sent` (#1387). Even if it ends in `Err` partway, the notes made up to then remain.
    #[allow(clippy::too_many_arguments)]
    fn copy_items_recording(
        &self,
        srcs: &[PathBuf],
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
        sent: &mut Vec<PathBuf>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let dest_dir = to_server_path(dest);
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            let src_path = to_server_path(src);
            // The name to use at the destination (#1479). `transfer_resolving_conflict` builds
            // `Destination` from `name` and also checks for a conflict by that spelling, so this
            // place alone is enough.
            let name =
                crate::domain::file_system::dest_name_at(dest_names, i, &base_name(&src_path));
            let copied = self.transfer_resolving_conflict(
                conflict,
                src,
                &dest_dir,
                &name,
                |target, overwrite| block_on_async(self.client.copy(&src_path, target, overwrite))?,
            )?;
            if !copied {
                continue; // Skip
            }
            sent.push(src.clone());
            emit_progress(progress_callback, src, i, total);
        }
        // The actual destination (the automatic rename on a conflict) is not captured → an empty
        // Vec (irreversible, outside the scope of Undo).
        Ok(Vec::new())
    }

    /// Gathers the comparison material to hand to the conflict dialog (#801). A side that could not
    /// be obtained is passed empty, and the dialog omits that row.
    ///
    /// The real name of the destination is also attached from the same PROPFIND (#1186). WebDAV is
    /// [`NameEquivalence::Exact`], so it should actually match `name`, but judging that is up to
    /// the dialog side (it shows the real names on both sides only when they differ), and here the
    /// fact that was obtained is carried as it is.
    ///
    /// [`NameEquivalence::Exact`]: crate::domain::file_system::NameEquivalence::Exact
    fn conflict_info(
        &self,
        src_path: &str,
        target: &str,
        name: &str,
    ) -> crate::domain::job_ui::ConflictInfo {
        use crate::domain::job_ui::{ConflictInfo, ConflictSide};
        let stat = |server_path: &str| self.stat(Path::new(server_path)).ok();
        let side = |item: Option<&FileItem>| item.map(ConflictSide::of).unwrap_or_default();
        let existing = stat(target);
        let info = ConflictInfo::new(name, side(stat(src_path).as_ref()), side(existing.as_ref()));
        match existing {
            Some(item) => info.with_dest_name(item.name),
            None => info,
        }
    }
}

/// The upper limit on candidate names tried for "keep both".
const KEEP_BOTH_MAX_ATTEMPTS: usize = 100;

/// Converts a [`Path`] to an absolute path on the server (`/`-separated).
///
/// # Calling convention
///
/// What is passed is an **absolute server path derived from `VirtualPath::fs_boundary_path()`**
/// (`/dav/docs`), not a canonical URL (`webdav://user@host:port/dav/docs`). This function only
/// adds a leading `/`, so even if a URL is passed it **turns into a plausible-looking server
/// path**. A violation of the convention is therefore detected and flagged by
/// [`debug_assert_server_path`] (see the module doc of that function for the background).
fn to_server_path(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    debug_assert_server_path("WebDAV", &raw);
    if raw.is_empty() {
        return "/".to_string();
    }
    if raw.starts_with('/') {
        raw
    } else {
        format!("/{raw}")
    }
}

/// Builds a server path with `name` placed under `parent`.
fn join_server_path(parent: &str, name: &str) -> String {
    let base = parent.trim_end_matches('/');
    format!("{base}/{name}")
}

/// Returns the last element (the display name) of a server path. The root is the empty string.
fn base_name(server_path: &str) -> String {
    server_path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string()
}

/// Converts a [`DavEntry`] to a [`FileItem`].
///
/// The name is **derived from the href**, not from `displayname`. Some servers do not return
/// `displayname`, and even when they do it can disagree with the actual path element (the
/// consistency of the path takes priority).
fn to_file_item(entry: &DavEntry, server_path: &str) -> FileItem {
    let file_type = if entry.is_collection {
        FileType::Directory
    } else {
        FileType::File
    };
    let name = {
        let from_path = base_name(server_path);
        if from_path.is_empty() {
            // The server root. The display name uses `/`, not the endpoint.
            "/".to_string()
        } else {
            from_path
        }
    };
    FileItem::new(
        name,
        PathBuf::from(server_path),
        file_type,
        if entry.is_collection {
            0
        } else {
            entry.content_length
        },
        entry.last_modified,
        0,
    )
    .with_created(entry.created)
}

/// Folds the result of a transfer without conflict resolution (rename, duplicate) into a
/// [`Result`].
///
/// A 412 with `Overwrite: F` became an ordinary result that means "the destination already
/// exists" rather than a failure of the transfer (#960), so for a call that has nobody to ask
/// about the conflict, it is **turned back into an error here**. Omitting this would make it count
/// as a success although nothing was done.
fn expect_completed(outcome: CopyMoveOutcome, dest: &str) -> Result<(), AppError> {
    match outcome {
        CopyMoveOutcome::Completed => Ok(()),
        CopyMoveOutcome::DestinationExists => Err(AppError::AlreadyExists(dest.to_string())),
    }
}

/// How to resend `COPY` / `MOVE` when the destination already existed (the result of
/// [`decide_conflict`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConflictAction {
    /// There is no conflict. It may be sent as it is with `Overwrite: F`.
    Proceed,
    /// Resend to the same destination with `Overwrite: T`.
    Overwrite,
    /// Keep the existing one and send to a free alternative name (#801).
    KeepBoth,
    /// Skip this item.
    Skip,
}

/// Decides how to resend `COPY` / `MOVE` from whether the destination exists (a pure function).
///
/// - No destination → `Proceed` (send with `Overwrite: F`; no conflict)
/// - A destination + `Overwrite` / `KeepBoth` / `Skip` → the [`ConflictAction`] of the same name
/// - A destination + `Cancel` → `Err(OperationCancelled)`
fn decide_conflict(
    conflict: &mut crate::domain::job_ui::ConflictResolver,
    dest_exists: bool,
    info: &crate::domain::job_ui::ConflictInfo,
) -> Result<ConflictAction, AppError> {
    use crate::domain::job_ui::ConflictResolution;
    if !dest_exists {
        return Ok(ConflictAction::Proceed);
    }
    match conflict.resolve(info) {
        ConflictResolution::Overwrite => Ok(ConflictAction::Overwrite),
        ConflictResolution::KeepBoth => Ok(ConflictAction::KeepBoth),
        ConflictResolution::Skip => Ok(ConflictAction::Skip),
        ConflictResolution::Cancel => Err(AppError::OperationCancelled),
    }
}

fn is_cancelled(token: Option<&AtomicBool>) -> bool {
    token.map(|t| t.load(Ordering::Relaxed)).unwrap_or(false)
}

/// Reports item-count-based progress (the unit operations of WebDAV return no byte progress, so 0
/// is put in).
fn emit_progress(
    callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    path: &Path,
    index: usize,
    total: usize,
) {
    if let Some(cb) = callback {
        cb(ProgressInfo {
            total_items: total,
            processed_items: index + 1,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: base_name(&to_server_path(path)),
            byte_scope: ByteProgressScope::Item,
        });
    }
}

// ─── FileSystem trait implementation ─────────────────────────────────────

impl FileSystem for WebDavFileSystem {
    /// Puts the absolute path on the server on the destination's identity (host / port / user /
    /// secure) (#2714). It is the same set as `webdav_filesystem::endpoint_profile`, and
    /// `WebDavSchemeProvider` resolves it to the same FS.
    fn item_location(&self, path: &Path) -> Option<VirtualPath> {
        Some(VirtualPath::WebDav {
            host: self.client.host().to_string(),
            port: self.client.port(),
            user: self.client.user().to_string(),
            path: path.to_string_lossy().into_owned(),
            secure: self.client.is_secure(),
        })
    }

    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        let dir = to_server_path(path);
        let entries = block_on_async(self.client.propfind(&dir, 1))??;
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }

        // `dir` is already a decoded server path, so only the trailing `/` is aligned, without
        // decoding (passing it through `href_to_server_path` would decode twice and not match for
        // an item whose name contains `%`).
        let dir_normalized = normalize_server_path(&dir);
        let mut items = Vec::with_capacity(entries.len());
        for entry in &entries {
            let child = href_to_server_path(&entry.href);
            // `Depth: 1` also includes the target collection itself (RFC 4918 §9.1). The item
            // itself is excluded.
            if child == dir_normalized {
                continue;
            }
            items.push(to_file_item(entry, &child));
        }
        // Arranged folders first, then by name (ignoring case). The order in which a server
        // returns entries is unspecified and implementation-dependent, so it is stabilized on the
        // client side.
        items.sort_by(|a, b| {
            b.is_dir()
                .cmp(&a.is_dir())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        sink.push_batch(items);
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    /// A failure of `stat` (PROPFIND) is not folded into "does not exist" (#2139). A 404/410 is
    /// mapped to `PathNotFound` ([`crate::infrastructure::webdav_filesystem::error`]), so only that
    /// is `Ok(false)`. A dropped connection or expired authentication is raised as `Err`.
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        exists_from_lookup(self.stat(path))
    }

    /// WebDAV resource paths are case-sensitive (#970). Depending on the server implementation they
    /// may be case-insensitive, but the case-sensitive side is made the default to close the route
    /// by which "a rename that changes only the case overwrites an existing resource" (`MOVE`
    /// gets a 412 with `Overwrite: F`, but the conflict should be detected before execution).
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::Exact
    }

    /// A server on Windows ignores case. Only the listing tells, as for SFTP (#3404).
    fn aliases_same_entry(&self, a: &Path, b: &Path) -> Result<bool, AppError> {
        crate::infrastructure::connection_filesystem::aliases_by_listing(a, b, |parent| {
            crate::domain::file_system::collect_directory(self, parent)
        })
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.stat(path)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
        let server_path = to_server_path(path);
        let url = self.client.url_for(&server_path, false);
        // A stream cannot be resent after a 401, so the authentication is arranged first (zero
        // round trips for a server known to pass with Basic).
        block_on_async(self.client.refresh_auth_for_transfer(&url))?;
        let request = self.client.authorized_request(Method::GET, &url)?;
        open_read(request, format!("GET {server_path}"))
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    /// In place of being directly executable by the OS shell, it supports external opening through
    /// a Web URL (#1030). A direct link of the same form can be built for any item of the
    /// destination, so it is exposed unconditionally.
    fn as_web_openable(&self) -> Option<&dyn WebOpenableFileSystem> {
        Some(self)
    }

    /// Invalidates the client as a whole (#1593). WebDAV has no connection pool, but in its place
    /// **the client holds the credentials**, so without closing this, tabs and running jobs could
    /// keep operating through the clones they still hold even after it is removed from the cache.
    /// For details see [`WebDavClient::retire`].
    fn retire(&self) {
        self.client.retire();
    }
}

// ─── WebOpenableFileSystem trait implementation (#1030) ──────────────────

/// The item URL of WebDAV is a **direct link ending in the extension**, of the form
/// `https://{host}[:{port}]/{path}`, so the one for the browser (`browser_url`) and the one for
/// desktop Office (`document_url`) are the same URL (the same shape as SharePoint / OneDrive for
/// Business).
///
/// Desktop Office can open a WebDAV endpoint directly and even edit and save (the direct link
/// `d.docs.live.net` of personal OneDrive is exactly a WebDAV endpoint, and this route was
/// established in #858).
///
/// However, **`document_url` is issued only for "a connection known to be openable by Office"**.
/// Neither NextFiler's credentials nor a certificate accepted by TOFU are carried over to Office,
/// and Office redoes the authentication and verification itself, so even if our connection is
/// established, the other side can fail. Moreover `ShellExecuteW` returns success the moment the
/// URI is handed over, so **there is no way to detect the failure and fall back** (an empty Excel
/// starts and that is all, i.e. indistinguishable from no response). The behavior confirmed on a
/// real machine:
///
/// | Connection | Office |
/// | --- | --- |
/// | Plain HTTP + anonymous | **Opens.** `OPTIONS` → `LOCK` → `GET` → `PROPFIND` → `UNLOCK` (Protected View) |
/// | Plain HTTP + Basic / Digest | Stays at a 401 and **does not attempt authentication** (#1030) |
/// | HTTPS (a certificate Windows can verify) + anonymous | **Opens.** The same sequence as plain anonymous arrives (#1035) |
/// | HTTPS (same) + Basic | Gives up at a 401. Never sends `Authorization` (#1035) |
/// | HTTPS + a certificate accepted only by TOFU | **Disconnected at the TLS handshake.** Not a single request reaches the server |
///
/// Only the cases that work are put on the Office route, and all the others fall to `browser_url`.
/// The browser asks for authentication on a 401 and shows a warning if the certificate is
/// suspicious, so **something appears on screen whichever way it goes** (confirmed on a real
/// machine).
///
/// HTTPS can be told apart because, separately from TOFU, the chain verification against the
/// Windows certificate store is done during the handshake (#1035,
/// `infrastructure::cert_tofu::platform_trust`). It looks at the same store as Office / schannel,
/// so the judgments do not disagree.
///
/// **A server that needs credentials cannot be opened regardless of the scheme.** When #1035 was
/// filed it was expected that, from "the Windows default `BasicAuthLevel = 1` i.e. Basic is
/// SSL-only", authentication would also pass over HTTPS, but on a real machine it gave up without
/// ever sending `Authorization` even after getting past TLS (the same even when the WebDAV
/// credentials of Windows are cached. Via `net use` the same server can be authenticated with
/// Basic, so the cause is neither TLS nor Basic but that Office's `ofe|u|` route does not ask for
/// credentials).
impl WebOpenableFileSystem for WebDavFileSystem {
    fn browser_url(&self, path: &Path) -> Result<String, AppError> {
        Ok(self.client.web_url(&to_server_path(path)))
    }

    fn document_url(&self, path: &Path) -> Result<String, AppError> {
        if !office_can_open(
            self.client.is_secure(),
            self.client.has_credentials(),
            self.client.has_platform_trusted_cert(),
        ) {
            return Err(AppError::ExternalOpenUnavailable);
        }
        Ok(self.client.web_url(&to_server_path(path)))
    }
}

/// Whether this is a connection known to be openable by desktop Office on its own (#1030 /
/// #1035).
///
/// The table above turned into an expression. All the material for the decision is values already
/// settled at connection time, and it does not touch the network. When in doubt it falls to false
/// (i.e. the browser route) — returning true by mistake would let an empty Office start and end
/// without the failure being detected.
fn office_can_open(secure: bool, has_credentials: bool, platform_trusted: bool) -> bool {
    // A server that needs authentication cannot be opened regardless of the scheme. Office's
    // `ofe|u|` route sends no `Authorization` and does not ask for credentials either (the same
    // over HTTPS; confirmed on a real machine).
    if has_credentials {
        return false;
    }
    // HTTPS only with a certificate Windows can verify. A certificate accepted only by TOFU is
    // cut by Office at the TLS handshake.
    !secure || platform_trusted
}

// ─── WritableFileSystem trait implementation ─────────────────────────────

impl WritableFileSystem for WebDavFileSystem {
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let full = join_server_path(&to_server_path(parent_path), name);
        block_on_async(self.client.mkcol(&full))??;
        Ok(PathBuf::from(full))
    }

    fn requires_create_before_write(&self) -> bool {
        false
    }

    fn supports_native_transfer(&self) -> bool {
        // Both COPY and MOVE are implemented server-side (see the module documentation).
        true
    }

    /// `create_file` is a PUT with `If-None-Match: *`, so it does not change an existing file
    /// (#2627).
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let full = join_server_path(&to_server_path(parent_path), base_name);
        block_on_async(self.client.put_empty(&full))??;
        Ok(PathBuf::from(full))
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        let src = to_server_path(target);
        let parent = match src.trim_end_matches('/').rfind('/') {
            Some(0) | None => "/".to_string(),
            Some(pos) => src.trim_end_matches('/')[..pos].to_string(),
        };
        let dest = join_server_path(&parent, new_name);
        // A rename does not overwrite an existing one (the caller resolves the conflict).
        let outcome = block_on_async(self.client.mv(&src, &dest, false))??;
        expect_completed(outcome, &dest)
    }

    /// WebDAV has no concept of a Recycle Bin and `DELETE` is always a permanent deletion (#862).
    fn supports_permanent_delete(&self) -> bool {
        true
    }

    /// The protocol has no Recycle Bin and deletion is permanent, so items can be set aside in the
    /// Virtual Trash (#1434).
    ///
    /// **The exception is Nextcloud / ownCloud** ([`has_server_trashbin`]). A DAV `DELETE` goes
    /// into the server-side trash (trashbin), so setting aside would waste a full download and the
    /// deletion would stop at the limit (previously it was a deletion that could be restored from
    /// the server side).
    fn supports_virtual_trash(&self, path: &Path) -> bool {
        !has_server_trashbin(path)
    }

    // `remove_empty_dir` (#2029) is not implemented. A `DELETE` of RFC 4918 removes the whole
    // collection, so it cannot satisfy "fails unless empty".
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        // WebDAV has no standard Recycle Bin (permanent deletion) → return an empty Vec and make it
        // irreversible (outside the scope of Undo).
        self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token)
            .1
            .map(|()| Vec::new())
    }

    /// Returns the results for what could be deleted even on failure (#1764). Items are deleted
    /// one at a time, so **even if it fails partway, everything up to there is gone** — it is a
    /// permanent deletion, so dropping it from the history would leave it unrestorable while `Z`
    /// undoes the unrelated operation before it.
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        let mut deleted: Vec<PathBuf> = Vec::new();
        let result = (|| -> Result<(), AppError> {
            let total = paths.len();
            for (i, path) in paths.iter().enumerate() {
                if is_cancelled(cancellation_token) {
                    return Err(AppError::OperationCancelled);
                }
                let server_path = to_server_path(path);
                // A DELETE of a collection deletes everything under it (RFC 4918 §9.6). The kind
                // does not matter, so no preliminary PROPFIND is needed (#960).
                block_on_async(self.client.delete(&server_path))??;
                deleted.push(path.clone());
                emit_progress(progress_callback, path, i, total);
            }
            Ok(())
        })();
        (
            DeleteOutcome::without_material(paths, deleted, false, &result),
            result,
        )
    }

    /// An ordinary deletion is already a permanent deletion, so this is the same as
    /// [`Self::delete_items_partial`] (#1764).
    ///
    /// The default implementation delegates to the non-partial version and so **drops the partial
    /// results** — the fact that a `Shift+Delete` deleted part of the items would not be recorded
    /// in the history, and the `Z` right after would undo the unrelated operation before it. The
    /// gate on whether permanent deletion is declared is passed here, as in the default.
    fn delete_items_permanently_partial(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        if !self.supports_permanent_delete() {
            return (
                DeleteOutcome::none(),
                Err(crate::domain::file_system::unsupported_permanent_delete_err()),
            );
        }
        self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token)
    }

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.copy_items_recording(
            srcs,
            dest_names,
            dest,
            conflict,
            progress_callback,
            cancellation_token,
            &mut Vec::new(),
        )
    }

    fn copy_items_partial(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
        _collect_verify_pairs: bool,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        // The same assembly as the default implementation, plus a note of the items actually sent
        // (#1387).
        let mut sent = Vec::new();
        let (dests, result) = split_transfer_result(self.copy_items_recording(
            srcs,
            dest_names,
            dest,
            conflict,
            progress_callback,
            cancellation_token,
            &mut sent,
        ));
        (
            NativeCopyOutcome {
                server_copied: Some(sent),
                ..NativeCopyOutcome::from_dests(dests)
            },
            result,
        )
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let dest_dir = to_server_path(dest);
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            let src_path = to_server_path(src);
            // The name to use at the destination (#1479). The reason is the same as in
            // `copy_items`.
            let name =
                crate::domain::file_system::dest_name_at(dest_names, i, &base_name(&src_path));
            let moved = self.transfer_resolving_conflict(
                conflict,
                src,
                &dest_dir,
                &name,
                |target, overwrite| block_on_async(self.client.mv(&src_path, target, overwrite))?,
            )?;
            if !moved {
                continue; // Skip
            }
            emit_progress(progress_callback, src, i, total);
        }
        Ok(Vec::new())
    }

    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
        // A duplicate ends in one call to the provider (one COPY), so there is no place to look at
        // the flag partway (#2066).
        _cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        let src_path = to_server_path(src);
        let target = join_server_path(&to_server_path(dest_dir), new_name);
        // The duplicate destination is a new name, so nothing is overwritten. It ends in one round
        // trip, so there is no partial product. On success the destination, on failure nothing
        // was created (the destination is in FS boundary form, not the `target` server path).
        let res = (|| -> Result<(), AppError> {
            let outcome = block_on_async(self.client.copy(&src_path, &target, false))??;
            expect_completed(outcome, &target)
        })();
        let made = res
            .is_ok()
            .then(|| crate::domain::fs_boundary_path::join_child(dest_dir, new_name));
        (made, res)
    }

    fn update_timestamps(
        &self,
        _path: &Path,
        _created: Option<SystemTime>,
        _modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        // WebDAV's `getlastmodified` is a protected property (RFC 4918 §15.7), and updating it with
        // PROPPATCH is server-dependent and most servers refuse. It **cannot be changed**, so
        // `timestamp_change_support()` returns the default `None` (the declaration and the
        // implementation agree). The call entry is guarded by that declaration, so it does not
        // reach here, but if it ever does, it returns `Unsupported` so as not to silently return
        // success (#1828; treated the same as the default of `update_modified_time` of the
        // connection providers).
        Err(AppError::Unsupported)
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        // WebDAV has no Windows attribute bits → ignored (the default).
        Ok(())
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let server_path = to_server_path(path);
        let url = self.client.url_for(&server_path, false);
        // The same reason as `open_read`. For an upload, a 401 after the whole body has been sent
        // is especially costly.
        block_on_async(self.client.refresh_auth_for_transfer(&url))?;
        let request = self.client.authorized_request(Method::PUT, &url)?;
        Ok(Box::new(WebDavWriter::start(
            request,
            size_hint,
            self.client.idle_timeout(),
            progress_callback,
            cancellation_token,
            format!("PUT {server_path}"),
        )))
    }
}

/// Whether `path` is under a WebDAV implementation that has a server-side trash (#1434).
///
/// Everything of Nextcloud / ownCloud DAV sits under `/remote.php/` (`/remote.php/dav/files/<user>`
/// / the older `/remote.php/webdav`), and a `DELETE` there goes into the trashbin. WebDAV has no
/// standard way to ask the server whether it has a trash, so it is told apart by the shape of this
/// path. If it is excluded, an ordinary deletion on Nextcloud is routed to the Virtual Trash, and
/// the side that is not excluded (wsgidav / Apache mod_dav, etc.) remains a permanent deletion as
/// before.
fn has_server_trashbin(path: &Path) -> bool {
    let s = path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    s.contains("/remote.php/")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only what is under Nextcloud / ownCloud is excluded from the Virtual Trash (#1434).
    #[test]
    fn nextcloud_paths_have_a_server_trashbin() {
        assert!(has_server_trashbin(Path::new(
            "/remote.php/dav/files/alice/a.txt"
        )));
        assert!(has_server_trashbin(Path::new(
            "/nc/remote.php/webdav/a.txt"
        )));
        assert!(has_server_trashbin(Path::new("/Remote.PHP/dav/files/a")));
        assert!(!has_server_trashbin(Path::new("/share/a.txt")));
        assert!(!has_server_trashbin(Path::new("/remote.php.bak/a.txt")));
    }

    #[test]
    fn test_to_server_path_normalizes_separators_and_root() {
        // Even if it arrives with Windows `\` separators, it is converted to `/` separators.
        assert_eq!(to_server_path(Path::new("/dav/docs")), "/dav/docs");
        assert_eq!(to_server_path(Path::new("\\dav\\docs")), "/dav/docs");
        // A leading `/` is guaranteed.
        assert_eq!(to_server_path(Path::new("dav/docs")), "/dav/docs");
        assert_eq!(to_server_path(Path::new("")), "/");
        assert_eq!(to_server_path(Path::new("/")), "/");
    }

    /// Passing `item_location` through `webdav_filesystem::endpoint_profile` matches the identity
    /// (host / port / user / secure) the client was built with. It covers http / https and
    /// anonymous (empty user).
    #[tokio::test]
    async fn item_location_matches_resolver_identity() {
        use crate::infrastructure::webdav_filesystem::endpoint_profile;
        use crate::infrastructure::webdav_filesystem::test_support;
        let server = mockito::Server::new_async().await;
        let (host, port) = {
            let hp = server.host_with_port();
            let (h, p) = hp.rsplit_once(':').unwrap();
            (h.to_string(), p.parse::<u16>().unwrap())
        };
        let cases = [
            (
                test_support::mock_client(&server),
                host.clone(),
                port,
                "alice",
                false,
            ),
            (
                test_support::anonymous_mock_client(&server),
                host,
                port,
                "",
                false,
            ),
            (
                test_support::secure_client("cloud.example.com", 443),
                "cloud.example.com".to_string(),
                443,
                "alice",
                true,
            ),
        ];
        for (client, host, port, user, secure) in cases {
            let fs = WebDavFileSystem::new(client, "label".into());
            let loc = fs.item_location(Path::new("/dav/a.txt")).unwrap();
            let VirtualPath::WebDav {
                host: h,
                port: p,
                user: u,
                path,
                secure: s,
            } = loc
            else {
                panic!("WebDAV is VirtualPath::WebDav");
            };
            assert_eq!(
                endpoint_profile(&h, p, &u, s),
                endpoint_profile(&host, port, user, secure)
            );
            assert_eq!(path, "/dav/a.txt");
        }
    }

    /// #2627: `create_file` is a PUT with `If-None-Match: *`, so it declares exclusive creation.
    #[tokio::test]
    async fn test_declares_exclusive_create() {
        let server = mockito::Server::new_async().await;
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::mock_client(&server),
            server.host_with_port(),
        );
        assert!(fs.supports_exclusive_create());
    }

    /// #970: WebDAV resource paths are case-sensitive. The conflict detection of batch rename looks
    /// at this declaration and matches "a new name that differs only in case" against existing
    /// resources.
    #[tokio::test]
    async fn test_name_equivalence_is_exact() {
        let server = mockito::Server::new_async().await;
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::mock_client(&server),
            server.host_with_port(),
        );
        assert_eq!(fs.name_equivalence(), NameEquivalence::Exact);
    }

    /// #1030: in place of a shell capability, it exposes a Web URL capability. If this is `None`,
    /// execution ends with a "nothing to open it with" toast.
    #[tokio::test]
    async fn test_exposes_web_openable_capability() {
        let server = mockito::Server::new_async().await;
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::mock_client(&server),
            server.host_with_port(),
        );
        assert!(
            fs.as_shell_actionable().is_none(),
            "it cannot be opened with the OS shell"
        );
        assert!(fs.as_web_openable().is_some());
    }

    /// The browser URL is issued regardless of the shape of the connection (on a 401 the browser
    /// asks for authentication and can open it). Credentials are not put in the URL
    /// (`https://user@host/` is subject to a warning / stripping on the browser side).
    #[tokio::test]
    async fn test_browser_url_is_a_direct_link_without_credentials() {
        let server = mockito::Server::new_async().await;
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::mock_client(&server),
            server.host_with_port(),
        );

        let browser = fs.browser_url(Path::new("/dav/Book 1.xlsx")).unwrap();
        assert_eq!(
            browser,
            format!("http://{}/dav/Book%201.xlsx", server.host_with_port())
        );
        // The client is `alice:secret`, but no credentials are put in the URL.
        assert!(
            !browser.contains("alice"),
            "the credentials leaked: {browser}"
        );
    }

    /// For an anonymous server, the direct Office link is issued. It has been confirmed on a real
    /// machine that Excel can open plain HTTP + anonymous WebDAV with `LOCK` → `GET` → `PROPFIND`
    /// → `UNLOCK` (#1030).
    ///
    /// It also pins that the URL is of a form that can be wrapped into an Office URI (if it could
    /// not be wrapped, execution would fall to the browser route and the purpose of #1030, "open
    /// with desktop Office", would be lost).
    #[tokio::test]
    async fn test_document_url_is_offered_for_anonymous_server() {
        let server = mockito::Server::new_async().await;
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::anonymous_mock_client(&server),
            server.host_with_port(),
        );

        let expected = format!("http://{}/dav/Book%201.xlsx", server.host_with_port());
        let document = fs.document_url(Path::new("/dav/Book 1.xlsx")).unwrap();
        assert_eq!(document, expected);
        assert_eq!(
            crate::domain::office_uri::office_open_uri("Book 1.xlsx", &document),
            Some(format!("ms-excel:ofe|u|{expected}"))
        );
    }

    /// With plain HTTP and credentials, the direct Office link is withheld and it falls to the
    /// browser route (#1030).
    ///
    /// The Windows WebDAV client by default (`BasicAuthLevel = 1`) does not send Basic over plain
    /// HTTP and gives up without even asking for Digest. `ShellExecuteW` succeeds, so the failure
    /// cannot be detected, and an empty Excel appears and that is all (confirmed on a real
    /// machine). The browser asks for authentication on the 401 and can open it.
    #[tokio::test]
    async fn test_document_url_is_suppressed_for_authenticated_plain_http() {
        let server = mockito::Server::new_async().await;
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::mock_client(&server),
            server.host_with_port(),
        );

        let path = Path::new("/dav/Book 1.xlsx");
        assert!(
            fs.document_url(path).is_err(),
            "the Office route is not offered for plain HTTP + authentication"
        );
        assert!(
            fs.browser_url(path).is_ok(),
            "the browser route remains (so the user is not left with no response)"
        );
    }

    /// A `davs://` with a certificate accepted only by TOFU (a self-signed NAS is typical) is not
    /// put on the Office route (#1030 / #1035).
    ///
    /// Office cuts at the TLS handshake, but `ShellExecuteW` returns success, so an empty Office
    /// starts and that is all (confirmed on a real machine). `browser_url` remains, so there is
    /// the user is not left with no response.
    #[test]
    fn test_document_url_is_suppressed_over_https_without_platform_trust() {
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::secure_client_with_platform_trust(
                "nas.local",
                8443,
                None,
                false,
            ),
            "nas.local:8443".to_string(),
        );
        let path = Path::new("/dav/Book 1.xlsx");
        assert!(fs.document_url(path).is_err());
        assert_eq!(
            fs.browser_url(path).unwrap(),
            "https://nas.local:8443/dav/Book%201.xlsx"
        );
    }

    /// Before the handshake (i.e. there is no material for the judgment) it is withheld (#1035).
    /// Since TLS has not been established, it is unknown whether Office can open it, so it falls to
    /// the safe side.
    #[test]
    fn test_document_url_is_suppressed_over_https_before_handshake() {
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::secure_client(
                "nas.local",
                8443,
            ),
            "nas.local:8443".to_string(),
        );
        assert!(fs.document_url(Path::new("/dav/Book 1.xlsx")).is_err());
    }

    /// With HTTPS + anonymous verified by the Windows certificate store, the direct Office link is
    /// issued (#1035).
    ///
    /// On a real machine the same sequence as plain anonymous (`OPTIONS` → `HEAD` → `LOCK` →
    /// `GET` → `PROPFIND` → `UNLOCK`) reached the server, and Excel opened it in Protected View.
    #[test]
    fn test_document_url_is_offered_over_https_with_platform_trusted_cert() {
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::secure_client_with_platform_trust(
                "cloud.example.com",
                443,
                None,
                true,
            ),
            "cloud.example.com:443".to_string(),
        );

        let expected = "https://cloud.example.com/dav/Book%201.xlsx";
        let document = fs.document_url(Path::new("/dav/Book 1.xlsx")).unwrap();
        assert_eq!(document, expected, "the default port is omitted");
        assert_eq!(
            crate::domain::office_uri::office_open_uri("Book 1.xlsx", &document),
            Some(format!("ms-excel:ofe|u|{expected}")),
            "it does not open in desktop Office unless it is of a form that can be wrapped into an Office URI"
        );
    }

    /// A server that **needs credentials** is withheld even if the certificate can be verified (the
    /// real-machine result of #1035).
    ///
    /// TLS is passed, but Office gives up without ever sending `Authorization` and an empty Excel
    /// remains. It did not change even when the credentials were cached on the Windows side.
    #[test]
    fn test_document_url_is_suppressed_over_https_when_credentials_are_required() {
        let fs = WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::secure_client_with_platform_trust(
                "cloud.example.com",
                443,
                Some("secret"),
                true,
            ),
            "cloud.example.com:443".to_string(),
        );
        let path = Path::new("/dav/Book 1.xlsx");
        assert!(fs.document_url(path).is_err());
        assert!(fs.browser_url(path).is_ok(), "the browser route remains");
    }

    /// Pins the judgment table (#1030 / #1035) as it is. These are combinations confirmed on a real
    /// machine, so when this changes, a re-check on a real machine is needed.
    #[test]
    fn test_office_can_open_matches_the_verified_matrix() {
        // A server that needs credentials cannot be opened regardless of the scheme or the
        // certificate.
        assert!(!office_can_open(false, true, false));
        assert!(!office_can_open(true, true, true));
        assert!(!office_can_open(true, true, false));
        // For anonymous, plain text as it is, and HTTPS only with a certificate Windows can
        // verify.
        assert!(office_can_open(false, false, false));
        assert!(office_can_open(true, false, true));
        assert!(!office_can_open(true, false, false));
    }

    #[test]
    fn test_join_server_path_avoids_double_slash() {
        assert_eq!(join_server_path("/dav", "a.txt"), "/dav/a.txt");
        assert_eq!(join_server_path("/dav/", "a.txt"), "/dav/a.txt");
        assert_eq!(join_server_path("/", "a.txt"), "/a.txt");
    }

    #[test]
    fn test_base_name() {
        assert_eq!(base_name("/dav/docs/a.txt"), "a.txt");
        // The trailing `/` of a collection is ignored.
        assert_eq!(base_name("/dav/docs/"), "docs");
        assert_eq!(base_name("/"), "");
    }

    #[test]
    fn test_to_file_item_directory_has_zero_size() {
        let entry = DavEntry {
            href: "/dav/docs/".to_string(),
            display_name: Some("docs".to_string()),
            is_collection: true,
            has_resource_type: true,
            // Even if the server returns a length for a collection, the display is 0.
            content_length: 4096,
            last_modified: None,
            created: None,
        };
        let item = to_file_item(&entry, "/dav/docs");
        assert_eq!(item.name, "docs");
        assert_eq!(item.path, PathBuf::from("/dav/docs"));
        assert!(item.is_dir());
        assert_eq!(item.size, 0);
    }

    #[test]
    fn test_to_file_item_file_keeps_size_and_mtime() {
        let mtime = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_751_364_000);
        let entry = DavEntry {
            href: "/dav/report.pdf".to_string(),
            display_name: None,
            is_collection: false,
            has_resource_type: true,
            content_length: 52428,
            last_modified: Some(mtime),
            created: None,
        };
        let item = to_file_item(&entry, "/dav/report.pdf");
        assert_eq!(item.name, "report.pdf");
        assert!(!item.is_dir());
        assert_eq!(item.size, 52428);
        assert_eq!(item.last_modified, Some(mtime));
    }

    #[test]
    fn test_to_file_item_carries_created_separately_from_mtime() {
        // The creation time (#1748). It is **a time different from the update time** — with equal
        // values, mixing up `created := last_modified` would stay green because the values match.
        let ctime = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_748_779_200);
        let mtime = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_751_445_000);
        let entry = DavEntry {
            href: "/dav/report.pdf".to_string(),
            display_name: None,
            is_collection: false,
            has_resource_type: true,
            content_length: 52428,
            last_modified: Some(mtime),
            created: Some(ctime),
        };
        let item = to_file_item(&entry, "/dav/report.pdf");
        assert_eq!(item.created, Some(ctime));
        assert_eq!(item.last_modified, Some(mtime));
        assert_ne!(
            item.created, item.last_modified,
            "the creation time and the update time should be carried separately"
        );
    }

    /// On a server that returns no `creationdate`, the creation time is `None` (the column is
    /// `----`).
    #[test]
    fn test_to_file_item_without_creation_date_has_no_created() {
        let entry = DavEntry {
            href: "/dav/a.txt".to_string(),
            display_name: None,
            is_collection: false,
            has_resource_type: true,
            content_length: 1,
            last_modified: Some(SystemTime::UNIX_EPOCH),
            created: None,
        };
        assert_eq!(to_file_item(&entry, "/dav/a.txt").created, None);
    }

    #[test]
    fn test_to_file_item_name_comes_from_path_not_displayname() {
        // When displayname disagrees with the path element, the path side is adopted (the
        // consistency of the path takes priority).
        let entry = DavEntry {
            href: "/dav/a.txt".to_string(),
            display_name: Some("まったく別の名前".to_string()),
            is_collection: false,
            has_resource_type: true,
            content_length: 1,
            last_modified: None,
            created: None,
        };
        assert_eq!(to_file_item(&entry, "/dav/a.txt").name, "a.txt");
    }

    #[test]
    fn test_to_file_item_server_root_name() {
        let entry = DavEntry {
            href: "/".to_string(),
            display_name: None,
            is_collection: true,
            has_resource_type: true,
            content_length: 0,
            last_modified: None,
            created: None,
        };
        assert_eq!(to_file_item(&entry, "/").name, "/");
    }

    #[test]
    fn test_emit_progress_reports_counts_and_name() {
        let seen = std::sync::Mutex::new(Vec::new());
        let cb = |p: ProgressInfo| {
            seen.lock()
                .unwrap()
                .push((p.processed_items, p.total_items, p.current_item_name))
        };
        emit_progress(Some(&cb), Path::new("/dav/a.txt"), 0, 3);
        assert_eq!(*seen.lock().unwrap(), vec![(1, 3, "a.txt".to_string())]);
    }

    /// A `JobUiDelegate` that only returns the given choice (to pin the branches of conflict
    /// resolution).
    struct StubUi(crate::domain::job_ui::OverwriteChoice);

    impl crate::domain::job_ui::JobUiDelegate for StubUi {
        fn ask_overwrite(
            &self,
            _conflict: &crate::domain::job_ui::ConflictInfo,
            _multiple: bool,
        ) -> crate::domain::job_ui::OverwriteChoice {
            self.0
        }
    }

    fn conflict_named(name: &str) -> crate::domain::job_ui::ConflictInfo {
        crate::domain::job_ui::ConflictInfo::named(name)
    }

    #[test]
    fn test_decide_conflict_no_conflict_does_not_ask() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        // If there is no destination, the UI is not asked and it is sent with Overwrite: F.
        let ui = StubUi(OverwriteChoice::Cancel);
        let mut conflict = ConflictResolver::new(&ui, false);
        assert_eq!(
            decide_conflict(&mut conflict, false, &conflict_named("a.txt")).unwrap(),
            ConflictAction::Proceed
        );
        assert!(
            !conflict.overwrote(),
            "nothing was asked, so no overwrite record is set either"
        );
    }

    #[test]
    fn test_decide_conflict_honors_overwrite_choice() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        let ui = StubUi(OverwriteChoice::Overwrite);
        let mut conflict = ConflictResolver::new(&ui, false);
        assert_eq!(
            decide_conflict(&mut conflict, true, &conflict_named("a.txt")).unwrap(),
            ConflictAction::Overwrite
        );
        assert!(conflict.overwrote(), "the overwrite is recorded");
    }

    #[test]
    fn test_decide_conflict_honors_skip_choice() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        // Skip means "skip this item". It must not overwrite.
        let ui = StubUi(OverwriteChoice::Skip);
        let mut conflict = ConflictResolver::new(&ui, false);
        assert_eq!(
            decide_conflict(&mut conflict, true, &conflict_named("a.txt")).unwrap(),
            ConflictAction::Skip
        );
        assert!(!conflict.overwrote());
    }

    #[test]
    fn test_decide_conflict_honors_keep_both_choice() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        // "Keep both" becomes an instruction to resend under another name and does not count as an
        // overwrite (#801).
        let ui = StubUi(OverwriteChoice::KeepBoth);
        let mut conflict = ConflictResolver::new(&ui, false);
        assert_eq!(
            decide_conflict(&mut conflict, true, &conflict_named("a.txt")).unwrap(),
            ConflictAction::KeepBoth
        );
        assert!(
            !conflict.overwrote(),
            "the existing one is kept, so no overwrite record is set"
        );
    }

    #[test]
    fn test_decide_conflict_honors_cancel_choice() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        let ui = StubUi(OverwriteChoice::Cancel);
        let mut conflict = ConflictResolver::new(&ui, false);
        assert!(matches!(
            decide_conflict(&mut conflict, true, &conflict_named("a.txt")),
            Err(AppError::OperationCancelled)
        ));
    }

    #[test]
    fn test_decide_conflict_never_silently_overwrites() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        // Regression guard: for an existing destination, Overwrite must not be returned when the
        // UI returned Skip/Cancel/KeepBoth (a review finding of #870; previously overwrite=true
        // was hard-coded).
        for choice in [
            OverwriteChoice::Skip,
            OverwriteChoice::Cancel,
            OverwriteChoice::KeepBoth,
        ] {
            let ui = StubUi(choice);
            let mut conflict = ConflictResolver::new(&ui, false);
            let decided = decide_conflict(&mut conflict, true, &conflict_named("a.txt"));
            assert_ne!(
                decided.ok(),
                Some(ConflictAction::Overwrite),
                "must not overwrite with {choice:?}"
            );
        }
    }

    #[test]
    fn test_decide_conflict_applies_all_choice_across_items() {
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        // "Apply to the rest" is maintained for "keep both" as well as for skip (#801).
        for (choice, expected) in [
            (OverwriteChoice::SkipAll, ConflictAction::Skip),
            (OverwriteChoice::KeepBothAll, ConflictAction::KeepBoth),
        ] {
            let ui = StubUi(choice);
            let mut conflict = ConflictResolver::new(&ui, true);
            assert_eq!(
                decide_conflict(&mut conflict, true, &conflict_named("a.txt")).unwrap(),
                expected
            );
            assert_eq!(
                decide_conflict(&mut conflict, true, &conflict_named("b.txt")).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn test_is_cancelled_reads_token() {
        assert!(!is_cancelled(None));
        assert!(!is_cancelled(Some(&AtomicBool::new(false))));
        assert!(is_cancelled(Some(&AtomicBool::new(true))));
    }

    #[test]
    fn test_expect_completed_turns_existing_destination_into_error() {
        assert!(expect_completed(CopyMoveOutcome::Completed, "/dav/b.txt").is_ok());
        // On a route that has nobody to ask about the conflict (rename, duplicate), success must
        // not be reported when nothing was done.
        assert!(matches!(
            expect_completed(CopyMoveOutcome::DestinationExists, "/dav/b.txt"),
            Err(AppError::AlreadyExists(p)) if p == "/dav/b.txt"
        ));
    }

    // ─── Reduction of extra PROPFINDs (#960) ─────────────────────────────
    //
    // "No PROPFIND was sent" cannot be known against a real server without reading the access log,
    // so a PROPFIND mock with `expect(0)` is placed in mockito to catch a regression.
    //
    // The synchronous FS methods use `block_on_async` internally, so calling them directly on a
    // current-thread runtime would block the driver. As in production, they are called from outside
    // the runtime thread (`spawn_blocking`) (the same shape as the tests of `box_filesystem`).

    fn mock_fs(server: &mockito::Server) -> WebDavFileSystem {
        WebDavFileSystem::new(
            crate::infrastructure::webdav_filesystem::test_support::mock_client(server),
            server.host_with_port(),
        )
    }

    /// A PROPFIND mock that fails if it is hit (detects the revival of the kind check and the
    /// destination check).
    async fn forbid_propfind(server: &mut mockito::Server) -> mockito::Mock {
        server
            .mock("PROPFIND", mockito::Matcher::Any)
            .with_status(207)
            .expect(0)
            .create_async()
            .await
    }

    /// Answers the PROPFIND of `path` as a file or a folder.
    async fn kind_mock(server: &mut mockito::Server, path: &str, is_dir: bool) -> mockito::Mock {
        let kind = if is_dir { "<d:collection/>" } else { "" };
        server
            .mock("PROPFIND", path)
            .with_status(207)
            .with_body(format!(
                "<d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>{path}</d:href><d:propstat>\
                 <d:prop><d:resourcetype>{kind}</d:resourcetype></d:prop>\
                 <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"
            ))
            .create_async()
            .await
    }

    /// With a folder on either side `Overwrite: T` is never sent, the reason is noted for the list,
    /// and the next item is carried (#3423). The server would delete the existing item first,
    /// whatever it is. Nor is it sent when a kind cannot be read, but then the transfer stops.
    ///
    /// Fails when: the kinds are not looked at before the resend, one of the verbs is left out, or a
    /// failed lookup is taken for a file.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_overwrite_with_a_folder_is_never_sent() {
        use crate::domain::file_system::FailureDetail;
        use crate::domain::job_ui::{ConflictResolver, NoopJobUiDelegate, UnattendedPolicy};
        let other_kind = FailureDetail::other_kind();
        let unsupported = FailureDetail::of(&AppError::OverwriteUnsupported("x".to_string()));
        // `None` = the kind of the existing item cannot be read: the lookup fails, or it succeeds
        // without an answer for `resourcetype`.
        const NO_TYPE: &str = "<d:multistatus xmlns:d=\"DAV:\"><d:response>\
             <d:href>/dav/docs/x</d:href><d:propstat><d:prop>\
             <d:getcontentlength>3</d:getcontentlength></d:prop>\
             <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>";
        const TYPE_REFUSED: &str = "<d:multistatus xmlns:d=\"DAV:\"><d:response>\
             <d:href>/dav/docs/x</d:href><d:propstat><d:prop><d:resourcetype/></d:prop>\
             <d:status>HTTP/1.1 403 Forbidden</d:status></d:propstat></d:response></d:multistatus>";
        for (source_is_dir, dest_is_dir, reason, unreadable) in [
            (true, Some(false), Some(&other_kind), (0, "")),
            (false, Some(true), Some(&other_kind), (0, "")),
            (true, Some(true), Some(&unsupported), (0, "")),
            (false, None, None, (500, "")),
            (false, None, None, (207, NO_TYPE)),
            (false, None, None, (207, TYPE_REFUSED)),
        ] {
            for verb in ["COPY", "MOVE"] {
                let mut server = mockito::Server::new_async().await;
                let _source = kind_mock(&mut server, "/dav/x", source_is_dir).await;
                let _existing = match dest_is_dir {
                    Some(is_dir) => kind_mock(&mut server, "/dav/docs/x", is_dir).await,
                    None => {
                        server
                            .mock("PROPFIND", "/dav/docs/x")
                            .with_status(unreadable.0)
                            .with_body(unreadable.1)
                            .create_async()
                            .await
                    }
                };
                let _refused = server
                    .mock(verb, "/dav/x")
                    .match_header("Overwrite", "F")
                    .with_status(412)
                    .create_async()
                    .await;
                let overwritten = server
                    .mock(verb, "/dav/x")
                    .match_header("Overwrite", "T")
                    .with_status(204)
                    .expect(0)
                    .create_async()
                    .await;
                let next = server
                    .mock(verb, "/dav/ok.txt")
                    .with_status(201)
                    .expect(usize::from(reason.is_some()))
                    .create_async()
                    .await;

                let fs = mock_fs(&server);
                let (result, refused, overwrote) = tokio::task::spawn_blocking(move || {
                    let mut conflict = ConflictResolver::with_unattended(
                        &NoopJobUiDelegate,
                        true,
                        UnattendedPolicy::Overwrite,
                    );
                    let srcs = [PathBuf::from("/dav/x"), PathBuf::from("/dav/ok.txt")];
                    let dest = Path::new("/dav/docs");
                    let result = if verb == "COPY" {
                        fs.copy_items(&srcs, None, None, dest, None, &mut conflict, None, None)
                    } else {
                        fs.move_items(&srcs, None, None, dest, None, &mut conflict, None, None)
                    };
                    (result, conflict.refused().to_vec(), conflict.overwrote())
                })
                .await
                .expect("blocking task should not panic");

                let case = format!("{verb} {source_is_dir} {dest_is_dir:?} {unreadable:?}");
                overwritten.assert_async().await;
                next.assert_async().await;
                assert_eq!(result.is_ok(), reason.is_some(), "{case}: {result:?}");
                assert_eq!(
                    refused.iter().map(|r| &r.detail).collect::<Vec<_>>(),
                    reason.into_iter().collect::<Vec<_>>(),
                    "{case}"
                );
                if reason.is_some() {
                    assert_eq!(refused[0].src, Path::new("/dav/x"), "{case}");
                    assert!(!overwrote, "{case}");
                }
            }
        }
    }

    /// `try_exists` maps a 404 of PROPFIND to "certainly does not exist" (#2139).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_try_exists_reports_404_as_false() {
        let mut server = mockito::Server::new_async().await;
        let propfind = server
            .mock("PROPFIND", "/dav/gone")
            .with_status(404)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        let result = tokio::task::spawn_blocking(move || fs.try_exists(Path::new("/dav/gone")))
            .await
            .expect("blocking task should not panic");

        assert!(!result.unwrap());
        propfind.assert_async().await;
    }

    /// Anything other than a 404 (equivalent to a dropped connection or expired authentication) is
    /// raised as `Err`, and `exists` folds it into `false` (#2139).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_try_exists_propagates_a_500_and_exists_folds_it() {
        let mut server = mockito::Server::new_async().await;
        let propfind = server
            .mock("PROPFIND", "/dav/x")
            .with_status(500)
            .expect(2)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        let (try_result, exists_result) = tokio::task::spawn_blocking(move || {
            let try_result = fs.try_exists(Path::new("/dav/x"));
            let exists_result = fs.exists(Path::new("/dav/x"));
            (try_result, exists_result)
        })
        .await
        .expect("blocking task should not panic");

        assert!(try_result.is_err(), "{try_result:?}");
        assert!(!exists_result);
        propfind.assert_async().await;
    }

    /// Deletion sends only one DELETE per item (no PROPFIND to check the kind is interposed).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_delete_items_sends_one_request_per_item() {
        let mut server = mockito::Server::new_async().await;
        let no_propfind = forbid_propfind(&mut server).await;
        let first = server
            .mock("DELETE", "/dav/a.txt")
            .with_status(204)
            .expect(1)
            .create_async()
            .await;
        let second = server
            .mock("DELETE", "/dav/docs")
            .with_status(204)
            .expect(1)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        tokio::task::spawn_blocking(move || {
            let paths = [PathBuf::from("/dav/a.txt"), PathBuf::from("/dav/docs")];
            fs.delete_items(&paths, None, None, None, None)
                .expect("the deletion succeeds");
        })
        .await
        .expect("blocking task should not panic");

        no_propfind.assert_async().await;
        first.assert_async().await;
        second.assert_async().await;
    }

    /// A copy without a conflict is done with a single COPY (no PROPFIND to check the destination
    /// is interposed).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_copy_items_does_not_probe_destination() {
        let mut server = mockito::Server::new_async().await;
        let no_propfind = forbid_propfind(&mut server).await;
        let copied = server
            .mock("COPY", "/dav/a.txt")
            .match_header("Overwrite", "F")
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        tokio::task::spawn_blocking(move || {
            let ui = StubUi(crate::domain::job_ui::OverwriteChoice::Cancel);
            let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
            fs.copy_items(
                &[PathBuf::from("/dav/a.txt")],
                None,
                None,
                Path::new("/dav/docs"),
                None,
                &mut conflict,
                None,
                None,
            )
            .expect("the copy succeeds");
        })
        .await
        .expect("blocking task should not panic");

        no_propfind.assert_async().await;
        copied.assert_async().await;
    }

    /// The destination name of a flatten copy / flatten move (#1479) goes into `Destination`.
    ///
    /// WebDAV is of the form "send with `Overwrite: F` first, and ask if a 412 comes back", so
    /// **conflict detection is also decided by the spelling in this one request**. If it were built
    /// from the source's name, the server would be made to judge whether something exists at a
    /// place different from the name to be put there, and a same-named item already at the
    /// destination would be missed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_copy_and_move_use_the_given_dest_name() {
        let mut server = mockito::Server::new_async().await;
        let base = server.url();
        let copied = server
            .mock("COPY", "/dav/a.txt")
            .match_header(
                "Destination",
                format!("{base}/dav/docs/2024_a.txt").as_str(),
            )
            .with_status(201)
            .expect(1)
            .create_async()
            .await;
        let moved = server
            .mock("MOVE", "/dav/a.txt")
            .match_header(
                "Destination",
                format!("{base}/dav/docs/2024_a.txt").as_str(),
            )
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        tokio::task::spawn_blocking(move || {
            let ui = StubUi(crate::domain::job_ui::OverwriteChoice::Cancel);
            let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
            let dest_names = [Some("2024_a.txt".to_string())];
            fs.copy_items(
                &[PathBuf::from("/dav/a.txt")],
                None,
                Some(&dest_names),
                Path::new("/dav/docs"),
                None,
                &mut conflict,
                None,
                None,
            )
            .expect("the copy succeeds");
            // The same for move. **Fixing only the copy and forgetting the move** is the most
            // common way of dropping the ball with paired verbs.
            fs.move_items(
                &[PathBuf::from("/dav/a.txt")],
                None,
                Some(&dest_names),
                Path::new("/dav/docs"),
                None,
                &mut conflict,
                None,
                None,
            )
            .expect("the move succeeds");
        })
        .await
        .expect("blocking task should not panic");

        copied.assert_async().await;
        moved.assert_async().await;
    }

    /// The material for "unverified" in the post-copy verification (#1387) is **only the items
    /// actually sent**. If items skipped on a conflict were included too, things that were not
    /// carried would become problem rows.
    ///
    /// It fails under a mutation that includes everything (even if `a.txt` is skipped it would be
    /// put in `server_copied`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn copied_items_exclude_skipped_conflicts() {
        let mut server = mockito::Server::new_async().await;
        // a.txt is at the destination = skipped with a 412. b.txt is not = sent.
        let _refused = server
            .mock("COPY", "/dav/a.txt")
            .match_header("Overwrite", "F")
            .with_status(412)
            .create_async()
            .await;
        let _propfind = server
            .mock("PROPFIND", mockito::Matcher::Any)
            .with_status(404)
            .create_async()
            .await;
        let copied = server
            .mock("COPY", "/dav/b.txt")
            .match_header("Overwrite", "F")
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        let (outcome, res) = tokio::task::spawn_blocking(move || {
            let ui = StubUi(crate::domain::job_ui::OverwriteChoice::Skip);
            let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
            fs.copy_items_partial(
                &[PathBuf::from("/dav/a.txt"), PathBuf::from("/dav/b.txt")],
                None,
                None,
                Path::new("/dav/docs"),
                None,
                &mut conflict,
                None,
                None,
                true,
            )
        })
        .await
        .expect("blocking task should not panic");

        assert!(res.is_ok(), "{res:?}");
        copied.assert_async().await;
        assert_eq!(
            outcome.server_copied,
            Some(vec![PathBuf::from("/dav/b.txt")])
        );
    }

    /// If the destination exists (412), the UI is asked, and if `Overwrite` is chosen it resends
    /// with overwrite.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_copy_items_retries_with_overwrite_after_412() {
        let mut server = mockito::Server::new_async().await;
        let _source = kind_mock(&mut server, "/dav/a.txt", false).await;
        let _existing = kind_mock(&mut server, "/dav/docs/a.txt", false).await;
        let refused = server
            .mock("COPY", "/dav/a.txt")
            .match_header("Overwrite", "F")
            .with_status(412)
            .expect(1)
            .create_async()
            .await;
        let overwritten = server
            .mock("COPY", "/dav/a.txt")
            .match_header("Overwrite", "T")
            .with_status(204)
            .expect(1)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        let overwrote = tokio::task::spawn_blocking(move || {
            let ui = StubUi(crate::domain::job_ui::OverwriteChoice::Overwrite);
            let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
            fs.copy_items(
                &[PathBuf::from("/dav/a.txt")],
                None,
                None,
                Path::new("/dav/docs"),
                None,
                &mut conflict,
                None,
                None,
            )
            .expect("the overwriting copy succeeds");
            conflict.overwrote()
        })
        .await
        .expect("blocking task should not panic");

        assert!(overwrote, "the fact of overwriting reaches the job layer");
        refused.assert_async().await;
        overwritten.assert_async().await;
    }

    /// If `Skip` is chosen, no overwrite resend is made (a regression guard so that the 412 is not
    /// swallowed into an overwrite).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_copy_items_skip_does_not_overwrite() {
        let mut server = mockito::Server::new_async().await;
        let refused = server
            .mock("COPY", "/dav/a.txt")
            .match_header("Overwrite", "F")
            .with_status(412)
            .expect(1)
            .create_async()
            .await;
        let must_not_hit = server
            .mock("COPY", "/dav/a.txt")
            .match_header("Overwrite", "T")
            .with_status(204)
            .expect(0)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        tokio::task::spawn_blocking(move || {
            let ui = StubUi(crate::domain::job_ui::OverwriteChoice::Skip);
            let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
            fs.copy_items(
                &[PathBuf::from("/dav/a.txt")],
                None,
                None,
                Path::new("/dav/docs"),
                None,
                &mut conflict,
                None,
                None,
            )
            .expect("a skip is not a failure of the whole job");
        })
        .await
        .expect("blocking task should not panic");

        refused.assert_async().await;
        must_not_hit.assert_async().await;
    }

    /// If `Cancel` is chosen, the whole job is aborted (on the move route too, the 412 is the
    /// resolution point).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_move_items_cancel_on_conflict() {
        let mut server = mockito::Server::new_async().await;
        let refused = server
            .mock("MOVE", "/dav/a.txt")
            .match_header("Overwrite", "F")
            .with_status(412)
            .expect(1)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        tokio::task::spawn_blocking(move || {
            let ui = StubUi(crate::domain::job_ui::OverwriteChoice::Cancel);
            let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
            let err = fs
                .move_items(
                    &[PathBuf::from("/dav/a.txt")],
                    None,
                    None,
                    Path::new("/dav/docs"),
                    None,
                    &mut conflict,
                    None,
                    None,
                )
                .expect_err("Cancel aborts the job");
            assert!(matches!(err, AppError::OperationCancelled), "got {err:?}");
        })
        .await
        .expect("blocking task should not panic");

        refused.assert_async().await;
    }

    /// A rename has no conflict resolution, so if the destination exists (412) it becomes an error.
    /// (Since the 412 is now received as the ordinary result "the destination exists", failing to
    /// turn it back here would show a rename success although nothing was done.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_rename_reports_already_exists_on_412() {
        let mut server = mockito::Server::new_async().await;
        let refused = server
            .mock("MOVE", "/dav/a.txt")
            .match_header("Overwrite", "F")
            .with_status(412)
            .expect(1)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        tokio::task::spawn_blocking(move || {
            let err = fs
                .rename(Path::new("/dav/a.txt"), "b.txt", None)
                .expect_err("a rename to an existing name fails");
            assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
        })
        .await
        .expect("blocking task should not panic");

        refused.assert_async().await;
    }

    /// A duplicate likewise becomes an error if the destination exists.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_duplicate_item_reports_already_exists_on_412() {
        let mut server = mockito::Server::new_async().await;
        let refused = server
            .mock("COPY", "/dav/a.txt")
            .match_header("Overwrite", "F")
            .with_status(412)
            .expect(1)
            .create_async()
            .await;

        let fs = mock_fs(&server);
        tokio::task::spawn_blocking(move || {
            let err = fs
                .duplicate_item(
                    Path::new("/dav/a.txt"),
                    Path::new("/dav"),
                    "a - コピー.txt",
                    None,
                    None,
                )
                .1
                .expect_err("a duplicate to an existing name fails");
            assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
        })
        .await
        .expect("blocking task should not panic");

        refused.assert_async().await;
    }
}
