use super::provider::{check_drive_response, extract_file_id, probe_item, shortcut_target_of};
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{ExportPlan, ExportRoute};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::{
    spawn_streaming_download, spawn_streaming_download_sized, spawn_streaming_download_sized_until,
};
use crate::infrastructure::http_client::error_text;
use crate::infrastructure::rest_cloud_filesystem::{CloudHttp, FreshToken};
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

/// Returns a reader that downloads on a background thread and is read through a pipe.
///
/// It fetches the file body with `GET /files/{id}?alt=media` (the common `open_read` convergence
/// of #752).
///
/// **Native formats such as Google Docs (`application/vnd.google-apps.*`) cannot pass through
/// here** (#1868). The actual item exists only on Drive, and `?alt=media` returns 403. In a
/// listing, `to_file_item` makes everything except a folder a plain `FileType::File`, so they can
/// be selected like ordinary files, and cross-FS copy, the lazy rendering of D&D / paste to the
/// outside, hash verification, file splitting and duplicate scanning all pass through here. The
/// error translation is done by [`check_drive_response`] — the response body names the reason, so this
/// function does not have to change the URL.
///
/// **Even after #1874, this function does not divert to export (`export`).** A conversion
/// changes the semantics of a copy, so only the routes where that makes sense — copy and D&D /
/// paste to the outside — call [`open_export`] (via [`ExportableFileSystem`]). If this were
/// rewritten, hash verification, file splitting and duplicate scanning would all fall to a
/// conversion as well. A native format that arrives at this function **is correctly stopped by
/// the diagnosis of #1868, even if it is a kind that can be exported**.
///
/// [`ExportableFileSystem`]: crate::domain::file_system::ExportableFileSystem
///
/// A failure surfaces in the **return value** of `open_read` (since #1864,
/// `spawn_streaming_download` waits until it has inspected the response headers).
///
/// **This alone does not guarantee that no 0-byte container is left at the destination**
/// (PR#1876 review P3 / #1878). For a destination whose `requires_create_before_write()` is true
/// (Box / Google Drive), `open_write` needs a real id, so the actual item to write to may be
/// created **before this function is called** — indeed it was so until #1878, and a container was
/// left only when the destination was a cloud (the in-app verification of #1864 used a local
/// destination, where `open_write` comes after `open_read`, and generalized from that side alone
/// to "nothing is left"). Now `copy_one_item` places `create_file` **after** `open_read`, so
/// **this failure makes nothing get created at the destination**. Dropping the laziness on the FS
/// side (#1864) is not enough to close it; **it holds only in combination with the ordering on
/// the job side**.
///
/// **A shortcut also has no body bytes**, so only on failure the target is looked up and
/// downloaded again once (#1869). With the reverse order — looking up "is it a shortcut?" first —
/// **every time an ordinary file is opened, one more round trip is added**. Whether something is a
/// shortcut cannot be told from the id, and the callers that hand it over (a listing row, a pin,
/// the cross-cutting aggregation of tags) do not carry it around either.
///
/// "Failure" is enough as the trigger for the second try because [`spawn_streaming_download`] now
/// returns after seeing the response headers (#1864). If it were still lazy, this failure would
/// surface at the first `read()` — not here but **after the destination container had been
/// created** — and there would have been no place to try again.
///
/// If it is not a shortcut, **the first failure is returned as it is**. The diagnosis is not
/// replaced with "could not look up the target". Native formats also pass through this arm — the
/// 403 of `?alt=media` is the same, but they have no `shortcutDetails`, so the target is `None`
/// and the diagnosis of #1868 remains as it is.
///
/// # The name rides on that single request (PR#1876 review P2)
///
/// The wording of `GoogleDriveNotDownloadable` instructs "open that item in the browser and export
/// it", so without a name, under a folder or with a multi-selection, it stops with **no way to
/// tell which one to export**. The FS boundary path of Drive is the opaque id `gdrive://{id}` and
/// contains no name, and the `FileItem.name` that the caller (`cross_fs_copy_items`) has is
/// discarded by `open_read(&src_path)?`, so **only this layer can look up the name**.
///
/// However, no dedicated round trip is added — the `SHORTCUT_FIELDS` that the lookup above
/// requests already contains `name`, so **both the "target" and the "name" are taken from the
/// same single response**. As a result, the round trips `open_read` uses have not grown by even
/// one since #1869.
///
/// If the name cannot be looked up, it stays `None` and falls to a **wording that does not touch
/// the name**. The id is not substituted because `1a2B3c…` is only noise to the user (#1427).
///
/// A failure retried on the target also carries **the name of the item that was looked up (= the
/// shortcut the user selected in the listing)**. It is not the target's name because the spelling
/// shown on the selected row is easier for the user to identify.
pub fn open_read(http: &CloudHttp<'_>, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
    let file_id = extract_file_id(path);
    let first_error = match download(http, &file_id) {
        Ok(reader) => return Ok(reader),
        Err(e) => e,
    };
    // If the lookup itself fails, treat it as "could not look up" = the same as `None` (guide with
    // the original error).
    let probe = block_on_async(probe_item(http, &file_id)).unwrap_or_default();
    let name = probe.as_ref().map(|file| file.name.clone());
    match probe
        .as_ref()
        .and_then(|file| shortcut_target_of(file, &file_id))
    {
        Some(target) => download(http, target).map_err(|e| with_name(e, name)),
        None => Err(with_name(first_error, name)),
    }
}

/// Returns a reader that reads a native format while exporting it with `export`, and its actual
/// byte count (#1874).
///
/// `GET /files/{id}/export?mimeType=…`. The format to request is
/// [`ExportPlan::mime_type`](crate::domain::file_system::ExportPlan::mime_type), which comes from
/// **the same single kind** as the name created at the destination (`domain::google_export`). If a
/// different spelling were built here, it would be possible to write the content of an xlsx under
/// a `.docx` name.
///
/// # The `size` in a listing cannot be used
///
/// The `Option<u64>` in the return value is the `Content-Length` of the response. Drive also
/// returns `size` for native formats, but it is not the amount of body bytes (measurement
/// 2026-08-26: the listed value of a document is 25,403, whereas the docx is 3,032,344 = about 119
/// times). **The denominator can be swapped for this value only because `open_read` comes before
/// `open_write`** (#1878) — in the reverse order, the real total would be known only after the
/// writing has started.
///
/// # One round trip only on failure
///
/// The same shape as [`open_read`] (#1869 / PR#1876 review P2). **The success route adds no round
/// trip**.
///
/// - A **shortcut** (#1869) cannot be exported with its own id. The target's kind is already
///   reflected in the plan via `effective_mime` (= the format and the name are correct), so only
///   the id is looked up again
/// - If the reason for the failure is `GoogleDriveNotDownloadable` /
///   `GoogleDriveExportTooLarge`, the wording instructs "open that item in the browser", so **the
///   name is attached**
///
/// # The download route (#3079)
///
/// A plan with [`ExportRoute::Download`] (Google Vids) goes through [`download_operation`]
/// instead of `export`. The lookup above applies to it only when the **first request** failed —
/// a cancellation or a failed / overdue operation is the answer for this item, and retrying on a
/// target would start the whole wait again.
///
/// `fresh_token` answers a current token for each request after the first: the wait can outlive
/// the token in `http` (its remaining lifetime is guaranteed only down to the refresh margin).
pub fn open_export(
    http: &CloudHttp<'_>,
    path: &Path,
    plan: &ExportPlan,
    cancelled: &dyn Fn() -> bool,
    fresh_token: &FreshToken,
) -> Result<(Box<dyn Read + Send>, Option<u64>), AppError> {
    let waiting = Waiting {
        cancelled,
        fresh_token,
        timing: &DownloadWait::DEFAULT,
        started: Instant::now(),
    };
    open_export_with(http, path, plan, &waiting)
}

/// What the download route needs while it waits: a cancellation check, a source of current
/// tokens, the timing, and **one budget for the whole call** (`started`): the first attempt, the
/// shortcut lookup and the retry on the target all count against the same deadline (PR#3189
/// review P2), so a drop target that cannot cancel is never held past it.
pub(crate) struct Waiting<'a> {
    pub cancelled: &'a dyn Fn() -> bool,
    pub fresh_token: &'a FreshToken,
    pub timing: &'a DownloadWait,
    pub started: Instant,
}

/// [`open_export`] with the timing of the download route given (tests shorten it).
pub(crate) fn open_export_with(
    http: &CloudHttp<'_>,
    path: &Path,
    plan: &ExportPlan,
    waiting: &Waiting<'_>,
) -> Result<(Box<dyn Read + Send>, Option<u64>), AppError> {
    // The download route takes even its first token within the budget (PR#3189 review P2):
    // the caller hands it an `http` without one, and every request of the call — the start, the
    // shortcut lookup, the retry — uses this token or a later fresh one.
    let first_token;
    let http = match plan.route {
        ExportRoute::Export => CloudHttp {
            client: http.client,
            upload_client: http.upload_client,
            transfer_client: http.transfer_client,
            base_url: http.base_url,
            token: http.token,
        },
        ExportRoute::Download => {
            first_token = current_token(waiting)?;
            CloudHttp {
                client: http.client,
                upload_client: http.upload_client,
                transfer_client: http.transfer_client,
                base_url: http.base_url,
                token: &first_token,
            }
        }
    };
    let http = &http;
    let file_id = extract_file_id(path);
    let first_error = match fetch_export(http, &file_id, plan, waiting) {
        Ok(sized) => return Ok(sized),
        Err(Failure::AtStart(e)) => e,
        Err(Failure::Later(e)) => return Err(e),
    };
    // The lookup is bounded like the requests of the download route: the API client's idle limit
    // (#3184) ends a silent connection only after a minute, and a stalled lookup would otherwise
    // hold the caller past its cancellation and the deadline.
    let probe = {
        let (client, upload_client, transfer_client, base_url, token) = (
            http.client.clone(),
            http.upload_client.clone(),
            http.transfer_client.clone(),
            http.base_url.to_string(),
            http.token.to_string(),
        );
        let id = file_id.clone();
        bounded_async(
            async move {
                let http = CloudHttp {
                    client: &client,
                    upload_client: &upload_client,
                    transfer_client: &transfer_client,
                    base_url: &base_url,
                    token: &token,
                };
                probe_item(&http, &id).await
            },
            waiting,
        )?
    };
    let name = probe.as_ref().map(|file| file.name.clone());
    match probe
        .as_ref()
        .and_then(|file| shortcut_target_of(file, &file_id))
    {
        Some(target) => {
            fetch_export(http, target, plan, waiting).map_err(|f| with_name(f.into_error(), name))
        }
        None => Err(with_name(first_error, name)),
    }
}

/// Where a fetch failed: at the first request (the item may be a shortcut, so the caller may
/// retry on its target) or after the server accepted it (the answer for this item).
enum Failure {
    AtStart(AppError),
    Later(AppError),
}

impl Failure {
    fn into_error(self) -> AppError {
        match self {
            Self::AtStart(e) | Self::Later(e) => e,
        }
    }
}

/// Fetches `file_id` along the plan's route.
fn fetch_export(
    http: &CloudHttp<'_>,
    file_id: &str,
    plan: &ExportPlan,
    waiting: &Waiting<'_>,
) -> Result<(Box<dyn Read + Send>, Option<u64>), Failure> {
    match plan.route {
        ExportRoute::Export => export(http, file_id, plan.mime_type).map_err(Failure::AtStart),
        ExportRoute::Download => download_operation(http, file_id, plan.mime_type, waiting),
    }
}

/// How the download route waits for its operation (#3079).
///
/// Drive documents no duration; its guide polls with an exponential backoff "such as 10
/// seconds". The deadline bounds the callers that cannot cancel (the external D&D, whose drop
/// target is blocked in `GetData` meanwhile).
///
/// **The copy job gets the same deadline although it can cancel.** While the operation runs
/// there is no byte progress to show, so an operation stuck on Drive's side would leave a job
/// that looks alive and never ends; ending it with a message is the better default. 15 minutes
/// is far above what was measured (a 5-second Vids was done in the first answer, 0.7–1.0 s,
/// 2026-11-22). If a real Vids is seen hitting it, make the deadline a parameter of the caller
/// rather than raising it for the drop target too.
pub(crate) struct DownloadWait {
    /// The pause before the first poll; doubled after each poll.
    pub first_interval: Duration,
    /// The ceiling of the doubled pause.
    pub max_interval: Duration,
    /// Giving up: the operation has not finished this long after it was started.
    pub deadline: Duration,
    /// How often `cancelled` is asked during a pause.
    pub tick: Duration,
}

impl DownloadWait {
    pub(crate) const DEFAULT: Self = Self {
        first_interval: Duration::from_secs(1),
        max_interval: Duration::from_secs(10),
        deadline: Duration::from_secs(15 * 60),
        tick: Duration::from_millis(200),
    };
}

/// The `Operation` resource that `files.download` and `operations.get` answer.
#[derive(serde::Deserialize, Debug)]
struct DriveOperation {
    name: String,
    /// Drive's guide shows `done` as `null` in a first answer (PR#3189 review P2); absent, `null`
    /// and `false` all mean "not done", so it is read as an `Option`.
    #[serde(default)]
    done: Option<bool>,
    error: Option<OperationStatus>,
    response: Option<DownloadResponse>,
}

impl DriveOperation {
    fn is_done(&self) -> bool {
        self.done == Some(true)
    }
}

#[derive(serde::Deserialize, Debug)]
struct OperationStatus {
    code: Option<i64>,
    message: Option<String>,
}

#[derive(serde::Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct DownloadResponse {
    download_uri: Option<String>,
}

/// Carries `file_id` out through `files.download` (#3079): starts the operation, polls it until
/// it is done and reads the content from its `downloadUri`.
///
/// `POST /files/{id}/download?mimeType=…` must have an empty body; reqwest sends no
/// `Content-Length` for an empty body, so it is set by hand (Google answers 411 without it).
///
/// The returned size is the `Content-Length` of the `downloadUri` response, as for `export`.
///
/// Every request after the first takes its token from `waiting.fresh_token`: an operation can
/// run for longer than the token of `http` still lives (the refresh margin is 10 minutes, the
/// deadline 15).
fn download_operation(
    http: &CloudHttp<'_>,
    file_id: &str,
    mime_type: &str,
    waiting: &Waiting<'_>,
) -> Result<(Box<dyn Read + Send>, Option<u64>), Failure> {
    let url = format!(
        "{}/files/{}/download?mimeType={}",
        http.base_url,
        file_id,
        urlencoding::encode(mime_type)
    );
    let request = http
        .client
        .post(&url)
        .bearer_auth(http.token)
        .header(reqwest::header::CONTENT_LENGTH, "0");
    let started = waiting.started;
    // A refusal of the start may be a shortcut's own id, so it is retried on the target; a
    // cancellation or the deadline while the start is in flight is the answer for this item.
    let mut operation = send_operation(request, "download", waiting).map_err(|e| match e {
        Sent::Answered(e) => Failure::AtStart(e),
        Sent::Stopped(e) => Failure::Later(e),
    })?;
    log::info!(
        "Google Drive download operation started (done={:?}, name={})",
        operation.done,
        operation.name
    );

    let wait = waiting.timing;
    let mut interval = wait.first_interval;
    let mut polls = 0u32;
    while !operation.is_done() {
        pause(interval, waiting).map_err(Failure::Later)?;
        let token = current_token(waiting).map_err(Failure::Later)?;
        let request = http
            .client
            .get(operations_url(http.base_url, &operation.name))
            .bearer_auth(token);
        operation = send_operation(request, "download_operation", waiting)
            .map_err(|e| Failure::Later(e.into_error()))?;
        polls += 1;
        interval = (interval * 2).min(wait.max_interval);
    }
    log::info!(
        "Google Drive download operation done after {} poll(s) in {:.1}s",
        polls,
        started.elapsed().as_secs_f64()
    );

    if let Some(status) = operation.error {
        return Err(Failure::Later(operation_failed(format!(
            "download operation: {} {}",
            status.code.unwrap_or_default(),
            status.message.unwrap_or_default()
        ))));
    }
    let uri = operation
        .response
        .and_then(|r| r.download_uri)
        .ok_or_else(|| Failure::Later(operation_failed("download operation: no downloadUri")))?;
    let carries_token = may_carry_token(&uri, http.base_url);
    log::info!("Google Drive download operation: fetching downloadUri (token={carries_token})");
    // A download: the transfer client, whose waits the download loop bounds per piece (#3184).
    let mut request = http.transfer_client.get(&uri);
    if carries_token {
        let token = current_token(waiting).map_err(Failure::Later)?;
        request = request.bearer_auth(token);
    }
    // The wait for the response headers is bounded and, when given up, drops the request
    // (PR#3189 review P2); the body is then streamed as for any download.
    spawn_streaming_download_sized_until(
        request,
        |r| async move { check_drive_response(r, "download_uri").await },
        waiting.timing.tick,
        &|| stop_reason(waiting),
    )
    .map_err(Failure::Later)
}

/// The `operations.get` URL of an operation `name`.
///
/// The resource path is `operations/{id}`, and `name` is documented only as *ending in*
/// `operations/{id}`, so the id is taken after the last `operations/` — a bare id, a name with
/// the prefix and a name with a longer path in front all land on the same URL. Measured
/// 2026-11-22: Drive answers a bare opaque id of URL-safe Base64 (`A-Za-z0-9-_=`), which needs
/// no escaping in a path.
fn operations_url(base_url: &str, name: &str) -> String {
    let id = name.rsplit("operations/").next().unwrap_or(name);
    format!("{base_url}/operations/{id}")
}

/// How a request answered by an `Operation` ended without one.
enum Sent {
    /// Drive answered, with an error (or a body that is not an operation).
    Answered(AppError),
    /// The wait was cancelled or ran past the deadline while the request was in flight.
    Stopped(AppError),
}

impl Sent {
    fn into_error(self) -> AppError {
        match self {
            Self::Answered(e) | Self::Stopped(e) => e,
        }
    }
}

/// Sends one request that is answered by an `Operation`, **without blocking past a cancellation
/// or the deadline** (PR#3189 review P2).
///
/// The request carries the remaining time as its timeout and is waited on through [`bounded`].
/// **A failed answer is checked against the cancellation and the deadline too**: the request's
/// own timeout can fire before the next tick of the wait, and that failure must read as "stopped"
/// (the answer for the item), not as a refused start that sends the caller to the shortcut lookup.
fn send_operation(
    request: reqwest::RequestBuilder,
    context: &'static str,
    waiting: &Waiting<'_>,
) -> Result<DriveOperation, Sent> {
    let remaining = waiting
        .timing
        .deadline
        .saturating_sub(waiting.started.elapsed());
    let request = request.timeout(remaining.max(Duration::from_millis(1)));
    let answer = bounded_async(
        async move {
            let response = request
                .send()
                .await
                .map_err(|e| AppError::GoogleDriveError(error_text(&e).into()))?;
            let response = check_drive_response(response, context).await?;
            response
                .json::<DriveOperation>()
                .await
                .map_err(|e| operation_failed(format!("{context}: {}", error_text(&e))))
        },
        waiting,
    )
    .map_err(Sent::Stopped)?;
    answer.map_err(|e| match stop_reason(waiting) {
        Some(stop) => Sent::Stopped(stop),
        None => Sent::Answered(e),
    })
}

/// Runs the network future `work` on its own thread and waits for it in `tick` slices, **giving
/// up on a cancellation or the deadline and then dropping the future** (PR#3189 review P2).
///
/// The API client ends a silent connection only at its idle limit (a minute, #3184), so a stalled
/// answer would otherwise hold a cancelled copy job that long, and the drop target past the
/// deadline when little of it remains. Giving up notifies the
/// thread, whose `select!` drops `work` — the request and its connection end there instead of
/// piling up with every cancelled or retried copy.
fn bounded_async<T: Send + 'static>(
    work: impl std::future::Future<Output = T> + Send + 'static,
    waiting: &Waiting<'_>,
) -> Result<T, AppError> {
    let abandon = std::sync::Arc::new(tokio::sync::Notify::new());
    let notified = abandon.clone();
    let (tx, rx) = std::sync::mpsc::channel::<T>();
    std::thread::spawn(move || {
        // Its own runtime, as `spawn_streaming_download` does: no need to care whether one is
        // active. If it cannot be built, `tx` is dropped and the wait below reports it.
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        rt.block_on(async move {
            tokio::select! {
                done = work => { let _ = tx.send(done); }
                _ = notified.notified() => {}
            }
        });
    });
    wait_in_slices(&rx, waiting).inspect_err(|_| abandon.notify_one())
}

/// Asks `waiting.fresh_token` for a current token **within the same budget** (PR#3189 review
/// P2): at a refresh it waits for the shared refresh lock and the token endpoint. That call is
/// synchronous and cannot be dropped midway, so a token given up on is left to its own bounds
/// (the token endpoint's timeouts); what matters is that the wait does not outlast the
/// cancellation and that **no further Drive request is sent once the wait has stopped**.
fn current_token(waiting: &Waiting<'_>) -> Result<String, AppError> {
    let fresh_token = waiting.fresh_token.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(fresh_token());
    });
    let token = wait_in_slices(&rx, waiting)??;
    match stop_reason(waiting) {
        Some(stop) => Err(stop),
        None => Ok(token),
    }
}

/// Receives the result of a worker thread in `tick` slices, stopping on a cancellation or the
/// deadline.
fn wait_in_slices<T>(
    rx: &std::sync::mpsc::Receiver<T>,
    waiting: &Waiting<'_>,
) -> Result<T, AppError> {
    loop {
        match rx.recv_timeout(waiting.timing.tick) {
            Ok(done) => return Ok(done),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if let Some(stop) = stop_reason(waiting) {
                    return Err(stop);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(operation_failed(
                    "download operation: the worker thread ended without an answer",
                ));
            }
        }
    }
}

/// Why the wait must stop now, if it must: a cancellation, or the call's deadline having passed.
fn stop_reason(waiting: &Waiting<'_>) -> Option<AppError> {
    if (waiting.cancelled)() {
        return Some(AppError::OperationCancelled);
    }
    let wait = waiting.timing;
    (waiting.started.elapsed() >= wait.deadline).then(|| {
        operation_failed(format!(
            "download operation not done after {}s",
            wait.deadline.as_secs()
        ))
    })
}

/// Waits `interval` before the next poll, asking `cancelled` every `wait.tick`, and gives up once
/// the operation has been waited on for `wait.deadline`.
fn pause(interval: Duration, waiting: &Waiting<'_>) -> Result<(), AppError> {
    let until = Instant::now() + interval;
    loop {
        if let Some(stop) = stop_reason(waiting) {
            return Err(stop);
        }
        let now = Instant::now();
        if now >= until {
            return Ok(());
        }
        std::thread::sleep(waiting.timing.tick.min(until - now));
    }
}

fn operation_failed(detail: impl Into<String>) -> AppError {
    AppError::GoogleDriveError(ErrorDetail::with_diagnostic(
        "error-detail-server-operation-failed",
        detail,
    ))
}

/// Whether the bearer token may go to `uri`: only to Google's own hosts over HTTPS, or to the
/// API's own origin (the mock server in tests). The `downloadUri` comes from a response body, so
/// the token is not handed to whatever host it happens to name.
pub(crate) fn may_carry_token(uri: &str, base_url: &str) -> bool {
    let Ok(target) = reqwest::Url::parse(uri) else {
        return false;
    };
    if let Ok(base) = reqwest::Url::parse(base_url)
        && base.origin() == target.origin()
    {
        return true;
    }
    target.scheme() == "https"
        && target.host_str().is_some_and(|host| {
            host == "googleapis.com"
                || host.ends_with(".googleapis.com")
                || host.ends_with(".googleusercontent.com")
                || host.ends_with(".google.com")
        })
}

/// Puts the name **only into errors that come from the absence of body bytes** (PR#1876 review
/// P2 / #1874).
///
/// Other errors are left alone. The name is a "nice to have", not the reason for the failure itself.
fn with_name(err: AppError, name: Option<String>) -> AppError {
    match err {
        AppError::GoogleDriveNotDownloadable(_) => AppError::GoogleDriveNotDownloadable(name),
        AppError::GoogleDriveExportTooLarge(_) => AppError::GoogleDriveExportTooLarge(name),
        other => other,
    }
}

/// Reads `file_id` while exporting it to `mime_type`. It may be called **twice within the same
/// operation** from `open_export` (the retry on a shortcut's target).
fn export(
    http: &CloudHttp<'_>,
    file_id: &str,
    mime_type: &str,
) -> Result<(Box<dyn Read + Send>, Option<u64>), AppError> {
    // `mimeType` contains `/` and `+` (`…wordprocessingml.document` / `…script+json`), so
    // embedding it raw breaks it as a query value. The construction is aligned with the other URLs
    // of the provider, using `urlencoding::encode`.
    let url = format!(
        "{}/files/{}/export?mimeType={}",
        http.base_url,
        file_id,
        urlencoding::encode(mime_type)
    );
    let request = http.transfer_client.get(&url).bearer_auth(http.token);

    spawn_streaming_download_sized(request, |r| async move {
        check_drive_response(r, "open_export").await
    })
}

/// Goes to fetch the body of `file_id`. It may be called **twice within the same operation** from
/// `open_read`.
fn download(http: &CloudHttp<'_>, file_id: &str) -> Result<Box<dyn Read + Send>, AppError> {
    let url = format!("{}/files/{}?alt=media", http.base_url, file_id);
    let request = http.transfer_client.get(&url).bearer_auth(http.token);

    spawn_streaming_download(request, |r| async move {
        check_drive_response(r, "open_read").await
    })
}
