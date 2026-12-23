//! The generic `FileSystem` shared by the Microsoft Graph twins (OneDrive / SharePoint).
//!
//! OneDrive and SharePoint are "near twins" that both use the Microsoft Graph API
//! (`graph.microsoft.com`), and they share the semantics of delete/copy/move: URLs of the form
//! `root:/{path}`, the asynchronous copy by 202 Accepted → polling of the monitor URL, progress
//! substituted by a percentage, and so on. The differences between the two (the URL root, path
//! resolution, parentReference, sharing link determination, the 401 retry, the error variant)
//! are cut out into the minimal hooks of [`GraphProvider`], and the outer loop body is unified in
//! [`GraphFileSystem`].
//!
//! It is a separate cluster (#689) from the three simple REST services (Dropbox / Box / Google
//! Drive); the only thing in common is the primitives of #752,
//! [`crate::infrastructure::cloud_primitives`].

use crate::application::auth_service::AuthService;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::RelativeLocation;
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, FileItem, FileSystem, FileType, ListingSink,
    NativeCopyOutcome, ProgressInfo, SearchableFileSystem, TransferDest, TrashRestoreOutcome,
    TrashedItem, WebOpenableFileSystem, WritableFileSystem, split_transfer_result,
};
use crate::domain::fs_boundary_path::join_child;
use crate::domain::virtual_path::SearchQuery;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::chunk_uploader::UploadChunk;
use crate::infrastructure::cloud_primitives::relative_location;
use crate::infrastructure::graph_api_utils::{
    self, GraphItem, GraphMonitorResponse, GraphResponse,
};
use crate::infrastructure::http_client::error_text;
use crate::infrastructure::search_filesystem::CLOUD_LOCATION_SEPARATOR;
use crate::infrastructure::transfer_utils::{check_cancellation, notify_progress};
use crate::infrastructure::upload_config::SIMPLE_UPLOAD_LIMIT;
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

pub(crate) mod download;
pub(crate) mod upload;
// Limited to the crate, like the other providers (Box / Google Drive / Dropbox).
// If exposed outside the crate, a type containing `UploadChunk` (pub(crate)) would leak into the
// public API.
pub(crate) mod writer;

#[cfg(test)]
mod tests;

/// A trait that cuts the differences between the Graph twins (OneDrive / SharePoint) out into
/// minimal hooks.
///
/// Each provider implements only the hooks for "path → concrete address resolution", "URL root",
/// "result path construction", "parentReference", "sharing link determination / listing", "401
/// retry" and "error variant", and leaves the outer loops of delete/copy/move and the polling of
/// the 202 monitor to the generic body of [`GraphFileSystem`].
pub trait GraphProvider: Send + Sync + Sized + 'static {
    /// The context after path resolution.
    /// OneDrive=`{url_prefix, item_path}`, SharePoint(P2-b)=the result of site/drive resolution.
    type Ctx: Send + Sync;

    /// The service name used in progress dialogs, logs and the like (`"OneDrive"` /
    /// `"SharePoint"`).
    const SERVICE_NAME: &'static str;

    /// Builds the error variant (`AppError::OneDriveError` / `SharePointError`).
    fn make_error(msg: ErrorDetail) -> AppError;

    /// Whether to `force_refresh` and retry on 401 Unauthorized
    /// (OneDrive=false / SharePoint=true).
    fn should_refresh_on_unauthorized() -> bool;

    /// Determines whether it is a sharing link (`1drv.ms` / `/:x:/s/` etc.).
    fn is_sharing_url(url: &str) -> bool;

    /// Whether `@microsoft.graph.conflictBehavior` is accepted (copy #1102 / move #1124).
    ///
    /// The Graph documentation states explicitly "The `conflictBehavior` parameter isn't
    /// supported for OneDrive Consumer.", so there is no point in passing `replace` on a Personal
    /// OneDrive even when asked to overwrite. The default is `true` (SharePoint / OneDrive for
    /// Business).
    ///
    /// This is about the `conflictBehavior` (`replace`) of copy / move. The
    /// `conflictBehavior=fail` of the content PUT (`create_file`) gives 409
    /// `nameAlreadyExists` even for Personal (measured in #2627, 2026-10-13), so `create_file`
    /// always attaches it without looking at this declaration.
    fn supports_conflict_behavior(&self) -> bool {
        true
    }

    /// Returns the direct link for **opening the item in desktop Office** (#858).
    ///
    /// The default is "the item path returned by `build_result_path` is the direct link as it
    /// is". SharePoint and OneDrive for Business build an actual URL of the form
    /// `https://{site}/{library}/{path}`, so this default is enough.
    ///
    /// Only the Personal OneDrive returns `https://onedrive.live.com/{path}`, a
    /// **NextFiler-internal navigation locator** (the actual URL has the form `?cid=…&id=…`), so
    /// it has an override that resolves the CID and builds `https://d.docs.live.net/{CID}/{path}`.
    fn document_url(&self, _fs: &GraphFileSystem<Self>, path: &Path) -> Result<String, AppError> {
        item_path_as_url::<Self>(path)
    }

    /// Returns the URL for **showing the item in the default browser** (#858).
    ///
    /// The default is the item path itself. The direct link of SharePoint / OneDrive for Business
    /// is redirected to the web viewer when opened in a browser, so the same URL as for Office is
    /// fine.
    fn browser_url(&self, _fs: &GraphFileSystem<Self>, path: &Path) -> Result<String, AppError> {
        item_path_as_url::<Self>(path)
    }

    /// **The provider-side hook** that resolves the context from a path.
    ///
    /// OneDrive is equivalent to a synchronous parse (only the `items/{id}` normalization is
    /// asynchronous), and SharePoint(P2-b) resolves the site/drive asynchronously.
    /// `block_on_async` requires `Send`, so it is declared as an RPITIT with an explicit
    /// `+ Send` instead of an `async fn`.
    ///
    /// It takes `&self` so that it can refer to the provider's settings (the kind of OneDrive,
    /// the drive cache of SharePoint, etc.).
    ///
    /// **Only [`Self::resolve_context_with`] may call it.** Calling it directly would skip the gate
    /// of [`reject_name_containing_a_separator`].
    ///
    /// `token` is the access token of a caller that refreshes and retries after a 401 itself: the
    /// requests of the resolution must carry it, and a 401 for them must come back as
    /// [`AppError::Unauthorized`]. With `None` a provider that refreshes on a 401 does so here, once
    /// (#3488). It is not used where [`Self::should_refresh_on_unauthorized`] is `false`.
    fn resolve_context_impl(
        &self,
        fs: &GraphFileSystem<Self>,
        path: &Path,
        token: Option<&str>,
    ) -> impl Future<Output = Result<Self::Ctx, AppError>> + Send;

    /// Resolves the context from a path: [`Self::resolve_context_with`], which holds the gate,
    /// without a token.
    ///
    /// The resolution may refresh the access token, so **read the token of the operation after
    /// it**: one read before may be the one that was refused. The listing and the search, which
    /// retry a 401 themselves, use [`Self::resolve_context_with`] instead.
    ///
    /// **Do not override it.**
    fn resolve_context(
        &self,
        fs: &GraphFileSystem<Self>,
        path: &Path,
    ) -> impl Future<Output = Result<Self::Ctx, AppError>> + Send {
        self.resolve_context_with(fs, path, None)
    }

    /// [`Self::resolve_context`] with the access token of a caller that retries a 401 itself, so
    /// that the token it reports to `force_refresh` is the one that was refused (#3187, #3488).
    ///
    /// **Every verb goes through here**, directly or by [`Self::resolve_context`]. It passes through
    /// the gate of [`reject_name_containing_a_separator`] and then delegates to
    /// [`Self::resolve_context_impl`]. The gate is placed here because there are 17 routes that
    /// obtain a `Ctx` — list / get / rename / delete / copy / move / upload / download — and if
    /// it were copied to each of them, the rest would be left behind as soon as one was fixed
    /// (#1753 / #1794).
    ///
    /// **Do not override it.**
    fn resolve_context_with(
        &self,
        fs: &GraphFileSystem<Self>,
        path: &Path,
        token: Option<&str>,
    ) -> impl Future<Output = Result<Self::Ctx, AppError>> + Send {
        async move {
            reject_name_containing_a_separator::<Self>(path)?;
            self.resolve_context_impl(fs, path, token).await
        }
    }

    /// Extracts the decoded item_path from the context.
    ///
    /// **This is the `/`-joined notation of the FS boundary** (because Graph's API paths are
    /// separated by `/`), a different form from the domain side's "the list of segments is the
    /// source of truth" (#1794). SharePoint gathers this conversion into the pair
    /// [`VirtualPath::join_sharepoint_item_path`](crate::domain::virtual_path::VirtualPath::join_sharepoint_item_path)
    /// / `split_sharepoint_item_path`.
    ///
    /// Joining loses no information because **[`reject_name_containing_a_separator`] rejects a
    /// segment whose name contains `/` at the entry point**, not because "the server cannot
    /// return such a name". If only the latter were relied on, a `…/a%2Fb` typed by hand by the
    /// user would become an **alias** of the existing `a/b` hierarchy.
    fn item_path(ctx: &Self::Ctx) -> &str;

    /// Whether an ordinary deletion goes to the recycle bin and can be restored item by item
    /// (#2713 / #2750). The default is `false`. How to restore branches on
    /// [`Self::restores_via_site_recycle_bin`]. A Personal OneDrive uses
    /// `POST items/{id}/restore` (the id is unchanged and it goes back to the path at the time of
    /// deletion. 404 after the original parent has been moved. Measured 2026-10-24, #2775).
    fn trashes_restorably(&self) -> bool {
        false
    }

    /// Whether to restore through **the site's recycleBin** (Graph **beta**) instead of
    /// `items/{id}/restore` (#2750). The default is `false`. For Business OneDrive and
    /// SharePoint, `items/{id}/restore` gives 400 `notSupported`, and v1.0 has no `recycleBin`
    /// route (measured 2026-10-25).
    ///
    /// An item in the recycleBin has no driveItem id, so the listings of the same name before
    /// and after the deletion are fetched and diffed, and the id of the one item that increased
    /// is left in the key ([`TRASH_KEY_SEP`]). Any failure of beta or ambiguity of matching falls
    /// to "no key = that deletion cannot be restored with `Z`", and the deletion itself (v1.0) is
    /// not made to fail.
    fn restores_via_site_recycle_bin(&self) -> bool {
        false
    }

    /// The `content_root` for building the original location and `items/{id}/restore` from the
    /// restore key (`{item id}|{item_path}`) alone. The original path need not be resolved again,
    /// so a pre-check is possible even for an original path of the `items/{id}` form (which
    /// cannot be resolved once it is gone). Only a provider whose `content_root` does not use
    /// ctx returns `Some`. The default is `None`.
    fn key_content_root(_fs: &GraphFileSystem<Self>) -> Option<String> {
        None
    }

    /// The root of the Graph API URL (`{base}/me/drive` / `{base}/drives/{drive_id}`).
    /// All the item/children/content/copy URLs after that derive from `{root}/root:/{path}…`.
    fn content_root(fs: &GraphFileSystem<Self>, ctx: &Self::Ctx) -> String;

    /// Builds the result path (VirtualPath URL) of a `FileItem`.
    /// OneDrive=`build_graph_url`, SharePoint=`build_sharepoint_url`.
    fn build_result_path(ctx: &Self::Ctx, item_path: &str) -> PathBuf;

    /// Builds the copy/move request body (`{"parentReference": {…}}`).
    /// OneDrive=`{id}` only, SharePoint=`{driveId, id}` + the cross-drive prohibition check.
    fn dest_parent_reference(
        fs: &GraphFileSystem<Self>,
        src_ctx: &Self::Ctx,
        dest_ctx: &Self::Ctx,
    ) -> impl Future<Output = Result<serde_json::Value, AppError>> + Send;

    /// Resolves a sharing link and lists the contents of the folder (a provider-specific route).
    /// `token` is the access token of the listing: on a 401, the caller tells `force_refresh` that it
    /// was refused (#3482). `cancel` is looked at before every request (#3474).
    fn list_sharing_url(
        fs: &GraphFileSystem<Self>,
        url: &str,
        token: &str,
        cancel: Option<&AtomicBool>,
    ) -> impl Future<Output = Result<Vec<FileItem>, AppError>> + Send;
}

/// The body of the generic `FileSystem` shared by the Graph twins.
pub struct GraphFileSystem<P: GraphProvider> {
    pub(crate) auth_service: Arc<AuthService>,
    pub(crate) client: reqwest::Client,
    /// The client of the requests that carry an upload body (no `read_timeout`, see
    /// [`http_client::cloud_upload_client`], #3184).
    pub(crate) upload_client: reqwest::Client,
    /// The client of the downloads (no `read_timeout`; the download loop bounds each wait itself,
    /// see [`http_client::cloud_transfer_client`], #3184).
    pub(crate) transfer_client: reqwest::Client,
    pub(crate) base_url: String,
    /// Cache of sharing link URL → canonical webUrl (for BackSpace navigation)
    pub(crate) sharing_url_cache: RwLock<HashMap<String, String>>,
    pub(crate) provider: P,
}

/// The number of items fetched per page of a search.
const SEARCH_PAGE_SIZE: u32 = 200;

/// Rejects a boundary path that contains a segment with `/` inside its name, **before it turns
/// into a different hierarchy** (#1794).
///
/// # Why "it is safe because it gives a 404" is not enough
///
/// Graph's API paths are separated by `/`, so the item_path on the inner side of the boundary is
/// flattened into the single string of [`GraphProvider::item_path`]. There `["a/b"]` (one name
/// containing `/`) and `["a", "b"]` (two levels) both become `a/b`, and **if a hierarchy `a/b`
/// actually exists, `…/a%2Fb` points at that different hierarchy**. Not only does the listing
/// show a different place; rename / delete / copy / move that use the same `Ctx` **operate on an
/// item other than the one the user intended**.
///
/// Furthermore, the domain side's `parent()` returns the library root while the `..` of the
/// listing returns `a` — even the navigation contract is split. "SharePoint / OneDrive cannot
/// put `/` in a name" does not rule out this collision (what collides is *the spelling on the
/// input side*, not a name on the server).
///
/// # Why it is rejected rather than fixed
///
/// To handle it correctly, the list of segments would have to be carried all the way to the
/// Graph boundary, but `item_path` is a trait hook shared with OneDrive, and many routes,
/// including `format!("{parent}/{name}")` and `rfind('/')`, presuppose the joined notation. On
/// the other hand, **the item that this spelling points at cannot exist on the server** (a name
/// cannot contain `/`), so what is lost by rejecting is only "an operation on a place that does
/// not exist". Failing explicitly is more correct than silently touching a different item.
///
/// # Determination
///
/// Only boundary paths of `https://` are looked at (SharePoint's old pipe-separated form
/// `site|drive|item` is not a URL, so it passes through). Each path segment is decoded, and if
/// any contains `/` it is rejected. A raw `/` before decoding is a segment separator by the
/// structure of the URL in the first place, so it does not appear here.
pub(crate) fn reject_name_containing_a_separator<P: GraphProvider>(
    path: &Path,
) -> Result<(), AppError> {
    let path_str = path.to_string_lossy();
    if !path_str.starts_with("https://") {
        return Ok(());
    }
    let Ok(parsed) = url::Url::parse(&path_str) else {
        return Ok(());
    };
    let Some(segments) = parsed.path_segments() else {
        return Ok(());
    };
    for segment in segments {
        let decoded = urlencoding::decode(segment)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| segment.to_string());
        if decoded.contains('/') {
            return Err(P::make_error(ErrorDetail::key_with(
                "error-detail-graph-name-has-slash",
                vec![("service", P::SERVICE_NAME.to_string()), ("name", decoded)],
            )));
        }
    }
    Ok(())
}

/// Returns `{content_root}/root/search(q='…')` or
/// `{content_root}/root:/{encoded_item_path}:/search(q='…')` (#1301).
///
/// The search term is embedded as an OData string literal, so single quotes are escaped by
/// doubling them and then URL-encoded. If this were passed through as is, a search term that
/// contains `'` would close the literal and break the query.
pub(crate) fn search_url(content_root: &str, item_path: &str, needle: &str) -> String {
    let q = urlencoding::encode(&needle.replace('\'', "''")).into_owned();
    if item_path.is_empty() {
        format!("{}/root/search(q='{}')", content_root, q)
    } else {
        format!(
            "{}/root:/{}:/search(q='{}')",
            content_root,
            graph_api_utils::encode_item_path_for_api(item_path),
            q
        )
    }
}

/// Returns `{content_root}/root` or `{content_root}/root:/{encoded_item_path}`.
pub(crate) fn item_url(content_root: &str, item_path: &str) -> String {
    if item_path.is_empty() {
        format!("{}/root", content_root)
    } else {
        format!(
            "{}/root:/{}",
            content_root,
            graph_api_utils::encode_item_path_for_api(item_path)
        )
    }
}

/// Rejects copy / move if `src` is the root of the drive itself (the document library for
/// SharePoint) (#1102).
///
/// The root cannot be duplicated, copied or moved as a driveItem. In addition, duplication
/// derives its destination from `src.parent()`, so the parent of the root (a URL that has lost
/// its library, like `https://{host}`) cannot be parsed as a SharePoint URL, and the pipe-form
/// fallback makes `https:` the drive_id. As a result it was caught by the "cross-drive" check of
/// `dest_parent_reference`, and an unrelated error `Cross-drive copy/move is not supported` came
/// out even though it was actually the same drive. What is broken is not the check but the
/// input, so the correct reason is returned earlier.
fn ensure_not_drive_root<P: GraphProvider>(ctx: &P::Ctx) -> Result<(), AppError> {
    if P::item_path(ctx).is_empty() {
        return Err(AppError::Unsupported);
    }
    Ok(())
}

impl<P: GraphProvider> GraphFileSystem<P> {
    /// Builds it from a given provider. The base URL is the Graph v1.0 default.
    pub fn with_provider(auth_service: Arc<AuthService>, provider: P) -> Self {
        Self {
            auth_service,
            client: crate::infrastructure::http_client::cloud_api_client(),
            upload_client: crate::infrastructure::http_client::cloud_upload_client(),
            transfer_client: crate::infrastructure::http_client::cloud_transfer_client(),
            base_url: "https://graph.microsoft.com/v1.0".to_string(),
            sharing_url_cache: RwLock::new(HashMap::new()),
            provider,
        }
    }

    /// Replaces the base URL for tests.
    pub fn with_base_url(mut self, url: &str) -> Self {
        self.base_url = url.to_string();
        self
    }

    /// Rebuilds both clients with shortened timeouts for tests (#3184).
    #[cfg(test)]
    pub(crate) fn with_http_timeouts(mut self, connect: Duration, idle: Duration) -> Self {
        self.client = crate::infrastructure::http_client::cloud_api_client_with(connect, idle);
        self.upload_client =
            crate::infrastructure::http_client::cloud_upload_client_with(connect, idle);
        self.transfer_client =
            crate::infrastructure::http_client::cloud_transfer_client_with(connect);
        self
    }

    /// The URL root of Graph **beta** (for the site's recycleBin, #2750). It replaces the `/v1.0`
    /// at the end of `base_url` with `/beta`. For the test mock (which does not end in `/v1.0`)
    /// it is `{base_url}/beta`.
    pub(crate) fn beta_root(&self) -> String {
        match self.base_url.strip_suffix("/v1.0") {
            Some(root) => format!("{root}/beta"),
            None => format!("{}/beta", self.base_url),
        }
    }

    pub(crate) fn get_token(&self) -> Result<String, AppError> {
        self.auth_service.get_access_token()
    }

    /// Resolves the Graph item id of an item from a path.
    pub(crate) async fn resolve_item_id(
        &self,
        content_root: &str,
        item_path: &str,
    ) -> Result<String, AppError> {
        let token = self.get_token()?;
        let url = item_url(content_root, item_path);

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;
        let response =
            graph_api_utils::check_graph_response(response, "resolve item id", P::make_error)
                .await?;

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;

        json["id"].as_str().map(|s| s.to_string()).ok_or_else(|| {
            P::make_error(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                "item id not found",
            ))
        })
    }

    // ─── list_directory ──────────────────────────────────────────────────

    pub(crate) async fn list_directory_async(
        &self,
        path: &Path,
    ) -> Result<Vec<FileItem>, AppError> {
        let token = self.get_token()?;
        self.list_directory_with(path, &token, None).await
    }

    /// The body of [`FileSystem::list_directory`]: all pages, with one retry after a 401.
    fn list_with_refresh(
        &self,
        path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FileItem>, AppError> {
        // The token the requests carry is read here and handed in, so a 401 tells
        // `force_refresh` the token that was refused — not a sign-in that landed meanwhile
        // (#3187 review) — and the retry carries the one `force_refresh` hands back.
        let sent = self.get_token()?;
        let result = block_on_async(self.list_directory_with(path, &sent, cancel))?;
        // On receiving a 401, refresh and retry in a synchronous context that does not use
        // block_in_place (SharePoint only).
        if P::should_refresh_on_unauthorized() && matches!(result, Err(AppError::Unauthorized)) {
            check_cancellation(cancel)?;
            let token = self.auth_service.force_refresh(&sent)?;
            return block_on_async(self.list_directory_with(path, &token, cancel))?;
        }
        result
    }

    /// [`list_directory_async`](Self::list_directory_async) with the access token the listing
    /// requests carry. The synchronous wrapper hands in the one it read, so on a 401 it tells
    /// `force_refresh` the token that was actually refused, not one read separately (#3187
    /// review).
    ///
    /// `cancel` is looked at before the path is resolved and before every page, so a canceled
    /// listing of a large folder ends with the page under way (#3474). It is not looked at while the
    /// path is resolved: at most two short requests, the first time a SharePoint library is used.
    async fn list_directory_with(
        &self,
        path: &Path,
        token: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FileItem>, AppError> {
        check_cancellation(cancel)?;
        let url_str = path.to_string_lossy();
        if P::is_sharing_url(url_str.as_ref()) {
            return P::list_sharing_url(self, url_str.as_ref(), token, cancel).await;
        }

        let ctx = self
            .provider
            .resolve_context_with(self, path, Some(token))
            .await?;
        let item_path = P::item_path(&ctx).to_string();
        let content_root = P::content_root(self, &ctx);

        let initial_url = if item_path.is_empty() {
            format!("{}/root/children", content_root)
        } else {
            format!(
                "{}/root:/{}:/children",
                content_root,
                graph_api_utils::encode_item_path_for_api(&item_path)
            )
        };

        let mut items = Vec::new();

        // Except at the library root, add a ".." parent folder entry at the top.
        if !item_path.is_empty() {
            let parent_item_path = match item_path.rfind('/') {
                Some(pos) => item_path[..pos].to_string(),
                None => String::new(),
            };
            items.push(FileItem::new(
                "..".to_string(),
                P::build_result_path(&ctx, &parent_item_path),
                FileType::ParentDir,
                0,
                None,
                0,
            ));
        }

        let mut next_url: Option<String> = Some(initial_url);
        while let Some(url) = next_url.take() {
            check_cancellation(cancel)?;
            let response = self
                .client
                .get(&url)
                .bearer_auth(token)
                .send()
                .await
                .map_err(|e| P::make_error(error_text(&e).into()))?;

            // SharePoint does a force_refresh on 401 in the caller's synchronous wrapper, so it is
            // turned into Unauthorized just before check_graph_response. OneDrive has already
            // been refreshed at the get_token stage and so does not go through this route.
            if P::should_refresh_on_unauthorized()
                && response.status() == reqwest::StatusCode::UNAUTHORIZED
            {
                return Err(AppError::Unauthorized);
            }

            let response =
                graph_api_utils::check_graph_response(response, "list children", P::make_error)
                    .await?;

            let json: GraphResponse<GraphItem> = response
                .json()
                .await
                .map_err(|e| P::make_error(error_text(&e).into()))?;

            for gi in json.value {
                let file_type = if gi.folder.is_some() {
                    FileType::Directory
                } else {
                    FileType::File
                };

                let last_modified = gi.last_modified_time();
                let created = gi.created_time();

                let new_item_path = if item_path.is_empty() {
                    gi.name.clone()
                } else {
                    format!("{}/{}", item_path, gi.name)
                };

                items.push(
                    FileItem::new(
                        gi.name,
                        P::build_result_path(&ctx, &new_item_path),
                        file_type,
                        gi.size,
                        last_modified,
                        0,
                    )
                    .with_created(created),
                );
            }

            next_url = json.next_link;
        }

        Ok(items)
    }

    // ─── search (server-side search, #1301) ──────────────────────────────

    /// Searches under `path` with the Graph `search(q=…)` and streams each page to `sink`.
    ///
    /// `q` is a single free-text query that spans "filename, metadata and **file body**", and it
    /// cannot be passed split by condition. Therefore only the one word chosen by
    /// [`search_needle`](crate::domain::virtual_path::SearchQuery::server_search_needle) is sent
    /// to the server, and the remaining conditions (kind, modification time, name) are applied to
    /// the results by the caller's `SearchMatcher`.
    ///
    /// **`$select` is not attached.** Search returns items from any depth in the drive, so the
    /// material for building the result path (`parentReference.path` / `webUrl`) is needed, but
    /// **which of them is returned differs by service** (see
    /// [`search_result_path`](Self::search_result_path)). Narrowing with `$select` can request
    /// only one of them, and on the side that is not returned every item would become "location
    /// unknown" and the result would quietly be 0 items. In the measurement SharePoint did not
    /// return `path` even when `$select=parentReference` was specified explicitly, so there is
    /// little point in narrowing in the first place.
    ///
    /// It returns **only one page**. Paging is driven by the synchronous side
    /// ([`SearchableFileSystem::search`]) — because `ListingSink` is not `Send` and cannot be
    /// brought into the future passed to `block_on_async`. As a result each page is streamed to
    /// `sink`, and cancellation also takes effect at the page boundary.
    async fn search_page_async(
        &self,
        path: &Path,
        needle: &str,
        next_link: Option<&str>,
        parent_paths: &mut HashMap<String, String>,
        token: &str,
    ) -> Result<(Vec<FileItem>, Option<String>), AppError> {
        // The context is looked up again for every page. OneDrive is equivalent to a synchronous
        // parse and SharePoint has the drive cached, so re-resolving once per page is practically
        // free.
        let ctx = self
            .provider
            .resolve_context_with(self, path, Some(token))
            .await?;
        let item_path = P::item_path(&ctx).to_string();
        let content_root = P::content_root(self, &ctx);

        let url = match next_link {
            Some(link) => link.to_string(),
            None => format!(
                "{}?$top={}",
                search_url(&content_root, &item_path, needle),
                SEARCH_PAGE_SIZE,
            ),
        };

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;
        log::debug!("[{}::search] status {}", P::SERVICE_NAME, response.status());

        // As with listing, SharePoint does a force_refresh on 401 on the synchronous wrapper
        // side, so it is turned into Unauthorized just before check_graph_response.
        if P::should_refresh_on_unauthorized()
            && response.status() == reqwest::StatusCode::UNAUTHORIZED
        {
            return Err(AppError::Unauthorized);
        }

        let response =
            graph_api_utils::check_graph_response(response, "search", P::make_error).await?;
        let json: GraphResponse<GraphItem> = response
            .json()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;

        let received = json.value.len();
        let mut items = Vec::with_capacity(received);
        // The "Location" column (#1303) is built once per folder and reused. Even with a large
        // number of hits, the allocation is proportional to the number of folders rather than the
        // number of hits (the same idea as the traversal route).
        let mut locations: HashMap<String, Option<RelativeLocation>> = HashMap::new();
        for gi in json.value {
            // An item whose location cannot be determined is discarded. If a path were built by
            // guesswork, items that can neither be opened nor deleted would line up in the
            // results.
            let Some(parent_item_path) = self
                .resolve_search_parent(
                    &content_root,
                    gi.parent_reference.as_ref(),
                    parent_paths,
                    token,
                )
                .await?
            else {
                continue;
            };
            let full_item_path = if parent_item_path.is_empty() {
                gi.name.clone()
            } else {
                format!("{}/{}", parent_item_path, gi.name)
            };
            let path = P::build_result_path(&ctx, &full_item_path);
            let file_type = if gi.folder.is_some() {
                FileType::Directory
            } else {
                FileType::File
            };
            let last_modified = gi.last_modified_time();
            let created = gi.created_time();
            let relative_dir = locations
                .entry(parent_item_path.clone())
                .or_insert_with(|| {
                    // The matching of the location follows the name rules of the FS. The origin
                    // comes from user input and the parent from the server's canonical
                    // spelling, so even for the same folder the letter case can differ.
                    let rel = relative_location(
                        &item_path,
                        &parent_item_path,
                        <Self as FileSystem>::name_equivalence(self),
                    );
                    // It comes from the server's item path, so splitting at `/` is reversible —
                    // Graph allows neither `/` nor `\` in a name (see `RelativeLocation` in
                    // #1645).
                    RelativeLocation::from_joined(&rel, CLOUD_LOCATION_SEPARATOR)
                })
                .clone();
            items.push(
                FileItem::new(gi.name, path, file_type, gi.size, last_modified, 0)
                    .with_created(created)
                    .with_relative_dir(relative_dir),
            );
        }
        log::debug!(
            "[{}::search] {} of {} hits placed (next_link={})",
            P::SERVICE_NAME,
            items.len(),
            received,
            json.next_link.is_some()
        );
        Ok((items, json.next_link))
    }

    /// Resolves the parent folder of a search hit to an item_path relative to the drive root
    /// (#1301). `None` if it cannot be determined (the caller discards that item).
    ///
    /// **The `parentReference` of a search response is a simplified version** (measured
    /// 2026-08-08). A Personal OneDrive returns `path`, but SharePoint returns only `driveType` /
    /// `driveId` / `id` / `siteId`. If there is a `path` it settles the matter; otherwise
    /// `/items/{id}` is fetched once, using the `id` as the clue (an ordinary driveItem fetch
    /// includes `parentReference.path`).
    ///
    /// **`webUrl` is not used.** SharePoint sometimes returns an actual URL that can be used as
    /// it is, but for an item without an extension and the like it returns a form URL such as
    /// `…/Forms/AllItems.aspx?ID=137`. If this were made the result path, it could not be opened
    /// and the kind column would become `ASPX?ID=137` (confirmed in-app).
    ///
    /// The resolution results are cached in `parent_paths`. The round trips are capped by "the
    /// number of folders that contain hits" and are always fewer than a recursive traversal (one
    /// per folder).
    ///
    /// **It is dropped only when "that parent truly does not exist"** (`Ok(None)`). On SharePoint
    /// this GET is needed for every hit, so if even token expiry, a communication failure and
    /// 429/5xx were folded into `None`, an authentication or API failure would turn into "0 items
    /// / partial results treated as success" and would not enter the 401 refresh route either.
    /// Anything other than 404 is returned to the caller as `Err`.
    async fn resolve_search_parent(
        &self,
        content_root: &str,
        parent: Option<&graph_api_utils::GraphParentReference>,
        parent_paths: &mut HashMap<String, String>,
        token: &str,
    ) -> Result<Option<String>, AppError> {
        let Some(parent) = parent else {
            return Ok(None);
        };
        if let Some(from_path) = parent
            .path
            .as_deref()
            .and_then(graph_api_utils::item_path_from_parent_reference)
        {
            return Ok(Some(from_path));
        }
        let Some(id) = parent.id.as_deref() else {
            return Ok(None);
        };
        if let Some(cached) = parent_paths.get(id) {
            return Ok(Some(cached.clone()));
        }
        match self.item_path_by_id(content_root, id, token).await {
            Ok(resolved) => {
                parent_paths.insert(id.to_string(), resolved.clone());
                Ok(Some(resolved))
            }
            // The parent is gone (deleted on another device, etc.). Drop only this item and
            // continue the traversal.
            Err(AppError::PathNotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Looks up the item_path (decoded) relative to the drive root from a driveItem id (#1301).
    /// The drive root itself is an empty string.
    /// `token` is the search page's (see [`search_page_async`](Self::search_page_async)). Only a
    /// provider whose synchronous wrapper retries a 401 (SharePoint) sends it: that retry hands
    /// `force_refresh` the page's token, so this request must carry the same one (#3187 review).
    /// The others (OneDrive) have no such retry and fetch a token per lookup, as before: one
    /// refreshed after the page started — the token endpoint was unreachable then and answers
    /// now — is used instead of letting the page's expire mid-search and fail the whole page.
    async fn item_path_by_id(
        &self,
        content_root: &str,
        id: &str,
        token: &str,
    ) -> Result<String, AppError> {
        let fetched;
        let token = if P::should_refresh_on_unauthorized() {
            token
        } else {
            fetched = self.get_token()?;
            fetched.as_str()
        };
        let url = format!("{}/items/{}", content_root, id);
        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;

        // Treat it the same as the search request. If it were swallowed here, the 401 of
        // SharePoint would turn into an "item whose parent cannot be placed" and never reach the
        // refresh route.
        if P::should_refresh_on_unauthorized()
            && response.status() == reqwest::StatusCode::UNAUTHORIZED
        {
            return Err(AppError::Unauthorized);
        }
        // Let the caller distinguish only the "parent that is truly gone".
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::PathNotFound(url));
        }
        let response =
            graph_api_utils::check_graph_response(response, "get parent item", P::make_error)
                .await?;
        let gi: GraphItem = response
            .json()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;

        // The root itself has no `parentReference.path` (it has no parent). The item_path is empty.
        let Some(grandparent) = gi
            .parent_reference
            .as_ref()
            .and_then(|p| p.path.as_deref())
            .and_then(graph_api_utils::item_path_from_parent_reference)
        else {
            return Ok(String::new());
        };
        Ok(if grandparent.is_empty() {
            gi.name
        } else {
            format!("{}/{}", grandparent, gi.name)
        })
    }

    // ─── get_item ────────────────────────────────────────────────────────

    pub(crate) async fn get_item_async(&self, path: &Path) -> Result<FileItem, AppError> {
        let ctx = self.provider.resolve_context(self, path).await?;
        let item_path = P::item_path(&ctx).to_string();
        let content_root = P::content_root(self, &ctx);
        let token = self.get_token()?;

        let url = item_url(&content_root, &item_path);

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::PathNotFound(path.display().to_string()));
        }
        let response =
            graph_api_utils::check_graph_response(response, "get item", P::make_error).await?;

        let gi: GraphItem = response
            .json()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;

        let file_type = if gi.folder.is_some() {
            FileType::Directory
        } else {
            FileType::File
        };

        let last_modified = gi.last_modified_time();
        let created = gi.created_time();

        Ok(FileItem::new(
            gi.name,
            P::build_result_path(&ctx, &item_path),
            file_type,
            gi.size,
            last_modified,
            0,
        )
        .with_created(created))
    }

    // ─── exists ──────────────────────────────────────────────────────────

    pub(crate) async fn exists_async(&self, path: &Path) -> Result<bool, AppError> {
        let ctx = self.provider.resolve_context(self, path).await?;
        let content_root = P::content_root(self, &ctx);
        let token = self.get_token()?;

        let url = item_url(&content_root, P::item_path(&ctx));

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(false);
        }
        graph_api_utils::check_graph_response(response, "check exists", P::make_error).await?;

        Ok(true)
    }

    // ─── create_dir ──────────────────────────────────────────────────────

    pub(crate) async fn create_dir_async(
        &self,
        parent_path: &Path,
        name: &str,
    ) -> Result<(), AppError> {
        let ctx = self.provider.resolve_context(self, parent_path).await?;
        let item_path = P::item_path(&ctx);
        let content_root = P::content_root(self, &ctx);
        let token = self.get_token()?;

        let url = if item_path.is_empty() {
            format!("{}/root/children", content_root)
        } else {
            format!(
                "{}/root:/{}:/children",
                content_root,
                graph_api_utils::encode_item_path_for_api(item_path)
            )
        };

        let body = serde_json::json!({
            "name": name,
            "folder": {},
            "@microsoft.graph.conflictBehavior": "fail"
        });

        let response = self
            .client
            .post(&url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;
        graph_api_utils::check_graph_response(response, "create directory", P::make_error).await?;

        Ok(())
    }

    // ─── create_file ─────────────────────────────────────────────────────

    pub(crate) async fn create_file_async(
        &self,
        parent_path: &Path,
        name: &str,
    ) -> Result<PathBuf, AppError> {
        let ctx = self.provider.resolve_context(self, parent_path).await?;
        let item_path = P::item_path(&ctx).to_string();
        let content_root = P::content_root(self, &ctx);
        let token = self.get_token()?;

        let encoded_name = urlencoding::encode(name).into_owned();
        let url = if item_path.is_empty() {
            format!(
                "{}/root:/{}:/content{}",
                content_root, encoded_name, CREATE_FILE_QUERY
            )
        } else {
            format!(
                "{}/root:/{}/{}:/content{}",
                content_root,
                graph_api_utils::encode_item_path_for_api(&item_path),
                encoded_name,
                CREATE_FILE_QUERY
            )
        };

        // `Content-Length: 0` is mandatory (#1077). reqwest 0.13 / hyper 1.9 attach neither
        // `Content-Length` nor `Transfer-Encoding: chunked` to a body of length 0, so unless it
        // is set explicitly the front end of Graph (IIS) rejects it with 411 Length Required and
        // creating a new file always fails.
        let response = self
            .client
            .put(&url)
            .bearer_auth(token)
            .header(reqwest::header::CONTENT_LENGTH, 0)
            .body(vec![]) // empty file
            .send()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;
        let full_item_path = if item_path.is_empty() {
            name.to_string()
        } else {
            format!("{}/{}", item_path, name)
        };
        // If the same name already exists, 409 `nameAlreadyExists` (the content is unchanged). It
        // is returned distinguished from other failures.
        if response.status() == reqwest::StatusCode::CONFLICT {
            let body = response.text().await.unwrap_or_default();
            if is_name_already_exists_body(&body) {
                return Err(AppError::AlreadyExists(full_item_path));
            }
            return Err(P::make_error(ErrorDetail::with_diagnostic(
                "error-detail-server-operation-failed",
                format!("create file: {body}"),
            )));
        }
        graph_api_utils::check_graph_response(response, "create file", P::make_error).await?;

        Ok(P::build_result_path(&ctx, &full_item_path))
    }

    // ─── rename ──────────────────────────────────────────────────────────

    pub(crate) async fn rename_async(&self, target: &Path, new_name: &str) -> Result<(), AppError> {
        let ctx = self.provider.resolve_context(self, target).await?;
        let content_root = P::content_root(self, &ctx);
        let token = self.get_token()?;

        let url = item_url(&content_root, P::item_path(&ctx));
        // No conflictBehavior: without it Graph refuses a name that exists with 409
        // `nameAlreadyExists` and changes nothing (measured on Personal and Business, #3483).
        let body = serde_json::json!({ "name": new_name });

        let response = self
            .client
            .patch(&url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;
        graph_api_utils::check_graph_response(response, "rename", P::make_error).await?;

        Ok(())
    }

    // ─── copy_item (202 → monitor URL polling) ───────────────────────────

    /// `overwrite` is `true` only when "the same name exists at the destination and the user
    /// chose to overwrite". For details see the comment where `copy_url` is built (#1102).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn copy_item_async(
        &self,
        src: &Path,
        dest_parent: &Path,
        new_name: Option<&str>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
        total_items: usize,
        item_index: usize,
        overwrite: bool,
    ) -> Result<(), AppError> {
        let item_name = src
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        // Notify 0% before the operation starts so that the dialog is created early.
        if let Some(callback) = progress_callback {
            callback(ProgressInfo {
                total_items,
                processed_items: item_index,
                total_bytes: 100,
                processed_bytes: 0,
                current_item_name: item_name.clone(),
                byte_scope: ByteProgressScope::Ratio,
            });
        }

        let src_ctx = self.provider.resolve_context(self, src).await?;
        ensure_not_drive_root::<P>(&src_ctx)?;
        let dest_ctx = self.provider.resolve_context(self, dest_parent).await?;
        let content_root = P::content_root(self, &src_ctx);
        let token = self.get_token()?;

        // conflictBehavior has to be passed in the URL query, not in the body (in the body it is
        // ignored, the default fail is applied, and it becomes nameAlreadyExists).
        //
        // However, it is attached **only when it has actually been decided to overwrite**
        // (#1102). Graph does not accept `replace` for a folder, and rejects it with
        // `invalidRequest: overwrite is not supported for folders.` even when there is no item of
        // the same name at the destination. Because it was attached unconditionally, duplicating
        // and copying folders on SharePoint / OneDrive always failed. On routes known to have no
        // conflict (duplicate = the unique name is already resolved, copy = the preceding
        // `exists_async` is false) it is omitted and left to the Graph default `fail`.
        let copy_url = format!(
            "{}/root:/{}:/copy{}",
            content_root,
            graph_api_utils::encode_item_path_for_api(P::item_path(&src_ctx)),
            if overwrite {
                "?@microsoft.graph.conflictBehavior=replace"
            } else {
                ""
            }
        );

        let mut body = P::dest_parent_reference(self, &src_ctx, &dest_ctx).await?;
        if let Some(name) = new_name {
            body["name"] = serde_json::json!(name);
        }

        let response = self
            .client
            .post(&copy_url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;
        let response =
            graph_api_utils::check_graph_response(response, "copy item", P::make_error).await?;

        // For 202 Accepted + a Location header, poll the monitor URL.
        #[allow(clippy::collapsible_if)]
        if response.status() == reqwest::StatusCode::ACCEPTED {
            if let Some(location_url) = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|h| h.to_str().ok())
            {
                let mut first_poll = true;
                loop {
                    if cancellation_token.is_some_and(|t| t.load(Ordering::Relaxed)) {
                        return Err(AppError::OperationCancelled);
                    }

                    // Poll immediately the first time and wait from the second time on (so that
                    // the progress of a copy that completes quickly is also captured).
                    if first_poll {
                        first_poll = false;
                    } else {
                        tokio::time::sleep(Duration::from_millis(1500)).await;
                        if cancellation_token.is_some_and(|t| t.load(Ordering::Relaxed)) {
                            return Err(AppError::OperationCancelled);
                        }
                    }

                    let monitor_resp = self
                        .client
                        .get(location_url)
                        .send()
                        .await
                        .map_err(|e| P::make_error(error_text(&e).into()))?;
                    let monitor_resp = graph_api_utils::check_graph_response(
                        monitor_resp,
                        "copy monitor",
                        P::make_error,
                    )
                    .await?;

                    let monitor_data: GraphMonitorResponse = monitor_resp
                        .json()
                        .await
                        .map_err(|e| P::make_error(error_text(&e).into()))?;

                    let is_completed = if let Some(status) = monitor_data.status.as_deref() {
                        if status == "failed" {
                            return Err(P::make_error(ErrorDetail::with_diagnostic(
                                "error-detail-server-operation-failed",
                                format!("copy job: {:?}", monitor_data.error),
                            )));
                        }
                        status == "completed"
                    } else {
                        false
                    };

                    if let Some(callback) = progress_callback {
                        // The monitor response of Graph does not contain the actual byte count, so
                        // this is the percentage-substitute approach: total_bytes=100 is a fixed
                        // scale and percentageComplete (0 to 100) is mapped to processed_bytes.
                        let mut progress = ProgressInfo {
                            total_items,
                            processed_items: if is_completed {
                                item_index + 1
                            } else {
                                item_index
                            },
                            total_bytes: 100,
                            processed_bytes: 0,
                            current_item_name: item_name.clone(),
                            byte_scope: ByteProgressScope::Ratio,
                        };
                        if let Some(percent) = monitor_data.percentage_complete {
                            progress.processed_bytes = percent.round() as u64;
                        }
                        if is_completed {
                            progress.processed_bytes = 100;
                        }
                        callback(progress);
                    }

                    if is_completed {
                        break;
                    }
                }
            }
        } else if let Some(callback) = progress_callback {
            // An immediate completion (200/201) also returns 100% on the same fixed scale.
            callback(ProgressInfo {
                total_items,
                processed_items: item_index + 1,
                total_bytes: 100,
                processed_bytes: 100,
                current_item_name: item_name,
                byte_scope: ByteProgressScope::Ratio,
            });
        }

        Ok(())
    }

    // ─── Material for conflict resolution ────────────────────────────────

    /// Builds the comparison material handed to the conflict dialog (#801).
    ///
    /// The destination side has already been obtained by the conflict detection, so there is no
    /// extra round trip. One round trip is added for the copy source, but it runs **only when
    /// asking** — once an "all …" choice has been confirmed,
    /// [`ConflictResolver::needs_conflict_info`] becomes `false` and a name-only
    /// [`ConflictInfo`] is returned to save the round trip (without that, a large selection
    /// would pay the cost needlessly for every item). Even if the fetch fails, it falls back to
    /// an empty side so that the user can still be asked with the name alone.
    ///
    /// [`ConflictResolver::needs_conflict_info`]: crate::domain::job_ui::ConflictResolver::needs_conflict_info
    /// [`ConflictInfo`]: crate::domain::job_ui::ConflictInfo
    async fn conflict_info_for(
        &self,
        conflict: &crate::domain::job_ui::ConflictResolver<'_>,
        src: &Path,
        name: &str,
        existing: &FileItem,
    ) -> crate::domain::job_ui::ConflictInfo {
        use crate::domain::job_ui::{ConflictInfo, ConflictSide};
        if !conflict.needs_conflict_info() {
            return ConflictInfo::named(name);
        }
        ConflictInfo::new(
            name,
            self.get_item_async(src)
                .await
                .ok()
                .as_ref()
                .map(ConflictSide::of)
                .unwrap_or_default(),
            ConflictSide::of(existing),
        )
        // Graph does not distinguish letter case in names, so the actual spelling of the
        // `existing` found by `name` can differ from `name` (#1186). It is `existing` that gets
        // removed, so its actual name is attached.
        .with_dest_name(&existing.name)
    }

    /// Resolves the destination name used for "Keep both" (#801).
    ///
    /// The naming rule (`foo.txt` → `foo~1.txt`) uses the single source of
    /// `application::unique_name` so that the same name comes out as in a cross-FS copy. That is
    /// also the reason for not leaving it to the Graph-side
    /// `@microsoft.graph.conflictBehavior=rename`: leaving it would make the name that gets
    /// attached change depending on the route (and OneDrive Consumer does not support
    /// `conflictBehavior` at all, #1102).
    ///
    /// The synchronous `exists` cannot be used for the check (this is an asynchronous context,
    /// and nesting `block_on_async` hangs), so the destination folder is enumerated once and the
    /// name set is looked up. Graph does not distinguish letter case in names, so the matching is
    /// aligned to that.
    async fn keep_both_name_async(&self, dest: &Path, name: &str) -> Result<String, AppError> {
        let taken: std::collections::HashSet<String> = self
            .list_directory_async(dest)
            .await?
            .into_iter()
            .map(|item| item.name.to_lowercase())
            .collect();
        Ok(crate::application::unique_name::resolve_duplicate_name(
            name,
            |candidate| taken.contains(&candidate.to_lowercase()),
        ))
    }

    // ─── move_item ───────────────────────────────────────────────────────

    /// As with copy, `overwrite` is `true` only when "the same name exists at the destination
    /// and the user chose to overwrite". For details see the comment where `url` is built
    /// (#1124).
    ///
    /// `new_name` is `Some` only when moving to a different name for "Keep both" (#801). A
    /// Graph move is a PATCH of the item, so if `name` is put in the same body as
    /// `parentReference`, the move and the rename can be finished in one round trip.
    pub(crate) async fn move_item_async(
        &self,
        src: &Path,
        dest_parent: &Path,
        new_name: Option<&str>,
        overwrite: bool,
    ) -> Result<(), AppError> {
        let src_ctx = self.provider.resolve_context(self, src).await?;
        ensure_not_drive_root::<P>(&src_ctx)?;
        let dest_ctx = self.provider.resolve_context(self, dest_parent).await?;
        let content_root = P::content_root(self, &src_ctx);
        let token = self.get_token()?;

        // conflictBehavior is put in the URL query by the same rule as copy (the POST of
        // `:/copy`). It is attached **only when it has actually been decided to overwrite** (the
        // decision of #1102 applied to move as well).
        let url = format!(
            "{}{}",
            item_url(&content_root, P::item_path(&src_ctx)),
            if overwrite {
                "?@microsoft.graph.conflictBehavior=replace"
            } else {
                ""
            }
        );
        let mut body = P::dest_parent_reference(self, &src_ctx, &dest_ctx).await?;
        if let Some(name) = new_name {
            body["name"] = serde_json::json!(name);
        }

        let response = self
            .client
            .patch(&url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;
        graph_api_utils::check_graph_response(response, "move item", P::make_error).await?;

        Ok(())
    }

    /// The body of `copy_items`. The source of each item that was actually sent (not skipped) is
    /// noted in `sent` (#1387). Even if it ends in `Err` midway, the notes made so far remain.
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
        use crate::domain::job_ui::ConflictResolution;

        let total = srcs.len();

        // The cloud cannot capture the actual destination, so an empty Vec is returned (outside
        // Undo).
        block_on_async(async {
            for (i, src) in srcs.iter().enumerate() {
                check_cancellation(cancellation_token)?;

                let src_name = src
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                // The name it takes at the destination (#1479). **This is the name to check for a
                // conflict** — if the source's name were used for the lookup, we would be asking
                // about the existence of an item other than the one placed under the name given by
                // a flatten copy.
                let item_name = crate::domain::file_system::dest_name_at(dest_names, i, &src_name);

                let target_path = join_child(dest, &item_name);

                // To avoid nesting block_on_async, get_item_async is awaited directly. The reason
                // for using `get_item_async` rather than `exists_async` for the existence check
                // is that the same single round trip also tells **whether the destination is a
                // folder** (needed for the overwrite check below). A failed fetch is treated as
                // "does not exist", the same as the former `exists_async(..).unwrap_or(false)`.
                let existing = self.get_item_async(&target_path).await.ok();

                // Overwriting happens only when "an item of the same name exists and the user
                // chose to overwrite". This determination is passed as it is to the Graph
                // conflictBehavior (#1102).
                let mut overwrite = false;
                // The alias given for "Keep both" (#801). It stays `None` when there is no
                // conflict.
                let mut new_name: Option<String> = None;
                if let Some(existing) = &existing {
                    let info = self
                        .conflict_info_for(conflict, src, &item_name, existing)
                        .await;
                    match conflict.resolve(&info) {
                        ConflictResolution::Overwrite => overwrite = true,
                        ConflictResolution::KeepBoth => {
                            new_name = Some(self.keep_both_name_async(dest, &item_name).await?);
                        }
                        ConflictResolution::Skip => continue,
                        ConflictResolution::Cancel => return Err(AppError::OperationCancelled),
                    }
                    // Combinations in which Graph cannot perform an overwriting copy are dropped
                    // before being sent (#1102). In both cases "the request always fails", so
                    // instead of showing the user a wasted round trip and the raw API error
                    // (`overwrite is not supported for folders.` / `nameAlreadyExists`), an error
                    // whose reason is understandable is returned.
                    //
                    // - `replace` is for files only. **A conflict on a folder is treated as
                    //   `fail`**.
                    // - `conflictBehavior` itself is not supported on OneDrive Consumer.
                    if overwrite
                        && (existing.is_dir() || !self.provider.supports_conflict_behavior())
                    {
                        return Err(AppError::OverwriteUnsupported(item_name));
                    }
                }

                // Even without an alias for "Keep both", if the destination name differs from the
                // source it is renamed (#1479).
                let new_name = new_name.or_else(|| {
                    crate::domain::file_system::dest_rename_at(dest_names, i, &src_name)
                });

                self.copy_item_async(
                    src,
                    dest,
                    new_name.as_deref(),
                    progress_callback,
                    cancellation_token,
                    total,
                    i,
                    overwrite,
                )
                .await?;
                sent.push(src.clone());
            }
            Ok(())
        })?
        .map(|()| Vec::new())
    }
}

// ─── FileSystem implementation ───────────────────────────────────────────

impl<P: GraphProvider> FileSystem for GraphFileSystem<P> {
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
        let listed = self.list_with_refresh(path, cancel);
        check_cancellation(cancel)?;
        sink.push_batch(listed?);
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    /// A failure of `exists_async` is not folded into "does not exist" (#2139). A 404 is mapped
    /// to `Ok(false)` by `exists_async` itself (this file's [`Self::exists_async`]), so any other
    /// failure (a lost connection, expired authentication, a failure to resolve the context) is
    /// raised as an `Err` as it is.
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        block_on_async(self.exists_async(path))?
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// **The spelling of a boundary path is not a display name**, so it declares that it cannot
    /// give a name (#1791).
    ///
    /// The path of a Graph twin is a URL of the form `https://{site}/{library}/{item_path}`, and
    /// each segment is percent-encoded (`Shared%20Documents`). The default implementation of the
    /// trait (`Path::file_name()`) returns that as it is, so callers had ended up decoding it
    /// individually. It is the domain side that holds the actual name (`VirtualPath::file_name()`
    /// returns it decoded), so `None` is returned and the lookup falls through to that. The same
    /// reason and the same treatment as the REST foundation side.
    fn get_display_name(&self, _path: &Path) -> Option<String> {
        None
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        block_on_async(self.get_item_async(path))?
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        download::open_read(self, path)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    /// Supports the server-side search by the Graph `search(q=…)` (#1301).
    ///
    /// Both OneDrive and SharePoint have the same endpoint, and `q` also covers the file body, so
    /// it can be exposed in common for the twins.
    fn as_searchable(&self) -> Option<&dyn SearchableFileSystem> {
        Some(self)
    }

    /// Instead of being executable directly by the OS shell, it supports external opening via a
    /// web URL (#857 / #858). Every Graph twin can provide a URL for the browser, so it is
    /// exposed unconditionally, and whether there is an Office direct link is decided on the
    /// `document_url()` side.
    fn as_web_openable(&self) -> Option<&dyn WebOpenableFileSystem> {
        Some(self)
    }

    fn resolve_canonical_path(&self, path: &Path) -> Option<PathBuf> {
        let url_str = path.to_string_lossy();
        if !P::is_sharing_url(url_str.as_ref()) {
            return None;
        }
        self.sharing_url_cache
            .read()
            .ok()
            .and_then(|cache| cache.get(url_str.as_ref()).map(PathBuf::from))
    }
}

// ─── WebOpenableFileSystem implementation (#857 / #858) ───────────────────

/// Returns the item path as it is as a web URL. A path that does not start with `https://` /
/// `http://` (i.e. an internal representation that is not a URL) gives `Err`.
///
/// The path of a Graph twin is itself the **direct link of the document** built by
/// `build_result_path` (`https://{site}/{library}/{item_path}`), so no API round trip is needed.
///
/// The Graph `webUrl` field is not used. Depending on the tenant / library settings it can
/// return **the URL of the web viewer**, such as
/// `…/_layouts/15/Doc.aspx?sourcedoc={GUID}&file=Book.xlsx&action=default`, and the Office URI
/// (`ofe|u|`) accepts only a direct link, so it fails with `指定されたコマンドを認識できなかった`
/// ("the specified command was not recognized"; confirmed in-app).
///
/// Only the listing through a sharing link (`list_sharing_url`) takes its item paths from the
/// Graph `webUrl`, so it can be subject to the same constraint. Even then it is valid as a URL,
/// so the browser route works.
pub(crate) fn item_path_as_url<P: GraphProvider>(path: &Path) -> Result<String, AppError> {
    let url = path.to_string_lossy();
    if url.starts_with("https://") || url.starts_with("http://") {
        Ok(url.into_owned())
    } else {
        Err(P::make_error(ErrorDetail::key_with(
            "error-detail-cloud-not-web-url",
            vec![("url", url.to_string())],
        )))
    }
}

impl<P: GraphProvider> WebOpenableFileSystem for GraphFileSystem<P> {
    fn browser_url(&self, path: &Path) -> Result<String, AppError> {
        self.provider.browser_url(self, path)
    }

    fn document_url(&self, path: &Path) -> Result<String, AppError> {
        self.provider.document_url(self, path)
    }
}

// ─── SearchableFileSystem implementation (#1301) ─────────────────────────

impl<P: GraphProvider> SearchableFileSystem for GraphFileSystem<P> {
    /// It supports search limited to under a folder (`/root:/{path}:/search(q=…)`), so the
    /// origin is basically not restricted.
    ///
    /// There are 3 cases it does not take on:
    /// - When there is not a single search term (only `type:` or `after:`). The service
    ///   specification is ambiguous about how `q=''` is handled, and it can go either way,
    ///   "returns everything" or "error". It is left to the traversal.
    /// - The empty-folder condition. It cannot be decided without looking at the recursive
    ///   structure underneath, and the search API cannot express it.
    /// - **An origin that is a sharing link (`1drv.ms` / `/:f:/s/` etc.).** Enumeration is
    ///   resolved by the separate route [`GraphProvider::list_sharing_url`], and
    ///   `resolve_context` cannot resolve these URLs to a site/drive. If it is left to the
    ///   traversal, the resolution on the enumeration side takes effect as it is.
    fn supports_search(&self, base: &Path, query: &SearchQuery) -> bool {
        !P::is_sharing_url(&base.to_string_lossy())
            && !query.empty_folders
            && query.server_search_needle().is_some()
    }

    fn search(
        &self,
        base: &Path,
        query: &SearchQuery,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let needle = query.server_search_needle().ok_or_else(|| {
            P::make_error(ErrorDetail::key("error-detail-graph-search-needs-term"))
        })?;

        // The resolution results of parent folders are reused across pages (the same folder is
        // not looked up again and again).
        let mut parent_paths: HashMap<String, String> = HashMap::new();
        let mut next_link: Option<String> = None;
        loop {
            check_cancellation(cancel)?;
            // The token this page's requests carry (see `list_directory`).
            let sent = self.get_token()?;
            let page = block_on_async(self.search_page_async(
                base,
                needle,
                next_link.as_deref(),
                &mut parent_paths,
                &sent,
            ))?;
            // Whatever the outcome, as with listing: a canceled search neither refreshes the token
            // nor hands the page on (#3488 review).
            check_cancellation(cancel)?;
            // As with listing, a 401 is refreshed in a synchronous context that does not use
            // block_in_place and retried only once (SharePoint only).
            //
            // **The retry redoes "only that page".** `next_link` still points at the page that
            // failed, so pages that were already streamed are not fetched again, and there are no
            // duplicates no matter which page the 401 arrives on. A form that reruns the whole
            // search from the start (an implementation like `list_directory` that accumulates
            // everything before returning) would produce duplicates, but here it proceeds page by
            // page, so there is no such concern. A guard "retry only when not a single item has
            // been streamed yet" was once introduced, but it only meant that refresh stopped
            // happening at the moment the token expired in the middle of a long search, so it was
            // excessive.
            let page = match page {
                Err(AppError::Unauthorized) if P::should_refresh_on_unauthorized() => {
                    let token = self.auth_service.force_refresh(&sent)?;
                    let retried = block_on_async(self.search_page_async(
                        base,
                        needle,
                        next_link.as_deref(),
                        &mut parent_paths,
                        &token,
                    ))?;
                    check_cancellation(cancel)?;
                    retried
                }
                other => other,
            };
            let (items, next) = page?;

            if !items.is_empty() {
                sink.push_batch(items);
            }
            match next {
                Some(link) => next_link = Some(link),
                None => return Ok(()),
            }
        }
    }
}

// ─── WritableFileSystem implementation ───────────────────────────────────

/// The specification attached to the empty PUT of `create_file` so that an existing item is not
/// overwritten (#2627). `@` is interpreted the same whether raw or as `%40` (measured
/// 2026-10-13).
const CREATE_FILE_QUERY: &str = "?@microsoft.graph.conflictBehavior=fail";

/// Whether the body of a 409 is `error.code == "nameAlreadyExists"` (determined from the JSON,
/// not by a substring match on the string).
fn is_name_already_exists_body(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v["error"]["code"]
                .as_str()
                .map(|c| c == "nameAlreadyExists")
        })
        .unwrap_or(false)
}

/// The separator of the restore key. The key is `{item id}|{item id of the original parent}|
/// {item_path resolved at the time of deletion}` (#2713).
///
/// If the original path is of the `items/{id}` form, then once the item is gone the original
/// parent and the name can no longer be resolved, and neither a pre-check for a conflict nor a
/// check for the existence of the parent is possible. So the canonical item_path is left in the
/// key at the time of a deletion that could be resolved. The id of the original parent is used
/// to tell whether a 404 from restore means "the parent has not been restored yet" or "it is
/// gone from the trash too", and to check whether the item sitting at the parent's old path is the
/// original parent (detecting a move after the deletion, #2775) — even if **a different folder
/// of the same name** is at the parent's path, that does not mean the original parent has been
/// restored. `|` appears neither in the names of OneDrive / SharePoint nor in item ids, so it
/// is not ambiguous as a separator.
///
/// A provider that restores through the site's recycleBin
/// ([`GraphProvider::restores_via_site_recycle_bin`], #2750) appends
/// `|{site}|{item id of the recycleBin}` at the end (site is `{host},{siteId},{webId}`, which
/// contains `,` but not `|`). The leading id remains the id of the driveItem — restore keeps the
/// id (measured 2026-10-25), so it can be used to check whether the item sitting at the original
/// location is "the very one that was restored from outside". A key with 3 fields (Personal, the
/// ones remaining in the persistent history) can be read as it is.
const TRASH_KEY_SEP: char = '|';

/// A restore key split into its parts ([`TRASH_KEY_SEP`]). A key without a separator is just the
/// id.
struct TrashKey {
    id: String,
    parent_id: Option<String>,
    item_path: Option<String>,
    bin: Option<SiteBinItem>,
}

/// One item of the site's recycleBin (#2750).
#[derive(Debug, Clone, PartialEq, Eq)]
struct SiteBinItem {
    /// `{host},{siteId},{webId}` (the site id of Graph).
    site: String,
    /// The id of the recycleBinItem. Even for the same item it is a new id at every deletion.
    id: String,
}

fn split_trash_key(key: &Path) -> TrashKey {
    let key = key.to_string_lossy();
    let mut parts = key.splitn(5, TRASH_KEY_SEP);
    let id = parts.next().unwrap_or_default().to_string();
    let parent_id = parts.next().filter(|p| !p.is_empty()).map(str::to_string);
    let item_path = parts.next().map(str::to_string);
    let bin = match (parts.next(), parts.next()) {
        (Some(site), Some(bin_id)) if !site.is_empty() && !bin_id.is_empty() => Some(SiteBinItem {
            site: site.to_string(),
            id: bin_id.to_string(),
        }),
        _ => None,
    };
    TrashKey {
        id,
        parent_id,
        item_path,
        bin,
    }
}

/// The items of the same name in the site's recycleBin, noted just before a deletion (#2750).
/// The one item that this deletion created is identified by the difference from the listing
/// after the deletion.
struct SiteBinProbe {
    site: String,
    name: String,
    /// The path of the original parent in the form of `deletedFromLocation` (server-relative,
    /// decoded, no leading `/`).
    location: String,
    before: std::collections::HashSet<String>,
}

/// Builds the Graph site id (`{host},{siteId},{webId}`) from the `sharepointIds` of a driveItem.
fn site_id_from_item(json: &serde_json::Value) -> Option<String> {
    let ids = &json["sharepointIds"];
    let host = url::Url::parse(ids["siteUrl"].as_str()?)
        .ok()?
        .host_str()?
        .to_string();
    let site_id = ids["siteId"].as_str().filter(|s| !s.is_empty())?;
    let web_id = ids["webId"].as_str().filter(|s| !s.is_empty())?;
    Some(format!("{host},{site_id},{web_id}"))
}

/// Builds the path of the original parent, in the same form as the `deletedFromLocation` of the
/// recycleBin, from the `webUrl` of the drive and the original item_path
/// (`https://h/sites/S/Shared%20Documents` and `d/a.txt` → `sites/S/Shared Documents/d`).
///
/// The `webUrl` of the driveItem itself cannot be used. For an Office document (.docx / .xlsx,
/// etc.) it becomes `https://h/sites/S/_layouts/15/Doc.aspx?sourcedoc=…`, which does not
/// represent a path (measured 2026-10-25).
fn deleted_from_location(drive_web_url: &str, item_path: &str) -> Option<String> {
    let url = url::Url::parse(drive_web_url).ok()?;
    let library = urlencoding::decode(url.path()).ok()?;
    let library = library.trim_matches('/');
    if library.is_empty() {
        return None;
    }
    Some(match item_path.rsplit_once('/') {
        Some((parent, _)) => format!("{library}/{parent}"),
        None => library.to_string(),
    })
}

/// The ids of the items in the post-deletion listing that were not there before the deletion
/// and that vanished from the original parent's location (#2750).
fn new_bin_items_at(probe: &SiteBinProbe, after: &[(String, Option<String>)]) -> Vec<String> {
    after
        .iter()
        .filter(|(id, loc)| {
            !probe.before.contains(id) && loc.as_deref() == Some(probe.location.as_str())
        })
        .map(|(id, _)| id.clone())
        .collect()
}

impl<P: GraphProvider> GraphFileSystem<P> {
    /// `DELETE`s one item. For `keyed` (a provider that declares restore), before deleting it
    /// fetches the item id and the id of the original parent with
    /// `GET ?$select=id,parentReference`, and returns them together with the resolved item_path
    /// as the key ([`TRASH_KEY_SEP`]; this is a failure before the deletion, so no harm is done).
    ///
    /// A provider that restores through the site's recycleBin (#2750) additionally fetches the
    /// recycleBin items of the same name before and after the deletion and appends the id of the
    /// one item that increased to the key. A failure of the recycleBin (beta) or an ambiguity of
    /// matching falls to no key (`Ok(None)`) and is not mixed into the success or failure of the
    /// deletion.
    async fn delete_one_item(&self, path: &Path, keyed: bool) -> Result<Option<PathBuf>, AppError> {
        let ctx = self.provider.resolve_context(self, path).await?;
        // After the resolution, which may have refreshed it (#3488).
        let token = &self.get_token()?;
        let content_root = P::content_root(self, &ctx);
        let url = item_url(&content_root, P::item_path(&ctx));
        let site_bin = keyed && self.provider.restores_via_site_recycle_bin();

        let (key, probe) = if keyed {
            let select = if site_bin {
                "id,name,parentReference,sharepointIds"
            } else {
                "id,parentReference"
            };
            let response = self
                .client
                .get(format!("{url}?$select={select}"))
                .bearer_auth(token)
                .send()
                .await
                .map_err(|e| P::make_error(error_text(&e).into()))?;
            let json = Self::json_from_response(response, path, "resolve item id").await?;
            let id = json["id"].as_str().ok_or_else(|| {
                P::make_error(ErrorDetail::with_diagnostic(
                    "error-detail-server-response-invalid",
                    "item id not found",
                ))
            })?;
            let parent_id = json["parentReference"]["id"].as_str().unwrap_or_default();
            let key = format!(
                "{id}{TRASH_KEY_SEP}{parent_id}{TRASH_KEY_SEP}{}",
                P::item_path(&ctx)
            );
            let probe = if site_bin {
                self.probe_site_bin(token, &json, &content_root, P::item_path(&ctx))
                    .await
            } else {
                None
            };
            (Some(key), probe)
        } else {
            (None, None)
        };

        let response = self
            .client
            .delete(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;
        if !response.status().is_success() {
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                return Err(AppError::PathNotFound(path.to_string_lossy().into_owned()));
            }
            let body = response.text().await.unwrap_or_default();
            return Err(P::make_error(ErrorDetail::with_diagnostic(
                "error-detail-server-operation-failed",
                format!("delete {}: {}", path.display(), body),
            )));
        }
        if !site_bin {
            return Ok(key.map(PathBuf::from));
        }
        let Some((key, probe)) = key.zip(probe) else {
            return Ok(None);
        };
        Ok(self
            .find_new_site_bin_item(token, &probe)
            .await
            .map(|bin_id| {
                PathBuf::from(format!(
                    "{key}{TRASH_KEY_SEP}{}{TRASH_KEY_SEP}{bin_id}",
                    probe.site
                ))
            }))
    }

    /// Notes the recycleBin items of the same name just before a deletion (#2750). `None` when
    /// the site or the location of the original parent cannot be built, or when the listing
    /// fails (that deletion ends up with no key).
    async fn probe_site_bin(
        &self,
        token: &str,
        item: &serde_json::Value,
        content_root: &str,
        item_path: &str,
    ) -> Option<SiteBinProbe> {
        let site = site_id_from_item(item)?;
        let name = item["name"].as_str()?.to_string();
        let probed = async {
            let location = self
                .drive_web_url(token, content_root)
                .await?
                .as_deref()
                .and_then(|web_url| deleted_from_location(web_url, item_path))
                .ok_or_else(|| P::make_error(ErrorDetail::key("error-detail-cloud-no-web-url")))?;
            let before = self.list_site_bin_named(token, &site, &name).await?;
            Ok::<_, AppError>((location, before))
        };
        match probed.await {
            Ok((location, before)) => Some(SiteBinProbe {
                before: before.into_iter().map(|(id, _)| id).collect(),
                site,
                name,
                location,
            }),
            Err(e) => {
                log::warn!(
                    "[{}::delete] recycle bin probe failed; delete stays not undoable: {e}",
                    P::SERVICE_NAME
                );
                None
            }
        }
    }

    /// The `webUrl` of the drive (`{content_root}?$select=webUrl`). Unlike the `webUrl` of a
    /// driveItem, the path of the library itself (`https://h/sites/S/Shared%20Documents`) is
    /// returned.
    async fn drive_web_url(
        &self,
        token: &str,
        content_root: &str,
    ) -> Result<Option<String>, AppError> {
        let response = self
            .client
            .get(format!("{content_root}?$select=webUrl"))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;
        let json: serde_json::Value =
            graph_api_utils::check_graph_response(response, "get drive", P::make_error)
                .await?
                .json()
                .await
                .map_err(|e| P::make_error(error_text(&e).into()))?;
        Ok(json["webUrl"].as_str().map(str::to_string))
    }

    /// Fetches the recycleBin again right after a deletion and returns the id of the item that
    /// this deletion created (#2750).
    ///
    /// Only a row that was not there before the deletion and that vanished from the original
    /// parent's location is taken. Even if there is one new row, it is not taken if the location
    /// differs — on a shared site another person may have deleted an item of the same name in a
    /// different folder, and if that row were made the key, `Z` would restore someone else's
    /// item. In the measurement it was listed about 0.2 seconds after the DELETE, but if there is
    /// no matching row, it waits a little and fetches again.
    async fn find_new_site_bin_item(&self, token: &str, probe: &SiteBinProbe) -> Option<String> {
        const ATTEMPTS: u32 = 4;
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            let after = match self
                .list_site_bin_named(token, &probe.site, &probe.name)
                .await
            {
                Ok(after) => after,
                Err(e) => {
                    log::warn!(
                        "[{}::delete] recycle bin listing failed; delete stays not undoable: {e}",
                        P::SERVICE_NAME
                    );
                    return None;
                }
            };
            match new_bin_items_at(probe, &after).as_slice() {
                [] => {}
                [id] => return Some(id.clone()),
                _ => {
                    log::warn!(
                        "[{}::delete] ambiguous recycle bin entry for {}; delete stays not undoable",
                        P::SERVICE_NAME,
                        probe.name
                    );
                    return None;
                }
            }
        }
        log::warn!(
            "[{}::delete] no recycle bin entry found for {}; delete stays not undoable",
            P::SERVICE_NAME,
            probe.name
        );
        None
    }

    /// Fetches the items named `name` from the site's recycleBin (beta) (#2750).
    async fn list_site_bin_named(
        &self,
        token: &str,
        site: &str,
        name: &str,
    ) -> Result<Vec<(String, Option<String>)>, AppError> {
        self.list_site_bin(
            token,
            site,
            &format!("name eq '{}'", name.replace('\'', "''")),
        )
        .await
    }

    /// Fetches all pages of the site's recycleBin (beta) with a `$filter` and returns
    /// `(id, deletedFromLocation)` (#2750). Even with a `$filter`, the first page can be empty,
    /// or a nextLink can be attached with fewer items than `$top`, so the pages are always
    /// followed (looking only at the first page would read an item that exists as "absent").
    async fn list_site_bin(
        &self,
        token: &str,
        site: &str,
        filter: &str,
    ) -> Result<Vec<(String, Option<String>)>, AppError> {
        // A brake against paging that never ends. A narrowed listing is not expected to exceed
        // this.
        const MAX_PAGES: usize = 50;
        let mut next = Some(format!(
            "{}/sites/{site}/recycleBin/items?$filter={}",
            self.beta_root(),
            urlencoding::encode(filter)
        ));
        let mut items = Vec::new();
        for _ in 0..MAX_PAGES {
            let Some(url) = next.take() else {
                return Ok(items);
            };
            let response = self
                .client
                .get(&url)
                .bearer_auth(token)
                .send()
                .await
                .map_err(|e| P::make_error(error_text(&e).into()))?;
            let json: serde_json::Value =
                graph_api_utils::check_graph_response(response, "list recycle bin", P::make_error)
                    .await?
                    .json()
                    .await
                    .map_err(|e| P::make_error(error_text(&e).into()))?;
            for v in json["value"].as_array().into_iter().flatten() {
                if let Some(id) = v["id"].as_str() {
                    items.push((
                        id.to_string(),
                        v["deletedFromLocation"].as_str().map(str::to_string),
                    ));
                }
            }
            next = json["@odata.nextLink"].as_str().map(str::to_string);
        }
        Err(P::make_error(ErrorDetail::with_diagnostic(
            "error-detail-server-response-invalid",
            "recycle bin listing did not finish",
        )))
    }

    /// Whether the recycleBin item still exists (#2750). A single `GET recycleBin/items/{id}`
    /// returns 404 even for an item that exists, so it cannot be used (measured 2026-10-25).
    /// With `$filter=id eq`, it is one item if it exists and empty if it does not.
    async fn site_bin_has(&self, token: &str, bin: &SiteBinItem) -> Result<bool, AppError> {
        Ok(self
            .list_site_bin(token, &bin.site, &format!("id eq '{}'", bin.id))
            .await?
            .iter()
            .any(|(id, _)| *id == bin.id))
    }

    /// Restores one item from the site's recycleBin (beta) (#2750). The ids are sent one at a
    /// time — if even one id that is not in the trash is mixed in, the whole request becomes
    /// 400 `badArgument`. Success is 207, and a per-item failure (the original parent is missing
    /// or has been moved, etc.) is carried in `value[0].error` (measured 2026-10-25).
    async fn restore_from_site_bin(
        &self,
        token: &str,
        bin: &SiteBinItem,
        name: &str,
    ) -> Result<(), AppError> {
        let response = self
            .client
            .post(format!(
                "{}/sites/{}/recycleBin/items/restore",
                self.beta_root(),
                bin.site
            ))
            .bearer_auth(token)
            .json(&serde_json::json!({ "ids": [bin.id] }))
            .send()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;
        let json: serde_json::Value =
            graph_api_utils::check_graph_response(response, "restore", P::make_error)
                .await?
                .json()
                .await
                .map_err(|e| P::make_error(error_text(&e).into()))?;
        let entry = json["value"]
            .as_array()
            .and_then(|items| items.first())
            .ok_or_else(|| {
                P::make_error(ErrorDetail::with_diagnostic(
                    "error-detail-server-response-invalid",
                    format!("restore {name}: empty response"),
                ))
            })?;
        match entry.get("error") {
            Some(err) => {
                // Without a `message` the whole error object is what is left to report.
                let server_message = err["message"]
                    .as_str()
                    .map_or_else(|| err.to_string(), str::to_string);
                Err(P::make_error(ErrorDetail::key_with(
                    "error-detail-restore-failed",
                    vec![("name", name.to_string()), ("detail", server_message)],
                )))
            }
            None => Ok(()),
        }
    }

    /// Reads the response of a `GET` as JSON. A 404 is `PathNotFound`.
    async fn json_from_response(
        response: reqwest::Response,
        path: &Path,
        context: &str,
    ) -> Result<serde_json::Value, AppError> {
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::PathNotFound(path.to_string_lossy().into_owned()));
        }
        let response =
            graph_api_utils::check_graph_response(response, context, P::make_error).await?;
        response
            .json()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))
    }

    /// Takes the id from the response of `GET ...?$select=id`. A 404 is `PathNotFound`.
    async fn id_from_response(
        response: reqwest::Response,
        path: &Path,
        context: &str,
    ) -> Result<String, AppError> {
        Self::json_from_response(response, path, context).await?["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| {
                P::make_error(ErrorDetail::with_diagnostic(
                    "error-detail-server-response-invalid",
                    "item id not found",
                ))
            })
    }

    /// Restores an item in the trash (key = item id) to its original location (#2713).
    ///
    /// On a Personal OneDrive, restore succeeds with 200 even if an item of the same name exists
    /// at the original location, and it **renames the existing one to `a(1).txt`** (measured
    /// 2026-10-21). So the original path is checked first, and restore is not called if a
    /// different item is there. The race in which an item is created between the check and the
    /// restore remains.
    ///
    /// The check uses the item_path at the time of deletion that was left in the key
    /// ([`TRASH_KEY_SEP`]). Even if the original path is of the `items/{id}` form, the original
    /// parent and the name are known, and the check need not be skipped.
    async fn untrash_item(&self, src: &Path, key: &Path) -> Result<(), AppError> {
        let TrashKey {
            id,
            parent_id,
            item_path: deleted_item_path,
            bin,
        } = split_trash_key(key);
        let name = deleted_item_path
            .as_deref()
            .and_then(|p| p.rsplit('/').next())
            .filter(|n| !n.is_empty())
            .map(str::to_string)
            .or_else(|| src.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| src.to_string_lossy().into_owned());

        // (content_root, item_path) pointing at the original location. If the key has an
        // item_path it is used; otherwise the original path is resolved and used. If neither can
        // be built, the check cannot be made, so it stops without proceeding to the restore
        // (skipping the check could get an existing item of the same name renamed).
        let (content_root, item_path) = match (P::key_content_root(self), deleted_item_path) {
            (Some(root), Some(item_path)) => (root, item_path),
            _ => {
                let ctx = self.provider.resolve_context(self, src).await?;
                (P::content_root(self, &ctx), P::item_path(&ctx).to_string())
            }
        };
        // After the resolution, which may have refreshed it (#3488).
        let token = &self.get_token()?;

        // 1. Whether a live item exists at the original location.
        match self
            .live_item_id(token, &content_root, &item_path, src)
            .await?
        {
            Some(live) if live == id => return Ok(()), // already restored
            Some(_) => return Err(AppError::AlreadyExists(name)),
            None => {}
        }

        // 1'. If it is a key restored through the site's recycleBin, whether the item is still in
        // the trash (#2750). restore returns a 400 for the whole request on an id that does not
        // exist, which cannot be told apart from "it is gone", so this is checked first and
        // treated as `gone`.
        if let Some(bin) = &bin
            && !self.site_bin_has(token, bin).await?
        {
            return Err(AppError::PathNotFound(src.to_string_lossy().into_owned()));
        }

        // 2. Whether the original parent (its id) is at the original parent's path. If not,
        // restore is not called and the record is kept.
        //
        // restore returns the item to the **path at the time of deletion**, not to the id of the
        // original parent (measured 2026-10-21 / 2026-10-24):
        // - If a **different folder** of the same name is at the parent's path, it goes back into
        //   that with 200 (both when the original parent is in the trash, and when the original
        //   parent was moved and a different folder was created at the old path).
        // - If nothing is at the parent's path, it is 404. Not only when the original parent is
        //   in the trash, but also when the original parent (or an ancestor) was **moved or
        //   renamed**, it is 404, and if the parent is put back at its original location, it is
        //   restored with 200 (#2775).
        // Calling it in either case breaks things (a misplacement, or reading the 404 as gone and
        // discarding the record). So the id of the item at the parent's path is looked at, and
        // if it is not the original parent, it stops. The reason it stopped is split by whether
        // the original parent is alive (the wording only): the case where the original parent is
        // gone from the trash too also falls under "not restored", and the record keeps
        // remaining (in v1.0 the parent side cannot tell "in the trash" from "gone").
        if let Some(parent_id) = &parent_id {
            let parent_path = item_path.rsplit_once('/').map_or("", |(p, _)| p);
            let at_parent_path = self
                .live_item_id(token, &content_root, parent_path, src)
                .await?;
            if at_parent_path.as_deref() != Some(parent_id.as_str()) {
                let key = if self
                    .item_is_live(token, &content_root, parent_id, src)
                    .await?
                {
                    "error-detail-restore-parent-moved"
                } else {
                    "error-detail-restore-parent-not-restored"
                };
                return Err(P::make_error(ErrorDetail::key_with(
                    key,
                    vec![("name", name)],
                )));
            }
        }

        // 3. Restore. The restore of Business OneDrive and SharePoint is also addressed to the
        // path at the time of deletion, and the check of 2 is needed just as for Personal (if a
        // different folder of the same name is at the parent's path, it goes back into that.
        // Measured 2026-10-25).
        if let Some(bin) = &bin {
            return self.restore_from_site_bin(token, bin, &name).await;
        }
        let response = self
            .client
            .post(format!("{content_root}/items/{id}/restore"))
            .bearer_auth(token)
            .json(&serde_json::json!({}))
            .send()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;
        match response.status() {
            s if s.is_success() => Ok(()),
            // That the original parent is at the original path was confirmed in 2. If it is still
            // 404, the item is gone from the trash too.
            reqwest::StatusCode::NOT_FOUND => {
                Err(AppError::PathNotFound(src.to_string_lossy().into_owned()))
            }
            reqwest::StatusCode::CONFLICT => Err(AppError::AlreadyExists(name)),
            _ => graph_api_utils::check_graph_response(response, "restore", P::make_error)
                .await
                .map(|_| ()),
        }
    }

    /// Whether the item with the item id is alive (outside the trash).
    async fn item_is_live(
        &self,
        token: &str,
        content_root: &str,
        id: &str,
        src: &Path,
    ) -> Result<bool, AppError> {
        let response = self
            .client
            .get(format!("{content_root}/items/{id}?$select=id"))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;
        match Self::id_from_response(response, src, "check parent").await {
            Ok(_) => Ok(true),
            Err(AppError::PathNotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// The id of the live item at `item_path` (`None` if there is none).
    async fn live_item_id(
        &self,
        token: &str,
        content_root: &str,
        item_path: &str,
        src: &Path,
    ) -> Result<Option<String>, AppError> {
        let url = item_url(content_root, item_path);
        let response = self
            .client
            .get(format!("{url}?$select=id"))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| P::make_error(error_text(&e).into()))?;
        match Self::id_from_response(response, src, "check origin").await {
            Ok(id) => Ok(Some(id)),
            Err(AppError::PathNotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl<P: GraphProvider> WritableFileSystem for GraphFileSystem<P> {
    /// The parent and the name **arrive already separated**, so no splitting back is needed
    /// (#1855). Previously this took the single string built by [`join_child`] and split it back
    /// with [`split_child`] — the convention of maintaining the joining and the splitting as a
    /// pair (#1804) was needed for that, but if no pair is made, there is nothing that can
    /// break.
    ///
    /// The handling of the query also no longer depends on splitting back. The boundary path of
    /// OneDrive / SharePoint can carry a query (`?role=personal`, `?e=…` of a sharing link), so
    /// splitting `…/My%20Work/New?role=personal` with a plain `Path` made the name
    /// `New?role=personal` and dropped the query from the parent (once dropped, the parent of a
    /// sharing link cannot be resolved, #1793). Now `parent_path` is passed as it is to
    /// [`resolve_context`], and only the return value is built with [`join_child`].
    ///
    /// [`join_child`]: crate::domain::fs_boundary_path::join_child
    /// [`split_child`]: crate::domain::fs_boundary_path::split_child
    /// [`resolve_context`]: crate::infrastructure::graph_filesystem::GraphProvider::resolve_context
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        block_on_async(self.create_dir_async(parent_path, name))?
            .map(|()| crate::domain::fs_boundary_path::join_child(parent_path, name))
    }

    /// `create_file` is an empty PUT with `?@microsoft.graph.conflictBehavior=fail`, and if the
    /// same name exists it returns 409 `nameAlreadyExists` and leaves the existing content
    /// unchanged (#2627). Confirmed with raw API probes against real accounts for both OneDrive
    /// Personal and Business (2026-10-13). SharePoint is the same Graph as Business.
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        block_on_async(self.create_file_async(parent_path, base_name))?
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        let ctx = block_on_async(self.provider.resolve_context(self, path))??;
        let item_path = P::item_path(&ctx);

        if item_path.is_empty() {
            return Err(P::make_error(ErrorDetail::key(
                "error-detail-graph-no-write-at-root",
            )));
        }

        let content_root = P::content_root(self, &ctx);
        let content_url = format!(
            "{}/root:/{}:/content",
            content_root,
            graph_api_utils::encode_item_path_for_api(item_path)
        );

        // 4 MB or less uses a simple PUT; anything else (or an unknown size) uses an upload
        // session.
        let use_session = size_hint.is_none_or(|s| s as usize > SIMPLE_UPLOAD_LIMIT);

        if !use_session {
            // The token is obtained synchronously and handed to the background task (to avoid
            // block_on_async inside the Write implementation).
            let access_token = self
                .auth_service
                .get_access_token()
                .map_err(|e| AppError::Io(e.to_io_error(std::io::ErrorKind::Other)))?;

            let (bytes_tx, bytes_rx) = tokio::sync::oneshot::channel::<Vec<u8>>();
            let (result_tx, result_rx) = std::sync::mpsc::channel::<std::io::Result<()>>();

            let task_future = upload::background_simple_put_task(
                bytes_rx,
                result_tx,
                self.upload_client.clone(),
                access_token,
                content_url,
            );

            let owned_runtime = spawn_upload_task(task_future)?;

            return Ok(Box::new(writer::GraphWriter {
                mode: writer::GraphUploadMode::SimplePut {
                    buffer: Vec::new(),
                    tx: Some(bytes_tx),
                    result_rx: Some(result_rx),
                    _runtime: owned_runtime,
                },
            }));
        }

        let upload_url = block_on_async(async {
            upload::create_upload_session(&self.client, &self.auth_service, &content_url)
                .await
                .map_err(AppError::Io)
        })
        .and_then(|r| r)?;

        let (tx, rx) = tokio::sync::mpsc::channel::<UploadChunk>(2);
        let (result_tx, result_rx) = std::sync::mpsc::channel::<std::io::Result<()>>();
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<()>();

        let task_future = upload::background_upload_task(
            rx,
            result_tx,
            ack_tx,
            self.upload_client.clone(),
            upload_url,
            size_hint,
            progress_callback,
            cancellation_token,
        );

        let owned_runtime = spawn_upload_task(task_future)?;

        Ok(Box::new(writer::GraphWriter {
            mode: writer::GraphUploadMode::UploadSession {
                chunk_buf: Vec::new(),
                tx: Some(tx),
                ack_rx,
                result_rx,
                _runtime: owned_runtime,
            },
        }))
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        block_on_async(self.rename_async(target, new_name))?
    }

    // `supports_permanent_delete` stays at the default false. The `DELETE driveItem` of
    // OneDrive / SharePoint goes to the recycle bin and is restorable, so it cannot be used as a
    // permanent deletion (a permanent deletion needs `POST .../permanentDelete` separately). The
    // UI side falls back to an ordinary deletion (#862).
    //
    // `remove_empty_dir` (#2029) is not implemented either. `DELETE driveItem` removes
    // everything underneath, so it cannot satisfy "fails if not empty".
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        // Only a provider with `trashes_restorably` can return the restore material (the item
        // id). Otherwise an empty Vec (outside Undo).
        let (outcome, result) =
            self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token);
        result.map(|()| outcome.trashed)
    }

    /// Deletes one item at a time and **stops there on failure** (the results for what could be
    /// deleted are returned, #1764). Previously a non-success of the DELETE was only logged and
    /// `Ok` was returned, so a deletion that had failed was recorded in the history as "deleted".
    ///
    /// The material is attached only when every item has a key (if attached for only some,
    /// `build_delete_record` would drop the items without a key from the record, and items that
    /// cannot be restored would silently disappear from the history).
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        // The display name for progress. For a path of the `items/{id}` form, file_name() would
        // be the id, so if names are passed they take priority.
        names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        let keyed = self.provider.trashes_restorably();
        let names = names.filter(|n| n.len() == paths.len());
        let run = async {
            let mut deleted: Vec<PathBuf> = Vec::new();
            let mut keys: Vec<Option<PathBuf>> = Vec::new();
            let result = async {
                let total = paths.len();
                for (i, path) in paths.iter().enumerate() {
                    if cancellation_token.is_some_and(|t| t.load(Ordering::Relaxed)) {
                        return Err(AppError::OperationCancelled);
                    }
                    let key = self.delete_one_item(path, keyed).await?;
                    deleted.push(path.clone());
                    keys.push(key);
                    notify_progress(
                        progress_callback,
                        total,
                        i + 1,
                        0,
                        0,
                        names.map(|n| n[i].clone()).unwrap_or_else(|| {
                            path.file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default()
                        }),
                        ByteProgressScope::Ratio,
                    );
                }
                Ok(())
            }
            .await;
            (deleted, keys, result)
        };
        match block_on_async(run) {
            // The runtime could not be started, i.e. not a single item has been deleted.
            Err(e) => (DeleteOutcome::none(), Err(e)),
            Ok((deleted, keys, result)) => {
                let all_keyed =
                    keyed && keys.len() == deleted.len() && keys.iter().all(Option::is_some);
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

    /// Permanent deletion is not declared (`DELETE driveItem` goes to the recycle bin, #862), so,
    /// as with the default, nothing is deleted and an unsupported error is returned. It is
    /// overridden as a pair with `delete_items_partial` so that, when `permanentDelete` is added
    /// in the future, it does not silently fall back to the default that drops partial results
    /// (#1764).
    fn delete_items_permanently_partial(
        &self,
        _paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        _progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        (
            DeleteOutcome::none(),
            Err(crate::domain::file_system::unsupported_permanent_delete_err()),
        )
    }

    fn supports_trash_restore(&self) -> bool {
        self.provider.trashes_restorably()
    }

    /// Restores each item with [`untrash_item`](GraphFileSystem::untrash_item). Even on a
    /// failure it continues with the rest and returns the first failure (except when the sign-in is
    /// refused for good, [`AppError::Unauthorized`], where it stops). The results are
    /// accumulated by key, and `PathNotFound` (not in the trash either) is `gone` (#2713).
    fn restore_trashed(
        &self,
        items: &[TrashedItem],
        _names: Option<&[String]>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (TrashRestoreOutcome, Result<(), AppError>) {
        let run = async {
            let total = items.len();
            let mut outcome = TrashRestoreOutcome::default();
            let mut first_err: Option<AppError> = None;
            for (i, item) in items.iter().enumerate() {
                if cancellation_token.is_some_and(|t| t.load(Ordering::Relaxed)) {
                    first_err.get_or_insert(AppError::OperationCancelled);
                    break;
                }
                match self.untrash_item(&item.src, &item.trash).await {
                    Ok(()) => outcome.restored.push(item.trash.clone()),
                    Err(e @ AppError::PathNotFound(_)) => {
                        outcome.gone.push(item.trash.clone());
                        first_err.get_or_insert(e);
                    }
                    // Refused again after a refresh: every other item would refresh the token and be
                    // refused as well (#3488).
                    Err(e @ AppError::Unauthorized) => {
                        first_err.get_or_insert(e);
                        break;
                    }
                    Err(e) => {
                        first_err.get_or_insert(e);
                    }
                }
                notify_progress(
                    progress_callback,
                    total,
                    i + 1,
                    0,
                    0,
                    item.src
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    ByteProgressScope::Ratio,
                );
            }
            Ok::<_, AppError>((outcome, first_err))
        };
        match block_on_async(run) {
            Err(e) | Ok(Err(e)) => (TrashRestoreOutcome::default(), Err(e)),
            Ok(Ok((outcome, first_err))) => (outcome, first_err.map_or(Ok(()), Err)),
        }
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
        // The same construction as the default implementation, with the note of the items
        // actually sent added (#1387).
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
        use crate::domain::job_ui::ConflictResolution;

        let total = srcs.len();

        // The cloud cannot capture the actual destination, so an empty Vec is returned (outside
        // Undo).
        block_on_async(async {
            for (i, src) in srcs.iter().enumerate() {
                check_cancellation(cancellation_token)?;

                let src_name = src
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                // The name it takes at the destination (#1479). The reason is the same as in
                // `copy_items`.
                let item_name = crate::domain::file_system::dest_name_at(dest_names, i, &src_name);

                let target_path = join_child(dest, &item_name);

                // As with copy_items, `get_item_async` is used rather than `exists_async`. The same
                // single round trip yields both "whether the destination exists" and "whether it
                // is a folder" (#1102).
                let existing = self.get_item_async(&target_path).await.ok();

                let mut overwrite = false;
                // The alias given for "Keep both" (#801). A move is a PATCH of the item, so if
                // `name` is put in the same body, the move and the rename finish in one round
                // trip.
                let mut new_name: Option<String> = None;
                if let Some(existing) = &existing {
                    let info = self
                        .conflict_info_for(conflict, src, &item_name, existing)
                        .await;
                    match conflict.resolve(&info) {
                        ConflictResolution::Overwrite => overwrite = true,
                        ConflictResolution::KeepBoth => {
                            new_name = Some(self.keep_both_name_async(dest, &item_name).await?);
                        }
                        ConflictResolution::Skip => continue,
                        ConflictResolution::Cancel => return Err(AppError::OperationCancelled),
                    }
                    // Combinations in which Graph always fails even when asked to overwrite are
                    // dropped before being sent (the same determination as copy_items, #1102).
                    //
                    // That this determination is needed for move as well has been confirmed
                    // in-app (#1124). If the guard is removed and a PATCH is made with `replace`
                    // on a folder conflict, `nameAlreadyExists` is returned, unlike the
                    // `invalidRequest: overwrite is not supported for folders.` of copy — i.e.
                    // `replace` is only silently ignored, and it still does not succeed.
                    if overwrite
                        && (existing.is_dir() || !self.provider.supports_conflict_behavior())
                    {
                        return Err(AppError::OverwriteUnsupported(item_name));
                    }
                }

                // Even without an alias for "Keep both", if the destination name differs from the
                // source it is renamed (#1479). A move is a PATCH of the item, so as with copy, if
                // it is put into this `name`, it finishes in one round trip.
                let new_name = new_name.or_else(|| {
                    crate::domain::file_system::dest_rename_at(dest_names, i, &src_name)
                });

                // Notify 0% before moving each file so that the dialog is created early.
                // 0/1 is not actual bytes but a substitute scale for "whether that file is done"
                // (#904).
                notify_progress(
                    progress_callback,
                    total,
                    i,
                    1,
                    0,
                    item_name.clone(),
                    ByteProgressScope::Ratio,
                );

                self.move_item_async(src, dest, new_name.as_deref(), overwrite)
                    .await?;

                notify_progress(
                    progress_callback,
                    total,
                    i + 1,
                    1,
                    1,
                    item_name,
                    ByteProgressScope::Ratio,
                );
            }
            Ok(())
        })?
        .map(|()| Vec::new())
    }

    fn duplicate_item(
        &self,
        src: &Path,
        // The paths are hierarchical, so the duplicate's destination is derived from
        // `src.parent()` (`dest_dir` is not needed).
        _dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
        // **The flag is not passed** (#2066 PR review). A Graph copy is carried out on the server
        // side by a single POST for the whole folder, and all that can be watched from here after
        // the 202 is the monitoring of the monitor URL. If the monitoring were cut off by the
        // flag, the copy would keep progressing on the server even after `OperationCancelled` is
        // returned, and the destination would show up late without being listed in the results
        // of `DuplicateJob` (so it could not be undone). Do not say "canceled" about something
        // that cannot be stopped — cancellation takes effect only between items (the loop of
        // `DuplicateJob`).
        _cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        let dest_parent = src.parent().unwrap_or_else(|| Path::new(""));
        // The duplicate's name has its unique name already resolved, so it does not conflict,
        // i.e. no overwrite is needed (#1102). It finishes in one round trip, so there is no
        // partial product. On success there is the destination; on failure nothing was created.
        let res = block_on_async(self.copy_item_async(
            src,
            dest_parent,
            Some(new_name),
            None,
            None,
            1,
            0,
            false,
        ))
        .and_then(|r| r);
        let made = res
            .is_ok()
            .then(|| crate::domain::fs_boundary_path::join_child(dest_parent, new_name));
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
        Err(AppError::Unsupported)
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }
}

/// Spawns the background task for uploading onto the existing Tokio runtime.
/// If there is no runtime (a synchronous unit test, etc.), a dedicated runtime is created and
/// returned, and the writer keeps it.
fn spawn_upload_task<F>(task_future: F) -> Result<Option<tokio::runtime::Runtime>, AppError>
where
    F: Future<Output = ()> + Send + 'static,
{
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn(task_future);
            Ok(None)
        }
        Err(_) => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|e| AppError::Io(std::io::Error::other(e.to_string())))?;
            rt.spawn(task_future);
            Ok(Some(rt))
        }
    }
}
