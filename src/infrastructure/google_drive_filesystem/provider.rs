use super::models::{DriveFile, FOLDER_MIME, FileListResponse, ROOT_ID};
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{ExportPlan, FileItem, ItemSubkind};
use crate::domain::google_export::ExportFormatCell;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::{check_rest_response, display_name_at};
use crate::infrastructure::http_client::error_text;
use crate::infrastructure::rest_cloud_filesystem::{CloudHttp, CloudProvider, RestCloudFileSystem};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime};

/// The base URL of the Google Drive REST API v3.
pub const BASE_URL: &str = "https://www.googleapis.com/drive/v3";

/// The fields requested for listings and metadata fetches. The creation time (#1748) is returned
/// as `createdTime`.
///
/// Including `shortcutDetails` **in the listing too** is the crux of #1869 — it is what decides
/// that a shortcut to a folder is listed as a folder, and **it adds not a single round trip** (it
/// rides on the response of `files.list`).
///
/// `trashed` is for [`get_metadata`](GoogleDriveProvider::get_metadata) (#2165). On the listing
/// side the `trashed = false` of `q` filters first, so it always comes back false and no arm looks
/// at the value.
const FIELDS: &str = "id,name,mimeType,size,modifiedTime,createdTime,shortcutDetails(targetId,targetMimeType),trashed";
/// The fields requested only when looking up the target of a shortcut (#1869). [`DriveFile`] has
/// `id` / `name` / `mimeType` as required fields, so requesting `shortcutDetails` alone fails to
/// deserialize.
const SHORTCUT_FIELDS: &str = "id,name,mimeType,shortcutDetails(targetId,targetMimeType)";
/// The fields requested for completing the ancestor chain (`resolve_virtual_path`).
///
/// Building the location needs only the name and the parent, so the size and the date-times are
/// dropped. `mimeType` is kept because [`DriveFile`] has it as a required field (omitting it fails
/// to deserialize).
const ANCESTOR_FIELDS: &str = "id,name,mimeType,parents";
/// The upper limit of round trips when walking up the ancestors (#1778). The actual depth is far
/// shallower, so this takes effect only when a response returns a cyclic parent — **a chain that
/// hit the limit is not used** (see "left as the input if it does not line up" below), so this is
/// placed as insurance against an infinite loop.
const MAX_ANCESTOR_HOPS: usize = 64;
/// The lifetime of the ancestor memo (#1778).
///
/// The purpose is **to share it for one listing**, so it is not made long. A folder name is a
/// value that can change from outside, and the longer it is held, the longer only the "location"
/// column keeps showing the old spelling (the listing itself is fetched from the API every time,
/// so the screen becomes inconsistent with itself).
const ANCESTOR_CACHE_TTL: Duration = Duration::from_secs(60);
/// The fields for getting the URL to open in a browser (#858). `DriveFile` has `name` /
/// `mimeType` as required fields, so requesting `webViewLink` alone fails to deserialize.
const FIELDS_WITH_WEB_VIEW_LINK: &str = "id,name,mimeType,webViewLink";
/// The number of items fetched per page (the upper limit of Google Drive).
const PAGE_SIZE: u64 = 1000;
/// The separator for binding **the parent id that the enumeration actually used** into the
/// continuation cursor (#1869).
///
/// While enumerating under a shortcut, the `pageToken` is **tied to the `q` of the target**. If
/// the continuation request rebuilt `q` from the shortcut's own id, the token and the query would
/// disagree — this shows up only when the target's children exceed [`PAGE_SIZE`].
///
/// The cursor is an **opaque value** that [`GoogleDriveProvider::list_page`] creates and
/// `list_page` merely receives (the common layer only passes it through), so putting this in it
/// does not leak outside. It is bound in **always**, not only for shortcuts — branching would make
/// it impossible to tell a "bare token" from a "bound value" when a token containing the separator
/// arrives.
const CURSOR_SEP: char = '\u{1}';

// ─── HTTP utilities ──────────────────────────────────────────────────────────

/// The product name carried by `AuthorizationScopeInsufficient`; it is a name, not prose.
const SERVICE_NAME: &str = "Google Drive";

/// Checks the status of a Google Drive API response and returns an error if it is one.
pub(crate) async fn check_drive_response(
    response: reqwest::Response,
    context: &str,
) -> Result<reqwest::Response, AppError> {
    check_rest_response(response, |r, status| async move {
        let body = r
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read body: {})", error_text(&e)));
        // Insufficient scope (the restricted `.../auth/drive` not consented to, or the narrow scope
        // of an old token) is returned as 403 + reason=ACCESS_TOKEN_SCOPE_INSUFFICIENT. A silent
        // refresh does not resolve it, so instead of the raw JSON it falls to a dedicated error
        // that prompts a new sign-in (forced re-consent).
        if status.as_u16() == 403 && body.contains("ACCESS_TOKEN_SCOPE_INSUFFICIENT") {
            return AppError::AuthorizationScopeInsufficient(SERVICE_NAME.to_string());
        }
        // The refusal to download an item that has no body bytes is also returned as 403 (#1868).
        // **No round trip to check the kind is needed** — the server names the reason
        // (measurement 2026-08-26: `"reason": "fileNotDownloadable"` / `"Only files with binary
        // content can be downloaded. Use Export with Docs Editors files."`). The `web_link` of Box
        // had the same kind of defect but no signal to catch on, and after a failure it had to fire
        // `/web_links/{id}` to check (#1864), but the situation here is different.
        //
        // **The point is that this is the same 403 as the insufficient scope above.** Shown as raw
        // JSON, it would read as the "signing in again fixes it" that the preceding branch
        // suggests, and it would not be fixed however many times the user signs in again. The name
        // is built as `None`. This place has only `context` and **does not know which id is
        // meant**, so [`super::reader::open_read`], which can look up the name, swaps it in
        // (PR#1876 review P2).
        if status.as_u16() == 403 && body.contains("fileNotDownloadable") {
            return AppError::GoogleDriveNotDownloadable(None);
        }
        // Exceeding the 10 MB limit of an export (`export`) is also 403, and again names the
        // reason (#1874: `"reason": "exportSizeLimitExceeded"`). **It is the same 403 as the two
        // above, so unless it is separated it becomes raw JSON** — the user's next move is neither
        // "sign in again" nor "give up because the kind cannot be taken out", but "download it from
        // the browser", which differs from both. The name is built as `None` for the same reason as
        // above, and [`super::reader::open_export`] swaps it in.
        if status.as_u16() == 403 && body.contains("exportSizeLimitExceeded") {
            return AppError::GoogleDriveExportTooLarge(None);
        }
        AppError::GoogleDriveError(ErrorDetail::with_diagnostic(
            "error-detail-server-operation-failed",
            format!("{}: HTTP {} - {}", context, status, body),
        ))
    })
    .await
}

/// The first item named `name` directly under `dir` that also meets `filter` (a Drive query that
/// starts with ` and `, or empty).
async fn find_named(
    http: &CloudHttp<'_>,
    dir: &Path,
    name: &str,
    filter: &str,
) -> Result<Option<FileItem>, AppError> {
    let parent_id = extract_file_id(dir);
    let q = format!(
        "'{}' in parents and name = '{}' and trashed = false{filter}",
        escape_drive_literal(&parent_id),
        escape_drive_literal(name),
    );
    let fields = format!("nextPageToken,files({})", FIELDS);
    let url = format!(
        "{}/files?q={}&fields={}&pageSize=1",
        http.base_url,
        urlencoding::encode(&q),
        urlencoding::encode(&fields),
    );
    let mut page_token: Option<String> = None;
    loop {
        let url = match &page_token {
            Some(token) => format!("{url}&pageToken={}", urlencoding::encode(token)),
            None => url.clone(),
        };
        let resp = http
            .client
            .get(&url)
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(error_text(&e).into()))?;
        let resp = check_drive_response(resp, "find_existing").await?;
        let page: FileListResponse = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                format!("JSON parse error: {}", error_text(&e)),
            ))
        })?;
        if let Some(file) = page.files.first() {
            return Ok(Some(file.to_file_item()));
        }
        // Drive may answer with an empty page before the results end, so an empty page alone does not
        // say that nothing has the name (#3423).
        match page.next_page_token.filter(|token| !token.is_empty()) {
            Some(token) => page_token = Some(token),
            None => return Ok(None),
        }
    }
}

/// Toggles `trashed` with `PATCH /files/{id}` (#2712). The ID does not change by trashing, so
/// sending to the trash and restoring point to the same ID.
async fn set_trashed(http: &CloudHttp<'_>, path: &Path, trashed: bool) -> Result<(), AppError> {
    let resp = http
        .client
        .patch(format!("{}/files/{}", http.base_url, extract_file_id(path)))
        .bearer_auth(http.token)
        .json(&serde_json::json!({ "trashed": trashed }))
        .send()
        .await
        .map_err(|e: reqwest::Error| AppError::GoogleDriveError(error_text(&e).into()))?;
    // Only the 404 of untrash is mapped to `PathNotFound` (it is gone from the trash too = it can
    // no longer be restored. The caller tells it apart so that Undo does not block the history.
    // #2712). The 404 on the trash side is the error of `check_drive_response` as before (so as
    // not to change how a partial failure of deletion is handled).
    if !trashed && resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(AppError::PathNotFound(format!(
            "gdrive://{}",
            extract_file_id(path)
        )));
    }
    check_drive_response(resp, if trashed { "trash" } else { "untrash" }).await?;
    Ok(())
}

/// Extracts the Google Drive file_id from the received path.
///
/// The `FileItem.path` of a listed item is generated in the `gdrive://{id}` form (a virtual path),
/// so it may arrive in this form as it is for a copy source, delete, rename and so on. The scheme
/// is stripped and the bare file_id is returned. A bare id that came via navigation
/// (`VirtualPath::to_fs_path()`) is returned as it is (no-op).
pub(crate) fn extract_file_id(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix("gdrive://").unwrap_or(&s).to_string()
}

/// Converts a `SystemTime` into the `modifiedTime` of Drive (RFC 3339). `None` for a value that
/// cannot be represented.
///
/// The conversion is gathered in one place because **the same date-time reaches Drive through
/// several routes** (#1835 / #1845) — an explicit timestamp change (the PATCH of
/// `update_modified_time`) and the value put into the body of a transfer or rename. If they were
/// written separately, a difference such as only one of them dropping the sub-second part would
/// arise silently.
///
/// **Pass it down to the sub-second part** (#1845 review P2). The `modifiedTime` of Drive has
/// milliseconds (measurement 2026-08-23: `2026-08-23T13:11:02.210Z`), and the reading side's
/// `parse_drive_time` keeps `timestamp_subsec_nanos()` in the `SystemTime`. If it were crushed to 0
/// here, an operation that merely reads a value and writes it back — **the very contract that a
/// rename does not change the date-time** — would shave off the sub-second part, and it would show
/// up as a difference in a backup / sync that compares date-times strictly. `to_rfc3339()` emits no
/// fractional part when the sub-second part is 0, so the spelling of a second-precision value does
/// not change.
fn to_drive_time(t: SystemTime) -> Option<String> {
    // Keep a date before 1970: `unwrap_or_default()` used to send 1970-01-01 for it and
    // report success (#3457).
    crate::infrastructure::filetime_utils::system_time_to_utc(t).map(|dt| dt.to_rfc3339())
}

/// Escapes a string literal to be embedded in the `q` of Google Drive.
///
/// The backslashes are set aside first and then the single quotes are handled. In the reverse
/// order, the backslash added for the quote would itself be escaped once more and become `\\'`,
/// the literal would close, and the query would break.
pub(crate) fn escape_drive_literal(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}

/// Fetches the DriveFile metadata of `file_id` (the requested fields are specified with `fields`).
///
/// **A 404 falls to [`AppError::PathNotFound`] (#1310).** For the caller, "that item does not
/// exist" means something different from the other failures (a connection loss, expired
/// authentication, quota), and the self-deletion check of the displayed folder relies on this
/// distinction alone to decide the irreversible action of "collapse and jump to an ancestor". With
/// a raw `GoogleDriveError` it falls to "undecidable" and nothing happens. Graph / Dropbox / Box /
/// WebDAV / SFTP / FTP already return it in the same shape, and only Google Drive had been left
/// behind.
///
/// Listings (`list_page`) are out of scope. The enumeration of Google Drive is a `q` query, so
/// **even a nonexistent parent ID returns 200 + an empty list** and never becomes a 404 in the
/// first place.
///
/// **An item in the trash is returned with 200** (`trashed: true`). It is not collapsed here —
/// falling to "does not exist" is only for the context of normal listings and existence checks,
/// and that decision is held by [`get_metadata`](GoogleDriveProvider::get_metadata), which
/// requests `trashed` (#2165). The other callers (the shortcut lookup, the ancestor chain,
/// `webViewLink`) do not request it and pass with the default `false`.
async fn fetch_drive_file(
    http: &CloudHttp<'_>,
    file_id: &str,
    fields: &str,
) -> Result<DriveFile, AppError> {
    let url = format!(
        "{}/files/{}?fields={}",
        http.base_url,
        file_id,
        urlencoding::encode(fields),
    );
    let resp = http
        .client
        .get(&url)
        .bearer_auth(http.token)
        .send()
        .await
        .map_err(|e: reqwest::Error| AppError::GoogleDriveError(error_text(&e).into()))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(AppError::PathNotFound(format!("gdrive://{}", file_id)));
    }
    let resp = check_drive_response(resp, "get_drive_file").await?;
    resp.json().await.map_err(|e: reqwest::Error| {
        AppError::GoogleDriveError(ErrorDetail::with_diagnostic(
            "error-detail-server-response-invalid",
            format!("JSON parse error: {}", error_text(&e)),
        ))
    })
}

/// If `file_id` is a shortcut, returns the id of its target (#1869). `None` if it is not a
/// shortcut or the target cannot be followed (deleted / no permission).
///
/// **Best effort.** The failures here (a connection loss, expired authentication, 404) are not
/// propagated to the caller because both callers **already have "the real answer" at hand** — an
/// empty page for an enumeration, the first failure for a body read. If it were swapped for a
/// different error here, the diagnosis of an item that is not even a shortcut would turn into
/// "could not look up the target".
///
/// A response that points to itself is dropped. Drive should never return that, but if it were let
/// through, the caller would look up the same id again and get the same result — **for an
/// enumeration one round trip with an empty result, for a read the same failure**, just repeated.
pub(crate) async fn shortcut_target(http: &CloudHttp<'_>, file_id: &str) -> Option<String> {
    let file = probe_item(http, file_id).await?;
    shortcut_target_of(&file, file_id).map(str::to_owned)
}

/// The lookup that fires just one request after a failure (#1869). Returns the response as it is.
///
/// **It is separate from [`shortcut_target`] because `open_read` needs both the "target" and the
/// "name" from the same single request** (PR#1876 review P2). `SHORTCUT_FIELDS` already contains
/// `name`, so there is no need to add a round trip for the name — adding one would send 2
/// requests every time an item that is not even a shortcut fails.
pub(crate) async fn probe_item(http: &CloudHttp<'_>, file_id: &str) -> Option<DriveFile> {
    fetch_drive_file(http, file_id, SHORTCUT_FIELDS).await.ok()
}

/// Decides the target id from the response of a lookup (#1869). **A response that points to itself
/// is dropped here.**
///
/// The rule is closed in one function because if `list_page` and `open_read` wrote it separately,
/// it would be **a second spelling that returns the same answer**, and breaking either one would
/// not change the output (#1842).
pub(crate) fn shortcut_target_of<'a>(file: &'a DriveFile, requested_id: &str) -> Option<&'a str> {
    file.shortcut_target_id().filter(|t| *t != requested_id)
}

/// Binds the parent id that the page was fetched with into the continuation cursor (#1869.
/// [`CURSOR_SEP`]).
fn encode_cursor(folder_id: &str, next: Option<String>) -> Option<String> {
    next.map(|token| format!("{folder_id}{CURSOR_SEP}{token}"))
}

/// Enumerates one page of a folder. `folder_id` is a **bare id** (the scheme has been stripped).
///
/// It may be called **twice within the same operation** from [`GoogleDriveProvider::list_page`]
/// (the retry when the parent was a shortcut), so it is kept independent so that it can be called
/// with the parent swapped.
async fn list_children_page(
    http: &CloudHttp<'_>,
    folder_id: &str,
    cursor: Option<String>,
) -> Result<(Vec<FileItem>, Option<String>), AppError> {
    let q = format!(
        "'{}' in parents and trashed = false",
        escape_drive_literal(folder_id)
    );
    let fields = format!("nextPageToken,files({})", FIELDS);
    let mut url = format!(
        "{}/files?q={}&fields={}&pageSize={}&orderBy=folder,name",
        http.base_url,
        urlencoding::encode(&q),
        urlencoding::encode(&fields),
        PAGE_SIZE,
    );
    // It is a flat-id kind, but the cursor of Google Drive uses nextPageToken as the continuation key.
    if let Some(pt) = &cursor {
        url.push_str(&format!("&pageToken={}", urlencoding::encode(pt)));
    }

    let resp = http
        .client
        .get(&url)
        .bearer_auth(http.token)
        .send()
        .await
        .map_err(|e: reqwest::Error| AppError::GoogleDriveError(error_text(&e).into()))?;
    let resp = check_drive_response(resp, "list_children").await?;
    let page: FileListResponse = resp.json().await.map_err(|e: reqwest::Error| {
        AppError::GoogleDriveError(ErrorDetail::with_diagnostic(
            "error-detail-server-response-invalid",
            format!("JSON parse error: {}", error_text(&e)),
        ))
    })?;

    let items: Vec<FileItem> = page.files.iter().map(|f| f.to_file_item()).collect();
    Ok((items, page.next_page_token))
}

// ─── CloudProvider implementation ────────────────────────────────────────────

/// The provider that implements the points specific to Google Drive.
///
/// Google Drive is a flat-id kind (`gdrive://{id}`, root `"root"`), and the id alone tells a file
/// from a folder (`mimeType == FOLDER_MIME`), so a single `/files/{id}` endpoint is enough to
/// fetch an item. It has points specific to it that differ from Box: paging by the nextPageToken
/// cursor, the multiple-parents model for move (`addParents` / `removeParents` PATCH), and `size`
/// being a JSON string (it is missing for folders. It is also returned for native formats, but it
/// is not the amount of body bytes · #1868. See [`DriveFile::size`]). These are hidden inside the
/// provider, and the common body (the count loop, all-page collection, the trait bridge) is
/// handled by [`RestCloudFileSystem`].
pub struct GoogleDriveProvider {
    /// A memo of ancestor id → (display name, id of the direct parent) (#1778).
    ///
    /// `resolve_virtual_path` fires `files.get` one level at a time up to the root, so **if items
    /// in the same folder cannot share their ancestors, the round trips scale as count × depth**.
    /// The cross-cutting aggregation of tags requests a completion for each item, so without this
    /// the perceived time of one listing changes by an order of magnitude.
    ///
    /// What is remembered is **the ancestor folders only**; the item that was the origin of the
    /// completion itself is not put in (it is used only once, and there is no point in dragging
    /// along a file rename).
    ancestors: RwLock<HashMap<String, CachedAncestor>>,
    /// The **real id** of the root folder of this account (#1778). It does not change per account,
    /// so no lifetime is attached. `None` if it could not be fetched.
    real_root: RwLock<Option<String>>,
    /// The format chosen when exporting native formats (#1885).
    ///
    /// **It holds the resolved value, not the setting itself** (the same shape as #1375 / #1502).
    /// Its being here means that the two routes, copy (`copy_one_item`) and external D&D
    /// (collecting descriptors), see the same choice — both call `export_plan`, so no wiring to
    /// carry the setting per route is needed.
    ///
    /// It is plugged in with [`set_export_formats`](Self::set_export_formats) just once right after
    /// construction. If left unset, it runs on [`GoogleExportFormats::default`] = the fixed values
    /// of #1874.
    export_formats: ExportFormatCell,
}

/// A memo of one ancestor. `fetched` is used to judge [`ANCESTOR_CACHE_TTL`].
#[derive(Clone)]
struct CachedAncestor {
    name: String,
    /// The id of the direct parent. `None` for the root (which has no parent).
    parent: Option<String>,
    fetched: Instant,
}

impl GoogleDriveProvider {
    /// Plugs in the shared cell of export formats (#1885). Call it **just once right after
    /// construction**.
    ///
    /// Later setting changes are made on the cell side (`ExportFormatCell::set`), so there is no
    /// need to call this again — to reach a live FS instance, sharing the cell is the only way.
    pub fn set_export_formats(&mut self, formats: ExportFormatCell) {
        self.export_formats = formats;
    }

    /// One level of the ancestor-chain completion — looks up the name and the direct parent with
    /// `files.get` (#1778).
    ///
    /// When `cacheable` is true, [`ancestors`](Self::ancestors) is consulted first, and the looked-up
    /// result is remembered if it is not there. It is called with false for **the item that was the
    /// origin of the completion itself**, which is used only once, and remembering it would only
    /// drag along a file rename.
    ///
    /// With the multiple-parents model (Drive can place one item in several folders), **the first
    /// parent** is taken. Only one location can be shown, so one of them has to be chosen.
    fn fetch_ancestor(
        &self,
        fs: &RestCloudFileSystem<Self>,
        id: &str,
        cacheable: bool,
    ) -> Option<CachedAncestor> {
        if cacheable && let Some(hit) = self.cached_ancestor(id) {
            return Some(hit);
        }
        let file = block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            fetch_drive_file(&http, id, ANCESTOR_FIELDS).await
        })
        .ok()
        .and_then(|r| r.ok())?;

        let entry = CachedAncestor {
            name: file.name,
            parent: file.parents.into_iter().next(),
            fetched: Instant::now(),
        };
        if cacheable && let Ok(mut cache) = self.ancestors.write() {
            cache.insert(id.to_string(), entry.clone());
        }
        Some(entry)
    }

    /// Returns only the memos within their lifetime. An expired entry is overwritten by the next
    /// fetch, so it is not removed here (so that this can stay under the read lock).
    fn cached_ancestor(&self, id: &str) -> Option<CachedAncestor> {
        let cache = self.ancestors.read().ok()?;
        let hit = cache.get(id)?;
        (hit.fetched.elapsed() < ANCESTOR_CACHE_TTL).then(|| hit.clone())
    }

    /// If the **level without a parent** reached by walking up is the root of this account, aligns
    /// its spelling with the app side (#1778). `chain` is received in walk-up order (the last is
    /// the topmost level) and rewritten in place.
    ///
    /// # Why it is needed
    ///
    /// The `parents` of Drive returns not the `root` alias but **the real id of the root**, so
    /// if it were put in as it is, the head would be `(0AJ…, "マイドライブ")` (Drive's own name
    /// for My Drive, in Japanese). Yet the head of the same place reached by descending from the
    /// tree is `("root", "Google Drive")` — **the same place gets two spellings**, and the
    /// address bar, the breadcrumbs and the "location" column disagree depending on the route (the
    /// same shape as #1779).
    ///
    /// The real id of the root is learned with one round trip of `files.get?fileId=root` and does
    /// not change per account, so once it is looked up it is not needed again. **If it cannot be
    /// looked up, nothing is done** — the spelling then is the name Drive itself gives, which is at
    /// least not a lie.
    fn normalize_root_segment(
        &self,
        fs: &RestCloudFileSystem<Self>,
        chain: &mut [(String, String)],
    ) {
        let Some((top_id, top_name)) = chain.last_mut() else {
            return;
        };
        let Some(real_root) = self.real_root_id(fs) else {
            return;
        };
        if *top_id == real_root {
            *top_id = ROOT_ID.to_string();
            *top_name = "Google Drive".to_string();
        }
    }

    /// The real id of the root folder of this account. `None` if it cannot be obtained.
    fn real_root_id(&self, fs: &RestCloudFileSystem<Self>) -> Option<String> {
        if let Ok(cached) = self.real_root.read()
            && let Some(id) = cached.as_ref()
        {
            return Some(id.clone());
        }
        let file = block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            fetch_drive_file(&http, ROOT_ID, "id,name,mimeType").await
        })
        .ok()
        .and_then(|r| r.ok())?;
        if let Ok(mut slot) = self.real_root.write() {
            *slot = Some(file.id.clone());
        }
        Some(file.id)
    }
}

impl CloudProvider for GoogleDriveProvider {
    fn create() -> Self {
        GoogleDriveProvider {
            ancestors: RwLock::new(HashMap::new()),
            real_root: RwLock::new(None),
            export_formats: ExportFormatCell::default(),
        }
    }

    fn base_url(&self) -> String {
        BASE_URL.to_string()
    }

    // ─── Read operations ──────────────────────────────────────────────────

    /// **Makes it possible to descend under a shortcut to a folder** (#1869).
    ///
    /// A shortcut has no children, so a `q` with its id as the parent returns 200 + an empty list
    /// — `'{id}' in parents` is not an error (the same even for a nonexistent id). That is,
    /// **an empty page means both an "empty folder" and a "shortcut"**, so only when it is empty is
    /// one request made to check, and if it is a shortcut the enumeration is retried on the target.
    ///
    /// The trigger is placed on "if it was empty" so as **not to add a single round trip to the
    /// normal route**. Whether the parent is a shortcut cannot be known by the side that hands over
    /// that id (tab restore, pins, argv, hierarchy-reproducing copy), so nothing is fired until it
    /// becomes clear here. No memo (cache) is kept because the contents of a folder are a value
    /// that changes from outside, so **"it was not empty a moment ago" cannot be used as grounds**.
    /// The only addition is one round trip when entering an empty folder.
    ///
    /// The second page onward (where `cursor` is present) is not checked. The fact that a
    /// continuation page is returned already establishes that the first page was not empty = it is
    /// not a shortcut.
    async fn list_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent: &'a Path,
        cursor: Option<String>,
    ) -> Result<(Vec<FileItem>, Option<String>), AppError> {
        let requested = extract_file_id(parent);
        // For a continuation, take out of the cursor the parent id that the first page actually used
        // ([`CURSOR_SEP`]).
        let (folder_id, token) = match cursor {
            Some(c) => match c.split_once(CURSOR_SEP) {
                Some((id, token)) => (id.to_string(), Some(token.to_string())),
                None => (requested.clone(), Some(c)),
            },
            None => (requested, None),
        };
        let first_page = token.is_none();
        let (items, next) = list_children_page(http, &folder_id, token).await?;
        if first_page
            && items.is_empty()
            && let Some(target) = shortcut_target(http, &folder_id).await
        {
            let (items, next) = list_children_page(http, &target, None).await?;
            return Ok((items, encode_cursor(&target, next)));
        }
        Ok((items, encode_cursor(&folder_id, next)))
    }

    // ─── Server-side search (#1301) is not taken on ──────────────────────
    //
    // Google Drive alone leaves [`CloudProvider::supports_search`] at its default (`false`) and
    // leaves `search://` to the recursive scan as before. There are two reasons, **both settled by
    // measurement**:
    //
    // 1. **The subtree cannot be limited.** The `'{id}' in parents` of `q` covers only the direct
    //    children, and there is no way to write a filter for the whole subtree. Walking the
    //    ancestors of every hit would make it exact, but that cancels the purpose of "using the
    //    search API to be faster".
    // 2. **Even from the root, it spreads outside the base.** It was thought that "no limit is
    //    needed for the whole of My Drive", but the `user` corpus that `files.list` looks at by
    //    default is "the files the user can access", and it includes shared items that are not in
    //    My Drive (Shared with me). Both the normal enumeration and the recursive scan follow
    //    `'root' in parents` and see only what is under My Drive, so only the server-side search
    //    would return items outside the base (confirmed in-app: one shared file appeared in the
    //    results).
    //
    // The narrowing for 2 did not work with either of the following:
    //
    // - `sharedWithMe = false` in `q` → **400 Bad Request**. The documentation says `=` / `!=` are
    //   supported, but they are actually not accepted.
    // - `'me' in owners` in `q` → it returns 200 and the shared files drop out, but it does **not
    //   exactly match** "under My Drive". A file owned by someone else and added to My Drive drops
    //   out conversely, and an inconsistency with the scan arises in the other direction.
    //
    // Declaring support with a narrowing that cannot be guaranteed would make a "fast but
    // untrustworthy search". The recursive scan of #652 is slow but does not return anything outside
    // the base. Here correctness is chosen. The content search (`content:`) accordingly stays
    // unsupported too (`CloudSearchBackend` notifies of it).

    /// **Maps an item in the trash to [`AppError::PathNotFound`]** (#2165). `GET /files/{id}`
    /// returns 200 even for an item that is in the trash, but the listing
    /// ([`list_children_page`]) and the name matching ([`find_existing`](Self::find_existing))
    /// filter with `trashed = false`, so if only this place answered "exists", the tags of an item
    /// that disappeared from the listing would not be cleaned up (`try_exists`), and the
    /// disappearance check of the displayed folder (`try_exists` → `fs_path_presence`, #1310 /
    /// #2164) would also fall to "exists". It is a second "does not exist" alongside 404, aligning
    /// with the same boundary as Box (an item in the trash is 404).
    ///
    /// A descendant whose parent folder was trashed is also returned with `trashed` true, so this
    /// one request is enough.
    async fn get_metadata<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<FileItem, AppError> {
        let file_id = extract_file_id(path);
        let file = fetch_drive_file(http, &file_id, FIELDS).await?;
        if file.trashed {
            return Err(AppError::PathNotFound(format!("gdrive://{file_id}")));
        }
        Ok(file.to_file_item())
    }

    // ─── Write operations ─────────────────────────────────────────────────

    /// **The name is not split back out** (#1855). Drive allows `/` and `\` in an item name, so if
    /// the parent and the name were read with `Path::file_name()` / `Path::parent()` from the
    /// concatenated spelling, `a/b` would split into the name `b` and the parent `{PARENT_ID}/a`
    /// (a nonexistent id) and give a 404. As [`create_file`](Self::create_file) of the same provider
    /// has done from the start, the parent id is taken from `parent_path` and the name from `name`.
    ///
    /// **The empty-name guard looks like a duplicate of the gate of
    /// [`WritableFileSystem::create_dir`] (#1871), but the window it protects is different.**
    /// `RestCloudFileSystem::copy_tree` calls this `create_dir` **directly** to create a container,
    /// so the gate of the FS layer does not reach it.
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
            "mimeType": FOLDER_MIME,
            "parents": [parent_id],
        });
        let resp = http
            .client
            .post(format!("{}/files", http.base_url))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(error_text(&e).into()))?;
        let resp = check_drive_response(resp, "create_dir").await?;
        let file: DriveFile = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                format!("JSON parse error: {}", error_text(&e)),
            ))
        })?;
        // Return the newly assigned real id (used as the parent of a cross-FS copy).
        Ok(PathBuf::from(file.id))
    }

    async fn create_file<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        base_name: &'a str,
    ) -> Result<PathBuf, AppError> {
        let parent_id = extract_file_id(parent_path);
        let body = serde_json::json!({
            "name": base_name,
            "parents": [parent_id],
        });
        let resp = http
            .client
            .post(format!("{}/files", http.base_url))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(error_text(&e).into()))?;
        let resp = check_drive_response(resp, "create_file").await?;
        let file: DriveFile = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                format!("JSON parse error: {}", error_text(&e)),
            ))
        })?;
        Ok(PathBuf::from(file.id))
    }

    async fn rename<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        target: &'a Path,
        new_name: &'a str,
        modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(target);
        let mut body = serde_json::json!({ "name": new_name });
        // **A PATCH carrying `name` advances the modified time**, so the value from before the
        // rename is put in the same body to cancel it (#1845. Measurement 2026-08-23: a PATCH of
        // only `{"name":...}` made `modifiedTime` the current time, and adding `modifiedTime`
        // preserved it. The same for files and folders). Firing `update_modified_time` after the
        // rename gives the same result, but adds one round trip.
        if let Some(rfc3339) = modified.and_then(to_drive_time) {
            body["modifiedTime"] = serde_json::Value::String(rfc3339);
        }
        let resp = http
            .client
            .patch(format!("{}/files/{}", http.base_url, file_id))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(error_text(&e).into()))?;
        check_drive_response(resp, "rename").await?;
        Ok(())
    }

    /// `DELETE /files/{id}` permanently deletes without going through the trash (#862). `delete_one`
    /// is for permanent deletion, and normal deletion is `trash_one` (#2712).
    fn deletes_permanently(&self) -> bool {
        true
    }

    fn trashes_restorably(&self) -> bool {
        true
    }

    async fn trash_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<Option<PathBuf>, AppError> {
        // The ID does not change, so the input path serves as the key as it is.
        set_trashed(http, path, true)
            .await
            .map(|()| Some(path.to_path_buf()))
    }

    async fn untrash_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        _src: &'a Path,
        trash: &'a Path,
        _cancel: Option<&'a AtomicBool>,
    ) -> Result<(), AppError> {
        set_trashed(http, trash, false).await
    }

    // `remove_empty_dir` (#2029) is not implemented. Deletion in this API removes everything
    // underneath too, so it cannot satisfy "fails if not empty".
    async fn delete_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(path);
        let resp = http
            .client
            .delete(format!("{}/files/{}", http.base_url, file_id))
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(error_text(&e).into()))?;
        check_drive_response(resp, "delete").await?;
        Ok(())
    }

    async fn copy_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(src);
        let parent_id = extract_file_id(dest_parent);
        let mut body = serde_json::json!({ "parents": [parent_id] });
        if let Some(name) = new_name {
            body["name"] = serde_json::Value::String(name.to_string());
        }
        // Put the source's modified time in the same request as the copy (#1835). The body of
        // `files.copy` is a File resource and `modifiedTime` is a writable field; if it is not
        // specified, Drive puts in the copy time. **Measured with a real account** (2026-08-23): the
        // supplied `2001-02-03T04:05:06Z` was set on the copy as it was, and the control without it
        // got the copy time. Firing `update_modified_time` after the copy gives the same result, but
        // adds one round trip, so it is not adopted.
        //
        // It does not reach folders ([`copies_folders`](Self::copies_folders) is false, so the common
        // layer replaces it with creating a container + copying what is underneath. #1844).
        if let Some(rfc3339) = modified.and_then(to_drive_time) {
            body["modifiedTime"] = serde_json::Value::String(rfc3339);
        }
        let resp = http
            .client
            .post(format!("{}/files/{}/copy", http.base_url, file_id))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(error_text(&e).into()))?;
        check_drive_response(resp, "copy_item").await?;
        Ok(())
    }

    /// **`files.copy` does not accept folders**, so the common layer is asked to reproduce the
    /// hierarchy (#1844).
    ///
    /// Measurement 2026-08-23 (real account): `POST /files/{folderId}/copy` returns
    /// `403 {"errors":[{"reason":"cannotCopyFile"}]}`. The `/folders/{id}/copy` of Box and the
    /// `files/copy_v2` of Dropbox accept it, so this is specific to Google Drive.
    ///
    /// **Move is a different matter** — the parent-swapping PATCH of [`move_one`](Self::move_one)
    /// also works on folders (measured), so nothing is changed there.
    fn copies_folders(&self) -> bool {
        false
    }

    async fn move_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(src);
        let dest_id = extract_file_id(dest_parent);

        // Multiple-parents model: GET the current parents, detach all of them with
        // `removeParents` and attach the destination with `addParents` (a point specific to
        // Google Drive, unlike the single-parent swap of Box).
        let url = format!("{}/files/{}?fields=parents", http.base_url, file_id);
        let meta_resp = http
            .client
            .get(&url)
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(error_text(&e).into()))?;
        let meta_resp = check_drive_response(meta_resp, "move: get parents").await?;
        let meta: serde_json::Value = meta_resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                format!("JSON parse error: {}", error_text(&e)),
            ))
        })?;
        let current_parents = meta["parents"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();

        let move_url = format!(
            "{}/files/{}?addParents={}&removeParents={}&fields=id",
            http.base_url,
            file_id,
            urlencoding::encode(&dest_id),
            urlencoding::encode(&current_parents),
        );
        let mut req = http.client.patch(&move_url).bearer_auth(http.token);
        // The alternative name for "keep both" (#801) is put in the body of the same PATCH to finish
        // in one round trip. When there is no alternative name, no body is attached (the request
        // stays as before).
        if let Some(name) = new_name {
            let mut body = serde_json::json!({ "name": name });
            // **A PATCH carrying a name advances the modified time** (measurement 2026-08-23: it is
            // preserved with just the parent swap, but adding `name` makes it the current time). It
            // was also measured that putting `modifiedTime` in the same body preserves it without
            // adding a round trip (#1835).
            if let Some(rfc3339) = modified.and_then(to_drive_time) {
                body["modifiedTime"] = serde_json::Value::String(rfc3339);
            }
            req = req.json(&body);
        }
        let resp = req
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(error_text(&e).into()))?;
        check_drive_response(resp, "move").await?;
        Ok(())
    }

    /// It is a flat-id kind, so a synthesized path does not become a valid id. The item is looked up
    /// with a query that filters the direct children of the parent folder by name (the same means as
    /// `resolve_existing` · #1153).
    ///
    /// Google Drive **allows the same name within one folder**, so unless it is detected here, a
    /// collision is not even an error and two items of the same name are silently created.
    ///
    /// # The literal escaping goes to [`escape_drive_literal`] (#1855)
    ///
    /// Only this place crushed the single quotes by hand, and **backslashes passed straight
    /// through**. Drive reads `\` as the escape character in a string literal of `q`, so `x\y`
    /// became `name = 'x\y'` and `\y` was an invalid escape, giving **400 Invalid Value**
    /// (measurement 2026-08-25, real account). Having `\` in a name is a property of this FS itself
    /// (#1855), so reaching it is nothing special — it shows up on **the first attempt to copy a
    /// folder with such a name**. `list_page` had used this function from the start, and only one
    /// side had been split off.
    async fn find_existing<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        dir: &'a Path,
        name: &'a str,
    ) -> Result<Option<FileItem>, AppError> {
        find_named(http, dir, name, "").await
    }

    async fn update_modified_time<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
        mtime: SystemTime,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(path);
        let rfc3339 = to_drive_time(mtime).ok_or_else(|| {
            AppError::InvalidPath(ErrorDetail::key("error-detail-invalid-timestamp"))
        })?;
        let body = serde_json::json!({ "modifiedTime": rfc3339 });
        let resp = http
            .client
            .patch(format!("{}/files/{}", http.base_url, file_id))
            .bearer_auth(http.token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(error_text(&e).into()))?;
        check_drive_response(resp, "update_modified_time").await?;
        Ok(())
    }

    // ─── I/O ──────────────────────────────────────────────────────────────

    fn open_read(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        super::reader::open_read(http, path)
    }

    /// Builds the export plan from the subkind that the listing carried (the slot of #1873) (#1874 /
    /// #1885).
    ///
    /// **It does not look up `mimeType` again.** The kind cannot be told from `gdrive://{id}`, but
    /// [`DriveFile::to_file_item`] has already put it in by looking at `effective_mime` (the
    /// target's for a shortcut). Firing `files.get` here would add a round trip **even for each
    /// ordinary file that is not a target of conversion**.
    ///
    /// The format is read from [`export_formats`](Self::export_formats) (#1885). It does not look up
    /// the setting but only reads the resolved value, so even when called for every item the real
    /// cost is a single lock acquisition.
    ///
    /// [`DriveFile::to_file_item`]: super::models::DriveFile::to_file_item
    fn export_plan(&self, name: &str, subkind: Option<ItemSubkind>) -> Option<ExportPlan> {
        match subkind {
            Some(ItemSubkind::GoogleNative(kind)) => {
                Some(kind.plan(name, self.export_formats.get()))
            }
            _ => None,
        }
    }

    fn open_export(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
        plan: &ExportPlan,
        cancelled: &dyn Fn() -> bool,
        fresh_token: &crate::infrastructure::rest_cloud_filesystem::FreshToken,
    ) -> Result<(Box<dyn Read + Send>, Option<u64>), AppError> {
        super::reader::open_export(http, path, plan, cancelled, fresh_token)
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

    // ─── Policy hooks (flat-id kinds) ─────────────────────────────────────

    /// Google Drive lets names that differ only in case (let alone exactly identical names) coexist
    /// within the same folder, so name identity **distinguishes case** (#1153 / #970). This matches
    /// the fact that the `name = '...'` query of `find_existing` distinguishes case — making it
    /// case-insensitive here would loosen only the free-name check and disagree with the detection.
    fn name_equivalence(&self) -> crate::domain::file_system::NameEquivalence {
        crate::domain::file_system::NameEquivalence::Exact
    }

    /// The sameness check is done by id. `gdrive://{id}` and bare ids (via navigation) are mixed, so
    /// a string comparison of paths would miss the same item (#1153).
    fn is_same_item(&self, a: &Path, b: &Path) -> bool {
        extract_file_id(a) == extract_file_id(b)
    }

    fn item_name(&self, path: &Path, names: Option<&[String]>, index: usize) -> String {
        // It is a flat id, so the real name uses the `names[index]` that was carried around (the id
        // if there is none, #467).
        display_name_at(names, index, &extract_file_id(path))
    }

    fn duplicate_parent<'a>(&self, _src: &'a Path, dest_dir: &'a Path) -> &'a Path {
        // With a flat-id path, `src.parent()` cannot lead to the duplicate's destination, so the
        // destination folder (`dest_dir`) that the caller passes is used as the parent id as it is.
        dest_dir
    }

    /// Google Drive is ID-based and allows the same name, so even when the same name exists,
    /// `create_file` (`POST /files`) **creates a new item with a different id** and returns its
    /// handle, leaving the existing one unchanged (measurement 2026-10-13: POSTing twice with the
    /// same name → both 200 with different ids). It is on the (b) side of the contract (a new item
    /// distinct from the existing one). #2627.
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    fn requires_create_before_write(&self) -> bool {
        // Google Drive must obtain the real id with `create_file` before writing the file body.
        true
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        // Google Drive supports PATCHing modifiedTime (not the creation/access times, #939).
        crate::domain::file_system::TimestampSupport::ModifiedOnly
    }

    fn resolve_existing(
        &self,
        fs: &RestCloudFileSystem<Self>,
        dir: &Path,
        name: &str,
    ) -> Result<Option<PathBuf>, AppError> {
        // A synthesized path does not become a valid id and `exists` is always false, so the item of
        // the same name directly under the parent folder is looked up with a name-filter query, and
        // its **real id** is returned. To keep the means of judgment single, the lookup itself is
        // left to the async `find_existing`, and this is its synchronous wrapper (#1153). The
        // requested fields grow from `files(id)` to the same [`FIELDS`] as the listing, but the
        // response can be deserialized as a `DriveFile` as it is (with `files(id)` alone, name /
        // mimeType were missing and deserialization failed).
        block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            Ok(self
                .find_existing(&http, dir, name)
                .await?
                .map(|i| PathBuf::from(extract_file_id(&i.path))))
        })?
    }

    /// Drive lets a file and a folder share a name, and [`find_existing`](Self::find_existing) asks
    /// for one match only.
    fn resolve_existing_file(
        &self,
        fs: &RestCloudFileSystem<Self>,
        dir: &Path,
        name: &str,
    ) -> Result<Option<PathBuf>, AppError> {
        block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            let filter = format!(" and mimeType != '{FOLDER_MIME}'");
            Ok(find_named(&http, dir, name, &filter)
                .await?
                .map(|i| PathBuf::from(extract_file_id(&i.path))))
        })?
    }

    /// Completes a single-segment Google Drive path (typed directly in the address bar, the key
    /// under which tags are attached) with **the ancestor chain up to the root** (#1778).
    ///
    /// # One round trip per level
    ///
    /// The `parents` of `files.get` returns **only the id** of the direct parent, so getting the
    /// names requires looking up once more for every level (this is where it differs from Box,
    /// where `path_collection` returns all levels in one response). The ancestors are shared via
    /// [`GoogleDriveProvider::ancestors`], so for items in the same folder it drops to effectively
    /// one round trip.
    ///
    /// # If it does not line up, the input is returned as it is
    ///
    /// Even if a `files.get` midway fails, the chain up to that point is not returned. **A partial
    /// absolute location is self-consistent** — the matching of the "location" column
    /// (`tag_aggregate_filesystem::item_location_of`) merely compares the display built by walking
    /// up against the address bar, so even a chain whose head is missing matches, and a location
    /// with the upper levels gone is shown on the screen as it is.
    ///
    /// When a level with no parent at all is reached, it is regarded there as a **complete chain**.
    /// If that is the root of the account, the spelling is aligned to `("root", "Google Drive")`
    /// ([`normalize_root_segment`]), and if it is an orphan of "Shared with me" it is returned as it
    /// is (the latter is a single level by itself, so no location is shown — which is correct,
    /// since there is no real place for it to sit).
    ///
    /// [`normalize_root_segment`]: GoogleDriveProvider::normalize_root_segment
    fn resolve_virtual_path(
        &self,
        fs: &RestCloudFileSystem<Self>,
        path: VirtualPath,
    ) -> VirtualPath {
        let VirtualPath::GoogleDrive { ref segments } = path else {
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

        let item = match self.fetch_ancestor(fs, &item_id, false) {
            Some(item) => item,
            None => return path,
        };
        let mut chain = vec![(item_id, item.name)];
        let mut next = item.parent;

        for _ in 0..MAX_ANCESTOR_HOPS {
            let Some(parent_id) = next else {
                // Reached a level with no parent = the root or an orphan of "Shared with me". For the
                // former, align the spelling.
                self.normalize_root_segment(fs, &mut chain);
                chain.reverse();
                return VirtualPath::GoogleDrive { segments: chain };
            };
            // `root` is a spelling that Drive accepts as an alias. When we get here, close the chain
            // with the app-side display name (the same `Google Drive` as the tree and the address
            // bar) without looking up the actual item.
            if parent_id == ROOT_ID {
                chain.push((ROOT_ID.to_string(), "Google Drive".to_string()));
                chain.reverse();
                return VirtualPath::GoogleDrive { segments: chain };
            }
            let Some(ancestor) = self.fetch_ancestor(fs, &parent_id, true) else {
                return path;
            };
            chain.push((parent_id, ancestor.name));
            next = ancestor.parent;
        }
        // Hit the limit = the chain is not closed. Do not return a partial one.
        path
    }

    /// Returns the `webViewLink` of `files.get` (the canonical URL for browsers issued by Google)
    /// (#858).
    ///
    /// One could also synthesize `https://drive.google.com/open?id={id}` from the ID (the clipboard
    /// copy's [`crate::domain::cloud_web_url::google_drive_web_url`] does so), but that is a
    /// best-effort that does not allow an API round trip. The execution route can afford one round
    /// trip, so it uses `webViewLink`, which returns the correct editor URL for each document kind.
    /// **Shortcuts change nothing either** (#1869). Measurement 2026-08-26 (real account): the
    /// `files.get` of a shortcut returns `webViewLink`, and its value is
    /// `https://drive.google.com/file/d/{shortcut's id}/view?usp=drivesdk` — that is, it points to
    /// **the shortcut itself, not the target**. An arm that falls back to the target on the
    /// assumption that it is not returned was about to be written, but **that arm is unreachable**,
    /// and the grounds "Drive redirects to the target" had not been measured either, so it is not
    /// placed.
    fn browser_url(&self, fs: &RestCloudFileSystem<Self>, path: &Path) -> Result<String, AppError> {
        let file_id = extract_file_id(path);
        let file = block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            fetch_drive_file(&http, &file_id, FIELDS_WITH_WEB_VIEW_LINK).await
        })??;

        file.web_view_link.ok_or_else(|| {
            AppError::GoogleDriveError(ErrorDetail::key("error-detail-cloud-no-web-url"))
        })
    }
}
