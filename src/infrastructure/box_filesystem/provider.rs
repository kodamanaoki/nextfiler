use super::models::{
    BoxEntry, BoxFolderItems, BoxParent, BoxSearchResults, BoxUploadResult, BoxUploadSession,
    ROOT_ID,
};
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{EmptyDirRemoval, FileItem, NameEquivalence, RelativeLocation};
use crate::domain::virtual_path::{SearchQuery, VirtualPath};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::{check_rest_response, display_name_at};
use crate::infrastructure::http_client::error_text;
use crate::infrastructure::rest_cloud_filesystem::{CloudHttp, CloudProvider, RestCloudFileSystem};
use crate::infrastructure::search_filesystem::CLOUD_LOCATION_SEPARATOR;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

/// The base URL of the Box Content API v2
pub const BASE_URL: &str = "https://api.box.com/2.0";
/// The base URL for uploads (replaced only in production).
const UPLOAD_BASE_URL: &str = "https://upload.box.com/api/2.0";

/// The fields requested when listing and fetching metadata.
///
/// **Both** `modified_at` and `content_modified_at` are requested. What is read is the latter, but
/// a `web_link` does not have it and falls back to the former (#1847; see `models.rs`).
const ITEM_FIELDS: &str = "id,name,type,size,modified_at,content_modified_at,created_at";
/// The fields requested when completing the ancestor chain of
/// [`CloudProvider::resolve_virtual_path`] (#1778).
///
/// **Kept separate from the listing ([`ITEM_FIELDS`]).** `path_collection` carries an array of
/// ancestors per item, so adding it to `list_page`, which returns 1000 items per page, would bloat
/// the whole response. The completion is a request per item, so it is carried only there. The size
/// and times are dropped because the location does not need them.
const ANCESTOR_FIELDS: &str = "id,name,type,path_collection";
/// The fields requested by external open ([`CloudProvider::browser_url`]) (#1859).
///
/// **Only the kind is needed.** The URL is decided by the id and the kind alone, and the name,
/// size and times are not used. Reusing [`ANCESTOR_FIELDS`], which carries `path_collection`, would
/// fetch the array of ancestors on every open.
const BROWSER_FIELDS: &str = "id,type";
/// The number of items fetched per page (Box's upper limit).
const PAGE_LIMIT: u64 = 1000;
/// The fields requested by a search (#1301).
///
/// Unlike the listing, **`path_collection` is added**. A search returns items from any depth, so
/// the location shown in the "Location" column (#1303) cannot be built from the single `parent`
/// level alone.
const SEARCH_FIELDS: &str =
    "id,name,type,size,modified_at,content_modified_at,created_at,path_collection";

/// The number of items fetched per page of a search (#1301). The upper limit of `/search` is 200,
/// smaller than the listing's 1000.
const SEARCH_PAGE_LIMIT: u64 = 200;
/// The upper limit of the search offset. Box rejects a request beyond this with a 400.
const SEARCH_MAX_OFFSET: u64 = 10_000;

/// The app-side spelling of the account root (id [`ROOT_ID`]). The same value that the tree, the
/// address bar and tag aggregation show; the locale-dependent name that Box returns is matched to
/// this ([`account_root_display_name`]).
const ROOT_DISPLAY_NAME: &str = "Box";

// ─── HTTP utilities ──────────────────────────────────────────────────────

/// Checks the status of a Box API response and returns an error if it is one.
pub(crate) async fn check_box_response(
    response: reqwest::Response,
    context: &str,
) -> Result<reqwest::Response, AppError> {
    check_rest_response(response, |r, status| async move {
        let body = r
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read body: {})", error_text(&e)));
        AppError::BoxError(ErrorDetail::with_diagnostic(
            "error-detail-server-operation-failed",
            format!("{}: HTTP {} - {}", context, status, body),
        ))
    })
    .await
}

/// Extracts the Box item_id from the received path.
///
/// The `FileItem.path` of a listed item is generated in the form `box://{id}`, so it may arrive in
/// this form as is for copy sources, deletion, renaming and so on. The scheme is stripped and the
/// bare id is returned. A bare id that came through navigation (`VirtualPath::to_fs_path()`) is
/// returned as is (a no-op).
pub(crate) fn extract_file_id(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix("box://").unwrap_or(&s).to_string()
}

/// Converts a [`SystemTime`] into Box's `content_modified_at` (RFC 3339). `None` for a value that
/// cannot be represented.
///
/// **Sub-seconds must be dropped** (#1847). Box does not accept a spelling that includes
/// sub-seconds, and returns a 400 `not a valid rfc 3339 formatted date` for a value such as
/// `2019-07-08T09:10:11.123Z` (measurement 2026-08-24). Google Drive's [`to_drive_time`] on the
/// contrary passes even the sub-seconds, because Drive's `modifiedTime` has milliseconds and the
/// reading side keeps them (#1845) — **even among those that "keep" the value, there is a side that
/// should round and a side that must not**.
///
/// The Box values received by the reading side (`parse_box_time`) are always second-precision, so
/// an operation that only reads and writes back never changes the value. The rounding takes effect
/// when the user specifies a value with sub-seconds in the timestamp-change dialog, and when a
/// date-time carried from local is written back (#1827).
///
/// The rounding is done at **one place, on the format side** (`SecondsFormat::Secs`). If 0 were
/// also passed to `from_timestamp` to drop it twice, the output would not change whichever of the
/// two were broken — the mutations would both slip through. Carry the sub-seconds up to here, and
/// drop them where the spelling is produced.
///
/// [`to_drive_time`]: crate::infrastructure::google_drive_filesystem
fn to_box_time(t: SystemTime) -> Option<String> {
    // Keep a date before 1970: `unwrap_or_default()` used to send 1970-01-01 for it and
    // report success (#3457).
    crate::infrastructure::filetime_utils::system_time_to_utc(t)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

/// Derives the base URL for uploads on `upload.box.com`.
///
/// In production it replaces `https://api.box.com/2.0` with `https://upload.box.com/api/2.0`. In
/// tests `base_url` is the mock server URL, so the replacement is a no-op and the upload goes to
/// the same server (the same policy as the Google Drive writer).
pub(crate) fn upload_base(base_url: &str) -> String {
    base_url.replace(BASE_URL, UPLOAD_BASE_URL)
}

/// The Box item kind = the **endpoint family** (#1858).
///
/// A Box id carries no kind, and get, update, delete and copy all have a different URL per family.
/// Moreover the app receives only `box://{id}` and does not carry the kind, so there is no choice
/// but to **try in turn until one hits**. [`try_item_kinds`] gathers in one place the order to try
/// and "the answer when it was 404 to the very end".
#[derive(Clone, Copy)]
enum ItemKind {
    File,
    Folder,
    /// A bookmark. It can be created ordinarily from Box Web and lines up in listings (#1858).
    WebLink,
}

impl ItemKind {
    /// The resource part of the URL (`/{segment}/{id}`).
    fn segment(self) -> &'static str {
        match self {
            ItemKind::File => "files",
            ItemKind::Folder => "folders",
            ItemKind::WebLink => "web_links",
        }
    }

    /// The query attached to `DELETE`. Only a folder needs the specification to delete it together
    /// with what is under it.
    ///
    /// **Not taken by a wildcard.** If, when a family is added, "does it have contents" were
    /// answered by default, `recursive=true` would be dragged onto a kind that has no contents, or
    /// the reverse. Make the match exhaustive, so that a new family has to decide here.
    fn delete_query(self) -> &'static str {
        match self {
            ItemKind::Folder => "?recursive=true",
            ItemKind::File | ItemKind::WebLink => "",
        }
    }
}

/// The order to try for an id of unknown kind (`files` first). Used by update, delete and copy.
///
/// **`WebLink` must be last** (#1858). Bookmarks are rare, so even with a third family added here,
/// one round trip for a file and two for a folder stay as they were; the increase is only for a
/// web_link.
const KINDS_FILE_FIRST: [ItemKind; 3] = [ItemKind::File, ItemKind::Folder, ItemKind::WebLink];
/// The order to try for an id of unknown kind (`folders` first). Used by [`fetch_entry`].
const KINDS_FOLDER_FIRST: [ItemKind; 3] = [ItemKind::Folder, ItemKind::File, ItemKind::WebLink];
/// The two families used only by rewriting the modified time
/// ([`CloudProvider::update_modified_time`]) (#1858).
///
/// **`WebLink` must not be included.** Putting `content_modified_at` on `PUT /web_links/{id}`
/// **returns 200 but is silently ignored** (measurement 2026-08-24, #1847), so adding it here
/// would take the same form as #1828, "it says success but nothing changes".
/// [`CloudProvider::update_modified_time`] drops a web_link to [`AppError::Unsupported`].
const KINDS_TIMESTAMP: [ItemKind; 2] = [ItemKind::File, ItemKind::Folder];

/// Fires requests in the order of `kinds`, and **on a 404 moves on to the next family** (#1858).
///
/// It moves on at a 404 because that only means "not found at the URL of that family" and there is
/// room for it to be found in another family. **If it is 404 up to the last family,
/// [`AppError::PathNotFound`]** is returned — passing this through [`check_box_response`] would
/// give a `BoxError` carrying Box's raw JSON, and a "vanished item" and a "Box-side anomaly" would
/// look the same.
///
/// What is carried is `box://{id}`, not the bare id. This value is **shown to the user as is** as
/// "Path not found: {message}", so it takes the same spelling as
/// [`FileItem::path`](crate::domain::file_system::FileItem::path) — a bare number alone does not
/// tell what it points at.
///
/// Whether to continue is judged by **whether anything remains**. Writing the first family name
/// hard-coded (the form before it grew to 3 families) would silently swallow the last arm when a
/// family is added.
fn item_not_found(id: &str) -> AppError {
    AppError::PathNotFound(format!("box://{id}"))
}

async fn try_item_kinds<F, Fut>(
    kinds: &[ItemKind],
    id: &str,
    context: &str,
    send: F,
) -> Result<reqwest::Response, AppError>
where
    F: Fn(ItemKind) -> Fut,
    Fut: Future<Output = Result<reqwest::Response, AppError>>,
{
    let mut rest = kinds.iter();
    while let Some(&kind) = rest.next() {
        let resp = send(kind).await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            if !rest.as_slice().is_empty() {
                continue; // not in that family -> try the next family
            }
            return Err(item_not_found(id));
        }
        return check_box_response(resp, context).await;
    }
    // The terminal for when an empty `kinds` is passed. The answer for "404 in every family" is
    // inside the loop.
    Err(item_not_found(id))
}

/// Tries `GET /{kind}/{id}` in the order of `kinds` and returns a `BoxEntry`.
///
/// Box cannot tell the kind from an id alone and the get endpoints are separate, so it tries in
/// turn until one hits ([`try_item_kinds`]). A `web_link` does not return `size` /
/// `content_modified_at` even if they are included in `fields=`, but this can be absorbed by the
/// defaults of [`BoxEntry`] (0 / `None` -> fallback to `modified_at`) (measurement 2026-08-24,
/// #1858). `path_collection` is returned, so the completion of the location works as is.
///
/// **The families to try are passed by the caller** (#1859). For listing and metadata, it is
/// desirable to hit a folder, which has many redirections, first; but external open
/// ([`CloudProvider::browser_url`]) is called after directories have been rejected, so trying
/// files first needs fewer round trips. If a default were provided, a newly added call site would
/// silently draw an order that does not suit it.
async fn fetch_entry(
    http: &CloudHttp<'_>,
    kinds: &[ItemKind],
    id: &str,
    fields: &str,
) -> Result<BoxEntry, AppError> {
    let resp = try_item_kinds(kinds, id, "get_entry", |kind| {
        let url = format!(
            "{}/{}/{}?fields={}",
            http.base_url,
            kind.segment(),
            id,
            urlencoding::encode(fields),
        );
        async move {
            http.client
                .get(&url)
                .bearer_auth(http.token)
                .send()
                .await
                .map_err(|e: reqwest::Error| AppError::BoxError(error_text(&e).into()))
        }
    })
    .await?;
    resp.json().await.map_err(|e: reqwest::Error| {
        AppError::BoxError(ErrorDetail::with_diagnostic(
            "error-detail-server-response-invalid",
            format!("JSON parse error: {}", error_text(&e)),
        ))
    })
}

/// Tries `PUT /{kind}/{id}` in the order of `kinds`, and updates attributes with a JSON body.
/// Shared by rename (`name`), move (`parent.id`) and the modified time (`content_modified_at`).
///
/// **The families to try are passed by the caller** (#1858). rename / move work on all 3
/// families, but only the modified time must exclude `web_links` (see [`KINDS_TIMESTAMP`]).
async fn update_item(
    http: &CloudHttp<'_>,
    kinds: &[ItemKind],
    id: &str,
    body: &serde_json::Value,
    context: &str,
) -> Result<(), AppError> {
    try_item_kinds(kinds, id, context, |kind| {
        let url = format!("{}/{}/{}", http.base_url, kind.segment(), id);
        async move {
            http.client
                .put(url)
                .bearer_auth(http.token)
                .json(body)
                .send()
                .await
                .map_err(|e: reqwest::Error| AppError::BoxError(error_text(&e).into()))
        }
    })
    .await
    .map(|_| ())
}

/// Whether the id is a `web_link` (a Box bookmark) (#1847 review P2).
///
/// Called only when the main request fails. It exists to **tell an id that does not exist from an
/// id that exists but is neither a file nor a folder**; the former keeps the original error and
/// the latter drops to `Unsupported`.
///
/// When it cannot be determined (a communication failure or another status), `false`. Keeping the
/// original error is safer, and to state flatly "not supported" it must have been confirmed to be
/// a web_link.
///
/// **It takes the bare three values, not a [`CloudHttp`]** (#1864). The determination in
/// `open_read` runs on the download thread (a `'static` closure), so it cannot take in a bundle of
/// borrows. If the same determination were written twice separately, a change of spelling in only
/// one of them would go unnoticed because the output is the same.
pub(crate) async fn is_web_link(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    id: &str,
) -> bool {
    let Ok(resp) = client
        .get(format!("{}/web_links/{}", base_url, id))
        .bearer_auth(token)
        .send()
        .await
    else {
        return false;
    };
    resp.status().is_success()
}

/// Whether the body of a 409 has `code == "item_name_in_use"` (a same-named item exists in the
/// same parent) (#2627). Judged by the JSON `code` field, not by a partial string match.
fn is_item_name_in_use_body(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["code"].as_str().map(|c| c == "item_name_in_use"))
        .unwrap_or(false)
}

/// Restores an item in the trash to its original parent (`POST /{kind}/{id}`, #2713).
///
/// Measurement 2026-10-21: success is 201 (id unchanged; a folder together with its contents). If
/// a same-named item exists in the original parent, 409 `item_name_in_use`; if the parent is in the
/// trash too, 400; for an item that is already live, 403. [`try_item_kinds`] passes everything but
/// 404 through [`check_box_response`] and so cannot tell 409 / 403 apart, so this is a dedicated
/// loop that keeps only the rule "on a 404 the next family, on a 404 in every family
/// [`item_not_found`]".
async fn restore_trashed_item(http: &CloudHttp<'_>, id: &str) -> Result<(), AppError> {
    let mut rest = KINDS_FILE_FIRST.iter();
    while let Some(&kind) = rest.next() {
        let resp = http
            .client
            .post(format!("{}/{}/{}", http.base_url, kind.segment(), id))
            .bearer_auth(http.token)
            .json(&serde_json::json!({}))
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(error_text(&e).into()))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            if !rest.as_slice().is_empty() {
                continue; // not in that family -> try the next family
            }
            return Err(item_not_found(id));
        }
        if status.is_success() {
            return Ok(());
        }
        if status == reqwest::StatusCode::CONFLICT {
            let body = resp.text().await.unwrap_or_default();
            if is_item_name_in_use_body(&body) {
                // A same-named item exists in the original parent. Attach the name on the trash
                // side (the id if it cannot be obtained).
                let name = trashed_item_name(http, kind, id)
                    .await
                    .unwrap_or_else(|| format!("box://{id}"));
                return Err(AppError::AlreadyExists(name));
            }
            return Err(AppError::BoxError(ErrorDetail::with_diagnostic(
                "error-detail-server-operation-failed",
                format!("restore: HTTP {status} - {body}"),
            )));
        }
        if status == reqwest::StatusCode::FORBIDDEN {
            // POSTing to an item that was restored from outside gives a 403. If it is live now,
            // the purpose has already been achieved.
            if item_is_active(http, kind, id).await {
                return Ok(());
            }
        }
        return check_box_response(resp, "restore").await.map(|_| ());
    }
    Err(item_not_found(id))
}

/// Gets the name of an item in the trash with `GET /{kind}/{id}/trash?fields=name`.
async fn trashed_item_name(http: &CloudHttp<'_>, kind: ItemKind, id: &str) -> Option<String> {
    let resp = http
        .client
        .get(format!(
            "{}/{}/{}/trash?fields=name",
            http.base_url,
            kind.segment(),
            id
        ))
        .bearer_auth(http.token)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let v: serde_json::Value = resp.json().await.ok()?;
    v["name"].as_str().map(str::to_string)
}

/// Whether `GET /{kind}/{id}?fields=item_status` is 200 with `active` (live outside the trash).
async fn item_is_active(http: &CloudHttp<'_>, kind: ItemKind, id: &str) -> bool {
    let Ok(resp) = http
        .client
        .get(format!(
            "{}/{}/{}?fields=item_status",
            http.base_url,
            kind.segment(),
            id
        ))
        .bearer_auth(http.token)
        .send()
        .await
    else {
        return false;
    };
    if !resp.status().is_success() {
        return false;
    }
    resp.json::<serde_json::Value>()
        .await
        .ok()
        .is_some_and(|v| v["item_status"].as_str() == Some("active"))
}

/// Performs a multipart simple upload and returns the response for the created or updated file.
/// When `attributes` is passed, it is sent first as the multipart `attributes` part (for new
/// creation).
///
/// On new creation (with `attributes`), if a same-named item already exists Box returns a 409
/// `item_name_in_use` and the existing content does not change (measurement 2026-10-13). This is
/// turned into `AppError::AlreadyExists(name)` (#2627).
async fn multipart_upload(
    http: &CloudHttp<'_>,
    url: &str,
    attributes: Option<serde_json::Value>,
    bytes: Vec<u8>,
) -> Result<BoxUploadResult, AppError> {
    let created_name = attributes
        .as_ref()
        .and_then(|a| a["name"].as_str())
        .map(str::to_string);
    let bytes_len = bytes.len() as u64;
    let mut form = reqwest::multipart::Form::new();
    if let Some(attrs) = attributes {
        form = form.text("attributes", attrs.to_string());
    }
    form = form.part(
        "file",
        reqwest::multipart::Part::bytes(bytes).file_name("file"),
    );
    let resp = http
        .upload_client
        .post(url)
        .bearer_auth(http.token)
        .timeout(crate::infrastructure::http_client::upload_timeout(
            bytes_len,
        ))
        .multipart(form)
        .send()
        .await
        .map_err(|e: reqwest::Error| AppError::BoxError(error_text(&e).into()))?;
    let resp = if resp.status() == reqwest::StatusCode::CONFLICT {
        let body = resp
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read body: {})", error_text(&e)));
        return Err(match created_name {
            Some(name) if is_item_name_in_use_body(&body) => AppError::AlreadyExists(name),
            _ => AppError::BoxError(ErrorDetail::with_diagnostic(
                "error-detail-server-operation-failed",
                format!("upload: HTTP 409 Conflict - {}", body),
            )),
        });
    } else {
        check_box_response(resp, "upload").await?
    };
    resp.json().await.map_err(|e: reqwest::Error| {
        AppError::BoxError(ErrorDetail::with_diagnostic(
            "error-detail-server-response-invalid",
            format!("JSON parse error: {}", error_text(&e)),
        ))
    })
}

/// Starts a chunked upload session and returns the session information (id, part_size, the actual
/// endpoints).
pub(crate) async fn create_upload_session(
    http: &CloudHttp<'_>,
    file_id: &str,
    file_size: u64,
) -> Result<BoxUploadSession, AppError> {
    let url = format!(
        "{}/files/{}/upload_sessions",
        upload_base(http.base_url),
        file_id
    );
    let body = serde_json::json!({ "file_size": file_size });
    let resp = http
        .client
        .post(&url)
        .bearer_auth(http.token)
        .json(&body)
        .send()
        .await
        .map_err(|e: reqwest::Error| AppError::BoxError(error_text(&e).into()))?;
    let resp = check_box_response(resp, "create_upload_session").await?;
    resp.json().await.map_err(|e: reqwest::Error| {
        AppError::BoxError(ErrorDetail::with_diagnostic(
            "error-detail-server-response-invalid",
            format!("JSON parse error: {}", error_text(&e)),
        ))
    })
}

// ─── CloudProvider implementation ──────────────────────────────────────────────────────

/// Builds the location of a search hit into a relative display path as seen from the search origin
/// (#1301 / #1303). Directly under the origin it is `None` (the "Location" column is blank).
///
/// Box's search results return only an id, and `path_collection` (from the root to the direct
/// parent) is the only clue. **Only the names after the origin id** are joined — including the
/// origin itself and what is above it would make the column show levels above the place the user
/// is looking at.
///
/// **Names are passed as segments as they are** (#1645). `path_collection` already has the names
/// discrete, so there is no need to join and split again — the form that splits a joined string
/// loses the boundary on an FS whose names may contain the separator (see [`RelativeLocation`]).
///
/// # When the origin is not in the chain, make it an "absolute location" (#1819)
///
/// A result returned from outside `ancestor_folder_ids` was **never observed** in probes against a
/// real account — `ancestor_folder_ids=X` does not even return X itself, every result returned has
/// a chain that passes through the origin starting from the root (id `0`), and the lengths of
/// `path_collection.total_count` and `entries` also matched (no truncation). The Box API reference
/// says only "starting at the root" about `path_collection` and **guarantees nothing** about
/// truncation or how it looks to collaborators, so the arm itself is kept.
///
/// **It is kept but never made `None`.** `None` is the existing contract meaning "location = the
/// search origin itself" (`item_model::compute_roles`), so returning it for an item that is not
/// under the origin would silently say "it is directly under the origin". That is worse than a
/// different spelling.
///
/// What is returned is the **absolute location** of [`RelativeLocation::absolute`], not a relative
/// location ([`RelativeLocation::new`]). There are two reasons, and neither is only a matter of
/// display.
///
/// 1. **The head is not a folder name.** The root name that Box returns at the head of
///    `path_collection` depends on the account's locale (`すべてのファイル` in a measurement, and
///    `All Files` for an English account) and disagrees with the `Box` that the tree, the address
///    bar and tag aggregation show. The spelling is unified to one through
///    [`account_root_display_name`]. **The head is not necessarily the account root** (the trash =
///    id `1`; #1821), but in that case the name Box returned is put as is — `None` is already
///    taken by "location = the origin itself", and there is no app-side spelling to match to. A
///    head whose name is empty is replaced by the id. An empty-string head would drop an absolute
///    location to a relative one, and wrap around to the same lie of "the origin itself".
/// 2. **If passed as relative, hierarchy-reproducing copy creates it at the destination.** A
///    relative location is not display-only; it is the very list of subfolders that
///    hierarchy-reproducing copy / move (#1645) cuts under the destination
///    (`TransferSource::with_rel_dir`). If an absolute chain starting from the root were passed as
///    relative, a folder named `すべてのファイル\…` would actually be created at the destination.
///    An absolute location is explicitly dropped by `placement_segments`, so this misplacement
///    cannot structurally happen (#1772).
fn search_relative_dir(entry: &BoxEntry, base_id: &str) -> Option<RelativeLocation> {
    let entries = &entry.path_collection.as_ref()?.entries;
    let names_from = |from: usize| -> Vec<Arc<str>> {
        entries[from.min(entries.len())..]
            .iter()
            .map(|p| p.name.as_str())
            .filter(|n| !n.is_empty())
            .map(Arc::from)
            .collect()
    };
    // The canonical location of the location folder (#1947). A material separate from the list of
    // names, used for the determination of limiting by location (#1455), which needs `id:name`
    // pairs. If it cannot be built, `None` is fine — the later stage falls back to the side that
    // represents it by the base.
    let location = search_parent_location(entries);
    match entries.iter().position(|p| p.id == base_id) {
        Some(i) => RelativeLocation::new(names_from(i + 1), CLOUD_LOCATION_SEPARATOR)
            .map(|r| r.with_location(location)),
        None => {
            let head = entries.first()?;
            let head_name = match account_root_display_name(head) {
                Some(app_name) => app_name,
                // Passing an empty string makes [`RelativeLocation::absolute`] **drop to a
                // relative location** (the same treatment as `new`). If nothing is below the head
                // it becomes `None` = "the location is the origin itself" as is, which is a lie
                // far beyond a difference of spelling (#1819). `name` is `#[serde(default)]`, so
                // it can be empty if the response lacks it. When it cannot name itself, emit the
                // id, and keep at least **that it is an absolute location**.
                None if head.name.is_empty() => head.id.as_str(),
                None => head.name.as_str(),
            };
            RelativeLocation::absolute(head_name, names_from(1), CLOUD_LOCATION_SEPARATOR)
                .map(|r| r.with_location(location))
        }
    }
}

/// The canonical location of the **location folder** of a search hit (#1947). `None` if it cannot
/// be built.
///
/// `path_collection` runs from the root to the direct parent, so the whole chain points as is at
/// the location folder. It is built by the same rule as [`BoxProvider::resolve_virtual_path`] —
/// **it even checks that the head is the account root** (#1821; the trash has id `1` at its head,
/// and a chain of the same shape is returned). A chain that does not reach the root is not built:
/// an absolute path that starts midway is self-consistent, and tells the lie "it is there" without
/// the matching on the receiving side being able to notice (#1778).
///
/// Unifying the spelling of the head with [`account_root_display_name`] is not for display. This
/// value is **matched by prefix** against the limiting by location (#1455), so a mix of the
/// locale-dependent `すべてのファイル` would stop it from matching.
fn search_parent_location(entries: &[BoxParent]) -> Option<VirtualPath> {
    let root_name = account_root_display_name(entries.first()?)?;
    let mut chain: Vec<(String, String)> = Vec::with_capacity(entries.len());
    chain.push((ROOT_ID.to_string(), root_name.to_string()));
    chain.extend(entries[1..].iter().map(|p| (p.id.clone(), p.name.clone())));
    Some(VirtualPath::Box { segments: chain })
}

/// The provider that implements what is specific to Box.
///
/// Box is a flat-id kind (`box://{id}`, root `"0"`), and an id alone does not tell a file from a
/// folder, so each of the get, update, delete and copy operations performs the `/folders`↔`/files`
/// 404 fallback. Paging is offset + total_count, and upload is the session API (variable
/// part_size) plus
/// [`BoxChunkStrategy`](crate::infrastructure::chunk_uploader::BoxChunkStrategy). These
/// differences are hidden inside the provider, and the common body (the count loop, all-page
/// collection, the bridge) is owned by [`RestCloudFileSystem`].
pub struct BoxProvider;

impl CloudProvider for BoxProvider {
    fn create() -> Self {
        BoxProvider
    }

    fn base_url(&self) -> String {
        BASE_URL.to_string()
    }

    // ─── Read operations ─────────────────────────────────────────────────────

    async fn list_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent: &'a Path,
        cursor: Option<String>,
    ) -> Result<(Vec<FileItem>, Option<String>), AppError> {
        let folder_id = extract_file_id(parent);
        // The cursor of a flat-id kind carries the offset as a string (None is the first page = 0).
        let offset: u64 = cursor.as_deref().and_then(|s| s.parse().ok()).unwrap_or(0);

        let url = format!(
            "{}/folders/{}/items?fields={}&limit={}&offset={}",
            http.base_url,
            folder_id,
            urlencoding::encode(ITEM_FIELDS),
            PAGE_LIMIT,
            offset,
        );
        let resp = http
            .client
            .get(&url)
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(error_text(&e).into()))?;
        let resp = check_box_response(resp, "list_children").await?;
        let page: BoxFolderItems = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::BoxError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                format!("JSON parse error: {}", error_text(&e)),
            ))
        })?;

        let items: Vec<FileItem> = page.entries.iter().map(|e| e.to_file_item()).collect();
        let fetched = page.offset + page.entries.len() as u64;
        let next = if page.entries.is_empty() || fetched >= page.total_count {
            None
        } else {
            Some(fetched.to_string())
        };
        Ok((items, next))
    }

    /// `GET /2.0/search` can do a search limited to what is under `ancestor_folder_ids`, so the
    /// origin does not matter.
    fn supports_search(&self, _base: &Path, query: &SearchQuery) -> bool {
        query.server_search_needle().is_some()
    }

    /// One page of a search (offset pagination).
    ///
    /// **`content_types` is switched by whether there is a content condition.** By default the
    /// name, description, body text, comments and tags are all targets, so even a name-only search
    /// gets body-text matches mixed in. The name condition is matched again by `SearchMatcher`, so
    /// nothing wrong is shown, but useless round trips and page turns increase.
    ///
    /// **The offset is capped at 10000** (Box returns a 400 beyond it). When it gets that far, cut
    /// off — stopping after returning what could be obtained does less actual harm than raising a
    /// 400 and failing the whole search.
    async fn search_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        base: &'a Path,
        query: &'a SearchQuery,
        cursor: Option<String>,
    ) -> Result<(Vec<FileItem>, Option<String>), AppError> {
        let offset: u64 = cursor.as_deref().and_then(|s| s.parse().ok()).unwrap_or(0);
        let needle = query.server_search_needle().unwrap_or_default();
        let content_types = if query.content.is_empty() {
            "name"
        } else {
            "name,file_content"
        };

        let url = format!(
            "{}/search?query={}&ancestor_folder_ids={}&content_types={}&fields={}&limit={}&offset={}",
            http.base_url,
            urlencoding::encode(needle),
            urlencoding::encode(&extract_file_id(base)),
            urlencoding::encode(content_types),
            urlencoding::encode(SEARCH_FIELDS),
            SEARCH_PAGE_LIMIT,
            offset,
        );
        let resp = http
            .client
            .get(&url)
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(error_text(&e).into()))?;
        let resp = check_box_response(resp, "search").await?;
        let page: BoxSearchResults = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::BoxError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                format!("JSON parse error: {}", error_text(&e)),
            ))
        })?;

        let base_id = extract_file_id(base);
        let items: Vec<FileItem> = page
            .entries
            .iter()
            .map(|e| {
                let item = e.to_file_item();
                item.with_relative_dir(search_relative_dir(e, &base_id))
            })
            .collect();
        let fetched = page.offset + page.entries.len() as u64;
        let next = if page.entries.is_empty()
            || fetched >= page.total_count
            || fetched > SEARCH_MAX_OFFSET
        {
            None
        } else {
            Some(fetched.to_string())
        };
        Ok((items, next))
    }

    async fn get_metadata<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<FileItem, AppError> {
        let id = extract_file_id(path);
        let entry = fetch_entry(http, &KINDS_FOLDER_FIRST, &id, ITEM_FIELDS).await?;
        Ok(entry.to_file_item())
    }

    // ─── Write operations ─────────────────────────────────────────────────────

    /// **The name is not split back** (#1855). Box does not allow `/` `\` in a name, so there is
    /// no actual harm like Drive's, but **rejecting is the server's job** — with a form that splits
    /// the joined spelling back, instead of that name being rejected with a 400 it would silently
    /// point at a different parent (a nonexistent id). The name is sent as is, the same as
    /// [`create_file`](Self::create_file).
    ///
    /// **The empty-name guard looks like a duplicate of the gate of
    /// [`WritableFileSystem::create_dir`] (#1871), but they guard different windows.**
    /// `RestCloudFileSystem::copy_tree` calls this `create_dir` **directly** to create a container,
    /// so the gate of the FS layer does not reach there.
    ///
    /// [`WritableFileSystem::create_dir`]: crate::domain::file_system::WritableFileSystem::create_dir
    async fn create_dir<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        name: &'a str,
    ) -> Result<PathBuf, AppError> {
        if name.is_empty() {
            return Err(AppError::InvalidPath(ErrorDetail::key(
                "error-detail-no-folder-name",
            )));
        }
        let parent_id = Some(extract_file_id(parent_path))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| ROOT_ID.to_string());

        let body = serde_json::json!({
            "name": name,
            "parent": { "id": parent_id },
        });
        let resp = http
            .client
            .post(format!("{}/folders", http.base_url))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(error_text(&e).into()))?;
        let resp = check_box_response(resp, "create_dir").await?;
        let entry: BoxEntry = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::BoxError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                format!("JSON parse error: {}", error_text(&e)),
            ))
        })?;
        // Return the newly assigned actual id (used as the parent of a cross-FS copy).
        Ok(PathBuf::from(entry.id))
    }

    async fn create_file<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        base_name: &'a str,
    ) -> Result<PathBuf, AppError> {
        // Box has no metadata-only file creation endpoint, so an empty body is simple-uploaded to
        // obtain the actual id (afterwards `open_write` sends the new version).
        let parent_id = extract_file_id(parent_path);
        let url = format!("{}/files/content", upload_base(http.base_url));
        let attributes = serde_json::json!({
            "name": base_name,
            "parent": { "id": parent_id },
        });
        let result = multipart_upload(http, &url, Some(attributes), Vec::new()).await?;
        let entry = result.entries.into_iter().next().ok_or_else(|| {
            AppError::BoxError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                "create_file: empty upload response",
            ))
        })?;
        Ok(PathBuf::from(entry.id))
    }

    async fn rename<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        target: &'a Path,
        new_name: &'a str,
        // `server_side_ops_preserve_modified_time()` is `true`, so `None` is always passed (#1847).
        // The caller does not pay a round trip to fetch the current value either — `PUT {name}`
        // keeps the `content_modified_at` that the reading side uses (only the unread `modified_at`
        // advances; measurement 2026-08-24). Google Drive is the opposite here: a PATCH carrying
        // `name` advances `modifiedTime` to the current time, so the value must be put on again
        // (#1845).
        _modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let id = extract_file_id(target);
        let body = serde_json::json!({ "name": new_name });
        // Works on all 3 families. Putting `name` on `PUT /web_links/{id}` gives 200 (measurement
        // 2026-08-24, #1858).
        update_item(http, &KINDS_FILE_FIRST, &id, &body, "rename").await
    }

    // `deletes_permanently` stays at the default false. Box's `DELETE /files|folders|web_links/{id}`
    // sends to the trash (depending on the enterprise settings), and permanent deletion would need
    // a separate purge of the trash (#862).
    // **A web_link is the same** (measurement 2026-08-24, #1858: after the 204 of
    // `DELETE /web_links/{id}`, `GET /web_links/{id}/trash` returns `item_status:"trashed"` and a
    // `purged_at` 30 days later).
    async fn delete_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<(), AppError> {
        let id = extract_file_id(path);
        try_item_kinds(&KINDS_FILE_FIRST, &id, "delete", |kind| {
            let url = format!(
                "{}/{}/{}{}",
                http.base_url,
                kind.segment(),
                id,
                kind.delete_query(),
            );
            async move {
                http.transfer_client
                    .delete(url)
                    .bearer_auth(http.token)
                    .timeout(crate::infrastructure::http_client::HEAVY_OPERATION_TIMEOUT)
                    .send()
                    .await
                    .map_err(|e: reqwest::Error| AppError::BoxError(error_text(&e).into()))
            }
        })
        .await
        .map(|_| ())
    }

    /// `DELETE` sends to the trash, and restoring is `POST /{kind}/{id}` with the id unchanged
    /// (measurement 2026-10-21). The restore key is the input path itself.
    fn trashes_restorably(&self) -> bool {
        true
    }

    /// The same DELETE as `delete_one` (sent to the trash). The id does not change, so the input
    /// path becomes the key.
    async fn trash_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<Option<PathBuf>, AppError> {
        self.delete_one(http, path).await?;
        Ok(Some(path.to_path_buf()))
    }

    async fn untrash_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        _src: &'a Path,
        trash: &'a Path,
        _cancel: Option<&'a AtomicBool>,
    ) -> Result<(), AppError> {
        restore_trashed_item(http, &extract_file_id(trash)).await
    }

    /// A `DELETE /folders/{id}` without `recursive=true` returns a 409 `folder_not_empty` if the
    /// folder is not empty (#2029), so it fits the primitive as is. If a file id is passed, it is
    /// not found at the `folders` URL and gives a 404, so nothing but a folder is deleted.
    async fn remove_empty_dir<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<EmptyDirRemoval, AppError> {
        let id = extract_file_id(path);
        let resp = http
            .client
            .delete(format!("{}/folders/{}", http.base_url, id))
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(error_text(&e).into()))?;
        check_box_response(resp, "remove_empty_dir").await?;
        Ok(EmptyDirRemoval::Removed)
    }

    /// Has a real `remove_empty_dir` primitive (#3404).
    fn removes_empty_dirs(&self) -> bool {
        true
    }

    async fn copy_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        // `server_side_ops_preserve_modified_time()` is `true`, so `None` is always passed (#1847).
        // **There is no need to put it on** — measurement 2026-08-24: the `content_modified_at` of
        // the copy destination (the value the reading side adopts) is inherited automatically from
        // the copy source, and even if a different date-time is put in the body of
        // `POST /files/{id}/copy`, it is accepted with 201 and then **ignored** (the inheritance
        // wins). The same for copying a folder.
        _modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let id = extract_file_id(src);
        let parent_id = extract_file_id(dest_parent);
        let mut body = serde_json::json!({ "parent": { "id": parent_id } });
        if let Some(name) = new_name {
            body["name"] = serde_json::Value::String(name.to_string());
        }
        // It is fired again per family, so the body is passed by borrow (it cannot be moved out of
        // an `Fn` closure).
        let body = &body;
        try_item_kinds(&KINDS_FILE_FIRST, &id, "copy_item", |kind| {
            let url = format!("{}/{}/{}/copy", http.base_url, kind.segment(), id);
            async move {
                http.transfer_client
                    .post(url)
                    .bearer_auth(http.token)
                    .timeout(crate::infrastructure::http_client::HEAVY_OPERATION_TIMEOUT)
                    .json(body)
                    .send()
                    .await
                    .map_err(|e: reqwest::Error| AppError::BoxError(error_text(&e).into()))
            }
        })
        .await
        .map(|_| ())
    }

    async fn move_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        // For the same reason as `copy_one`, `None` is always passed (#1847). Even the
        // `PUT {parent, name}` that a move under an alternate name sends keeps
        // `content_modified_at` (measurement 2026-08-24).
        _modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let id = extract_file_id(src);
        let dest_id = extract_file_id(dest_parent);
        // A move is a swap of the parent id. Box has a single parent, so it only updates
        // `parent.id`. The alternate name of "Keep both" (#801) goes into the `name` of the same
        // PUT, finishing in one round trip.
        let mut body = serde_json::json!({ "parent": { "id": dest_id } });
        if let Some(name) = new_name {
            body["name"] = serde_json::Value::String(name.to_string());
        }
        // Works on all 3 families. `PUT /web_links/{id}` gives 200 for `parent` alone as well as
        // for `parent`+`name` (measurement 2026-08-24, #1858).
        update_item(http, &KINDS_FILE_FIRST, &id, &body, "move").await
    }

    /// It is a flat-id kind, so a composed path does not become a valid id. Enumerate the children
    /// and look up a name match (the same means as `resolve_existing`, #1153).
    ///
    /// The matching uses the rule of [`name_equivalence`](CloudProvider::name_equivalence) (Box is
    /// case-insensitive), not an exact match. With an exact match, even sending `report.txt` for an
    /// existing `Report.txt` would be read as "no conflict" and fail with Box's 409
    /// (`item_name_in_use`) without ever showing the confirmation — i.e. **the confirmation is
    /// bypassed for an ordinary conflict**.
    async fn find_existing<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        dir: &'a Path,
        name: &'a str,
    ) -> Result<Option<FileItem>, AppError> {
        let equivalence = self.name_equivalence();
        let key = equivalence.name_key(name);
        let mut cursor: Option<String> = None;
        loop {
            let (page, next) = self.list_page(http, dir, cursor.take()).await?;
            if let Some(found) = page
                .into_iter()
                .find(|i| equivalence.name_key(&i.name) == key)
            {
                return Ok(Some(found));
            }
            match next {
                Some(c) => cursor = Some(c),
                None => return Ok(None),
            }
        }
    }

    /// Rewrites the modified time (#1847).
    ///
    /// `PUT`s as is the `content_modified_at` that the reading side adopts (`models.rs`). At the
    /// time of #1846 it was unsupported on the grounds that "there is a place to write but the
    /// value being read cannot be moved", because the reading side was `modified_at` (the
    /// server-side last-update time that the client cannot specify). By moving the reading side,
    /// **the place that can be written and the value that is read became the same field**.
    ///
    /// It goes through [`update_item`], so it works on both files and folders (`PUT /files/{id}` →
    /// 404 → `PUT /folders/{id}`). That it also works on folders has been confirmed by measurement
    /// (2026-08-24).
    ///
    /// **Only a `web_link` (a Box bookmark) cannot be handled, so it drops to `Unsupported`**
    /// (review P2). `timestamp_change_support()` can be declared only per FS, so even when a
    /// web_link mixed into a listing is selected, the dialog enables the modified time. Then the
    /// files→folders of [`update_item`] was **404 for both** (measurement: `f_{id}` / `d_{id}`
    /// not found), and although the actual item exists it ended in a **false error** saying "not
    /// found".
    ///
    /// **Only here are there 2 families to try** ([`KINDS_TIMESTAMP`]). For rename, move, delete
    /// and copy, #1858 added `web_links` as a third family, but the modified time cannot add it —
    /// the reason is in the next paragraph, and **even among operations that go through the same
    /// `update_item`, "does it reach a web_link" differs per operation**.
    ///
    /// The determination runs only after a failure, so the success route gets no extra round
    /// trip.
    ///
    /// **The idea of routing to `/web_links/{id}` is not adopted.** Measurement 2026-08-24: a
    /// `PUT /web_links/{id}` carrying `content_modified_at` **returns 200 but the response has no
    /// such field, and `modified_at` advances to "now" with that PUT** — that is, it is silently
    /// ignored. Passing it through here would give "it says success but nothing changes", the same
    /// form as the `Ok(())` that #1828 discarded (and moreover it advances in the direction
    /// opposite to what was specified). **Decide by whether the value being read moves, not by
    /// whether there is a place to write** (#1846).
    async fn update_modified_time<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
        mtime: SystemTime,
    ) -> Result<(), AppError> {
        let id = extract_file_id(path);
        let rfc3339 = to_box_time(mtime).ok_or_else(|| {
            AppError::InvalidPath(ErrorDetail::key("error-detail-invalid-timestamp"))
        })?;
        let body = serde_json::json!({ "content_modified_at": rfc3339 });
        match update_item(http, &KINDS_TIMESTAMP, &id, &body, "update_modified_time").await {
            // Add no round trip to the success route. The kind is looked up only **after a
            // failure**.
            //
            // **Do not narrow by the type of the error.** A 404 up to the last family gives
            // `PathNotFound`, but that is a result of consolidating into `try_item_kinds` in #1858
            // and not a contract that may be relied on here — if the order of the families
            // changes, so does the type. A form that looks for "404" in a string also depends on
            // the spelling of Box's error body. Make **the fact of failure** the only condition,
            // and let the kind check itself decide.
            Err(e) => {
                if is_web_link(http.client, http.base_url, http.token, &id).await {
                    Err(AppError::Unsupported)
                } else {
                    Err(e)
                }
            }
            ok => ok,
        }
    }

    // ─── I/O ──────────────────────────────────────────────────────────────

    fn open_read(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        super::reader::open_read(http, path)
    }

    fn open_write(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        super::writer::open_write(http, path, size_hint, progress_callback, cancellation_token)
    }

    // ─── Policy hooks (flat-id kind) ───────────────────────────────────

    /// Box makes names within the same folder unique **insensitive to diacritics as well as
    /// case** (#1162).
    ///
    /// The ground is a statement by Box staff on the Box Community:
    /// "File/folder names are case-insensitive (no distinction between "a" and "A") and
    /// accent-insensitive (no distinction between "a" and "ă")"
    /// <https://community.box.com/end-user-forum-26/using-pinyin-in-filenames-3217>
    ///
    /// With the case-only declaration (where #1153 had got to), even sending `tèst.txt` for an
    /// existing `Test.txt` was read as "no conflict" and failed with Box's 409
    /// (`item_name_in_use`) **without showing the overwrite confirmation**. The range that is
    /// folded is only combining diacritics, as noted in
    /// [`NameEquivalence::IgnoreCaseAndAccents`](crate::domain::file_system::NameEquivalence), so
    /// that it is never coarser than Box's implementation.
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::IgnoreCaseAndAccents
    }

    /// Sameness is judged by id. `box://{id}` and a bare id (through navigation) are mixed, so a
    /// string comparison of paths would miss the same item (#1153).
    fn is_same_item(&self, a: &Path, b: &Path) -> bool {
        extract_file_id(a) == extract_file_id(b)
    }

    fn item_name(&self, path: &Path, names: Option<&[String]>, index: usize) -> String {
        // It is a flat id, so the actual name uses the `names[index]` that was carried along (the
        // id if absent, #467).
        display_name_at(names, index, &extract_file_id(path))
    }

    fn duplicate_parent<'a>(&self, _src: &'a Path, dest_dir: &'a Path) -> &'a Path {
        // With a flat-id path `src.parent()` cannot derive the duplicate destination, so the
        // duplicate destination folder (`dest_dir`) passed by the caller is used as is as the
        // parent id.
        dest_dir
    }

    /// If a same-named item exists, `create_file` returns a 409 `item_name_in_use` and leaves the
    /// existing content unchanged (a raw API probe on a real account, 2026-10-13). #2627.
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    fn requires_create_before_write(&self) -> bool {
        // Before writing the file body, Box must obtain the actual id with `create_file`.
        true
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        // The reading side now adopts `content_modified_at`, and that value can be moved with `PUT`
        // (#1847). The creation time cannot — `content_created_at` moves in step with
        // `content_modified_at` for folders and cannot be specified independently (see
        // `created_at` in `models.rs`).
        crate::domain::file_system::TimestampSupport::ModifiedOnly
    }

    fn server_side_ops_preserve_modified_time(&self) -> bool {
        // `content_modified_at` is inherited automatically from the original by a copy, and is kept
        // by `PUT {name}` (rename) and `PUT {parent, name}` (move under an alternate name) as well
        // (measurement 2026-08-24). A round trip to fetch the source is unnecessary, so `None` is
        // passed to `copy_one` / `move_one` / `rename`.
        true
    }

    /// Composes the Box Web URL from `box://{id}` (#858 / #1859).
    ///
    /// **The kind is asked of the server before building.** Box's Web URL is decided by the id
    /// alone, but the route is strict per kind, and a mix-up gives a 404 page inside Box
    /// (measurement 2026-08-26, #1859: putting a bookmark's id on `/file/` gives
    /// `お探しのページが見つかりません。` ("The page you are looking for cannot be found.")).
    /// `box://{id}` does not carry the kind, so **for this route** there is no way to tell them
    /// apart other than confirming with one round trip — the same judgment as the same-named
    /// method of Google Drive fetching `webViewLink`; **the execution route can afford one round
    /// trip**. Path copy (#863), which cannot hold a round trip, reads the
    /// [`FileItem::subkind`](crate::domain::file_system::FileItem::subkind) that the enumeration
    /// carried (#1873). The mapping to the spelling is the single
    /// [`BoxItemKind::from_item`](crate::domain::cloud_web_url::BoxItemKind::from_item) for both.
    ///
    /// The order of the families is **files first**. What comes here is after `open_directly` has
    /// rejected directories, so it almost always hits in one round trip. Only a bookmark takes 3
    /// round trips, but "put the rare family last" is exactly the order that #1858 set.
    ///
    /// **The UI thread stalling for one round trip** is accepted knowingly (it is called
    /// synchronously from `open_directly`). Google Drive's `browser_url` already has the same
    /// form, and it is limited to the single request right after the user explicitly pressed Enter
    /// / double-clicked. Going back to composition would leave no way to know the kind.
    ///
    /// **Dropping the hard-coded `false` removes one premise.** It used to lean on a *property of
    /// the caller*, "no directory comes to the execution route", and as soon as another route such
    /// as `.url` resolution (#1063) started handling Box, a folder would turn into `/file/{id}`.
    fn browser_url(&self, fs: &RestCloudFileSystem<Self>, path: &Path) -> Result<String, AppError> {
        let id = extract_file_id(path);
        if id.is_empty() {
            return Err(AppError::BoxError(ErrorDetail::with_diagnostic(
                "error-detail-location-mismatch",
                format!("No Box item id in path: {}", path.display()),
            )));
        }
        let entry = block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            fetch_entry(&http, &KINDS_FILE_FIRST, &id, BROWSER_FIELDS).await
        })??;
        Ok(crate::domain::cloud_web_url::box_web_url(
            &id,
            entry.web_url_kind(),
        ))
    }

    fn resolve_existing(
        &self,
        fs: &RestCloudFileSystem<Self>,
        dir: &Path,
        name: &str,
    ) -> Result<Option<PathBuf>, AppError> {
        // A composed path does not become a valid id and `exists` is always false, so enumerate the
        // children, look up a name match, and return its **actual id**. To keep the means of
        // determination to one, the search itself is held by the async `find_existing`, and this
        // is its synchronous wrapper (#1153).
        block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            Ok(self
                .find_existing(&http, dir, name)
                .await?
                .map(|i| PathBuf::from(extract_file_id(&i.path))))
        })?
    }

    /// Completes a single-segment Box path (typed directly into the address bar, or the key a tag
    /// is attached with) with the **ancestor chain up to the root** (#1778).
    ///
    /// # The hard-coded `/folders` was dropped (#1778)
    ///
    /// It used to hit `/folders/{id}` directly, so **a file got a 404 and was passed through
    /// untouched**. The main target of tags is files (`box://{id}` is the attachment key), so the
    /// location would not be filled in. It is moved to [`fetch_entry`], which can look up
    /// regardless of kind (`/folders` → 404 → `/files`).
    ///
    /// # One fetch regardless of depth
    ///
    /// `path_collection` returns everything from the root to the direct parent in one response.
    /// Unlike the Google Drive side, which looks up the parent again at each level, the fetch is
    /// closed here (the same material that the location building of search,
    /// [`search_relative_dir`], uses). However, [`fetch_entry`] cannot tell the kind, so it fires
    /// at most 2 requests, `/folders` → 404 → `/files`, and **for a file the HTTP count is 2** (it
    /// does not depend on depth).
    ///
    /// # If the head is not the account root, do not build (#1821)
    ///
    /// That `path_collection` **exists** does not mean "it is complete up to the root". Box's
    /// structural pseudo roots are not only `0`; **the trash is id `1`**, and a chain with that at
    /// its head comes back in the same shape (`GET /{folders|files}/{id}/trash`). Building without
    /// looking at the head would create by ourselves the same "absolute location that starts
    /// midway" as the missing `path_collection` below — and since it is self-consistent, the
    /// matching on the receiving side cannot notice.
    fn resolve_virtual_path(
        &self,
        fs: &RestCloudFileSystem<Self>,
        path: VirtualPath,
    ) -> VirtualPath {
        let VirtualPath::Box { ref segments } = path else {
            return path;
        };
        if segments.len() != 1 {
            return path;
        }
        let (item_id, _) = &segments[0];
        if item_id == ROOT_ID {
            return path;
        }
        let item_id = item_id.clone();

        let entry = match block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            fetch_entry(&http, &KINDS_FOLDER_FIRST, &item_id, ANCESTOR_FIELDS).await
        })
        .ok()
        .and_then(|r| r.ok())
        {
            Some(e) => e,
            None => return path,
        };

        // `path_collection` was requested but not returned, which is an unexpected response.
        // **Do not build a partial chain** — a location that is not complete up to the root
        // becomes an "absolute path that starts midway", and since it is self-consistent the
        // matching on the receiving side cannot notice (#1778).
        let Some(collection) = entry.path_collection else {
            return path;
        };

        // Even check that the head is the account root (#1821). A chain with the trash (id `1`) at
        // its head falls out here, and the location falls back to blank — "it is in the trash, so
        // the location cannot be stated" is not a lie, but fabricating a location that starts from
        // `Box` would be.
        let Some(root_name) = collection
            .entries
            .first()
            .and_then(account_root_display_name)
        else {
            return path;
        };

        let mut chain: Vec<(String, String)> = Vec::with_capacity(collection.entries.len() + 1);
        chain.push((ROOT_ID.to_string(), root_name.to_string()));
        chain.extend(
            collection.entries[1..]
                .iter()
                .map(|p| (p.id.clone(), p.name.clone())),
        );
        chain.push((item_id, entry.name));
        VirtualPath::Box { segments: chain }
    }
}

/// **Checks that the head of the ancestor chain is the account root**, and returns the app-side
/// spelling. `None` if the head is anything but the root.
///
/// The root name that Box returns in `path_collection` disagrees with the `Box` that the tree and
/// the address bar show. Moreover it **depends on the account's locale**: in a measurement it is
/// `すべてのファイル`, and for an English account `All Files` (#1819). The job here is to **not
/// have two spellings for the same place** — the matching of the location
/// (`tag_aggregate_filesystem::item_location_of`) is made against the spelling of the address bar,
/// so if they are not unified the whole location falls back to blank.
///
/// # The head is not necessarily the root (#1821)
///
/// **Box's structural pseudo roots are not only `0`.** The trash is id `1`, and at the head of
/// `path_collection` it appears with a locale-dependent name (in a measurement `ごみ箱`, and for
/// an English account `Trash`). It is an ordinary name that satisfies `is_plain_child_name`, so
/// even the downstream checks cannot notice.
///
/// So "head = root" cannot be an implicit premise. **The return value is made an `Option`, and
/// the caller is made to write the answer for when the head is not the root** — the answer differs
/// per call site.
///
/// - What [`BoxProvider::resolve_virtual_path`] builds is a [`VirtualPath`] = a value with
///   identity and a navigation destination. A chain that is not complete up to the root is
///   **returned as the input without being built** (the contract of
///   `docs/dev/development/cloud_storage_providers.md`).
/// - What [`search_relative_dir`] builds is the display-only [`RelativeLocation`]. It cannot fall
///   back to `None` (= the location is the origin itself) (#1819), and there is **no** app-side
///   spelling to match to either (the trash has no UI yet, so deciding a spelling here would be
///   deciding the wording of a feature that does not exist). So the name Box returned is placed as
///   is as a "head that cannot be split back".
fn account_root_display_name(head: &BoxParent) -> Option<&'static str> {
    (head.id == ROOT_ID).then_some(ROOT_DISPLAY_NAME)
}
