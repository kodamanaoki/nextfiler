//! Utility functions shared by the URL construction for the Microsoft Graph API.
//! Both OneDrive and SharePoint use the Graph API (`graph.microsoft.com`), so the
//! percent-encoding and URL construction logic is gathered here.

use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::filetime_utils::datetime_to_system_time;
use crate::infrastructure::http_client::error_text;
use serde::Deserialize;
use std::time::SystemTime;

#[cfg(test)]
mod tests;

/// A Graph API collection response (a `value` array + `@odata.nextLink` paging).
/// Both OneDrive and SharePoint use it, so it is gathered into a single definition.
#[derive(Deserialize, Debug)]
pub(crate) struct GraphResponse<T> {
    pub(crate) value: Vec<T>,
    #[serde(rename = "@odata.nextLink")]
    pub(crate) next_link: Option<String>,
}

/// A Graph API driveItem (the common fields used when listing and fetching metadata).
#[derive(Deserialize, Debug)]
pub(crate) struct GraphItem {
    pub(crate) name: String,
    pub(crate) size: u64,
    pub(crate) folder: Option<serde_json::Value>,
    #[serde(rename = "lastModifiedDateTime")]
    pub(crate) last_modified: String,
    /// The creation time (#1748). It is a default property of a driveItem, so **it is returned by
    /// listing, search and single fetch alike unless `$select` is attached** (this FS uses
    /// `$select` on no route).
    ///
    /// It is an `Option` because every response that returns a driveItem is accepted by this
    /// type — a route that returns only the minimal fields, such as the response of an upload or
    /// a copy, does not fail deserialization either. If it is not returned, the only effect is
    /// that the creation-time column shows `----`.
    #[serde(rename = "createdDateTime", default)]
    pub(crate) created: Option<String>,
    #[serde(rename = "webUrl")]
    pub(crate) web_url: Option<String>,
    /// The reference to the parent folder (#1301).
    ///
    /// Listing (`/children`) does not need it because the caller knows the parent from its own
    /// context, but search (`/search(q=…)`) returns items from any depth in the drive, so
    /// without it the path of a result cannot be built. **It is not returned unless explicitly
    /// requested with `$select`**.
    #[serde(rename = "parentReference")]
    pub(crate) parent_reference: Option<GraphParentReference>,
}

impl GraphItem {
    /// Interprets `lastModifiedDateTime` as a [`SystemTime`]. `None` if it cannot be interpreted.
    pub(crate) fn last_modified_time(&self) -> Option<SystemTime> {
        parse_graph_time(Some(self.last_modified.as_str()))
    }

    /// Interprets `createdDateTime` as a [`SystemTime`] (#1748). `None` if it is missing or cannot
    /// be interpreted.
    pub(crate) fn created_time(&self) -> Option<SystemTime> {
        parse_graph_time(self.created.as_deref())
    }
}

/// Converts an ISO 8601 date and time returned by Graph into a [`SystemTime`].
///
/// The modification time and the creation time go through **the same single function**. If only
/// one of them were written differently, a mix-up of the field names would go unnoticed because
/// the shape of the value is the same (#1748).
///
/// A date that a `SystemTime` cannot hold is no date: the format has a four-digit year, so it can
/// be before 1601 (such as `0001-01-01T00:00:00Z`), where chrono's `From` panics (#3448).
fn parse_graph_time(text: Option<&str>) -> Option<SystemTime> {
    let datetime = chrono::DateTime::parse_from_rfc3339(text?).ok()?;
    datetime_to_system_time(&datetime)
}

/// The `parentReference` of a driveItem (#1301).
#[derive(Deserialize, Debug)]
pub(crate) struct GraphParentReference {
    /// The parent path in the form `/drive/root:/Docs/Sub` or `/drives/{drive-id}/root:/Docs/Sub`.
    /// For an item directly under the drive root it ends with `root:`, as in `/drive/root:`.
    ///
    /// **It may not be returned in a search response** (measurement 2026-08-08: SharePoint does
    /// not return it). In that case it is resolved from [`id`](Self::id).
    pub(crate) path: Option<String>,
    /// The driveItem id of the parent folder. A clue for when `path` is absent.
    pub(crate) id: Option<String>,
}

/// Extracts the item_path relative to the drive root from `parentReference.path` (#1301).
///
/// `/drives/{id}/root:/Docs/Sub` → `Docs/Sub`, `/drive/root:` → `""` (directly under the root).
/// The path is **returned percent-encoded**, so each segment is decoded to restore the raw
/// item_path that `build_result_path` expects.
///
/// A form that does not contain `root:` (an item outside this drive, such as one that comes from
/// a `remoteItem`) gives `None`. The caller discards that item — if a path were built by guesswork,
/// items that can neither be opened nor deleted would line up in the results.
pub(crate) fn item_path_from_parent_reference(parent_path: &str) -> Option<String> {
    let rest = parent_path.split_once("root:")?.1;
    let trimmed = rest.trim_start_matches('/');
    Some(
        trimmed
            .split('/')
            .filter(|s| !s.is_empty())
            .map(|s| {
                urlencoding::decode(s)
                    .map(|d| d.into_owned())
                    .unwrap_or_else(|_| s.to_string())
            })
            .collect::<Vec<_>>()
            .join("/"),
    )
}

/// The progress monitor response of an asynchronous copy and the like.
#[derive(Deserialize, Debug)]
pub(crate) struct GraphMonitorResponse {
    #[serde(rename = "percentageComplete")]
    pub(crate) percentage_complete: Option<f64>,
    pub(crate) status: Option<String>,
    pub(crate) error: Option<serde_json::Value>,
}

/// Percent-encodes an item_path used in a Graph API URL such as `/drives/{id}/root:/{path}`.
/// The path is split into segments at `/`, each segment is encoded individually, and the
/// segments are joined again with `/`.
pub fn encode_item_path_for_api(item_path: &str) -> String {
    item_path
        .split('/')
        .map(|s| urlencoding::encode(s).into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Checks the status of a Graph API response and returns an error if it is one.
///
/// On success it returns the original response as is (so a following `.json()` or header lookup
/// is possible). On an error it reads the response body and returns
/// `make_err` of a catalog error whose diagnostic is `"{context}: {body}"`.
///
/// # Arguments
/// - `response`: the HTTP response returned by `reqwest::Client`
/// - `context`: a short operation name that goes into the diagnostic, not a sentence
///   (e.g. `"copy item"`, `"list children"`)
/// - `make_err`: `AppError::OneDriveError`, `AppError::SharePointError`, etc.
pub async fn check_graph_response<F>(
    response: reqwest::Response,
    context: &str,
    make_err: F,
) -> Result<reqwest::Response, AppError>
where
    F: Fn(ErrorDetail) -> AppError,
{
    if !response.status().is_success() {
        let err_body = response
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read response body: {})", error_text(&e)));
        return Err(make_err(ErrorDetail::with_diagnostic(
            "error-detail-server-operation-failed",
            format!("{context}: {err_body}"),
        )));
    }
    Ok(response)
}

/// Builds a VirtualPath URL from `url_prefix` and `item_path` (already decoded).
/// The path segments are percent-encoded and an RFC 3986-compliant URL is returned.
/// Empty segments are skipped.
pub fn build_graph_url(url_prefix: &str, item_path: &str) -> String {
    if item_path.is_empty() {
        url_prefix.to_string()
    } else {
        let encoded = item_path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(|s| urlencoding::encode(s).into_owned())
            .collect::<Vec<_>>()
            .join("/");
        format!("{}/{}", url_prefix.trim_end_matches('/'), encoded)
    }
}
