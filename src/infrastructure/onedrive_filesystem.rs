//! The [`GraphProvider`] implementation for OneDrive (Personal / Business).
//!
//! The generic body of the Graph twins is gathered in [`crate::infrastructure::graph_filesystem`],
//! and this file takes on only the OneDrive-specific differences (the `/me/drive` root, the path
//! decomposition for three kinds of paths, 1drv.ms sharing links, and `items/{id}`
//! normalization). `OneDriveFileSystem` is a type alias of `GraphFileSystem<OneDriveProvider>`,
//! so the existing callers are unchanged.

use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::graph_api_utils;
use crate::infrastructure::graph_api_utils::{GraphItem, GraphResponse};
use crate::infrastructure::graph_filesystem::{
    GraphFileSystem, GraphProvider, item_path_as_url, item_url,
};
use crate::infrastructure::http_client::error_text;
use crate::infrastructure::transfer_utils::check_cancellation;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};

#[cfg(test)]
#[path = "onedrive_filesystem/tests.rs"]
mod tests;

/// The kind of OneDrive (Personal / Business)
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OneDriveType {
    /// Personal OneDrive (onedrive.live.com)
    Personal,
    /// OneDrive for Business (-my.sharepoint.com/personal/...)
    Business,
}

/// The [`GraphProvider`] of OneDrive. It holds the kind.
pub struct OneDriveProvider {
    pub drive_type: OneDriveType,
    /// The CID of a Personal OneDrive (needed for the direct link of `d.docs.live.net`, #858).
    /// It does not change while signed in, so it is cached when first resolved. Not used for
    /// Business.
    cid: RwLock<Option<String>>,
}

impl OneDriveProvider {
    pub fn new(drive_type: OneDriveType) -> Self {
        Self {
            drive_type,
            cid: RwLock::new(None),
        }
    }
}

/// The path resolution context of OneDrive. It corresponds to the result of
/// `parse_onedrive_path`, and the `items/{id}` form has already been normalized to a canonical
/// path.
pub struct OneDriveCtx {
    url_prefix: String,
    item_path: String,
}

/// `OneDriveFileSystem` is the generic body of the Graph twins specialized for OneDrive.
pub type OneDriveFileSystem = GraphFileSystem<OneDriveProvider>;

#[derive(Deserialize, Debug)]
struct GraphDriveItem {
    id: String,
    #[serde(rename = "webUrl")]
    web_url: Option<String>,
}

/// Decomposes a OneDrive URL into `(url_prefix, item_path)`.
fn parse_onedrive_path_impl(path: &Path) -> (String, String) {
    let url_str = path.to_string_lossy();
    if let Ok(parsed) = url::Url::parse(url_str.as_ref()) {
        let host = parsed.host_str().unwrap_or("").to_string();
        let segments: Vec<String> = parsed
            .path_segments()
            .map(|segs| {
                segs.map(|s| {
                    urlencoding::decode(s)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| s.to_string())
                })
                .filter(|s| !s.is_empty())
                .collect()
            })
            .unwrap_or_default();

        if host.contains("-my.sharepoint.com")
            && segments.first().map(|s| s.as_str()) == Some("personal")
        {
            // Business OneDrive: /personal/{username}/{library}/{item...}
            // segments[2] is the document library name ("Documents") and corresponds to the drive
            // root. In the Graph API /me/drive/root corresponds to this library root, so
            // url_prefix includes up to the library name, and item_path is only the path after
            // the library.
            let url_prefix = if segments.len() >= 3 {
                format!("https://{}/personal/{}/{}", host, segments[1], segments[2])
            } else if segments.len() >= 2 {
                format!("https://{}/personal/{}", host, segments[1])
            } else {
                format!("https://{}", host)
            };
            let item_path = if segments.len() > 3 {
                segments[3..].join("/")
            } else {
                String::new()
            };
            (url_prefix, item_path)
        } else if host.contains("-my.sharepoint.com") {
            // For a portal URL (e.g. https://tenant-my.sharepoint.com/my), /my is the portal path
            // of the browser and not an actual folder, so it is treated as the root.
            let portal_segments = ["my", "_layouts", "_api"];
            let item_path = if segments
                .first()
                .map(|s| portal_segments.contains(&s.as_str()))
                .unwrap_or(false)
            {
                segments[1..].join("/")
            } else {
                segments.join("/")
            };
            (format!("https://{}", host), item_path)
        } else {
            // Consumer OneDrive (onedrive.live.com)
            // A path expanded from the browser's ?id= has the form /personal/{user_id}/{items...}.
            // personal/{user_id} represents the drive container, so it is excluded from
            // item_path.
            let item_path = if segments.first().map(|s| s.as_str()) == Some("personal")
                && segments.len() >= 2
            {
                segments[2..].join("/")
            } else {
                segments.join("/")
            };
            (format!("https://{}", host), item_path)
        }
    } else {
        (String::new(), String::new())
    }
}

/// Determines whether it is a sharing link.
///
/// This determination decides the dispatch of `list_directory` (the `/shares/{id}` route),
/// `resolve_canonical_path` and `supports_search`, so **it must call the same spellings sharing
/// links as the domain's [`VirtualPath::is_sharepoint_sharing_url`]**. If the determination of
/// short links were kept separately, there would be a mismatch in which the FS throws a URL that
/// the domain reads as an "ordinary item" at `/shares/` (PR #1814 review P2).
fn is_sharing_url_impl(url_str: &str) -> bool {
    // A Personal OneDrive short sharing link (e.g. https://1drv.ms/f/c/...). **It is determined
    // by the host** — `1drv.ms` is a spelling that can actually exist as an item name, so a
    // substring test cannot tell them apart.
    if VirtualPath::is_onedrive_short_link(url_str) {
        return true;
    }
    // OneDrive for Business sharing link: contains a /:X:/g/ segment (e.g. /:f:/g/, /:fl:/g/)
    url_str.contains("/:") && url_str.contains(":/g/")
}

/// Encodes a sharing link in base64url for the shares endpoint of the Graph API.
fn encode_sharing_url(url: &str) -> String {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(url.as_bytes());
    let encoded = encoded
        .replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_string();
    format!("u!{}", encoded)
}

// ─── OneDrive-specific concrete methods ──────────────────────────────────

impl GraphFileSystem<OneDriveProvider> {
    /// Builds a OneDrive FS from the authentication service and the kind.
    pub fn new(
        auth_service: Arc<crate::application::auth_service::AuthService>,
        drive_type: OneDriveType,
    ) -> Self {
        GraphFileSystem::with_provider(auth_service, OneDriveProvider::new(drive_type))
    }

    /// Decomposes a OneDrive URL into `(url_prefix, item_path)`.
    pub fn parse_onedrive_path(path: &Path) -> (String, String) {
        parse_onedrive_path_impl(path)
    }

    /// Fetches the webUrl of the drive root (for resolving the tree node URL of a Business
    /// OneDrive). `GET /me/drive/root` → returns the `webUrl` field.
    pub async fn get_drive_root_url(&self) -> Result<String, AppError> {
        #[derive(Deserialize)]
        struct DriveRoot {
            #[serde(rename = "webUrl")]
            web_url: String,
        }

        let token = self.get_token()?;
        let url = format!("{}/me/drive/root", self.base_url);
        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::OneDriveError(error_text(&e).into()))?;
        let response = graph_api_utils::check_graph_response(
            response,
            "get drive root",
            AppError::OneDriveError,
        )
        .await?;
        let root: DriveRoot = response
            .json()
            .await
            .map_err(|e| AppError::OneDriveError(error_text(&e).into()))?;
        Ok(root.web_url)
    }

    /// Resolves the canonical item_path (decoded) of OneDrive from a Graph API item ID.
    ///
    /// The form of `parentReference.path`: "/drive/root:/Documents/Temp" or "/drive/root:"
    /// (directly under the root) → returns "Documents/Temp" or "FolderName".
    async fn resolve_item_id_to_canonical_path(&self, item_id: &str) -> Result<String, AppError> {
        #[derive(serde::Deserialize)]
        struct ItemMeta {
            name: String,
            #[serde(rename = "parentReference")]
            parent_reference: Option<ParentRef>,
        }
        #[derive(serde::Deserialize)]
        struct ParentRef {
            path: Option<String>,
        }

        let token = self.get_token()?;
        let url = format!("{}/me/drive/items/{}", self.base_url, item_id);
        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::OneDriveError(error_text(&e).into()))?;
        let response = graph_api_utils::check_graph_response(
            response,
            "resolve item id",
            AppError::OneDriveError,
        )
        .await?;

        let meta: ItemMeta = response
            .json()
            .await
            .map_err(|e| AppError::OneDriveError(error_text(&e).into()))?;

        // "/drive/root:/Documents/Temp" → "Documents/Temp"
        // "/drive/root:" → "" (directly under the root)
        let parent_path = meta
            .parent_reference
            .and_then(|r| r.path)
            .unwrap_or_default();
        let relative_parent = parent_path
            .strip_prefix("/drive/root:")
            .unwrap_or("")
            .trim_start_matches('/')
            .to_string();

        // Percent-decode and return the decoded item_path
        let decoded_parent = urlencoding::decode(&relative_parent)
            .map(|s| s.into_owned())
            .unwrap_or(relative_parent);
        let decoded_name = urlencoding::decode(&meta.name)
            .map(|s| s.into_owned())
            .unwrap_or(meta.name);

        if decoded_parent.is_empty() {
            Ok(decoded_name)
        } else {
            Ok(format!("{}/{}", decoded_parent, decoded_name))
        }
    }

    /// Resolves a sharing link and lists the contents of the folder.
    ///
    /// `cancel` is looked at before the children are resolved and before every page of them
    /// (#3474). The caller has looked at it just before this.
    async fn list_sharing_url_async(
        &self,
        sharing_url: &str,
        token: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FileItem>, AppError> {
        let share_id = encode_sharing_url(sharing_url);

        // Fetch the metadata (webUrl, etc.) of the shared item
        let item_url = format!("{}/shares/{}/driveItem", self.base_url, share_id);
        let response = self
            .client
            .get(&item_url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::OneDriveError(error_text(&e).into()))?;
        let response = graph_api_utils::check_graph_response(
            response,
            "get shared item",
            AppError::OneDriveError,
        )
        .await?;

        let shared_item: GraphDriveItem = response
            .json()
            .await
            .map_err(|e| AppError::OneDriveError(error_text(&e).into()))?;

        check_cancellation(cancel)?;
        let item_id = shared_item.id;

        // Derive url_prefix and item_path from the webUrl and build the path for navigation
        let folder_web_url = shared_item.web_url.ok_or_else(|| {
            AppError::OneDriveError(ErrorDetail::key("error-detail-cloud-no-web-url"))
        })?;

        // For a Personal OneDrive (1drv.ms):
        // The webUrl can take various forms (?id={resid}, etc.), so the canonical path is
        // resolved from the item ID. /shares/{id}/driveItem/children may return an empty list on
        // consumer OneDrive, so /me/drive/items/{id}/children is used.
        let (canonical_url, children_url) = if sharing_url.contains("1drv.ms") {
            let canonical = match self.resolve_item_id_to_canonical_path(&item_id).await {
                Ok(path) => {
                    // path = "Documents/SomeFolder" (relative to the drive root)
                    graph_api_utils::build_graph_url("https://onedrive.live.com", &path)
                }
                Err(_) => {
                    // Fallback: the items/{id} form (BackSpace does not work, but the listing is
                    // shown)
                    format!("https://onedrive.live.com/items/{}", item_id)
                }
            };
            let children = format!("{}/me/drive/items/{}/children", self.base_url, item_id);
            (canonical, children)
        } else {
            let children = format!("{}/shares/{}/driveItem/children", self.base_url, share_id);
            (folder_web_url, children)
        };

        // Cache the mapping sharing link → canonical URL (for BackSpace navigation)
        if let Ok(mut cache) = self.sharing_url_cache.write() {
            cache.insert(sharing_url.to_string(), canonical_url.clone());
        }

        let (url_prefix, item_path) = {
            let p = PathBuf::from(&canonical_url);
            parse_onedrive_path_impl(&p)
        };

        let mut items = Vec::new();

        // Add the parent directory (..) entry
        let parent_item_path = match item_path.rfind('/') {
            Some(pos) => item_path[..pos].to_string(),
            None => String::new(),
        };
        let parent_url = graph_api_utils::build_graph_url(&url_prefix, &parent_item_path);
        items.push(FileItem::new(
            "..".to_string(),
            PathBuf::from(parent_url),
            FileType::ParentDir,
            0,
            None,
            0,
        ));

        // Fetch the child items
        let mut next_url: Option<String> = Some(children_url);
        while let Some(url) = next_url.take() {
            check_cancellation(cancel)?;
            let response = self
                .client
                .get(&url)
                .bearer_auth(token)
                .send()
                .await
                .map_err(|e| AppError::OneDriveError(error_text(&e).into()))?;
            let response = graph_api_utils::check_graph_response(
                response,
                "list shared children",
                AppError::OneDriveError,
            )
            .await?;

            let json: GraphResponse<GraphItem> = response
                .json()
                .await
                .map_err(|e| AppError::OneDriveError(error_text(&e).into()))?;

            for gi in json.value {
                let file_type = if gi.folder.is_some() {
                    FileType::Directory
                } else {
                    FileType::File
                };

                let last_modified = gi.last_modified_time();
                let created = gi.created_time();

                // If there is a webUrl, use it as the path; otherwise build it from the parent path
                let child_path = if let Some(web_url) = gi.web_url {
                    PathBuf::from(web_url)
                } else {
                    let new_item_path = format!("{}/{}", item_path, gi.name);
                    PathBuf::from(graph_api_utils::build_graph_url(
                        &url_prefix,
                        &new_item_path,
                    ))
                };

                items.push(
                    FileItem::new(gi.name, child_path, file_type, gi.size, last_modified, 0)
                        .with_created(created),
                );
            }

            next_url = json.next_link;
        }

        Ok(items)
    }
}

// ─── The external-open URL of a Personal OneDrive (#858) ─────────────────

/// The host of the Office direct link of a Personal OneDrive. This followed by
/// `/{CID}/{item_path}` **matches byte for byte** the URL that "File > Info > Copy Path" of Excel
/// returns (because the percent-encoding of the item path follows the same rule as
/// `build_graph_url`).
const PERSONAL_DOCS_HOST: &str = "https://d.docs.live.net";

/// Returns the string in lowercase if it can be interpreted as a CID.
///
/// The Personal drive ID returned by `/me/drive` of Graph is the CID itself. If it comes from an
/// item ID, it can be uppercase with a suffix, like `155619F8C0A76AC3!123`, so everything from
/// `!` onward is dropped and it is aligned to the lowercase form confirmed on a real machine.
///
/// A CID is the hexadecimal notation of a 64-bit value, so it is told apart from the drive ID of
/// Business (`b!Ci8…`) by length. If it were only cut at `!`, the `b!…` of Business would pass as
/// "a 1-digit hexadecimal".
fn normalize_cid(raw: &str) -> Option<String> {
    const CID_HEX_LEN: std::ops::RangeInclusive<usize> = 8..=16;

    let candidate = raw.split('!').next().unwrap_or(raw);
    if CID_HEX_LEN.contains(&candidate.len()) && candidate.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(candidate.to_ascii_lowercase())
    } else {
        None
    }
}

/// Extracts the CID from a URL of the form `https://onedrive.live.com/?cid=155619f8c0a76ac3`.
fn cid_from_web_url(web_url: &str) -> Option<String> {
    let parsed = url::Url::parse(web_url).ok()?;
    let raw = parsed
        .query_pairs()
        .find(|(key, _)| key == "cid")
        .map(|(_, value)| value.into_owned())?;
    normalize_cid(&raw)
}

impl OneDriveProvider {
    /// Resolves the CID of the Personal drive (the API only the first time, the cache after).
    ///
    /// The `id` of `GET /me/drive` is the first candidate, and if it cannot be interpreted as a
    /// CID it falls back to the `cid=` query of the `webUrl` in the same response. Both can be
    /// tried in a single round trip.
    fn resolve_cid(&self, fs: &GraphFileSystem<Self>) -> Result<String, AppError> {
        if let Ok(cached) = self.cid.read()
            && let Some(cid) = cached.as_ref()
        {
            return Ok(cid.clone());
        }

        let cid = block_on_async(fetch_personal_cid(fs))??;
        if let Ok(mut slot) = self.cid.write() {
            *slot = Some(cid.clone());
        }
        Ok(cid)
    }
}

/// Fetches the CID of the Personal drive from `GET /me/drive`.
async fn fetch_personal_cid(fs: &GraphFileSystem<OneDriveProvider>) -> Result<String, AppError> {
    let token = fs.get_token()?;
    let url = format!("{}/me/drive", fs.base_url);
    let response = fs
        .client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| AppError::OneDriveError(error_text(&e).into()))?;
    let response = graph_api_utils::check_graph_response(
        response,
        "get personal drive",
        AppError::OneDriveError,
    )
    .await?;
    let drive: GraphDriveItem = response
        .json()
        .await
        .map_err(|e| AppError::OneDriveError(error_text(&e).into()))?;

    normalize_cid(&drive.id)
        .or_else(|| drive.web_url.as_deref().and_then(cid_from_web_url))
        .ok_or_else(|| {
            AppError::OneDriveError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                format!("personal OneDrive CID, drive id: {}", drive.id),
            ))
        })
}

/// Fetches the Graph `webUrl` of an item (the actual URL for display in a browser).
async fn fetch_item_web_url(
    fs: &GraphFileSystem<OneDriveProvider>,
    item_path: &str,
) -> Result<String, AppError> {
    let token = fs.get_token()?;
    let content_root = format!("{}/me/drive", fs.base_url);
    let url = format!("{}?select=id,webUrl", item_url(&content_root, item_path));
    let response = fs
        .client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| AppError::OneDriveError(error_text(&e).into()))?;
    let response = graph_api_utils::check_graph_response(
        response,
        "get item web url",
        AppError::OneDriveError,
    )
    .await?;
    let item: GraphDriveItem = response
        .json()
        .await
        .map_err(|e| AppError::OneDriveError(error_text(&e).into()))?;

    item.web_url
        .ok_or_else(|| AppError::OneDriveError(ErrorDetail::key("error-detail-cloud-no-web-url")))
}

// ─── GraphProvider implementation ──────────────────────────────────────────────────

impl GraphProvider for OneDriveProvider {
    type Ctx = OneDriveCtx;

    const SERVICE_NAME: &'static str = "OneDrive";

    fn make_error(msg: ErrorDetail) -> AppError {
        AppError::OneDriveError(msg)
    }

    fn should_refresh_on_unauthorized() -> bool {
        false
    }

    /// A Personal OneDrive (Consumer) does not support `@microsoft.graph.conflictBehavior`
    /// (#1102). Business accepts it because it behaves the same as SharePoint in Graph.
    ///
    /// This is about the `conflictBehavior` (`replace`) of copy / move. The
    /// `conflictBehavior=fail` of the content PUT (`create_file`) gives 409
    /// `nameAlreadyExists` even for Personal (measured in #2627, 2026-10-13), so `create_file`
    /// always attaches it without looking at this declaration.
    fn supports_conflict_behavior(&self) -> bool {
        self.drive_type == OneDriveType::Business
    }

    fn is_sharing_url(url: &str) -> bool {
        is_sharing_url_impl(url)
    }

    /// For Business the item path is an actual URL of the form
    /// `https://{tenant}-my.sharepoint.com/personal/{user}/Documents/{path}`, so it can be used
    /// as a direct link as it is (the default).
    ///
    /// For Personal, `https://onedrive.live.com/{path}` is only an internal locator (the actual
    /// URL is `?cid=…&id=…`), so the CID is resolved and
    /// `https://d.docs.live.net/{CID}/{item_path}` is built. The path part is built with the same
    /// `build_graph_url` as the item path (#858).
    fn document_url(&self, fs: &GraphFileSystem<Self>, path: &Path) -> Result<String, AppError> {
        if self.drive_type == OneDriveType::Business {
            return item_path_as_url::<Self>(path);
        }

        let ctx = block_on_async(self.resolve_context(fs, path))??;
        if ctx.item_path.is_empty() {
            return Err(AppError::OneDriveError(ErrorDetail::key(
                "error-detail-cloud-no-web-url",
            )));
        }
        let cid = self.resolve_cid(fs)?;
        Ok(graph_api_utils::build_graph_url(
            &format!("{PERSONAL_DOCS_HOST}/{cid}"),
            &ctx.item_path,
        ))
    }

    /// For Business / SharePoint the item path can be opened in a browser as it is (the default).
    ///
    /// The item path of Personal is an internal locator, so the `webUrl` of Graph is fetched
    /// (#858). The direct link of `d.docs.live.net` asks for authentication when opened in a
    /// browser, so it cannot be reused.
    fn browser_url(&self, fs: &GraphFileSystem<Self>, path: &Path) -> Result<String, AppError> {
        if self.drive_type == OneDriveType::Business {
            return item_path_as_url::<Self>(path);
        }

        let ctx = block_on_async(self.resolve_context(fs, path))??;
        block_on_async(fetch_item_web_url(fs, &ctx.item_path))?
    }

    // The trait declares it as `-> impl Future + Send` because of the Send constraint of
    // `block_on_async`. If the impl side is written as an `async fn`, Send is verified
    // automatically and the description is also more concise.
    async fn resolve_context_impl(
        &self,
        fs: &GraphFileSystem<Self>,
        path: &Path,
        _token: Option<&str>,
    ) -> Result<Self::Ctx, AppError> {
        let (url_prefix, item_path) = parse_onedrive_path_impl(path);

        // The items/{id} form: viewid-based access.
        // The canonical path is resolved from the item ID, and processing moves on to the
        // ordinary path-based handling.
        if let Some(item_id) = item_path.strip_prefix("items/") {
            let canonical = fs.resolve_item_id_to_canonical_path(item_id).await?;
            return Ok(OneDriveCtx {
                url_prefix: "https://onedrive.live.com".to_string(),
                item_path: canonical,
            });
        }

        Ok(OneDriveCtx {
            url_prefix,
            item_path,
        })
    }

    fn item_path(ctx: &Self::Ctx) -> &str {
        &ctx.item_path
    }

    /// Both Personal and Business can be restored. Personal uses `POST items/{id}/restore` (the id
    /// is unchanged, and it goes back to the path at the time of deletion. 404 after the
    /// original parent has been moved. Measured 2026-10-21 / 2026-10-24, #2775).
    fn trashes_restorably(&self) -> bool {
        true
    }

    /// For Business, `items/{id}/restore` gives 400 `notSupported` (#2713), so it is restored
    /// through the recycleBin (beta) of one's own OneDrive site (#2750).
    fn restores_via_site_recycle_bin(&self) -> bool {
        self.drive_type == OneDriveType::Business
    }

    /// The `content_root` of OneDrive does not use ctx.
    fn key_content_root(fs: &GraphFileSystem<Self>) -> Option<String> {
        Some(format!("{}/me/drive", fs.base_url))
    }

    fn content_root(fs: &GraphFileSystem<Self>, _ctx: &Self::Ctx) -> String {
        format!("{}/me/drive", fs.base_url)
    }

    fn build_result_path(ctx: &Self::Ctx, item_path: &str) -> PathBuf {
        PathBuf::from(graph_api_utils::build_graph_url(&ctx.url_prefix, item_path))
    }

    async fn dest_parent_reference(
        fs: &GraphFileSystem<Self>,
        _src_ctx: &Self::Ctx,
        dest_ctx: &Self::Ctx,
    ) -> Result<serde_json::Value, AppError> {
        let content_root = Self::content_root(fs, dest_ctx);
        let dest_id = fs
            .resolve_item_id(&content_root, &dest_ctx.item_path)
            .await?;
        Ok(serde_json::json!({ "parentReference": { "id": dest_id } }))
    }

    async fn list_sharing_url(
        fs: &GraphFileSystem<Self>,
        url: &str,
        token: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FileItem>, AppError> {
        fs.list_sharing_url_async(url, token, cancel).await
    }
}
