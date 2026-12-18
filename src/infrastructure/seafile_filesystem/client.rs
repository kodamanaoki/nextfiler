//! A thin Seafile Web API client on top of reqwest (#2537).
//!
//! It holds the endpoint (host, port, TLS) and the API token and sends each API. The behavior of
//! the APIs is based on what was measured with Seafile CE 13.0.28 (hereafter "measurement").
//!
//! # Authentication
//!
//! - `POST /api2/auth-token/` (form: `username`, `password`) → `{"token": "<40hex>"}`. A wrong
//!   password is 400 `{"non_field_errors": [...]}`. **With 2FA enabled and no OTP, it is 400 + the
//!   response header `X-Seafile-OTP: required`** (the body is `Two factor auth token is
//!   missing.`), and a wrong OTP is also 400 with **the same header attached** (the body is `Two
//!   factor auth token is invalid.`), so a request and a rejection are told apart by "whether an
//!   OTP was sent". The OTP goes in the request header `X-SEAFILE-OTP`.
//! - From then on the APIs use `Authorization: Token <token>`. **This is attached only to the APIs
//!   under the origin (`/api2/`, `/api/v2.1/`)** and not to the upload / download links
//!   (`/seafhttp/…`) (the token is in the URL, and it works without Authorization in measurement.
//!   It is also so as not to leak the access token to another host through a needless header).
//!
//! # On a conflict the server silently renames
//!
//! Creating, renaming, copying and moving do not fail even when the same name exists but succeed
//! by renaming to `x (1)` (measurement). This client **returns the `obj_name` of the response (the
//! actual name) as is**. How to handle a mismatch with the requested name (checking beforehand,
//! detecting a race) is the responsibility of the caller.
//!
//! # APIs that are not used
//!
//! `sync-batch-copy-item` / `sync-batch-move-item` are not used (measurement: they return
//! `success:true` even if the source does not exist, they do not return the landing name, a copy
//! into one's own subtree succeeds while a move into the subtree gives 500, and transferring into
//! the subtree with `fileops` gives 520). Copy / move use `POST /api2/repos/{id}/fileops/{copy|move}/`,
//! which returns the landing name.

use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::filetime_utils::unix_to_system_time;
use crate::infrastructure::http_client;
use crate::infrastructure::seafile_filesystem::error::{map_error_response, map_reqwest_error};
use reqwest::{Method, RequestBuilder};
use serde_json::Value;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

/// The default port of `seafile://` (HTTPS).
pub const SEAFILE_DEFAULT_PORT_HTTPS: u16 = 443;
/// The default port of `seafilehttp://` (plain HTTP).
pub const SEAFILE_DEFAULT_PORT_HTTP: u16 = 80;

/// The timeout for establishing a connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// The idle limit. The API client uses it as `read_timeout`, and an upload fails when its body is
/// not pulled for it (#3185). A download is bounded per network wait by the shared download loop
/// (`CLOUD_IDLE_TIMEOUT`) instead. It is not an upper limit on the whole transfer (a large file is
/// not cut off).
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// A Seafile endpoint (the non-secret part of the connection identity).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeafileEndpoint {
    pub host: String,
    pub port: u16,
    /// True for HTTPS (`seafile://`), false for plain HTTP (`seafilehttp://`).
    pub secure: bool,
}

impl SeafileEndpoint {
    /// The default port of this endpoint.
    pub fn default_port(secure: bool) -> u16 {
        if secure {
            SEAFILE_DEFAULT_PORT_HTTPS
        } else {
            SEAFILE_DEFAULT_PORT_HTTP
        }
    }

    fn scheme(&self) -> &'static str {
        if self.secure { "https" } else { "http" }
    }

    /// The origin of the API (`https://host` / `http://host:8000`). **The default port is not
    /// written** (so as not to disagree when the server builds its own URL from the `Host`
    /// header).
    pub fn origin(&self) -> String {
        let host = if self.host.contains(':') && !self.host.starts_with('[') {
            // An IPv6 literal is enclosed in square brackets in a URL.
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == Self::default_port(self.secure) {
            format!("{}://{host}", self.scheme())
        } else {
            format!("{}://{host}:{}", self.scheme(), self.port)
        }
    }

    /// The `seafile://host:port` notation to put in the retirement error (#1593) (it does not
    /// contain credentials).
    pub(crate) fn endpoint_url(&self) -> String {
        let scheme = if self.secure {
            "seafile"
        } else {
            "seafilehttp"
        };
        format!("{scheme}://{}:{}", self.host, self.port)
    }
}

/// The result of `auth_token`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthTokenOutcome {
    /// Sign-in succeeded. The API token.
    Token(String),
    /// 2FA is enabled and an OTP is required (the request was made without an OTP).
    OtpRequired,
    /// The credentials (or the OTP) were rejected. The server's message.
    Rejected(String),
}

/// One library (an element of `GET /api2/repos/`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeafileRepo {
    pub id: String,
    pub name: String,
    /// `type` (own = `repo`, shared = `srepo`, group = `grepo`, and so on).
    pub kind: String,
    pub encrypted: bool,
    /// `rw` / `r`.
    pub permission: String,
    pub size: u64,
    pub mtime: Option<SystemTime>,
}

/// The kind of a directory item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeafileItemKind {
    File,
    Dir,
}

/// One item inside a library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeafileDirent {
    pub kind: SeafileItemKind,
    pub name: String,
    /// The size of a file. `None` for a folder (measurement: a dir element has no size).
    pub size: Option<u64>,
    pub mtime: Option<SystemTime>,
    /// `rw` / `r` (empty if absent from the response).
    pub permission: String,
}

/// The client of the Seafile Web API.
pub struct SeafileClient {
    /// For the APIs under the origin (short exchanges): connect and idle limits.
    http: reqwest::Client,
    /// For the upload / download links (streaming bodies): a connect limit only. reqwest's
    /// `read_timeout` would cut an upload that is still sending and a download whose consumer
    /// pauses, so the transfers watch their own stalls (#3185).
    transfer: reqwest::Client,
    /// The idle limit handed to the transfers (`read_timeout` of the API client).
    idle: Duration,
    endpoint: SeafileEndpoint,
    /// The API token. `None` before sign-in (the stage where `auth_token` is called).
    token: RwLock<Option<String>>,
    /// Whether this connection has been retired (disconnect, delete; #1593). Once set it does not
    /// return.
    retired: AtomicBool,
}

impl SeafileClient {
    /// Creates a client from the endpoint and the token (if any).
    pub fn new(endpoint: SeafileEndpoint, token: Option<String>) -> Result<Self, AppError> {
        Self::with_timeouts(endpoint, token, CONNECT_TIMEOUT, READ_TIMEOUT)
    }

    /// [`Self::new`] with the timeouts given (shortened in tests).
    pub(crate) fn with_timeouts(
        endpoint: SeafileEndpoint,
        token: Option<String>,
        connect: Duration,
        idle: Duration,
    ) -> Result<Self, AppError> {
        // Redirects are not followed. Following a POST through a 301/302 turns it into a GET and
        // the operation is silently lost. A forward from http to https and the like is a
        // configuration mistake of "the connection target is different", so it is shown as an
        // error.
        let finish = |builder: reqwest::ClientBuilder| {
            builder
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| {
                    AppError::Io(
                        ErrorDetail::with_diagnostic(
                            "error-detail-client-start-failed",
                            format!("Seafile HTTP client: {e}"),
                        )
                        .into_io(std::io::ErrorKind::Other),
                    )
                })
        };
        let http = finish(http_client::cloud_api_builder(connect, idle))?;
        let transfer = finish(http_client::cloud_transfer_builder(connect))?;
        Ok(Self {
            http,
            transfer,
            idle,
            endpoint,
            token: RwLock::new(token),
            retired: AtomicBool::new(false),
        })
    }

    pub fn endpoint(&self) -> &SeafileEndpoint {
        &self.endpoint
    }

    /// Sets the API token afterwards (right after sign-in, for example).
    pub fn set_token(&self, token: String) {
        *self.token.write().unwrap_or_else(|e| e.into_inner()) = Some(token);
    }

    /// **Permanently invalidates this connection** (disconnect, delete; #1593).
    ///
    /// From then on every request through this `Arc` becomes [`AppError::FileSystemRetired`]. The
    /// client holds the token, so merely removing it from the holder's cache would let a tab or a
    /// running job continue operating through the `Arc` it grabbed.
    pub fn retire(&self) {
        self.retired.store(true, Ordering::Release);
    }

    fn check_not_retired(&self) -> Result<(), AppError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(AppError::FileSystemRetired(self.endpoint.endpoint_url()));
        }
        Ok(())
    }

    /// Builds a request for the APIs under the origin. **Attaches `Authorization: Token`.**
    fn api(&self, method: Method, path_and_query: &str) -> Result<RequestBuilder, AppError> {
        self.check_not_retired()?;
        let url = format!("{}{path_and_query}", self.endpoint.origin());
        let builder = self.http.request(method, url);
        let token = self.token.read().unwrap_or_else(|e| e.into_inner());
        Ok(match token.as_deref() {
            Some(token) => builder.header(reqwest::header::AUTHORIZATION, format!("Token {token}")),
            None => builder,
        })
    }

    /// Builds a request for the upload / download links. **Authorization is not attached** (the
    /// token is in the URL of the link; there is no reason to hand over the API token).
    pub fn link_request(&self, method: Method, url: &str) -> Result<RequestBuilder, AppError> {
        self.check_not_retired()?;
        Ok(self.transfer.request(method, url))
    }

    /// The idle limit of a transfer: it fails when it makes no progress for this long (#3185).
    pub(crate) fn idle_timeout(&self) -> Duration {
        self.idle
    }

    /// Sends, and returns the body on success. A failure is mapped with [`map_error_response`].
    async fn send(&self, request: RequestBuilder, context: &str) -> Result<String, AppError> {
        let response = request
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, context))?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if status.is_success() {
            Ok(body)
        } else {
            Err(map_error_response(status, &body, context))
        }
    }

    /// Sends and interprets the response as JSON.
    async fn send_json(&self, request: RequestBuilder, context: &str) -> Result<Value, AppError> {
        let body = self.send(request, context).await?;
        parse_json(&body, context)
    }

    // ─── Authentication ───────────────────────────────────────────────

    /// Obtains an API token from the password (and an optional OTP) with `POST /api2/auth-token/`.
    ///
    /// Measurement: 2FA enabled and no OTP → 400 + `X-Seafile-OTP: required`
    /// ([`AuthTokenOutcome::OtpRequired`]). A wrong password → 400 (no header;
    /// [`AuthTokenOutcome::Rejected`]).
    /// **A wrong OTP is also 400 but `X-Seafile-OTP: required` is attached** (`Two factor auth
    /// token is invalid.`; live measurement 13.0.28), so a response where **the header is attached
    /// although an OTP was sent** is read as a rejection, not as a "request". If the two were
    /// confused, a wrong code would merely reopen the input field and the rejection message would
    /// never reach the user. Attaching the OTP header for a user without 2FA still gives 200. The
    /// token has the same value no matter how many times one signs in.
    /// No Authorization is attached to this request (even if a token already exists).
    pub async fn auth_token(
        &self,
        username: &str,
        password: &str,
        otp: Option<&str>,
    ) -> Result<AuthTokenOutcome, AppError> {
        self.check_not_retired()?;
        let context = "POST /api2/auth-token/";
        let url = format!("{}/api2/auth-token/", self.endpoint.origin());
        let mut request = self
            .http
            .post(url)
            .form(&[("username", username), ("password", password)]);
        if let Some(otp) = otp {
            // Made from the bytes: since `http` 1.6 a value made from a string refuses non-ASCII
            // (an OTP typed in full-width digits) and the request would fail before it is sent,
            // where up to 1.5 it reached the server and came back as a rejected code (#3353).
            request = match reqwest::header::HeaderValue::from_bytes(otp.as_bytes()) {
                Ok(value) => request.header("X-SEAFILE-OTP", value),
                Err(_) => request.header("X-SEAFILE-OTP", otp),
            };
        }
        let response = request
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, context))?;
        let status = response.status();
        let otp_required = response
            .headers()
            .get("x-seafile-otp")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("required"));
        let body = response.text().await.unwrap_or_default();
        if status.is_success() {
            let value = parse_json(&body, context)?;
            return value
                .get("token")
                .and_then(Value::as_str)
                .map(|t| AuthTokenOutcome::Token(t.to_string()))
                .ok_or_else(|| unexpected(context, "no token in the response"));
        }
        if status == reqwest::StatusCode::BAD_REQUEST {
            if otp_required && otp.is_none() {
                return Ok(AuthTokenOutcome::OtpRequired);
            }
            let message = crate::infrastructure::seafile_filesystem::error::extract_message(&body)
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Ok(AuthTokenOutcome::Rejected(message));
        }
        Err(map_error_response(status, &body, context))
    }

    /// `GET /api2/auth/ping/` (authentication check; measurement: 200 `"pong"`).
    pub async fn ping(&self) -> Result<(), AppError> {
        let path = "/api2/auth/ping/";
        let request = self.api(Method::GET, path)?;
        self.send(request, &format!("GET {path}")).await.map(|_| ())
    }

    // ─── Libraries ────────────────────────────────────────────────────

    /// `GET /api2/repos/` (the library list).
    ///
    /// Measurement: **several libraries with the same name can be listed side by side**, and **the
    /// same id can be duplicated under different kinds**, so duplicates are removed by id and the
    /// one that appeared first is kept.
    pub async fn list_repos(&self) -> Result<Vec<SeafileRepo>, AppError> {
        let path = "/api2/repos/";
        let request = self.api(Method::GET, path)?;
        let value = self.send_json(request, &format!("GET {path}")).await?;
        let array = value
            .as_array()
            .ok_or_else(|| unexpected(path, "expected an array"))?;
        let mut seen = std::collections::HashSet::new();
        let mut repos = Vec::new();
        for element in array {
            if let Some(repo) = parse_repo(element, None)
                && seen.insert(repo.id.clone())
            {
                repos.push(repo);
            }
        }
        Ok(repos)
    }

    /// `GET /api2/repos/{id}/` (one library). Used to decide on encryption.
    ///
    /// Measurement: a nonexistent repo is 404 `{"error_msg":"Library <id> not found."}`.
    pub async fn repo_info(&self, repo_id: &str) -> Result<SeafileRepo, AppError> {
        let path = format!("/api2/repos/{}/", enc(repo_id));
        let request = self.api(Method::GET, &path)?;
        let value = self.send_json(request, &format!("GET {path}")).await?;
        parse_repo(&value, Some(repo_id)).ok_or_else(|| unexpected(&path, "not a library object"))
    }

    // ─── Lookup ───────────────────────────────────────────────────────

    /// `GET /api2/repos/{id}/dir/?p=<dir>` (the listing directly under it).
    ///
    /// Measurement: 404 when it does not exist or points at a file. **An encrypted library
    /// (locked) returns 200 with an empty array**, so the caller must first reject it with the
    /// `encrypted` of [`repo_info`](Self::repo_info).
    pub async fn list_dir(
        &self,
        repo_id: &str,
        inner: &str,
    ) -> Result<Vec<SeafileDirent>, AppError> {
        let path = format!("/api2/repos/{}/dir/?p={}", enc(repo_id), enc(inner));
        let request = self.api(Method::GET, &path)?;
        let value = self.send_json(request, &format!("GET {path}")).await?;
        let array = value
            .as_array()
            .ok_or_else(|| unexpected(&path, "expected an array"))?;
        Ok(array.iter().filter_map(parse_dirent).collect())
    }

    /// `GET /api2/repos/{id}/file/detail/?p=<file>` (one file).
    ///
    /// Measurement: 404 `File /x not found.` when it does not exist or points at a folder.
    pub async fn file_detail(&self, repo_id: &str, inner: &str) -> Result<SeafileDirent, AppError> {
        let path = format!("/api2/repos/{}/file/detail/?p={}", enc(repo_id), enc(inner));
        let request = self.api(Method::GET, &path)?;
        let value = self.send_json(request, &format!("GET {path}")).await?;
        let mut dirent = parse_dirent_with_default_kind(&value, SeafileItemKind::File)
            .ok_or_else(|| unexpected(&path, "not a file object"))?;
        dirent.kind = SeafileItemKind::File;
        Ok(dirent)
    }

    /// `GET /api/v2.1/repos/{id}/dir/detail/?path=<dir>` (one folder; `mtime` is ISO8601).
    ///
    /// Measurement: 404 when it does not exist or points at a file. **The root `/` gives 400 `path
    /// invalid.`**, so do not call it for the root (the library itself) and use
    /// [`repo_info`](Self::repo_info).
    pub async fn dir_detail(&self, repo_id: &str, inner: &str) -> Result<SeafileDirent, AppError> {
        let path = format!(
            "/api/v2.1/repos/{}/dir/detail/?path={}",
            enc(repo_id),
            enc(inner)
        );
        let request = self.api(Method::GET, &path)?;
        let value = self.send_json(request, &format!("GET {path}")).await?;
        let mut dirent = parse_dirent_with_default_kind(&value, SeafileItemKind::Dir)
            .ok_or_else(|| unexpected(&path, "not a directory object"))?;
        dirent.kind = SeafileItemKind::Dir;
        dirent.size = None;
        Ok(dirent)
    }

    // ─── Create and rename ────────────────────────────────────────────

    /// `POST /api/v2.1/repos/{id}/dir/?p=<path>` (form `operation=mkdir`). Returns the actual name
    /// (`obj_name`).
    ///
    /// Measurement: **it does not fail even if the same name exists but becomes `new (1)`**. 404 if
    /// the parent does not exist.
    pub async fn mkdir(&self, repo_id: &str, inner: &str) -> Result<String, AppError> {
        let path = format!("/api/v2.1/repos/{}/dir/?p={}", enc(repo_id), enc(inner));
        let request = self
            .api(Method::POST, &path)?
            .form(&[("operation", "mkdir")]);
        self.send_obj_name(request, &format!("POST {path}")).await
    }

    /// `POST /api/v2.1/repos/{id}/file/?p=<path>` (form `operation=create`). Returns the actual
    /// name.
    ///
    /// Measurement: **if the same name exists it becomes `f (1).txt`**.
    pub async fn create_file(&self, repo_id: &str, inner: &str) -> Result<String, AppError> {
        let path = format!("/api/v2.1/repos/{}/file/?p={}", enc(repo_id), enc(inner));
        let request = self
            .api(Method::POST, &path)?
            .form(&[("operation", "create")]);
        self.send_obj_name(request, &format!("POST {path}")).await
    }

    /// `POST /api/v2.1/repos/{id}/file/?p=<path>` (form `operation=rename`, `newname`). Returns the
    /// actual name.
    ///
    /// Measurement: renaming to an existing name does not fail but succeeds by an automatic rename
    /// such as `u (2).bin`. A new name containing `/` is 400 `name invalid.`. A rename that changes
    /// only the case goes through.
    pub async fn rename_file(
        &self,
        repo_id: &str,
        inner: &str,
        new_name: &str,
    ) -> Result<String, AppError> {
        let path = format!("/api/v2.1/repos/{}/file/?p={}", enc(repo_id), enc(inner));
        let request = self
            .api(Method::POST, &path)?
            .form(&[("operation", "rename"), ("newname", new_name)]);
        self.send_obj_name(request, &format!("POST {path}")).await
    }

    /// `POST /api/v2.1/repos/{id}/dir/?p=<path>` (form `operation=rename`, `newname`). Returns the
    /// actual name. The behavior on a conflict is the same as [`rename_file`](Self::rename_file)
    /// (measurement: `a\b (1)`).
    pub async fn rename_dir(
        &self,
        repo_id: &str,
        inner: &str,
        new_name: &str,
    ) -> Result<String, AppError> {
        let path = format!("/api/v2.1/repos/{}/dir/?p={}", enc(repo_id), enc(inner));
        let request = self
            .api(Method::POST, &path)?
            .form(&[("operation", "rename"), ("newname", new_name)]);
        self.send_obj_name(request, &format!("POST {path}")).await
    }

    // ─── Delete ───────────────────────────────────────────────────────

    /// `DELETE /api/v2.1/repos/{id}/file/?p=<path>`.
    ///
    /// Measurement: **it returns 200 even for something that does not exist**. A folder is also
    /// deleted by this. The deleted item goes into the library's trash (restorable from the web).
    /// There is no API that permanently deletes a single item.
    pub async fn delete_file(&self, repo_id: &str, inner: &str) -> Result<(), AppError> {
        let path = format!("/api/v2.1/repos/{}/file/?p={}", enc(repo_id), enc(inner));
        let request = self.api(Method::DELETE, &path)?;
        self.send(request, &format!("DELETE {path}"))
            .await
            .map(|_| ())
    }

    /// `DELETE /api/v2.1/repos/{id}/dir/?p=<path>` (recursive deletion).
    ///
    /// Measurement: 200 for a recursive deletion, 404 if it does not exist. It goes into the trash.
    pub async fn delete_dir(&self, repo_id: &str, inner: &str) -> Result<(), AppError> {
        let path = format!("/api/v2.1/repos/{}/dir/?p={}", enc(repo_id), enc(inner));
        let request = self.api(Method::DELETE, &path)?;
        self.send(request, &format!("DELETE {path}"))
            .await
            .map(|_| ())
    }

    // ─── Copy and move ────────────────────────────────────────────────

    /// `POST /api2/repos/{src_repo}/fileops/copy/?p=<src_parent>` (form `file_names`, `dst_repo`,
    /// `dst_dir`). Returns the name that landed (the `obj_name` at the head of the response array).
    ///
    /// Measurement: it supports both files and folders and can cross libraries. On a conflict it
    /// lands as `sub (1)` and the like and returns that name. Copying into an encrypted library is
    /// 500. **A success can come back even if the source does not exist**, so the caller must
    /// check beforehand that the source exists. The server separates `file_names` with `:`, so a
    /// name containing `:` cannot be handled (it is rejected with the Unsupported of
    /// [`AppError::Io`]).
    pub async fn fileops_copy(
        &self,
        src_repo: &str,
        src_parent: &str,
        name: &str,
        dst_repo: &str,
        dst_dir: &str,
    ) -> Result<String, AppError> {
        self.fileops("copy", src_repo, src_parent, name, dst_repo, dst_dir)
            .await
    }

    /// `POST /api2/repos/{src_repo}/fileops/move/?p=<src_parent>`. The shape is the same as
    /// [`fileops_copy`](Self::fileops_copy).
    ///
    /// Measurement: a move into one's own subtree must be rejected by the caller (it was 500 with
    /// `sync-batch-move-item`).
    pub async fn fileops_move(
        &self,
        src_repo: &str,
        src_parent: &str,
        name: &str,
        dst_repo: &str,
        dst_dir: &str,
    ) -> Result<String, AppError> {
        self.fileops("move", src_repo, src_parent, name, dst_repo, dst_dir)
            .await
    }

    async fn fileops(
        &self,
        verb: &str,
        src_repo: &str,
        src_parent: &str,
        name: &str,
        dst_repo: &str,
        dst_dir: &str,
    ) -> Result<String, AppError> {
        if name.contains(':') {
            return Err(AppError::Io(
                ErrorDetail::key("error-detail-seafile-colon-name")
                    .into_io(std::io::ErrorKind::Unsupported),
            ));
        }
        let path = format!(
            "/api2/repos/{}/fileops/{verb}/?p={}",
            enc(src_repo),
            enc(src_parent)
        );
        let context = format!("POST {path}");
        let request = self.api(Method::POST, &path)?.form(&[
            ("file_names", name),
            ("dst_repo", dst_repo),
            ("dst_dir", dst_dir),
        ]);
        let value = self.send_json(request, &context).await?;
        value
            .as_array()
            .and_then(|a| a.first())
            .and_then(|e| e.get("obj_name"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| unexpected(&context, "no obj_name in the response"))
    }

    // ─── Transfer links ───────────────────────────────────────────────

    /// `GET /api2/repos/{id}/file/?p=<file>` (the download link; a JSON string).
    ///
    /// Measurement: **a link expires after being used once** (the second time is 403 `Access token
    /// not found`). 404 if it does not exist / is a folder. No Authorization is needed for the GET
    /// to the link.
    pub async fn download_link(&self, repo_id: &str, inner: &str) -> Result<String, AppError> {
        let path = format!("/api2/repos/{}/file/?p={}", enc(repo_id), enc(inner));
        self.fetch_link(&path).await
    }

    /// `GET /api2/repos/{id}/upload-link/?p=<dir>` (the upload link; a JSON string).
    ///
    /// Measurement: 404 if the parent does not exist. The `parent_dir` of the upload must match the
    /// `p` passed here (a different one gives 403 `Parent dir doesn't match.`).
    pub async fn upload_link(&self, repo_id: &str, dir_inner: &str) -> Result<String, AppError> {
        let path = format!(
            "/api2/repos/{}/upload-link/?p={}",
            enc(repo_id),
            enc(dir_inner)
        );
        self.fetch_link(&path).await
    }

    async fn fetch_link(&self, path: &str) -> Result<String, AppError> {
        let context = format!("GET {path}");
        let request = self.api(Method::GET, path)?;
        let value = self.send_json(request, &context).await?;
        value
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| unexpected(&context, "expected a link string"))
    }

    async fn send_obj_name(
        &self,
        request: RequestBuilder,
        context: &str,
    ) -> Result<String, AppError> {
        let value = self.send_json(request, context).await?;
        value
            .get("obj_name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| unexpected(context, "no obj_name in the response"))
    }
}

/// Percent-encodes a query value. **Encodes all reserved characters (`& + # % /`, whitespace,
/// brackets and non-ASCII)** (to prevent the query from breaking, or turning into a different
/// argument, with a name like `p=/a&b#c`).
fn enc(value: &str) -> String {
    urlencoding::encode(value).into_owned()
}

fn unexpected(context: &str, what: &str) -> AppError {
    AppError::Io(
        ErrorDetail::with_diagnostic(
            "error-detail-server-response-invalid",
            format!("{context}: {what}"),
        )
        .into_io(std::io::ErrorKind::Other),
    )
}

fn parse_json(body: &str, context: &str) -> Result<Value, AppError> {
    serde_json::from_str(body).map_err(|e| unexpected(context, &format!("invalid JSON: {e}")))
}

/// Interprets `mtime`. Depending on the API it arrives as seconds (an integer) or as an ISO8601
/// string (`/api/v2.1/`).
fn parse_mtime(value: Option<&Value>) -> Option<SystemTime> {
    match value? {
        Value::Number(n) => {
            // A time before 1970 is not handled.
            let secs = n.as_i64().filter(|s| *s >= 0)?;
            unix_to_system_time(secs, 0)
        }
        Value::String(text) => {
            let utc = chrono::DateTime::parse_from_rfc3339(text)
                .map(|d| d.with_timezone(&chrono::Utc))
                .or_else(|_| {
                    // An ISO8601 without a time zone is regarded as UTC.
                    chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
                        .map(|n| n.and_utc())
                })
                .ok()?;
            let secs = Some(utc.timestamp()).filter(|s| *s >= 0)?;
            unix_to_system_time(secs, 0)
        }
        _ => None,
    }
}

/// Interprets one library. `fallback_id` supplies the id for `repo_info` when the response has
/// none.
fn parse_repo(value: &Value, fallback_id: Option<&str>) -> Option<SeafileRepo> {
    let object = value.as_object()?;
    let text = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| object.get(*k).and_then(Value::as_str))
            .map(str::to_string)
    };
    let id = text(&["id", "repo_id"]).or_else(|| fallback_id.map(str::to_string))?;
    Some(SeafileRepo {
        id,
        name: text(&["name", "repo_name"]).unwrap_or_default(),
        kind: text(&["type"]).unwrap_or_else(|| "repo".to_string()),
        encrypted: object
            .get("encrypted")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        permission: text(&["permission"]).unwrap_or_default(),
        size: object.get("size").and_then(Value::as_u64).unwrap_or(0),
        mtime: parse_mtime(object.get("mtime")),
    })
}

fn parse_dirent(value: &Value) -> Option<SeafileDirent> {
    let kind = match value.get("type")?.as_str()? {
        "file" => SeafileItemKind::File,
        "dir" => SeafileItemKind::Dir,
        _ => return None,
    };
    parse_dirent_with_default_kind(value, kind)
}

fn parse_dirent_with_default_kind(value: &Value, kind: SeafileItemKind) -> Option<SeafileDirent> {
    let object = value.as_object()?;
    let kind = match object.get("type").and_then(Value::as_str) {
        Some("file") => SeafileItemKind::File,
        Some("dir") => SeafileItemKind::Dir,
        _ => kind,
    };
    Some(SeafileDirent {
        kind,
        name: object.get("name")?.as_str()?.to_string(),
        size: match kind {
            SeafileItemKind::File => object.get("size").and_then(Value::as_u64),
            SeafileItemKind::Dir => None,
        },
        mtime: parse_mtime(object.get("mtime")),
        permission: object
            .get("permission")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
