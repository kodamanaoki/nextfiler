//! The [`GraphProvider`] implementation for SharePoint (document libraries).
//!
//! The generic body of the Graph twins is gathered in [`crate::infrastructure::graph_filesystem`],
//! and this file takes on only the SharePoint-specific differences. The biggest difference from
//! OneDrive is that every operation first needs **the extra state and asynchronous I/O of
//! resolving site → drive**; this is absorbed into [`GraphProvider::resolve_context`], and the
//! resolved [`SharePointCtx`] includes even the `drive_id`. The resolution cache of `drive_id`
//! (`drive_id_cache`) is kept as state inside the provider (the generic body has only
//! provider-independent fields).
//!
//! The other specific points are the URL base (`/drives/{drive_id}`), the `{driveId, id}` of the
//! parentReference, the prohibition of cross-drive copy/move, the 401 retry and the sharing link
//! resolution, all of which are cut out into the minimal hooks of [`GraphProvider`].
//! `SharePointFileSystem` is a type alias of `GraphFileSystem<SharePointProvider>`, so the
//! existing callers are unchanged.

use crate::application::auth_service::AuthService;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::FileItem;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::graph_filesystem::{GraphFileSystem, GraphProvider};
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};

pub mod models;
pub mod sharing;

#[cfg(test)]
#[path = "sharepoint_filesystem/tests.rs"]
mod tests;

/// The [`GraphProvider`] of SharePoint. It holds the site/drive resolution cache.
///
/// Key `(site_url, library_name_or_drive_id)` → resolved `drive_id`.
/// The generic body `GraphFileSystem<P>` has only provider-independent fields, so the
/// SharePoint-specific state is gathered here.
#[derive(Default)]
pub struct SharePointProvider {
    drive_id_cache: RwLock<HashMap<(String, String), String>>,
}

/// The path resolution context of SharePoint. It is the result of `parse_drive_path` plus the
/// resolved `drive_id`. It also keeps the original `drive_id_or_name` for `build_sharepoint_url`.
pub struct SharePointCtx {
    site_url: String,
    /// The library name or drive_id that appears in the path (for building the result URL).
    drive_id_or_name: String,
    /// The actual drive_id after the site/drive resolution (for `/drives/{drive_id}`).
    drive_id: String,
    item_path: String,
}

/// `SharePointFileSystem` is the generic body of the Graph twins specialized for SharePoint.
pub type SharePointFileSystem = GraphFileSystem<SharePointProvider>;

// ─── SharePoint-specific concrete methods ────────────────────────────────

impl GraphFileSystem<SharePointProvider> {
    /// Builds a SharePoint FS from the authentication service.
    pub fn new(auth_service: Arc<AuthService>) -> Self {
        GraphFileSystem::with_provider(auth_service, SharePointProvider::default())
    }
}

// ─── GraphProvider implementation ──────────────────────────────────────────────────

impl GraphProvider for SharePointProvider {
    type Ctx = SharePointCtx;

    const SERVICE_NAME: &'static str = "SharePoint";

    fn make_error(msg: ErrorDetail) -> AppError {
        AppError::SharePointError(msg)
    }

    fn should_refresh_on_unauthorized() -> bool {
        true
    }

    fn is_sharing_url(url: &str) -> bool {
        sharing::is_sharing_url(url)
    }

    // The trait declares it as `-> impl Future + Send` because of the Send constraint of
    // `block_on_async`. If the impl side is written as an `async fn`, Send is verified
    // automatically and the description is also more concise.
    async fn resolve_context_impl(
        &self,
        fs: &GraphFileSystem<Self>,
        path: &Path,
        token: Option<&str>,
    ) -> Result<Self::Ctx, AppError> {
        let (site_url, drive_id_or_name, item_path) = sharing::parse_drive_path(path);
        // The drive_id is resolved with the cache inside the provider
        // (`fs.provider.drive_id_cache`).
        let drive_id =
            sharing::resolve_drive_id_cached(fs, &site_url, &drive_id_or_name, token).await?;
        Ok(SharePointCtx {
            site_url,
            drive_id_or_name,
            drive_id,
            item_path,
        })
    }

    fn item_path(ctx: &Self::Ctx) -> &str {
        &ctx.item_path
    }

    /// Restores through the recycleBin of the site (beta) (#2750. `items/{id}/restore` gives 400
    /// `notSupported`).
    fn trashes_restorably(&self) -> bool {
        true
    }

    fn restores_via_site_recycle_bin(&self) -> bool {
        true
    }

    fn content_root(fs: &GraphFileSystem<Self>, ctx: &Self::Ctx) -> String {
        format!("{}/drives/{}", fs.base_url, ctx.drive_id)
    }

    fn build_result_path(ctx: &Self::Ctx, item_path: &str) -> PathBuf {
        // The item_path coming from Graph is written joined with `/`, so it is turned back into a
        // list of segments before the URL is built (#1794). This is the direction that builds
        // from a Graph response, where the name comes from the server, i.e. it contains no `/`,
        // so the decomposition is faithful (the entry point in the opposite direction is guarded
        // by `reject_name_containing_a_separator`).
        PathBuf::from(VirtualPath::build_sharepoint_url(
            &ctx.site_url,
            &ctx.drive_id_or_name,
            &VirtualPath::split_sharepoint_item_path(item_path),
        ))
    }

    // The request body of copy/move. The parentReference is `{driveId, id}`, and a cross-drive
    // operation (`src_drive_id != dest_drive_id`) is not possible on the SharePoint API side
    // either, so it is rejected here.
    async fn dest_parent_reference(
        fs: &GraphFileSystem<Self>,
        src_ctx: &Self::Ctx,
        dest_ctx: &Self::Ctx,
    ) -> Result<serde_json::Value, AppError> {
        if src_ctx.drive_id != dest_ctx.drive_id {
            return Err(AppError::SharePointError(ErrorDetail::key(
                "error-detail-graph-cross-drive",
            )));
        }
        let dest_content_root = Self::content_root(fs, dest_ctx);
        let dest_id = fs
            .resolve_item_id(&dest_content_root, &dest_ctx.item_path)
            .await?;
        Ok(serde_json::json!({
            "parentReference": { "driveId": dest_ctx.drive_id, "id": dest_id }
        }))
    }

    fn list_sharing_url(
        fs: &GraphFileSystem<Self>,
        url: &str,
        token: &str,
        cancel: Option<&AtomicBool>,
    ) -> impl Future<Output = Result<Vec<FileItem>, AppError>> + Send {
        sharing::list_sharing_url_async(fs, url, token, cancel)
    }
}
