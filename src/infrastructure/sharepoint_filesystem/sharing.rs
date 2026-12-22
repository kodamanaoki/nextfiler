//! The SharePoint-specific site/drive resolution and sharing link listing.
//!
//! Called from the provider hooks of `GraphFileSystem<SharePointProvider>` (`resolve_context` /
//! `list_sharing_url` / `is_sharing_url`). The resolution cache of drive_id is kept in the
//! provider (`fs.provider.drive_id_cache`).

use super::SharePointFileSystem;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::graph_api_utils;
use crate::infrastructure::graph_api_utils::{GraphItem, GraphResponse};
use crate::infrastructure::http_client::error_text;
use crate::infrastructure::transfer_utils::check_cancellation;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Determines whether it is a SharePoint sharing link (/:f:/s/ etc.).
pub(crate) fn is_sharing_url(url_str: &str) -> bool {
    // A sharing link contains a /:X:/s/ or /:X:/g/ segment in its path
    url_str.contains("/:") && (url_str.contains(":/s/") || url_str.contains(":/g/"))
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

/// Sends one GET of the sharing link listing. A 401 becomes [`AppError::Unauthorized`], on which the
/// caller refreshes the access token and lists again, as for an ordinary folder (#3482).
async fn get_shared(
    fs: &SharePointFileSystem,
    url: &str,
    token: &str,
    context: &str,
) -> Result<reqwest::Response, AppError> {
    let response = fs
        .client
        .get(url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| AppError::SharePointError(error_text(&e).into()))?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Err(AppError::Unauthorized);
    }
    graph_api_utils::check_graph_response(response, context, AppError::SharePointError).await
}

/// Resolves a SharePoint sharing link and lists the contents of the folder.
///
/// `cancel` is looked at before every page of the children (#3474). The caller has looked at it just
/// before this.
pub(crate) async fn list_sharing_url_async(
    fs: &SharePointFileSystem,
    sharing_url: &str,
    token: &str,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<FileItem>, AppError> {
    log::debug!(
        "[SharePoint::list_sharing_url_async] sharing_url: {:?}",
        sharing_url
    );
    let share_id = encode_sharing_url(sharing_url);

    // Fetch the metadata (webUrl) of the shared item
    #[derive(serde::Deserialize)]
    struct SharedItem {
        #[serde(rename = "webUrl")]
        web_url: Option<String>,
    }

    let item_url = format!("{}/shares/{}/driveItem", fs.base_url, share_id);
    let shared_item: SharedItem = get_shared(fs, &item_url, token, "driveItem")
        .await?
        .json()
        .await
        .map_err(|e| AppError::SharePointError(error_text(&e).into()))?;

    let folder_web_url = shared_item.web_url.ok_or_else(|| {
        AppError::SharePointError(ErrorDetail::key("error-detail-cloud-no-web-url"))
    })?;
    log::debug!(
        "[SharePoint::list_sharing_url_async] folder_web_url: {:?}",
        folder_web_url
    );

    // Save sharing link → resolved URL in the cache (used by go_up through BackSpace)
    if let Ok(mut cache) = fs.sharing_url_cache.write() {
        cache.insert(sharing_url.to_string(), folder_web_url.clone());
    }

    // Parent directory URL: remove the last segment of the path of the SharePoint URL
    let parent_url = {
        let vp = VirtualPath::from_string(&folder_web_url);
        vp.parent()
            .map(|p| p.to_canonical_url())
            .unwrap_or_else(|| folder_web_url.clone())
    };

    let mut items = Vec::new();
    items.push(FileItem::new(
        "..".to_string(),
        PathBuf::from(parent_url),
        FileType::ParentDir,
        0,
        None,
        0,
    ));

    // Fetch the child items
    let mut next_url = Some(format!(
        "{}/shares/{}/driveItem/children",
        fs.base_url, share_id
    ));
    while let Some(url) = next_url.take() {
        check_cancellation(cancel)?;
        let json: GraphResponse<GraphItem> = get_shared(fs, &url, token, "children")
            .await?
            .json()
            .await
            .map_err(|e| AppError::SharePointError(error_text(&e).into()))?;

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
                PathBuf::from(format!("{}/{}", folder_web_url, gi.name))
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

/// Splits a path string into (site_url, library_name_or_drive_id, item_path)
///
/// New form: https:// URL → split by VirtualPath::parse_sharepoint_url_parts()
/// Old form (backward compatible): site_url|drive_id|item_path separated by pipes
pub(crate) fn parse_drive_path(path: &Path) -> (String, String, String) {
    let path_str = path.to_string_lossy();
    log::debug!("[SharePoint::parse_drive_path] input path: {:?}", path_str);

    // A SharePoint URL in the https:// form
    if path_str.starts_with("https://")
        && let Some((site_url, library, item_segments)) =
            VirtualPath::parse_sharepoint_url_parts(&path_str)
    {
        // The FS boundary uses the `/`-joined notation that matches the API paths of Graph
        // (#1794). This pair (`join_sharepoint_item_path` / `split_sharepoint_item_path`) is the
        // only conversion point between the domain's list of segments and the joined notation of
        // the boundary.
        //
        // No information is lost by joining because `reject_name_containing_a_separator` rejects
        // a name containing `/` at the entry point of `resolve_context`. By the time we get here,
        // no segment contains `/`, i.e. the joining is injective.
        let item_path = VirtualPath::join_sharepoint_item_path(&item_segments);
        log::debug!(
            "[SharePoint::parse_drive_path] parsed → site_url={:?}, library={:?}, item_path={:?}",
            site_url,
            library,
            item_path
        );
        return (site_url, library, item_path);
    }

    // Backward compatibility: the pipe-separated form (site_url|drive_id|item_path)
    let mut parts = path_str.splitn(3, '|');
    let site_url = parts.next().unwrap_or("").to_string();

    if let Some(drive_id) = parts.next() {
        let item_path = parts.next().unwrap_or("").to_string();
        (site_url, drive_id.to_string(), item_path.replace('\\', "/"))
    } else {
        let mut parts = path_str.splitn(2, '/');
        let drive_id = parts.next().unwrap_or("").to_string();
        let item_path = parts.next().unwrap_or("").to_string();
        (String::new(), drive_id, item_path.replace('\\', "/"))
    }
}

/// Resolves the drive_id from site_url + library_name/drive_id (with the cache inside the
/// provider).
pub(crate) async fn resolve_drive_id_cached(
    fs: &SharePointFileSystem,
    site_url: &str,
    drive_id_or_name: &str,
) -> Result<String, AppError> {
    // If it looks like an ID (a form like b!xxx, or a UUID form), return it as is
    if drive_id_or_name.contains('!')
        || drive_id_or_name.len() == 36 && drive_id_or_name.contains('-')
    {
        return Ok(drive_id_or_name.to_string());
    }

    if site_url.is_empty() {
        return Ok(drive_id_or_name.to_string());
    }

    // Cache lookup (the cache is kept inside the provider)
    {
        let cache = fs
            .provider
            .drive_id_cache
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let key = (site_url.to_string(), drive_id_or_name.to_string());
        if let Some(id) = cache.get(&key) {
            return Ok(id.clone());
        }
    }

    let site_id = resolve_site_id(fs, site_url).await?;
    let drive_id = resolve_drive_id(fs, &site_id, drive_id_or_name).await?;

    // Cache store
    {
        let mut cache = fs
            .provider
            .drive_id_cache
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let key = (site_url.to_string(), drive_id_or_name.to_string());
        cache.insert(key, drive_id.clone());
    }

    Ok(drive_id)
}

/// Resolves the site_id from site_url (host/sites/name)
async fn resolve_site_id(fs: &SharePointFileSystem, site_url: &str) -> Result<String, AppError> {
    let token = fs.get_token()?;
    let url = format!("{}/sites/{}", fs.base_url, site_url.replacen('/', ":/", 1));

    let response = fs
        .client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| AppError::SharePointError(error_text(&e).into()))?;
    let response =
        graph_api_utils::check_graph_response(response, "resolve site", AppError::SharePointError)
            .await?;

    let json: serde_json::Value = response
        .json()
        .await
        .map_err(|e| AppError::SharePointError(error_text(&e).into()))?;

    json["id"].as_str().map(|s| s.to_string()).ok_or_else(|| {
        AppError::SharePointError(ErrorDetail::with_diagnostic(
            "error-detail-server-response-invalid",
            "site id not found",
        ))
    })
}

/// Resolves the drive_id from site_id and library_name
async fn resolve_drive_id(
    fs: &SharePointFileSystem,
    site_id: &str,
    library_name: &str,
) -> Result<String, AppError> {
    use super::models::GraphDrive;

    let token = fs.get_token()?;
    let url = format!("{}/sites/{}/drives", fs.base_url, site_id);

    let response = fs
        .client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| AppError::SharePointError(error_text(&e).into()))?;

    let json: GraphResponse<GraphDrive> = response
        .json()
        .await
        .map_err(|e| AppError::SharePointError(error_text(&e).into()))?;

    let decoded_library_name = urlencoding::decode(library_name)
        .unwrap_or(std::borrow::Cow::Borrowed(library_name))
        .into_owned();

    let target_suffix = format!("/{}", decoded_library_name);

    json.value
        .iter()
        .find(|d| {
            let decoded_name = urlencoding::decode(&d.name)
                .unwrap_or(std::borrow::Cow::Borrowed(&d.name))
                .into_owned();

            if decoded_name == decoded_library_name {
                return true;
            }

            if let Some(web_url) = &d.web_url {
                let decoded_web_url = urlencoding::decode(web_url)
                    .unwrap_or(std::borrow::Cow::Borrowed(web_url))
                    .into_owned();
                if decoded_web_url.ends_with(&target_suffix) {
                    return true;
                }
            }
            false
        })
        .map(|d| d.id.clone())
        .ok_or_else(|| {
            AppError::SharePointError(ErrorDetail::key_with(
                "error-detail-graph-drive-not-found",
                vec![("name", library_name.to_string())],
            ))
        })
}
