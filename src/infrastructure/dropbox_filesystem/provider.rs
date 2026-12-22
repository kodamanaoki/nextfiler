use super::models::{
    DropboxEntry, ListFolderContinueResponse, ListFolderResponse, SearchV2Response,
    SharedLinkMetadata, file_preview_url, parent_display_path, path_display_to_url,
    url_to_api_path,
};
use super::{API_BASE_URL, CONTENT_BASE_URL, DropboxProvider, header_safe_json};
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::FileItem;
use crate::domain::file_system::RelativeLocation;
use crate::domain::fs_boundary_path::join_child;
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use crate::infrastructure::cloud_primitives::{
    check_rest_response, display_name_at, relative_location,
};
use crate::infrastructure::http_client::error_text;
use crate::infrastructure::rest_cloud_filesystem::{
    CloudHttp, CloudProvider, RestCloudFileSystem, sort_folders_first,
};
use crate::infrastructure::search_filesystem::CLOUD_LOCATION_SEPARATOR;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

/// The number of items fetched per page of a search (#1301) (`options.max_results`).
const SEARCH_PAGE_SIZE: u32 = 200;

/// Checks the status of a Dropbox API response and returns an error if it is one.
pub(crate) async fn check_dropbox_response(
    response: reqwest::Response,
    context: &str,
) -> Result<reqwest::Response, AppError> {
    check_rest_response(response, |r, status| async move {
        let body = r.text().await.unwrap_or_default();
        AppError::DropboxError(ErrorDetail::with_diagnostic(
            "error-detail-server-operation-failed",
            format!("{}: HTTP {} — {}", context, status, body),
        ))
    })
    .await
}

/// POSTs JSON to `{base}/{endpoint}` (judging the status is up to the caller).
pub(super) async fn post_json(
    http: &CloudHttp<'_>,
    endpoint: &str,
    body: serde_json::Value,
) -> Result<reqwest::Response, AppError> {
    http.client
        .post(format!("{}/{}", http.base_url, endpoint))
        .bearer_auth(http.token)
        .json(&body)
        .send()
        .await
        .map_err(|e| AppError::DropboxError(error_text(&e).into()))
}

/// [`post_json`] for an operation the server may work on for a long time before answering (a
/// recursive delete): it has no `read_timeout` and waits up to `HEAVY_OPERATION_TIMEOUT` (#3184).
async fn post_json_heavy(
    http: &CloudHttp<'_>,
    endpoint: &str,
    body: serde_json::Value,
) -> Result<reqwest::Response, AppError> {
    http.transfer_client
        .post(format!("{}/{}", http.base_url, endpoint))
        .bearer_auth(http.token)
        .timeout(crate::infrastructure::http_client::HEAVY_OPERATION_TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|e| AppError::DropboxError(error_text(&e).into()))
}

/// `files/delete_v2` (sent to the trash). Returns the successful response as is (`trash_one` reads
/// the `metadata`).
async fn delete_v2(http: &CloudHttp<'_>, path: &Path) -> Result<reqwest::Response, AppError> {
    let api_path = url_to_api_path(&path.to_string_lossy())?;
    let resp = post_json_heavy(
        http,
        "files/delete_v2",
        serde_json::json!({ "path": api_path }),
    )
    .await?;
    check_dropbox_response(resp, "delete_v2").await
}

/// Whether the body of a 409 says "the path does not exist" (`error_summary` starts with
/// `path/not_found`) (#2139).
///
/// A Dropbox error body has the form `{"error_summary":"path/not_found/...","error":{...}}`, and
/// `error_summary` is a string made by chaining the `.tag`s with `/`. If the body is not JSON or
/// has no `error_summary`, it cannot be said that "it does not exist", so false.
pub(super) fn is_path_not_found_summary(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error_summary")
                .and_then(|s| s.as_str())
                .map(|s| s.starts_with("path/not_found"))
        })
        .unwrap_or(false)
}

/// Whether the `error_summary` of a 409 is `path/conflict` (a same-named item already exists)
/// (#2627). In the same manner as `is_path_not_found_summary`, it is judged by the beginning of
/// the chained `.tag`s.
pub(super) fn is_path_conflict_summary(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error_summary")
                .and_then(|s| s.as_str())
                .map(|s| s.starts_with("path/conflict"))
        })
        .unwrap_or(false)
}

/// Builds the API path of the creation destination (`/Work/a.txt`) from the boundary URL of the
/// parent and the name of the child (#1855).
///
/// Dropbox is **hierarchical path-based**, so both `create_dir` and `create_file` convert the
/// parent to an API path and then append the name with `/`. Directly under the root the API path
/// of the parent is the empty string, so put just one `/` (with `//name` Dropbox returns a 400).
fn child_api_path(parent_path: &Path, name: &str) -> Result<String, AppError> {
    let parent_api = url_to_api_path(&parent_path.to_string_lossy())?;
    Ok(if parent_api.is_empty() {
        format!("/{}", name)
    } else {
        format!("{}/{}", parent_api, name)
    })
}

/// Decides the name placed at the end of a copy / move destination (#1161).
///
/// If `new_name` (an alternate name) is given, use it as is — the duplicate name, the "keep both"
/// name and the temporary name of an overwrite (#801 / #1153) are all **actual names** built by
/// the caller, so no decoding may be inserted. If not, use the end of `from_api` — the **decoded
/// API path** that went through [`url_to_api_path`].
///
/// Each segment of a Dropbox path at the FS boundary is percent-encoded by
/// [`path_display_to_url`] (`My File.txt` → `My%20File.txt`), whereas the contract of the
/// `from_path` / `to_path` of `copy_v2` / `move_v2` is to send decoded API paths. Joining
/// `src.file_name()` here as is would leave only `to_path` encoded, and **a file named
/// `My%20File.txt` would be created at the destination** (the same type as #765, which fell into
/// the same trap with the progress display name).
///
/// `fallback` is insurance for when a name cannot be extracted (for example when the root itself
/// is passed).
fn dest_file_name<'a>(from_api: &'a str, new_name: Option<&'a str>, fallback: &'a str) -> &'a str {
    new_name.unwrap_or_else(|| {
        from_api
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(fallback)
    })
}

impl CloudProvider for DropboxProvider {
    fn create() -> Self {
        Self {
            content_base_url: CONTENT_BASE_URL.to_string(),
        }
    }

    fn base_url(&self) -> String {
        API_BASE_URL.to_string()
    }

    // ─── Resolving sharing links (#1806) ───────────────────────────────────────

    /// The spelling is determined by drawing on **the same single function as the domain**
    /// ([`VirtualPath::is_dropbox_sharing_url`]).
    fn is_sharing_url(url: &str) -> bool {
        VirtualPath::is_dropbox_sharing_url(url)
    }

    /// Resolves a sharing link to a **canonical path** in one's own Dropbox (#1806).
    ///
    /// Once it can be resolved, it goes through exactly the same route as an ordinary item from
    /// then on — the paths of children, `join` / `parent`, download and search all hold without a
    /// second path space dedicated to sharing links.
    ///
    /// # It takes 2 round trips
    ///
    /// 1. `sharing/get_shared_link_metadata` — obtains the only material that decides whether the
    ///    link is **one's own** (whether `path_lower` is present, see [`SharedLinkMetadata`]), and
    ///    the stable ID of the item.
    /// 2. `files/get_metadata` — what 1 returns is a **lowercased** path, so using it as is as the
    ///    item URL would make it differ from the value ordinary navigation produces. Fetch
    ///    `path_display` again from the ID to match the case.
    ///
    /// The cost is paid just **that once** when the sharing link is opened; the result goes into
    /// the cache of [`RestCloudFileSystem`], and later path substitution needs no round trip.
    ///
    /// # A link to a file resolves to the parent folder
    ///
    /// Even if the path of the file itself were returned, `files/list_folder` would just fail with
    /// `not_folder` and the user could see nothing — that is no different from before the fix,
    /// which stopped at "cannot open". If the parent folder is opened, the target file is in its
    /// listing, and the address bar and breadcrumbs also show the resolved destination, so where
    /// it opened is not hidden.
    ///
    /// # Scope
    ///
    /// `sharing/get_shared_link_metadata` requires `sharing.read` (`DROPBOX_SCOPES`). A token
    /// without it gets a 401, and the common layer drops it to [`AppError::Unauthorized`] = "please
    /// sign in again". Signing in again is the actual means of resolution, so the guidance fits.
    async fn resolve_sharing_url<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        url: &'a str,
    ) -> Result<PathBuf, AppError> {
        let resp = http
            .client
            .post(format!(
                "{}/sharing/get_shared_link_metadata",
                http.base_url
            ))
            .bearer_auth(http.token)
            .json(&serde_json::json!({ "url": url }))
            .send()
            .await
            .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;
        let resp = check_dropbox_response(resp, "get_shared_link_metadata").await?;
        let meta: SharedLinkMetadata = resp
            .json()
            .await
            .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;

        // No `path_lower` = a sharing link made by someone else. It has no place in one's own path
        // space, so there is no destination to translate to (even with an `id`,
        // `files/get_metadata` can look up only one's own items).
        if meta.path_lower.is_none() {
            return Err(AppError::SharingLinkNotInAccount(url.to_string()));
        }
        // A missing field from here on is **a different matter** — once `path_lower` is returned
        // the link is one's own, so saying "it is not in your Dropbox" would make the guidance
        // contradict the facts (the user would read it as having tried to open someone else's
        // link). Report as is that the response is unexpected.
        let id = meta.id.ok_or_else(|| {
            AppError::DropboxError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                format!("get_shared_link_metadata returned no id for {url}"),
            ))
        })?;

        let resp = http
            .client
            .post(format!("{}/files/get_metadata", http.base_url))
            .bearer_auth(http.token)
            .json(&serde_json::json!({ "path": id }))
            .send()
            .await
            .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;
        let resp = check_dropbox_response(resp, "get_metadata").await?;
        let entry: DropboxEntry = resp
            .json()
            .await
            .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;

        let path_display = entry.path_display.as_deref().ok_or_else(|| {
            AppError::DropboxError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                format!("get_metadata returned no path_display for {id}"),
            ))
        })?;
        let target = if entry.tag == "folder" {
            path_display
        } else {
            parent_display_path(path_display)
        };
        Ok(PathBuf::from(path_display_to_url(target)))
    }

    // ─── Read operations ─────────────────────────────────────────────────────

    async fn list_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent: &'a Path,
        cursor: Option<String>,
    ) -> Result<(Vec<FileItem>, Option<String>), AppError> {
        let (entries, next_cursor, has_more) = match cursor {
            None => {
                let api_path = url_to_api_path(&parent.to_string_lossy())?;
                let body = serde_json::json!({
                    "path": api_path,
                    "recursive": false,
                    "include_deleted": false,
                    "limit": 2000,
                });
                let resp = http
                    .client
                    .post(format!("{}/files/list_folder", http.base_url))
                    .bearer_auth(http.token)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;
                let resp = check_dropbox_response(resp, "list_folder").await?;
                let r: ListFolderResponse = resp
                    .json()
                    .await
                    .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;
                (r.entries, r.cursor, r.has_more)
            }
            Some(c) => {
                let body = serde_json::json!({ "cursor": c });
                let resp = http
                    .client
                    .post(format!("{}/files/list_folder/continue", http.base_url))
                    .bearer_auth(http.token)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;
                let resp = check_dropbox_response(resp, "list_folder/continue").await?;
                let r: ListFolderContinueResponse = resp
                    .json()
                    .await
                    .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;
                (r.entries, r.cursor, r.has_more)
            }
        };

        let items = entries.iter().map(|e| e.to_file_item()).collect();
        let next = if has_more { Some(next_cursor) } else { None };
        Ok((items, next))
    }

    /// `files/search_v2` can do a search limited to what is under `options.path`, so the origin
    /// does not matter.
    ///
    /// The only free text that can be sent is the single `query`, so the condition is folded into
    /// the one word chosen by [`SearchQuery::server_search_needle`].
    /// **A sharing-link base is not taken on** (#1806). The `options.path` of `search_v2` requires
    /// an API path that went through `url_to_api_path`, but a sharing link cannot be stripped that
    /// way. If it is yielded to the scan, resolution takes effect on the enumeration side the scan
    /// calls, and what is under the canonical path is searched normally (the same arrangement as
    /// the Graph twin's `search_capability_declines_sharing_link_bases`).
    fn supports_search(&self, base: &Path, query: &SearchQuery) -> bool {
        !Self::is_sharing_url(&base.to_string_lossy()) && query.server_search_needle().is_some()
    }

    /// One page of a search. `search_v2` and `search/continue_v2` are used depending on whether
    /// there is a cursor.
    ///
    /// **`filename_only` is switched by whether there is a content condition.** Left at the default
    /// (`false`), even a name-only search would include the body text in its target, and unrelated
    /// documents that happen to contain the search word would line up. The name condition is
    /// matched again by `SearchMatcher`, so the actual harm is only an "extra round trip", but
    /// there is no reason not to be explicit either.
    ///
    /// Note that **Dropbox's full-text search is limited to the Professional / Business or higher
    /// plans**, and on Basic only names are indexed even if `filename_only: false` is sent. The
    /// plan cannot be obtained straightforwardly from the API, and even if it could, declaring
    /// "content search is not available" would drop to a recursive scan and download every file —
    /// which is the very reason it was decided not to decline content search. Here it is taken on,
    /// and the fact that no results appear is noted in `docs` as a constraint of the plan.
    async fn search_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        base: &'a Path,
        query: &'a SearchQuery,
        cursor: Option<String>,
    ) -> Result<(Vec<FileItem>, Option<String>), AppError> {
        // The API path of the search scope. Both the request (`options.path`) and the "Location"
        // column (#1303) look at it.
        let base_api_path = url_to_api_path(&base.to_string_lossy())?;
        let (url, body) = match &cursor {
            Some(c) => (
                format!("{}/files/search/continue_v2", http.base_url),
                serde_json::json!({ "cursor": c }),
            ),
            None => {
                let needle = query.server_search_needle().unwrap_or_default();
                (
                    format!("{}/files/search_v2", http.base_url),
                    serde_json::json!({
                        "query": needle,
                        "options": {
                            "path": base_api_path,
                            "max_results": SEARCH_PAGE_SIZE,
                            "file_status": "active",
                            "filename_only": query.content.is_empty(),
                        },
                    }),
                )
            }
        };

        let resp = http
            .client
            .post(&url)
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;
        let resp = check_dropbox_response(resp, "search_v2").await?;
        let r: SearchV2Response = resp
            .json()
            .await
            .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;

        // The "Location" column (#1303) is built once per folder and reused.
        let mut locations: HashMap<String, Option<RelativeLocation>> = HashMap::new();
        let items: Vec<FileItem> = r
            .matches
            .iter()
            // A match whose `.tag` is anything but `metadata` (deleted and the like) has no actual
            // item.
            .filter_map(|m| m.metadata.metadata.as_ref())
            .map(|e| {
                let item = e.to_file_item();
                // The location is the parent part of `path_display` (`/Work/Sub/report.txt`). Drop
                // the API path of the origin to make it relative. A response without
                // `path_display` yields no location.
                let relative_dir = e
                    .path_display
                    .as_deref()
                    .and_then(|p| p.rsplit_once('/').map(|(parent, _)| parent.to_string()))
                    .and_then(|parent| {
                        locations
                            .entry(parent.clone())
                            .or_insert_with(|| {
                                // Matching the location follows the provider's name rules. The
                                // origin comes from user input and the parent from
                                // `path_display` (the server's display spelling), so even for
                                // the same folder the case differs.
                                let rel = relative_location(
                                    &base_api_path,
                                    &parent,
                                    self.name_equivalence(),
                                );
                                // It comes from `path_display`, so splitting on `/` is reversible
                                // — Dropbox does not allow `/` in a name (see `RelativeLocation`
                                // in #1645).
                                RelativeLocation::from_joined(&rel, CLOUD_LOCATION_SEPARATOR)
                            })
                            .clone()
                    });
                item.with_relative_dir(relative_dir)
            })
            .collect();
        let next = if r.has_more { r.cursor } else { None };
        Ok((items, next))
    }

    async fn get_metadata<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<FileItem, AppError> {
        let api_path = url_to_api_path(&path.to_string_lossy())?;
        let body = serde_json::json!({ "path": api_path });
        let resp = http
            .client
            .post(format!("{}/files/get_metadata", http.base_url))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;

        let status = resp.status();
        if status.as_u16() == 409 {
            // 409 is common to the whole `path/*` family (besides `not_found`, also
            // `restricted_content` / `locked` / `not_file` …), so only "does not exist" is mapped
            // to `PathNotFound` by the `error_summary` of the body (#2139). If it were folded by
            // the status alone, an existing file with a viewing restriction would become the
            // `Ok(false)` of `try_exists` = "definitely does not exist", and be used as the ground
            // for the permanent deletion in tag cleanup.
            let body = resp.text().await.unwrap_or_default();
            return Err(if is_path_not_found_summary(&body) {
                AppError::PathNotFound(path.to_string_lossy().to_string())
            } else {
                AppError::DropboxError(ErrorDetail::with_diagnostic(
                    "error-detail-server-operation-failed",
                    format!("get_metadata: HTTP {} — {}", status, body),
                ))
            });
        }
        let resp = check_dropbox_response(resp, "get_metadata").await?;
        let entry: DropboxEntry = resp
            .json()
            .await
            .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;
        Ok(entry.to_file_item())
    }

    // ─── Write operations ─────────────────────────────────────────────────────

    async fn create_dir<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        name: &'a str,
    ) -> Result<PathBuf, AppError> {
        let api_path = child_api_path(parent_path, name)?;
        let body = serde_json::json!({
            "path": api_path,
            "autorename": false,
        });
        let resp = http
            .client
            .post(format!("{}/files/create_folder_v2", http.base_url))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;
        check_dropbox_response(resp, "create_folder_v2").await?;
        // It is hierarchical path-based, so the path of the created folder is the parent and the
        // name joined.
        Ok(join_child(parent_path, name))
    }

    /// `create_file` carries `strict_conflict: true`, and if a same-named item exists it returns a
    /// 409 `path/conflict` and leaves the existing one unchanged (a raw API probe on a real
    /// account, 2026-10-13). #2627.
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    /// Does not change the existing item, and makes it `AlreadyExists` if a same-named item exists
    /// (#2627).
    ///
    /// `strict_conflict: true` is needed. By measurement (2026-10-13), when the existing item is an
    /// **empty file (identical content)**, `mode: add` / `autorename: false` alone does not give a
    /// 409 but returns a 200 with the **existing metadata (the same id)** = it would return
    /// someone else's empty file as if we had created it. Adding `strict_conflict` gives a 409
    /// `path/conflict/file/`. For an existing item with content, a 409 `path/conflict/file/` comes
    /// regardless of strict.
    async fn create_file<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        base_name: &'a str,
    ) -> Result<PathBuf, AppError> {
        let api_path = child_api_path(parent_path, base_name)?;

        let arg = serde_json::json!({
            "path": api_path,
            "mode": "add",
            "autorename": false,
            "mute": true,
            "strict_conflict": true,
        });
        // State `Content-Length` explicitly for a zero-length body (#1080). reqwest 0.13 /
        // hyper 1.9 attach neither `Content-Length` nor `Transfer-Encoding: chunked` to a
        // zero-length body, and in HTTP/1.1 that means "no body", so a server that requires a
        // length rejects it with 411 Length Required (the IIS in front of Graph actually did so,
        // i.e. #1077). It has been confirmed by measurement that Dropbox's content endpoint accepts
        // it even without a length, but state it explicitly so as not to depend on differences
        // between server implementations.
        let resp = http
            .client
            .post(format!("{}/files/upload", self.content_base_url))
            .bearer_auth(http.token)
            .header("Dropbox-API-Arg", header_safe_json(&arg))
            .header("Content-Type", "application/octet-stream")
            .header(reqwest::header::CONTENT_LENGTH, 0)
            .body(vec![])
            .send()
            .await
            .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;
        if resp.status().as_u16() == 409 {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(if is_path_conflict_summary(&body) {
                AppError::AlreadyExists(api_path)
            } else {
                AppError::DropboxError(ErrorDetail::with_diagnostic(
                    "error-detail-upload-failed",
                    format!("upload (create_file): HTTP {} — {}", status, body),
                ))
            });
        }
        let resp = check_dropbox_response(resp, "upload (create_file)").await?;
        let entry: DropboxEntry = resp
            .json()
            .await
            .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;
        let url = entry
            .path_display
            .as_deref()
            .map(path_display_to_url)
            .unwrap_or_else(|| format!("https://www.dropbox.com/home{}", api_path));
        Ok(PathBuf::from(url))
    }

    async fn rename<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        target: &'a Path,
        new_name: &'a str,
        // As with `copy_one`, the declaration is `None`, so `None` is always passed (#1845).
        // `files/move_v2` has no `client_modified` argument, so even if one were passed there would
        // be no means to apply it.
        _modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let from_api = url_to_api_path(&target.to_string_lossy())?;
        // Take the parent directory path and join the new name
        let to_api = if let Some(pos) = from_api.rfind('/') {
            format!("{}/{}", &from_api[..pos], new_name)
        } else {
            format!("/{}", new_name)
        };

        let body = serde_json::json!({
            "from_path": from_api,
            "to_path": to_api,
            "autorename": false,
        });
        let resp = http
            .transfer_client
            .post(format!("{}/files/move_v2", http.base_url))
            .bearer_auth(http.token)
            .timeout(crate::infrastructure::http_client::HEAVY_OPERATION_TIMEOUT)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;
        check_dropbox_response(resp, "move_v2 (rename)").await?;
        Ok(())
    }

    // `deletes_permanently` stays at the default false. `files/delete_v2` sends to the trash and
    // can be restored for a fixed period, and the permanent-deletion `files/permanently_delete`
    // requires a team-type scope (#862).
    //
    // `remove_empty_dir` (#2029) is not implemented either. `files/delete_v2` deletes everything
    // under it, so it cannot satisfy "fail if not empty".
    async fn delete_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<(), AppError> {
        delete_v2(http, path).await?;
        Ok(())
    }

    /// A file can be restored by id, and a folder by the contents noted down before the deletion
    /// (#2751). This is because `files/restore` needs a rev and a folder has no rev (measurement
    /// 2026-10-21). A folder for which no note can be taken (too large, or the enumeration failed)
    /// returns the key `None`, and the deletion as a whole becomes a record that cannot be undone.
    fn trashes_restorably(&self) -> bool {
        true
    }

    /// The same `files/delete_v2` as `delete_one`. For a file, returns the Dropbox ID (`id:...`) as
    /// the key (it is path-based, so the key is distinct from the original path; an opaque value
    /// used only for matching `untrash_one` against the history).
    ///
    /// The contents of a folder cannot be enumerated after the deletion, so **before the
    /// deletion** the items under it are noted down with `list_folder {recursive}` and that note
    /// becomes the key ([`folder_trash`](super::folder_trash)). This enumeration also doubles as
    /// the kind determination, and for a file only a 409 `not_folder` comes back (the deletion of
    /// one file gets one more round trip). Items added between the enumeration and the deletion
    /// are not in the note (they remain in the Dropbox trash). If no note can be taken or the body
    /// cannot be read, it is certain that the item is gone but there is no key to restore it with,
    /// so `None`.
    async fn trash_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<Option<PathBuf>, AppError> {
        let api_path = url_to_api_path(&path.to_string_lossy())?;
        let manifest = super::folder_trash::capture(http, &api_path).await;
        let resp = delete_v2(http, path).await?;
        let Ok(v) = resp.json::<serde_json::Value>().await else {
            return Ok(None);
        };
        let meta = &v["metadata"];
        let key = match meta[".tag"].as_str() {
            Some("file") => meta["id"].as_str().map(PathBuf::from),
            Some("folder") => manifest.map(|m| m.encode()),
            _ => None,
        };
        Ok(key)
    }

    /// Looks up the latest rev of the ID and restores to the original path with `files/restore`.
    ///
    /// `files/restore` **silently overwrites** when a live file exists at the same path
    /// (measurement 2026-10-21), so the original path is checked first with `get_metadata`, and it
    /// is not called if a different item is there. The race in which another item is created
    /// between this check and the restore remains (the API has no "if absent" condition).
    ///
    /// If it is a folder key (a note), it is routed to
    /// [`folder_trash::untrash_folder`](super::folder_trash::untrash_folder) (#2751).
    async fn untrash_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        trash: &'a Path,
        cancel: Option<&'a AtomicBool>,
    ) -> Result<(), AppError> {
        if let Some(manifest) = super::folder_trash::FolderManifest::decode(trash)? {
            return super::folder_trash::untrash_folder(http, src, &manifest, cancel).await;
        }
        let id = trash.to_string_lossy().into_owned();
        if !id.starts_with("id:") {
            return Err(AppError::DropboxError(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!("restore: invalid key {id}"),
            )));
        }
        let api_path = url_to_api_path(&src.to_string_lossy())?;

        // 1. Whether a live item exists at the original path.
        let resp = post_json(
            http,
            "files/get_metadata",
            serde_json::json!({ "path": api_path, "include_deleted": true }),
        )
        .await?;
        if resp.status().as_u16() == 409 {
            let body = resp.text().await.unwrap_or_default();
            if !is_path_not_found_summary(&body) {
                return Err(AppError::DropboxError(ErrorDetail::with_diagnostic(
                    "error-detail-server-operation-failed",
                    format!("get_metadata: HTTP 409 — {body}"),
                )));
            }
        } else {
            let v: serde_json::Value = check_dropbox_response(resp, "get_metadata")
                .await?
                .json()
                .await
                .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;
            if v[".tag"].as_str() != Some("deleted") {
                // It is live. With the same ID it has already been restored. With a different item,
                // stop to avoid an overwrite.
                if v["id"].as_str() == Some(id.as_str()) {
                    return Ok(());
                }
                let name = api_path.rsplit('/').next().unwrap_or(&api_path).to_string();
                return Err(AppError::AlreadyExists(name));
            }
        }

        // 2. The latest rev from the ID.
        let resp = post_json(
            http,
            "files/list_revisions",
            serde_json::json!({ "path": id, "mode": "id", "limit": 1 }),
        )
        .await?;
        let gone = || AppError::PathNotFound(src.to_string_lossy().into_owned());
        if resp.status().as_u16() == 409 {
            let body = resp.text().await.unwrap_or_default();
            return Err(if is_path_not_found_summary(&body) {
                gone()
            } else {
                AppError::DropboxError(ErrorDetail::with_diagnostic(
                    "error-detail-server-operation-failed",
                    format!("list_revisions: HTTP 409 — {body}"),
                ))
            });
        }
        let v: serde_json::Value = check_dropbox_response(resp, "list_revisions")
            .await?
            .json()
            .await
            .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;
        let Some(rev) = v["entries"][0]["rev"].as_str() else {
            return Err(gone());
        };

        // 3. Restore.
        let resp = post_json(
            http,
            "files/restore",
            serde_json::json!({ "path": api_path, "rev": rev }),
        )
        .await?;
        if resp.status().as_u16() == 409 {
            let body = resp.text().await.unwrap_or_default();
            let summary_starts = |p: &str| {
                serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v["error_summary"].as_str().map(|s| s.starts_with(p)))
                    .unwrap_or(false)
            };
            return Err(
                if summary_starts("path/not_found") || summary_starts("invalid_revision") {
                    gone()
                } else {
                    AppError::DropboxError(ErrorDetail::with_diagnostic(
                        "error-detail-server-operation-failed",
                        format!("restore: HTTP 409 — {body}"),
                    ))
                },
            );
        }
        check_dropbox_response(resp, "restore").await?;
        Ok(())
    }

    async fn copy_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        // For Dropbox `timestamp_change_support()` is the default `None`, so `None` is always
        // passed (#1835). `client_modified` can be sent only at upload time and is not an argument
        // of `files/copy_v2` — ignore it, in line with the declaration (`update_modified_time` is
        // not implemented either, #1846).
        _modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let from_api = url_to_api_path(&src.to_string_lossy())?;
        let dest_api = url_to_api_path(&dest_parent.to_string_lossy())?;
        let file_name = dest_file_name(&from_api, new_name, "copy");
        let to_api = if dest_api.is_empty() {
            format!("/{}", file_name)
        } else {
            format!("{}/{}", dest_api, file_name)
        };

        let body = serde_json::json!({
            "from_path": from_api,
            "to_path": to_api,
            "autorename": false,
        });
        let resp = http
            .transfer_client
            .post(format!("{}/files/copy_v2", http.base_url))
            .bearer_auth(http.token)
            .timeout(crate::infrastructure::http_client::HEAVY_OPERATION_TIMEOUT)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;
        check_dropbox_response(resp, "copy_v2").await?;
        Ok(())
    }

    async fn move_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        // For the same reason as `copy_one`, `None` is always passed (#1835).
        _modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let from_api = url_to_api_path(&src.to_string_lossy())?;
        let dest_api = url_to_api_path(&dest_parent.to_string_lossy())?;
        let file_name = dest_file_name(&from_api, new_name, "file");
        let to_api = if dest_api.is_empty() {
            format!("/{}", file_name)
        } else {
            format!("{}/{}", dest_api, file_name)
        };
        let body = serde_json::json!({
            "from_path": from_api,
            "to_path": to_api,
            "autorename": false,
        });
        let resp = http
            .transfer_client
            .post(format!("{}/files/move_v2", http.base_url))
            .bearer_auth(http.token)
            .timeout(crate::infrastructure::http_client::HEAVY_OPERATION_TIMEOUT)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(error_text(&e).into()))?;
        check_dropbox_response(resp, "move_v2").await?;
        Ok(())
    }

    /// It is a hierarchical-path kind, so the composed path can be looked up as is with
    /// `get_metadata` (1 round trip, #1153).
    ///
    /// However, each segment of a path at the FS boundary is already URL-encoded
    /// ([`path_display_to_url`]), while `name` arrives as the actual name (`My File.txt`). Unless
    /// it is encoded by the same rule before joining, it will not agree with the decoding of
    /// [`url_to_api_path`] on the `get_metadata` side.
    ///
    /// "Does not exist" comes back as a 409 → [`AppError::PathNotFound`], but it is not
    /// distinguished from other failures and all of them are folded into `None` (= no conflict).
    /// The same as the previous treatment of `exists`.
    async fn find_existing<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        dir: &'a Path,
        name: &'a str,
    ) -> Result<Option<FileItem>, AppError> {
        let target = join_child(dir, &urlencoding::encode(name));
        Ok(self.get_metadata(http, &target).await.ok())
    }

    // `update_modified_time` is not implemented, and the default `Err(AppError::Unsupported)` is
    // used. `timestamp_change_support()` also stays at the default `None`, so the declaration and
    // the implementation are paired (#1846).
    //
    // The Dropbox API v2 has no means to set the modified time directly (`client_modified` can be
    // declared only at upload time, and neither `files/move_v2` nor `files/copy_v2` has such an
    // argument). It used to be "do nothing and return `Ok(())`", but that told a route that called
    // without reading the declaration that it "succeeded", the same thing that #1828 discarded in
    // the connection file system.

    // ─── I/O ──────────────────────────────────────────────────────────────

    fn open_read(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        super::reader::open_read(self, http, path)
    }

    fn open_write(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        super::writer::open_write(
            self,
            http,
            path,
            size_hint,
            progress_callback,
            cancellation_token,
        )
    }

    // ─── Policy hooks ────────────────────────────────────────────────────

    fn item_name(&self, path: &Path, names: Option<&[String]>, index: usize) -> String {
        // The actual name prefers the `names[index]` (the human-readable name) that was carried
        // along (#467, #765). The fallback for a route without names is `file_name()`, but each
        // segment of a Dropbox path is URL-encoded (`path_display_to_url`), so decode it back to
        // the actual name (`My File.txt`).
        let raw = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let fallback = urlencoding::decode(&raw)
            .map(|s| s.into_owned())
            .unwrap_or(raw);
        display_name_at(names, index, &fallback)
    }

    fn duplicate_parent<'a>(&self, src: &'a Path, _dest_dir: &'a Path) -> &'a Path {
        // It is a hierarchical path, so the duplicate destination is derived from `src.parent()`
        // (`dest_dir` is not needed).
        src.parent().unwrap_or(src)
    }

    fn finalize_listing(&self, items: &mut Vec<FileItem>) {
        // Sort with folders first, then by name
        sort_folders_first(items);
    }

    /// A Dropbox item path is originally `https://www.dropbox.com/home/{path}`, so it only needs to
    /// be shaped into the form that opens a preview, with no API round trip (#858).
    fn browser_url(
        &self,
        _fs: &RestCloudFileSystem<Self>,
        path: &Path,
    ) -> Result<String, AppError> {
        let url = path.to_string_lossy();
        if !url.starts_with("https://") {
            return Err(AppError::DropboxError(ErrorDetail::key_with(
                "error-detail-cloud-not-web-url",
                vec![("url", url.to_string())],
            )));
        }
        Ok(file_preview_url(&url))
    }
}
