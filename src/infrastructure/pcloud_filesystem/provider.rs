use super::models::{
    FileLink, IdKind, MetadataResponse, PCloudEntry, ROOT_DISPLAY_NAME, ROOT_ID, UploadResponse,
    extract_id, format_id, item_path, parse_id,
};
use crate::application::auth_service::AuthService;
use crate::domain::auth::PCLOUD_API_HOSTS;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{EmptyDirRemoval, FileItem, NameEquivalence, TimestampSupport};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::{check_rest_response, display_name_at};
use crate::infrastructure::http_client::{error_text, json_error_text};
use crate::infrastructure::rest_cloud_filesystem::{CloudHttp, CloudProvider, RestCloudFileSystem};
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

/// Invalid token. **A correct token sent to a host of the wrong region also returns the same
/// value** (measurement 2026-10-20).
const RESULT_INVALID_TOKEN: i64 = 2094;
/// Log in required (no token / the token has expired).
const RESULT_LOGIN_REQUIRED: i64 = 1000;
/// "Revoked 'access_token' provided, you need to re-authorize the application." — what a token
/// whose app access the user revoked gets (measured 2026-11-22, #3187; not 2094).
const RESULT_REVOKED_TOKEN: i64 = 2095;
/// File not found.
const RESULT_FILE_NOT_FOUND: i64 = 2009;
/// Directory does not exist.
const RESULT_DIR_NOT_FOUND: i64 = 2005;
/// File or folder already exists (rename, move and copy with `noover=1`, and `createfolder`).
const RESULT_ALREADY_EXISTS: i64 = 2004;

/// The upper limit of the depth to which `resolve_virtual_path` follows ancestors (insurance
/// against cycles and abnormal responses).
const MAX_ANCESTOR_DEPTH: usize = 128;

/// Whether an authentication failure may only mean that the token was sent to the other region
/// (2094 is measured to; 1000 is treated alike): the region resolution then tries the next host.
/// A revoked token (2095) is refused outright, whichever host answers it (#3187 review): trying
/// the next host would let that host's network error replace the refusal, and the dead session
/// would stay.
fn may_be_wrong_region(result: i64) -> bool {
    result == RESULT_INVALID_TOKEN || result == RESULT_LOGIN_REQUIRED
}

/// Whether the `result` of a pCloud API response is an authentication failure.
fn is_auth_error(result: i64) -> bool {
    matches!(
        result,
        RESULT_INVALID_TOKEN | RESULT_LOGIN_REQUIRED | RESULT_REVOKED_TOKEN
    )
}

/// Builds an `AppError` from the `result` (0 = success) and `error` of the response body.
/// **Consolidated into one function.**
///
/// pCloud returns HTTP 200 even on failure, so the decision is made here rather than from the HTTP
/// status.
///
/// - 2094 / 1000 / 2095 → [`AppError::Unauthorized`]
/// - 2009 / 2005 → [`AppError::PathNotFound`] (`subject` is the `pcloud://…` spelling)
/// - 2004 → [`AppError::AlreadyExists`]. This matches Box's `item_name_in_use` (409) and Dropbox's
///   `path/conflict`, which are both mapped to the same `AlreadyExists` for the creation kinds
///   (#2627). The caller replaces the string it carries with the **conflicting name** through
///   [`conflict_named`].
/// - 2006 (`deletefolder` of a non-empty folder) is not mapped here and becomes
///   [`AppError::PCloudError`]. Box's `remove_empty_dir` likewise does not turn 409
///   `folder_not_empty` into a dedicated `AppError` but returns it as the original error (see
///   `remove_empty_dir` in `box_filesystem/provider.rs`).
/// - Anything else → [`AppError::PCloudError`]
fn map_api_error(method: &str, result: i64, error: &str, subject: &str) -> AppError {
    match result {
        r if is_auth_error(r) => AppError::Unauthorized,
        RESULT_FILE_NOT_FOUND | RESULT_DIR_NOT_FOUND => AppError::PathNotFound(subject.to_string()),
        RESULT_ALREADY_EXISTS => AppError::AlreadyExists(subject.to_string()),
        _ => AppError::PCloudError(format!("{method}: {result} {error}").into()),
    }
}

/// Replaces the string carried by the `AlreadyExists` of a conflict (2004) with the **name** that
/// conflicted. Other errors are left as they are.
fn conflict_named(err: AppError, name: &str) -> AppError {
    match err {
        AppError::AlreadyExists(_) => AppError::AlreadyExists(name.to_string()),
        other => other,
    }
}

/// Converts a `SystemTime` to Unix seconds (as a string). `None` before 1970, which cannot be
/// represented.
fn unix_secs(t: SystemTime) -> Option<String> {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs().to_string())
}

/// The numeric part of a folder id (`d…` / `pcloud://d…`). `PathNotFound` if it is not a folder.
fn folder_number(path: &Path) -> Result<String, AppError> {
    let id = extract_id(path);
    match parse_id(&id) {
        Some((IdKind::Folder, n)) => Ok(n.to_string()),
        _ => Err(AppError::PathNotFound(
            item_path(&id).to_string_lossy().into_owned(),
        )),
    }
}

/// The kind and numeric part of an item id (both `d…` and `f…`). `PathNotFound` if it cannot be
/// interpreted.
fn item_kind_and_number(path: &Path) -> Result<(IdKind, String), AppError> {
    let id = extract_id(path);
    match parse_id(&id) {
        Some((kind, n)) => Ok((kind, n.to_string())),
        None => Err(AppError::PathNotFound(
            item_path(&id).to_string_lossy().into_owned(),
        )),
    }
}

/// Builds the query string (reqwest's `query` is outside the enabled features).
/// The body of a 0-byte upload (`multipart/form-data`, one empty file part) and its `Content-Type`.
///
/// **Sending a zero-length body with `PUT uploadfile` makes the server not respond for about 2
/// minutes** (the file is created afterwards; measured 2026-10-20, found when creating a new file
/// froze for 2 minutes during in-app verification). A `POST` with no body returns 200 immediately
/// but creates nothing. A multipart `POST` with an empty file part creates the file within 0.7
/// seconds, and `renameifexists`, overwriting a file of the same name (0 bytes, keeping the same
/// fileid) and UTF-8 names behave the same as with PUT (measurement). The name used is the
/// **`filename` of the file part**, and the `filename` in the query is ignored (measurement).
///
/// A `"` and line breaks in `filename` become `%22` / `%0D` / `%0A`, the same as HTML's multipart
/// encoding (so as not to break the delimiters; none of them appears in a Windows name).
pub(super) fn empty_upload_form(filename: &str) -> (String, Vec<u8>) {
    const BOUNDARY: &str = "nextfiler-pcloud-empty-upload";
    let escaped = filename
        .replace('"', "%22")
        .replace('\r', "%0D")
        .replace('\n', "%0A");
    let body = format!(
        "--{BOUNDARY}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"{escaped}\"\r\n\
         Content-Type: application/octet-stream\r\n\
         \r\n\
         \r\n\
         --{BOUNDARY}--\r\n"
    );
    (
        format!("multipart/form-data; boundary={BOUNDARY}"),
        body.into_bytes(),
    )
}

pub(super) fn build_url(base: &str, method: &str, params: &[(&str, &str)]) -> String {
    let query = params
        .iter()
        .map(|(k, v)| format!("{k}={}", urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{}/{}?{}", base.trim_end_matches('/'), method, query)
}

/// The HTTP check of a response (401 → `Unauthorized`, non-200 → `PCloudError`) and the JSON read.
/// The `result` of the body is not looked at (the caller looks at it with [`check_result`]).
pub(super) async fn read_json(
    resp: reqwest::Response,
    method: &str,
) -> Result<serde_json::Value, AppError> {
    let resp = check_rest_response(resp, |r, status| async move {
        let body = r
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read body: {})", error_text(&e)));
        AppError::PCloudError(ErrorDetail::with_diagnostic(
            "error-detail-server-operation-failed",
            format!("{method}: HTTP {status} - {body}"),
        ))
    })
    .await?;
    resp.json().await.map_err(|e: reqwest::Error| {
        AppError::PCloudError(ErrorDetail::with_diagnostic(
            "error-detail-server-response-invalid",
            format!("{method}: JSON parse error: {}", error_text(&e)),
        ))
    })
}

/// Reads the `result` of the response body. `None` if it is missing.
fn result_code(value: &serde_json::Value) -> Option<i64> {
    value.get("result").and_then(|r| r.as_i64())
}

/// Checks the response body by its `result` and returns it as is on success.
pub(super) fn check_result(
    method: &str,
    value: serde_json::Value,
    subject: &str,
) -> Result<serde_json::Value, AppError> {
    match result_code(&value) {
        Some(0) => Ok(value),
        Some(code) => {
            let error = value.get("error").and_then(|e| e.as_str()).unwrap_or("");
            Err(map_api_error(method, code, error, subject))
        }
        None => Err(AppError::PCloudError(ErrorDetail::with_diagnostic(
            "error-detail-server-response-invalid",
            format!("{method}: response has no result field"),
        ))),
    }
}

/// The pCloud provider.
///
/// **The region is not stored in the token.** For each account only one of `api.pcloud.com` (US)
/// and `eapi.pcloud.com` (EU) works, so the provider holds a list of candidate base URLs
/// ([`hosts`](Self::hosts)) and decides by sending the actual request to the candidates in turn.
/// The host that was decided is cached per token. Every API call goes through the single
/// [`api_call`](Self::api_call).
pub struct PCloudProvider {
    /// The candidate base URLs (by default [`PCLOUD_API_HOSTS`] with `https://` prepended).
    pub(super) hosts: Vec<String>,
    /// The resolved regions (token → base URL).
    resolved: RwLock<HashMap<String, String>>,
    /// Where a refused token is reported (#3187). `None` for a provider built without a service
    /// (`create()`, provider-level tests); `RestCloudFileSystem::new` plugs it in.
    auth: Option<Arc<AuthService>>,
}

impl PCloudProvider {
    /// Reports `token` as dead when `result` is [`AppError::Unauthorized`] (pCloud tokens have no
    /// refresh token, so a refusal cannot be recovered from) and returns `result` unchanged.
    fn report_refusal<T>(&self, token: &str, result: Result<T, AppError>) -> Result<T, AppError> {
        if matches!(result, Err(AppError::Unauthorized))
            && let Some(auth) = &self.auth
        {
            auth.reject_unrenewable(token);
        }
        result
    }

    /// The pin by `CloudHttp.base_url` (no pin if it is empty).
    fn pinned_base<'h>(&self, http: &'h CloudHttp<'_>) -> Option<&'h str> {
        (!http.base_url.is_empty()).then_some(http.base_url)
    }

    /// The base URL that became the destination of the request (the pin if there is one, otherwise
    /// the resolved cache).
    fn effective_base(&self, http: &CloudHttp<'_>) -> Option<String> {
        self.pinned_base(http)
            .map(str::to_string)
            .or_else(|| self.cached_base(http.token))
    }

    fn cached_base(&self, token: &str) -> Option<String> {
        self.resolved
            .read()
            .ok()
            .and_then(|map| map.get(token).cloned())
    }

    fn remember_base(&self, token: &str, base: &str) {
        if let Ok(mut map) = self.resolved.write() {
            map.insert(token.to_string(), base.to_string());
        }
    }

    /// Sends one request to `method` of `base` and returns the JSON of the body (the `result` is not
    /// looked at).
    ///
    /// If `put_body` is `Some` it is a `PUT` (for `uploadfile`; the body is raw bytes) and
    /// **`Content-Length` is set explicitly** — reqwest does not attach a length header to a
    /// zero-length body, and pCloud accepted 0 bytes with `Content-Length: 0` (measurement), so it
    /// is always set explicitly so as not to depend on differences between server implementations
    /// (#1077 / #1080). `None` is a `GET`.
    ///
    /// Only failures of HTTP itself (a dropped connection, non-200) become an `AppError` here. 401 is
    /// [`AppError::Unauthorized`].
    async fn send(
        &self,
        http: &CloudHttp<'_>,
        base: &str,
        method: &str,
        params: &[(&str, &str)],
        put_body: Option<&[u8]>,
        heavy: bool,
    ) -> Result<serde_json::Value, AppError> {
        let url = build_url(base, method, params);
        let request = match put_body {
            // A heavy operation (a recursive delete) may be worked on by the server for long
            // before it answers, so it goes without a `read_timeout` and is bounded as a whole
            // (#3184).
            None if heavy => http
                .transfer_client
                .get(url)
                .timeout(crate::infrastructure::http_client::HEAVY_OPERATION_TIMEOUT),
            None => http.client.get(url),
            // A 0-byte body is not sent with PUT (see [`empty_upload_form`]).
            Some([]) => {
                let filename = params
                    .iter()
                    .find(|(k, _)| *k == "filename")
                    .map(|(_, v)| *v)
                    .unwrap_or_default();
                let (content_type, form) = empty_upload_form(filename);
                http.client
                    .post(url)
                    .header(reqwest::header::CONTENT_TYPE, content_type)
                    .header(reqwest::header::CONTENT_LENGTH, form.len())
                    .body(form)
            }
            Some(bytes) => http
                .upload_client
                .put(url)
                .header(reqwest::header::CONTENT_LENGTH, bytes.len())
                .timeout(crate::infrastructure::http_client::upload_timeout(
                    bytes.len() as u64,
                ))
                .body(bytes.to_vec()),
        };
        let resp = request
            .bearer_auth(http.token)
            .send()
            .await
            .map_err(|e: reqwest::Error| {
                AppError::PCloudError(format!("{method}: {}", error_text(&e)).into())
            })?;
        read_json(resp, method).await
    }

    /// **The single entry point of every API call.** Region resolution and the mapping of errors
    /// are done here.
    ///
    /// - If the host of that token is already resolved, the request goes to **that host only**.
    ///   2094 / 1000 / 2095 is [`AppError::Unauthorized`] (no retry).
    /// - If it is unresolved, the candidates are tried in turn with **the actual request itself**,
    ///   and on an authentication failure that may mean a wrong region (2094 / 1000) the next
    ///   candidate is tried; a revoked token (2095) is a refusal at once. When anything
    ///   else comes back, that result is returned, and the candidate is cached **only on success**.
    ///   If every candidate fails authentication the result is [`AppError::Unauthorized`]. A wrong
    ///   region is rejected at the authentication stage and has no side effect, so this retry is
    ///   safe even for creation requests (measurement 2026-10-20).
    ///
    /// `subject` is the `pcloud://…` spelling to put in the not-found errors (2009 / 2005).
    async fn api_call(
        &self,
        http: &CloudHttp<'_>,
        method: &str,
        params: &[(&str, &str)],
        subject: &str,
    ) -> Result<serde_json::Value, AppError> {
        self.api_request(http, method, params, subject, None, false)
            .await
    }

    /// [`api_call`](Self::api_call) for an operation the server may work on for a long time
    /// before answering (`deletefolderrecursive`) (#3184).
    async fn api_call_heavy(
        &self,
        http: &CloudHttp<'_>,
        method: &str,
        params: &[(&str, &str)],
        subject: &str,
    ) -> Result<serde_json::Value, AppError> {
        self.api_request(http, method, params, subject, None, true)
            .await
    }

    /// The body of [`api_call`](Self::api_call). If `put_body` is `Some` it is a `PUT` (for small
    /// uploads; `create_file`). **Writes go through the same rule** — if region resolution were
    /// scattered, reads and writes would end up picking different hosts.
    ///
    /// An `Unauthorized` leaving here is the server's refusal (a wrong region is retried inside,
    /// and a cached host already accepted this token), so it is reported to the auth service
    /// (#3187).
    async fn api_request(
        &self,
        http: &CloudHttp<'_>,
        method: &str,
        params: &[(&str, &str)],
        subject: &str,
        put_body: Option<&[u8]>,
        heavy: bool,
    ) -> Result<serde_json::Value, AppError> {
        let result = self
            .api_request_inner(http, method, params, subject, put_body, heavy)
            .await;
        self.report_refusal(http.token, result)
    }

    async fn api_request_inner(
        &self,
        http: &CloudHttp<'_>,
        method: &str,
        params: &[(&str, &str)],
        subject: &str,
        put_body: Option<&[u8]>,
        heavy: bool,
    ) -> Result<serde_json::Value, AppError> {
        // If `CloudHttp.base_url` is not empty, **pin to that host** (region resolution is not
        // used). The product's `base_url()` is empty, so this normally has no effect; it is used as
        // a seam for tests (the common harness passes the URL of mockito).
        if let Some(base) = self.pinned_base(http) {
            let value = self
                .send(http, base, method, params, put_body, heavy)
                .await?;
            return check_result(method, value, subject);
        }
        if let Some(base) = self.cached_base(http.token) {
            let value = self
                .send(http, &base, method, params, put_body, heavy)
                .await?;
            return check_result(method, value, subject);
        }
        for base in &self.hosts {
            let value = self
                .send(http, base, method, params, put_body, heavy)
                .await?;
            if result_code(&value).is_some_and(may_be_wrong_region) {
                continue; // Wrong region (or a really invalid token) → the next candidate
            }
            // **Cache only on success.** "A wrong region is always 2094 at the authentication
            // stage" is a fact measured on a single account; if some method returned its argument
            // check (2001 and the like) before authentication, a failure response would pin to the
            // wrong region and 2094 would continue until the next sign-in. A failure is returned
            // without being cached, and the next call tries the candidates in turn again.
            if result_code(&value) == Some(0) {
                self.remember_base(http.token, base);
            }
            return check_result(method, value, subject);
        }
        Err(AppError::Unauthorized)
    }

    /// Reads the result of [`api_call`](Self::api_call) into a type.
    async fn call_as<T: DeserializeOwned>(
        &self,
        http: &CloudHttp<'_>,
        method: &str,
        params: &[(&str, &str)],
        subject: &str,
    ) -> Result<T, AppError> {
        let value = self.api_call(http, method, params, subject).await?;
        serde_json::from_value(value).map_err(|e| {
            AppError::PCloudError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                format!("{method}: JSON parse error: {}", json_error_text(&e)),
            ))
        })
    }

    /// The metadata of one entry (`listfolder` with `nofiles=1` for a folder, `stat` for a file).
    async fn entry_meta(&self, http: &CloudHttp<'_>, id: &str) -> Result<PCloudEntry, AppError> {
        let subject = item_path(id).to_string_lossy().into_owned();
        let Some((kind, number)) = parse_id(id) else {
            return Err(AppError::PathNotFound(subject));
        };
        let number = number.to_string();
        let resp: MetadataResponse = match kind {
            IdKind::Folder => {
                self.call_as(
                    http,
                    "listfolder",
                    &[
                        ("folderid", &number),
                        ("nofiles", "1"),
                        ("timeformat", "timestamp"),
                    ],
                    &subject,
                )
                .await?
            }
            IdKind::File => {
                self.call_as(
                    http,
                    "stat",
                    &[("fileid", &number), ("timeformat", "timestamp")],
                    &subject,
                )
                .await?
            }
        };
        Ok(resp.metadata)
    }

    /// The body of `resolve_virtual_path`: follows `parentfolderid` from `id` up to the root and
    /// builds a chain of `(id, display name)`.
    async fn ancestor_chain(
        &self,
        http: &CloudHttp<'_>,
        id: &str,
    ) -> Result<Vec<(String, String)>, AppError> {
        let item = self.entry_meta(http, id).await?;
        let mut chain = vec![(id.to_string(), item.name.clone())];
        let mut parent = item.parentfolderid;
        while let Some(parent_number) = parent {
            if parent_number == 0 {
                break;
            }
            if chain.len() > MAX_ANCESTOR_DEPTH {
                return Err(AppError::PCloudError(ErrorDetail::with_diagnostic(
                    "error-detail-server-response-invalid",
                    "ancestor chain is too deep",
                )));
            }
            let parent_id = format_id(IdKind::Folder, parent_number);
            let entry = self.entry_meta(http, &parent_id).await?;
            chain.push((parent_id, entry.name.clone()));
            parent = entry.parentfolderid;
        }
        if parent.is_none() {
            // A chain that does not reach the root is not built (an absolute path that starts midway
            // would be self-consistent).
            return Err(AppError::PCloudError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                "ancestor chain does not reach the root",
            )));
        }
        chain.push((ROOT_ID.to_string(), ROOT_DISPLAY_NAME.to_string()));
        chain.reverse();
        Ok(chain)
    }
}

impl CloudProvider for PCloudProvider {
    fn create() -> Self {
        Self {
            hosts: PCLOUD_API_HOSTS
                .iter()
                .map(|h| format!("https://{h}"))
                .collect(),
            resolved: RwLock::new(HashMap::new()),
            auth: None,
        }
    }

    fn attach_auth(&mut self, auth: &Arc<AuthService>) {
        self.auth = Some(Arc::clone(auth));
    }

    /// **Returns empty** (i.e. no pin). The region is decided per token by
    /// [`PCloudProvider::api_call`], so `CloudHttp.base_url` is not used in the product. Only when a
    /// non-empty value is passed does it pin to that host (a seam for tests).
    fn base_url(&self) -> String {
        String::new()
    }

    // ─── Read operations ──────────────────────────────────────────────────

    /// One `listfolder` returns every entry (**no paging**), so the cursor is always `None`.
    async fn list_page<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent: &'a Path,
        _cursor: Option<String>,
    ) -> Result<(Vec<FileItem>, Option<String>), AppError> {
        let id = extract_id(parent);
        let subject = item_path(&id).to_string_lossy().into_owned();
        let Some((IdKind::Folder, number)) = parse_id(&id) else {
            return Err(AppError::PathNotFound(subject));
        };
        let number = number.to_string();
        let resp: MetadataResponse = self
            .call_as(
                http,
                "listfolder",
                &[("folderid", &number), ("timeformat", "timestamp")],
                &subject,
            )
            .await?;
        let items = resp
            .metadata
            .contents
            .unwrap_or_default()
            .iter()
            .map(PCloudEntry::to_file_item)
            .collect();
        Ok((items, None))
    }

    async fn get_metadata<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<FileItem, AppError> {
        let id = extract_id(path);
        let entry = self.entry_meta(http, &id).await?;
        let mut item = entry.to_file_item();
        if id == ROOT_ID {
            // pCloud returns the name of the root as `"/"`. Align it to the spelling of the tree and
            // the address bar.
            item.name = ROOT_DISPLAY_NAME.to_string();
        }
        Ok(item)
    }

    // ─── Write operations ─────────────────────────────────────────────────
    //
    // Conflicts are **not left to the server; `noover=1` is always attached to stop at 2004**. In
    // measurement (2026-10-20) `renamefile` / `copyfile` **silently overwrite an existing item of
    // the same name** unless it is attached (`renamefile` only returns `deletedfileid` in the
    // response). `noover=1` is not in the documentation but takes effect in measurement.

    /// `createfolder` → the `pcloud://d<folderid>` of the new folder. 2004 (`AlreadyExists`) if a
    /// folder of the same name exists.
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
        let parent = folder_number(parent_path)?;
        let subject = item_path(&extract_id(parent_path))
            .to_string_lossy()
            .into_owned();
        let resp: MetadataResponse = self
            .call_as(
                http,
                "createfolder",
                &[("folderid", &parent), ("name", name)],
                &subject,
            )
            .await
            .map_err(|e| conflict_named(e, name))?;
        // Return the newly assigned actual id (used as the parent of a cross-FS copy).
        Ok(item_path(&resp.metadata.item_id()))
    }

    /// Creates an empty file. **Does not change an existing item** (`supports_exclusive_create`).
    ///
    /// `uploadfile` **overwrites keeping the same fileid** when a file of the same name exists, so
    /// using it as is would empty the existing file. With `renameifexists=1` it does not overwrite
    /// but creates a file under another name such as `a (2).txt` (the existing file is unchanged).
    /// If the returned name differs from the requested name an existing file was there, so the
    /// alias file that was created is deleted with `deletefile` and `AlreadyExists` is returned.
    async fn create_file<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        parent_path: &'a Path,
        base_name: &'a str,
    ) -> Result<PathBuf, AppError> {
        let parent = folder_number(parent_path)?;
        let subject = item_path(&extract_id(parent_path))
            .to_string_lossy()
            .into_owned();
        let value = self
            .api_request(
                http,
                "uploadfile",
                &[
                    ("folderid", &parent),
                    ("filename", base_name),
                    ("nopartial", "1"),
                    ("renameifexists", "1"),
                ],
                &subject,
                Some(&[][..]),
                false,
            )
            .await
            .map_err(|e| conflict_named(e, base_name))?;
        let resp: UploadResponse = serde_json::from_value(value).map_err(|e| {
            AppError::PCloudError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                format!("uploadfile: JSON parse error: {e}"),
            ))
        })?;
        let entry = resp.metadata.into_iter().next().ok_or_else(|| {
            AppError::PCloudError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                "uploadfile: empty metadata in response",
            ))
        })?;
        let id = entry.item_id();
        if entry.name != base_name {
            // An existing file of the same name was there. Clean up the alias file that was created
            // anyway and refuse without changing the existing one.
            if let Some((IdKind::File, number)) = parse_id(&id)
                && let Err(e) = self
                    .api_call(
                        http,
                        "deletefile",
                        &[("fileid", &number.to_string())],
                        &item_path(&id).to_string_lossy(),
                    )
                    .await
            {
                log::warn!("pCloud create_file: failed to remove the renamed leftover {id}: {e:?}");
            }
            return Err(AppError::AlreadyExists(base_name.to_string()));
        }
        Ok(item_path(&id))
    }

    /// Rename. `noover=1` is attached, so 2004 (`AlreadyExists`) if the name exists.
    ///
    /// `_modified`: whether `renamefile` / `renamefolder` moves the modification time has **not been
    /// measured**. On the assumption that merely changing the name does not move the time, it is
    /// not used here (if it did move, the time would have to be set again with
    /// `update_modified_time`, whose self-copy has the side effect of making created "now", so it
    /// is not added without a measurement).
    async fn rename<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        target: &'a Path,
        new_name: &'a str,
        _modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let (kind, number) = item_kind_and_number(target)?;
        let subject = item_path(&extract_id(target))
            .to_string_lossy()
            .into_owned();
        let (method, key) = match kind {
            IdKind::File => ("renamefile", "fileid"),
            IdKind::Folder => ("renamefolder", "folderid"),
        };
        self.api_call(
            http,
            method,
            &[(key, &number), ("toname", new_name), ("noover", "1")],
            &subject,
        )
        .await
        .map(|_| ())
        .map_err(|e| conflict_named(e, new_name))
    }

    /// `deletefile` for a file, `deletefolderrecursive` for a folder. Both are sent to the trash
    /// (success is result 0, deleting again is 2009).
    async fn delete_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<(), AppError> {
        let (kind, number) = item_kind_and_number(path)?;
        let subject = item_path(&extract_id(path)).to_string_lossy().into_owned();
        let (method, key) = match kind {
            IdKind::File => ("deletefile", "fileid"),
            IdKind::Folder => ("deletefolderrecursive", "folderid"),
        };
        match kind {
            IdKind::File => {
                self.api_call(http, method, &[(key, &number)], &subject)
                    .await
            }
            IdKind::Folder => {
                self.api_call_heavy(http, method, &[(key, &number)], &subject)
                    .await
            }
        }
        .map(|_| ())
    }

    /// `deletefolder` stops at 2006 if the folder is not empty (`PCloudError`). A file id is
    /// rejected.
    async fn remove_empty_dir<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
    ) -> Result<EmptyDirRemoval, AppError> {
        let number = folder_number(path)?;
        let subject = item_path(&extract_id(path)).to_string_lossy().into_owned();
        self.api_call(http, "deletefolder", &[("folderid", &number)], &subject)
            .await?;
        Ok(EmptyDirRemoval::Removed)
    }

    /// Has a real `remove_empty_dir` primitive (#3404).
    fn removes_empty_dirs(&self) -> bool {
        true
    }

    /// Files only (`copies_folders()` is false, so for a folder the common layer substitutes the
    /// creation of a container plus a copy of each child one by one). 2004 if an item exists, with
    /// `noover=1`. If `modified` is given it becomes the modification time of the copy through
    /// `mtime` (without it modified becomes the time of the copy; measurement).
    async fn copy_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let (kind, number) = item_kind_and_number(src)?;
        if kind != IdKind::File {
            return Err(AppError::Unsupported);
        }
        let to = folder_number(dest_parent)?;
        let subject = item_path(&extract_id(src)).to_string_lossy().into_owned();
        let mtime = modified.and_then(unix_secs);
        let mut params: Vec<(&str, &str)> =
            vec![("fileid", &number), ("tofolderid", &to), ("noover", "1")];
        if let Some(name) = new_name {
            params.push(("toname", name));
        }
        if let Some(mtime) = mtime.as_deref() {
            params.push(("mtime", mtime));
        }
        self.api_call(http, "copyfile", &params, &subject)
            .await
            .map(|_| ())
            .map_err(|e| match new_name {
                // For a conflict of a transfer that does not change the name, the source's name is
                // not known here, so it is returned as the `subject` (do not make it
                // `AlreadyExists("")` with an empty name).
                Some(name) => conflict_named(e, name),
                None => e,
            })
    }

    /// Move (renaming at the same time if `new_name` is given). `renamefile` for a file,
    /// `renamefolder` with `tofolderid` for a folder. 2004 if an item exists, with `noover=1`.
    ///
    /// `_modified`: not used, for the same reason as [`rename`](Self::rename).
    async fn move_one<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        src: &'a Path,
        dest_parent: &'a Path,
        new_name: Option<&'a str>,
        _modified: Option<SystemTime>,
    ) -> Result<(), AppError> {
        let (kind, number) = item_kind_and_number(src)?;
        let to = folder_number(dest_parent)?;
        let subject = item_path(&extract_id(src)).to_string_lossy().into_owned();
        let (method, key) = match kind {
            IdKind::File => ("renamefile", "fileid"),
            IdKind::Folder => ("renamefolder", "folderid"),
        };
        let mut params: Vec<(&str, &str)> =
            vec![(key, &number), ("tofolderid", &to), ("noover", "1")];
        if let Some(name) = new_name {
            params.push(("toname", name));
        }
        self.api_call(http, method, &params, &subject)
            .await
            .map(|_| ())
            .map_err(|e| match new_name {
                // For a conflict of a transfer that does not change the name, the source's name is
                // not known here, so it is returned as the `subject` (do not make it
                // `AlreadyExists("")` with an empty name).
                Some(name) => conflict_named(e, name),
                None => e,
            })
    }

    /// Conflict detection. Lists the children and looks for a name match **case-sensitively**
    /// (pCloud lets `a.txt` and `A.TXT` coexist in the same folder; measurement 2026-10-20).
    async fn find_existing<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        dir: &'a Path,
        name: &'a str,
    ) -> Result<Option<FileItem>, AppError> {
        let equivalence = self.name_equivalence();
        let key = equivalence.name_key(name);
        let (items, _) = self.list_page(http, dir, None).await?;
        Ok(items
            .into_iter()
            .find(|i| equivalence.name_key(&i.name) == key))
    }

    // ─── I/O ──────────────────────────────────────────────────────────────

    /// Gets a signed URL with `getfilelink` and then fetches the content with GET. This is a
    /// synchronous API, so even if the region is unresolved it is resolved here (running
    /// [`PCloudProvider::api_call`] with `block_on_async`).
    fn open_read(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        let id = extract_id(path);
        let subject = item_path(&id).to_string_lossy().into_owned();
        let Some((IdKind::File, number)) = parse_id(&id) else {
            return Err(AppError::PathNotFound(subject));
        };
        let number = number.to_string();
        let link: FileLink = block_on_async(async {
            self.call_as(http, "getfilelink", &[("fileid", &number)], &subject)
                .await
        })??;
        super::reader::open_read(http.transfer_client, &link)
    }

    /// Overwrites the content of an existing file **keeping the same fileid**. Gets the parent folder
    /// and name with `stat` and sends with `PUT uploadfile?folderid=<parent>&filename=<name>&nopartial=1`
    /// (a file of the same name is overwritten with the same fileid; measurement). `stat` resolves
    /// and caches the region, so the write itself (another thread, another runtime) sends directly
    /// to that host.
    fn open_write(
        &self,
        http: &CloudHttp<'_>,
        path: &Path,
        _size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let id = extract_id(path);
        let subject = item_path(&id).to_string_lossy().into_owned();
        let Some((IdKind::File, number)) = parse_id(&id) else {
            return Err(AppError::PathNotFound(subject));
        };
        let number = number.to_string();
        let (base, parent, name) = block_on_async(async {
            let resp: MetadataResponse = self
                .call_as(
                    http,
                    "stat",
                    &[("fileid", &number), ("timeformat", "timestamp")],
                    &subject,
                )
                .await?;
            let base = self.effective_base(http).ok_or(AppError::Unauthorized)?;
            let parent = resp.metadata.parentfolderid.ok_or_else(|| {
                AppError::PCloudError(ErrorDetail::with_diagnostic(
                    "error-detail-server-response-invalid",
                    "stat: response has no parentfolderid",
                ))
            })?;
            Ok::<_, AppError>((base, parent, resp.metadata.name))
        })??;
        super::writer::open_write(
            super::writer::UploadTarget {
                client: http.upload_client.clone(),
                token: http.token.to_string(),
                base,
                parent_folder_id: parent,
                name,
                subject,
                auth: self.auth.clone(),
            },
            progress_callback,
            cancellation_token,
        )
    }

    // ─── Policy hooks (flat-id kinds) ─────────────────────────────────────

    /// ID kinds: spelling `{parent}/{name}` does not make a valid id, so the actual id is obtained
    /// with `create_file` before writing (`open_write` overwrites an existing fileid).
    fn requires_create_before_write(&self) -> bool {
        true
    }

    /// `create_file` sidesteps to another name with `renameifexists=1` and, if it landed under
    /// another name, cleans up and refuses, so it does not change the existing item (#2627).
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    /// `copyfolder` is not used because it ignores `toname` and **merges the contents** when a
    /// folder of the same name exists (measurement). The common layer substitutes the creation of a
    /// container (`create_dir`) plus a copy of each child one by one (`copy_one`).
    fn copies_folders(&self) -> bool {
        false
    }

    /// `deletefile` / `deletefolderrecursive` send to the trash.
    fn deletes_permanently(&self) -> bool {
        false
    }

    /// The trash listing and restore APIs (`trash_list` and the like) cannot be used with an OAuth
    /// token (1000). Nothing can be put back, so `trash_one` / `untrash_one` for Undo are not
    /// declared.
    fn trashes_restorably(&self) -> bool {
        false
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    /// Only the modification time can be changed (the self-copy of `update_modified_time`). The
    /// creation time cannot be moved (a self-copy makes created "now").
    fn timestamp_change_support(&self) -> TimestampSupport {
        TimestampSupport::ModifiedOnly
    }

    /// Changes modified with a self-copy. The `fileid` does not change, but created becomes "now"
    /// (measurement).
    ///
    /// The parent and name are obtained from `stat`. **`noover` is not attached** — attaching it
    /// would conflict with the item itself and give 2004. It cannot be used for folders
    /// (`copyfile` is for files only).
    async fn update_modified_time<'a>(
        &'a self,
        http: &'a CloudHttp<'a>,
        path: &'a Path,
        mtime: SystemTime,
    ) -> Result<(), AppError> {
        let id = extract_id(path);
        let subject = item_path(&id).to_string_lossy().into_owned();
        let Some((IdKind::File, number)) = parse_id(&id) else {
            return Err(AppError::Unsupported);
        };
        let number = number.to_string();
        let secs = unix_secs(mtime).ok_or_else(|| {
            AppError::InvalidPath(ErrorDetail::key("error-detail-invalid-timestamp"))
        })?;
        let meta = self.entry_meta(http, &id).await?;
        let parent = meta.parentfolderid.ok_or_else(|| {
            AppError::PCloudError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                "stat: response has no parentfolderid",
            ))
        })?;
        let parent = parent.to_string();
        // A self-copy makes the creation time "now" unless `ctime` is passed. If a change of only
        // the modification time also lost the creation time, Undo would not restore it (Undo records
        // only the old value of the kind that was changed), so the creation time obtained with
        // `stat` is passed again as `ctime` (`ctime` is used together with `mtime`; created
        // unchanged in the 2026-10-21 measurement).
        let ctime = meta.created.map(|c| c.max(0).to_string());
        let mut params: Vec<(&str, &str)> = vec![
            ("fileid", &number),
            ("tofolderid", &parent),
            ("toname", &meta.name),
            ("mtime", &secs),
        ];
        if let Some(ctime) = ctime.as_deref() {
            params.push(("ctime", ctime));
        }
        self.api_call(http, "copyfile", &params, &subject)
            .await
            .map(|_| ())
    }

    /// pCloud **distinguishes case** in names (`a.txt` and `A.TXT`, `dirA` and `DIRA` coexist in
    /// the same folder; measurement 2026-10-20).
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::Exact
    }

    /// Sameness is decided by id. `pcloud://{id}` and bare ids (via navigation) are mixed.
    fn is_same_item(&self, a: &Path, b: &Path) -> bool {
        extract_id(a) == extract_id(b)
    }

    fn item_name(&self, path: &Path, names: Option<&[String]>, index: usize) -> String {
        // The ids are flat, so the real name uses the `names[index]` that was passed around (the id
        // if there is none).
        display_name_at(names, index, &extract_id(path))
    }

    fn duplicate_parent<'a>(&self, _src: &'a Path, dest_dir: &'a Path) -> &'a Path {
        // With flat-id paths `src.parent()` cannot lead to the duplicate destination, so the
        // destination folder the caller passes (`dest_dir`) is used as is as the parent id.
        dest_dir
    }

    /// Completes a single-segment pCloud path (typed directly into the address bar, or a tag
    /// assignment key) with the **ancestor chain up to the root**. Follows `parentfolderid` one
    /// level at a time up to the root.
    ///
    /// If the chain does not reach the root (a fetch failure, a cycle, and so on) it **is not built
    /// and the input is returned as is** (an absolute path that starts midway would be
    /// self-consistent, and the receiving side could not notice).
    /// Resolves an existing item of the same name at the write destination (conflict detection,
    /// numbering of unique names, descending into an existing folder).
    ///
    /// **Override required.** The default `Ok(None)` combined with
    /// `requires_create_before_write() == true` makes the common layer assume "nothing exists"
    /// (`unique_name::name_exists`) — numbering for new creation does not take effect and fails
    /// with 2004, a copy from another FS shows no conflict dialog, and a hierarchical copy into an
    /// existing folder stops at the 2004 of `createfolder`. To keep a single means of decision, the
    /// search is left to [`find_existing`](CloudProvider::find_existing), and this is its
    /// synchronous wrapper (the same shape as Box).
    fn resolve_existing(
        &self,
        fs: &RestCloudFileSystem<Self>,
        dir: &Path,
        name: &str,
    ) -> Result<Option<PathBuf>, AppError> {
        block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            Ok(self
                .find_existing(&http, dir, name)
                .await?
                .map(|i| PathBuf::from(extract_id(&i.path))))
        })?
    }

    fn resolve_virtual_path(
        &self,
        fs: &RestCloudFileSystem<Self>,
        path: VirtualPath,
    ) -> VirtualPath {
        let VirtualPath::PCloud { ref segments } = path else {
            return path;
        };
        if segments.len() != 1 {
            return path;
        }
        let item_id = segments[0].0.clone();
        if item_id == ROOT_ID {
            return path;
        }
        let chain = block_on_async(async {
            let token = fs.get_token()?;
            let http = fs.http(&token);
            self.ancestor_chain(&http, &item_id).await
        })
        .ok()
        .and_then(|r| r.ok());
        match chain {
            Some(segments) => VirtualPath::PCloud { segments },
            None => path,
        }
    }
}
