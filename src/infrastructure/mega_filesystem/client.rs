//! A thin MEGA API client on top of reqwest (#2536).
//!
//! The primary source of the specification is the MEGA SDK (C++), and the doc of each process
//! records the corresponding place.
//!
//! # The shape of a request (`MegaClient::api`)
//!
//! It sends a **JSON array of commands** with `POST {base}/cs?id=<id>[&sid=<sid>]` (the SDK's
//! `pendingcs->posturl` in `megaclient.cpp`). `id` is a sequence number of 10 lowercase letters
//! (`reqidCounter` of `Request::get`), and **a retry resends the same `id` and the same body** —
//! the server keeps idempotency with this `id`, so a creation, a move and the like are not executed
//! twice (`cachedIdempotenceId` in `request.cpp`).
//!
//! The response is one of the following.
//!
//! - An array — the result of each command. If an element is a negative number, that command failed
//!   ([`MegaApiError`]).
//! - A single negative number — failure of the whole request. `-3` (EAGAIN) is exponential backoff,
//!   and `-4` (ERATELIMIT) waits and resends. Any other negative number is, as in the SDK's
//!   `reqs.servererror`, **distributed as a failure of every command** (the caller reads it the
//!   same whether the `-9` / `-26` of a sign-in arrives for the whole request or as an array
//!   element).
//! - HTTP 500 and a connection failure — resend with exponential backoff (`RETRY_SERVERS_BUSY` /
//!   `RETRY_CONNECTIVITY`).
//! - HTTP 402 + `X-Hashcash` — solve the PoW with [`hashcash`] and resend with the header, keeping
//!   the **same `id`**.
//!
//! # Session
//!
//! The `sid` obtained with `us` is 43 bytes of binary turned into base64url (it goes into the URL as
//! it is). The byte sequence for saving corresponds one to one with the SDK's `dumpsession` v1
//! format, and the steps are written at [`MegaSession::to_blob`] /
//! [`MegaClient::resume_session`]. **The sid, the master key and the password are not output to
//! Debug or the log** (`Debug` is written by hand to hide them).

use std::future::Future;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use reqwest::header::CONTENT_TYPE;
use serde_json::{Value, json};

use super::crypto::{
    self, RsaPrivateKey, aes_ecb_decrypt, aes_ecb_encrypt, b64_decode, b64_encode,
    parse_rsa_private_key, prepare_key_v1, rsa_raw_decrypt_csid, sid_from_csid, stringhash64,
    utf8_to_a32_for_js,
};
use super::error::{
    API_EAGAIN, API_EMFAREQUIRED, API_ENOENT, API_EOVERQUOTA, API_ERATELIMIT, API_ETOOMANY,
    MegaApiError, map_api_error, map_http_status, map_reqwest_error, transfer_quota_error,
};
use super::hashcash;
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::http_client;

type Result<T> = std::result::Result<T, AppError>;

/// The result of a single command (the response value on success, the API's negative code on
/// failure).
pub type CommandResult = std::result::Result<Value, MegaApiError>;

/// The production API endpoint.
pub const MEGA_API_BASE: &str = "https://g.api.mega.co.nz";

/// The timeout for establishing a connection (the same thinking as Seafile).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// The idle allowance of the clients. The API client uses it as its `read_timeout`; the upload
/// client uses it as the base of the per-request deadline (`http_client::upload_timeout_with`).
/// It is not an upper limit on a download (the transfer client has no overall timeout).
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// The deadline for the PoW search.
const HASHCASH_DEADLINE: Duration = Duration::from_secs(120);
/// The upper limit on the number of times a PoW is demanded in one request (so as not to keep
/// company with a server that demands forever).
const MAX_HASHCASH_ROUNDS: u32 = 3;
/// The interval at which the cancel flag is checked.
const CANCEL_POLL: Duration = Duration::from_millis(50);
/// The length of `sid` (bytes; the SDK's `MegaClient::SIDLEN` = 2 * 16 + 8 * 4 / 3 + 1).
const SID_LEN: usize = 43;
/// The modulus of the sequence number (26^10; 10 characters of a-z).
const SEQ_MODULUS: u64 = 141_167_095_653_376;

/// An error representing invalid input (the shape of the server response differs from what was
/// expected).
/// The session saved on this computer is unusable, and signing in again is the way out.
fn invalid_session(token: &str) -> AppError {
    AppError::Io(
        ErrorDetail::with_diagnostic("error-detail-mega-session-invalid", token)
            .into_io(std::io::ErrorKind::InvalidData),
    )
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::Io(
        ErrorDetail::with_diagnostic("error-detail-server-response-invalid", message)
            .into_io(std::io::ErrorKind::InvalidData),
    )
}

/// The retry policy. It holds the upper limit on attempts and the base value of the wait (shrunk to
/// the ms range in tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// The total number of sends allowed to fail (it gives up once this is reached).
    pub max_attempts: u32,
    /// The base value of the exponential backoff (the wait after the first failure).
    pub base_delay: Duration,
    /// The upper limit of the backoff.
    pub max_delay: Duration,
    /// The minimum wait time for `-4` (ERATELIMIT).
    pub ratelimit_min: Duration,
    /// The deadline for one search of the PoW (`X-Hashcash`).
    pub hashcash_deadline: Duration,
    /// The number of times the PoW may be solved again in one request.
    pub max_hashcash_rounds: u32,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 8,
            base_delay: Duration::from_millis(250),
            max_delay: Duration::from_secs(8),
            ratelimit_min: Duration::from_millis(900),
            hashcash_deadline: HASHCASH_DEADLINE,
            max_hashcash_rounds: MAX_HASHCASH_ROUNDS,
        }
    }
}

impl RetryPolicy {
    /// For synchronous requests where the user is waiting for the result (the sign-in from the
    /// connection dialog, and the check right after it). It tightens the upper limit of waiting: at
    /// most 3 retries on connection failure, and the PoW for at most 1 round and 30 seconds (even
    /// so, in the worst case it can make the user wait 1 to 2 minutes). With the default (for
    /// workers) it would show a window that does not respond for several minutes when offline or
    /// with a heavy PoW, with no means of canceling. **Do not use it for a client the FS keeps
    /// holding**.
    pub fn interactive() -> Self {
        Self {
            max_attempts: 3,
            hashcash_deadline: Duration::from_secs(30),
            max_hashcash_rounds: 1,
            ..Self::default()
        }
    }
}

impl RetryPolicy {
    /// The time to wait after the `failures`-th failure (1-based): the base value doubled each time
    /// + up to 50% jitter.
    fn backoff(&self, failures: u32) -> Duration {
        let shift = failures.saturating_sub(1).min(20);
        let base = self
            .base_delay
            .saturating_mul(1u32 << shift)
            .min(self.max_delay);
        let jitter: f64 = rand::random::<f64>() * 0.5;
        base + base.mul_f64(jitter)
    }
}

/// A signed-in session.
#[derive(Clone)]
pub struct MegaSession {
    /// The session ID (43 bytes of base64url; it goes into the `sid=` of the URL as it is).
    pub sid: String,
    /// The master key (the root of decrypting node keys, the private key and attributes).
    pub master_key: [u8; 16],
    /// The user handle (`u`; 11 base64url characters).
    pub user_handle: String,
    /// The RSA private key. `None` for an account without an RSA key pair (the `tsid` route).
    pub rsa: Option<RsaPrivateKey>,
    /// The session key (`sek`). What the server returned in the response of `us`, and the key that
    /// encrypts the master key in the byte sequence for saving. `None` if it was not returned
    /// (`dumpsession`'s old format = not encrypted).
    pub session_key: Option<[u8; 16]>,
}

impl std::fmt::Debug for MegaSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The sid, the master key, the RSA key and the session key are not output.
        f.debug_struct("MegaSession")
            .field("user_handle", &self.user_handle)
            .field("has_rsa", &self.rsa.is_some())
            .finish_non_exhaustive()
    }
}

impl MegaSession {
    /// The byte sequence for saving (the SDK's `MegaClient::dumpsession`).
    ///
    /// When there is a `session_key` (`sek`): `0x01 || AES-ECB(sek, master_key) || sid(43 bytes)`
    /// (60 bytes). When there is not: `master_key || sid` (59 bytes; the old format). It is **a
    /// secret itself**, so the caller must put it in a credential store such as DPAPI.
    pub fn to_blob(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + 16 + SID_LEN);
        match &self.session_key {
            Some(sek) => {
                out.push(1);
                let mut encrypted = self.master_key;
                // It is exactly 16 bytes, so it cannot be an Err.
                let _ = aes_ecb_encrypt(sek, &mut encrypted);
                out.extend_from_slice(&encrypted);
            }
            None => out.extend_from_slice(&self.master_key),
        }
        // `sid` is a base64url we built ourselves, so it can be decoded.
        out.extend(b64_decode(&self.sid).unwrap_or_default());
        out
    }
}

/// The result of [`MegaClient::login`].
#[derive(Debug, Clone)]
pub enum LoginOutcome {
    /// Sign-in succeeded.
    LoggedIn(MegaSession),
    /// 2FA is enabled and no code was sent (`-26`).
    MfaRequired,
    /// The credentials (or the 2FA code) were rejected.
    Rejected,
}

/// The raw form of a single node returned by `f` (decryption is in `tree.rs`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawNode {
    /// The handle (8 base64url characters).
    pub h: String,
    /// The parent's handle (empty for root kinds).
    pub p: String,
    /// The owner's user handle.
    pub u: String,
    /// The kind (0 file / 1 folder / 2 root / 3 Vault / 4 trash).
    pub t: i64,
    /// The encrypted attributes (base64url).
    pub a: String,
    /// The encrypted node key (`<handle>:<key>/…` or just the key).
    pub k: String,
    /// The size (0 for a folder).
    pub s: u64,
    /// The creation time (UNIX seconds).
    pub ts: i64,
}

impl RawNode {
    /// Reads it from JSON. An element without `h` is `None` (one broken element does not bring down
    /// the whole listing).
    pub fn from_value(value: &Value) -> Option<RawNode> {
        let text = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let h = text("h");
        if h.is_empty() {
            return None;
        }
        Some(RawNode {
            h,
            p: text("p"),
            u: text("u"),
            t: value.get("t").and_then(Value::as_i64).unwrap_or(-1),
            a: text("a"),
            k: text("k"),
            s: value
                .get("s")
                .and_then(Value::as_i64)
                .map_or(0, |s| s.max(0) as u64),
            ts: value.get("ts").and_then(Value::as_i64).unwrap_or(0),
        })
    }
}

/// The result of `fetch_nodes`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawFetch {
    pub nodes: Vec<RawNode>,
    /// The sequence number of the server-side state (`sn`).
    pub sn: String,
}

/// One response of `sc` (action packets) (#2757). Interpretation (application to the tree) is in
/// `tree.rs`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawActions {
    /// The action packets (`a`). Applied in array order.
    pub packets: Vec<Value>,
    /// The sequence number after this response has been applied (`sn`). Left as is if absent.
    pub sn: Option<String>,
    /// The wait URL (`w`). A marker that the server has no accumulated packets (measurement: after a
    /// response with packets, the next request returns only `w`. No `sn` is attached). The wait URL
    /// itself is not visited.
    pub wait_url: Option<String>,
    /// Delivery is being split into pieces and there is more to come (`ir: 1`).
    pub incomplete: bool,
}

/// The result of [`MegaClient::fetch_actions`].
#[derive(Debug, Clone, PartialEq)]
pub enum ActionFetch {
    /// One batch of packets.
    Batch(RawActions),
    /// `sn` is too old to produce a difference (`-6` ETOOMANY). It must be fetched again from `f`
    /// (the SDK's `handleScErrorInSuccessState`).
    Resync,
}

/// The result of obtaining a download.
#[derive(Clone)]
pub struct DownloadTicket {
    /// The temporary URL (contains a token; not output to Debug or the log).
    pub url: String,
    pub size: u64,
}

impl std::fmt::Debug for DownloadTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadTicket")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// The response of [`MegaClient::upload_chunk`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadChunkResponse {
    /// This chunk was accepted. There is more to come.
    Continue,
    /// The last chunk was accepted and the upload completion token (the `h` to turn into a node with
    /// `p`) was returned.
    Completed(String),
}

/// The client of the MEGA API.
///
/// It holds three HTTP clients (#3185; see the docs of `http_client::cloud_api_client_with`,
/// `cloud_upload_client_with` and `cloud_transfer_client_with` for why): `api` for the command
/// POSTs, `upload` for the upload chunks, and `transfer` for streaming downloads.
pub struct MegaClient {
    api: reqwest::Client,
    upload: reqwest::Client,
    transfer: reqwest::Client,
    /// The idle allowance given to `http_client::upload_timeout_with` per upload request.
    upload_idle: Duration,
    api_base: String,
    policy: RetryPolicy,
    /// The sequence number of the next request `id` (with a random starting point).
    seq: AtomicU64,
    session: RwLock<Option<MegaSession>>,
}

impl std::fmt::Debug for MegaClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MegaClient")
            .field("api_base", &self.api_base)
            .field("logged_in", &self.session().is_some())
            .finish_non_exhaustive()
    }
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Relaxed))
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<()> {
    if is_cancelled(cancel) {
        Err(AppError::OperationCancelled)
    } else {
        Ok(())
    }
}

/// Waits while watching the cancel flag.
async fn sleep_cancellable(duration: Duration, cancel: Option<&AtomicBool>) -> Result<()> {
    let deadline = tokio::time::Instant::now() + duration;
    loop {
        check_cancel(cancel)?;
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Ok(());
        }
        tokio::time::sleep((deadline - now).min(CANCEL_POLL)).await;
    }
}

/// Waits for a future to complete while watching the cancel flag. If the flag is set,
/// `OperationCancelled`.
async fn with_cancel<F: Future>(future: F, cancel: Option<&AtomicBool>) -> Result<F::Output> {
    let Some(cancel) = cancel else {
        return Ok(future.await);
    };
    let mut future = std::pin::pin!(future);
    loop {
        tokio::select! {
            out = &mut future => return Ok(out),
            _ = tokio::time::sleep(CANCEL_POLL) => {
                if cancel.load(Ordering::Relaxed) {
                    return Err(AppError::OperationCancelled);
                }
            }
        }
    }
}

/// Turns the sequence number into 10 characters of a-z (the same character set and length as the
/// SDK's `reqidCounter`).
fn format_id(mut n: u64) -> String {
    let mut chars = [b'a'; 10];
    for slot in chars.iter_mut().rev() {
        *slot = b'a' + (n % 26) as u8;
        n /= 26;
    }
    chars.iter().map(|c| *c as char).collect()
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn expect_array16(bytes: Vec<u8>, what: &str) -> Result<[u8; 16]> {
    <[u8; 16]>::try_from(bytes.as_slice()).map_err(|_| invalid(format!("{what} is not 16 bytes")))
}

impl MegaClient {
    /// Creates the client. `api_base` is [`MEGA_API_BASE`] in production (the mockito URL in tests).
    pub fn new(api_base: String) -> Result<Self> {
        Self::with_timeouts(api_base, CONNECT_TIMEOUT, READ_TIMEOUT)
    }

    /// [`Self::new`] with the timeouts given (shortened in tests).
    pub(crate) fn with_timeouts(
        api_base: String,
        connect: Duration,
        idle: Duration,
    ) -> Result<Self> {
        // Do not follow redirects. Following a POST through a 301/302 turns it into a GET and the
        // operation is silently lost.
        let finish = |builder: reqwest::ClientBuilder| {
            builder
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| {
                    AppError::Io(
                        ErrorDetail::with_diagnostic(
                            "error-detail-client-start-failed",
                            format!("MEGA HTTP client: {e}"),
                        )
                        .into_io(std::io::ErrorKind::Other),
                    )
                })
        };
        let api = finish(http_client::cloud_api_builder(connect, idle))?;
        let upload = finish(http_client::cloud_upload_builder(connect, idle))?;
        let transfer = finish(http_client::cloud_transfer_builder(connect))?;
        let start: u64 = rand::random::<u64>() % SEQ_MODULUS;
        Ok(Self {
            api,
            upload,
            transfer,
            upload_idle: idle,
            api_base: api_base.trim_end_matches('/').to_string(),
            policy: RetryPolicy::default(),
            seq: AtomicU64::new(start),
            session: RwLock::new(None),
        })
    }

    /// Replaces the retry policy (to shrink the waits in tests).
    pub fn with_retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// The current retry policy.
    pub fn retry_policy(&self) -> RetryPolicy {
        self.policy
    }

    /// Sets the session (for example right after restoring it from the credential store).
    pub fn set_session(&self, session: MegaSession) {
        *self.session.write().unwrap_or_else(|e| e.into_inner()) = Some(session);
    }

    /// The current session (`None` if not signed in).
    pub fn session(&self) -> Option<MegaSession> {
        self.session
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn clear_session(&self) {
        *self.session.write().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn current_sid(&self) -> Option<String> {
        self.session
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.sid.clone())
    }

    fn next_id(&self) -> String {
        format_id(self.seq.fetch_add(1, Ordering::Relaxed) % SEQ_MODULUS)
    }

    // ─── Sending and receiving the API ───────────────────────────────

    /// Sends an array of commands in one request and returns the result of each command (the `sid`
    /// is attached if there is a session).
    ///
    /// For the retry rules see this module's doc. A failure of the whole request (a negative number
    /// other than `-3` / `-4`) is distributed as an `Err` of every command. If it still does not
    /// succeed after resending up to the limit, `Err(AppError)`.
    pub async fn api(
        &self,
        commands: Vec<Value>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<CommandResult>> {
        let sid = self.current_sid();
        self.post_commands(sid.as_deref(), &commands, cancel).await
    }

    /// For a single command. A failure of the command is mapped to [`AppError`] and returned
    /// (`context` is the operation name).
    pub async fn api_one(
        &self,
        command: Value,
        context: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Value> {
        let mut results = self.api(vec![command], cancel).await?;
        match results.pop() {
            Some(Ok(value)) => Ok(value),
            Some(Err(code)) => Err(code.into_app_error(context)),
            None => Err(invalid(format!("{context}: empty response"))),
        }
    }

    async fn post_commands(
        &self,
        sid: Option<&str>,
        commands: &[Value],
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<CommandResult>> {
        let body = serde_json::to_string(commands).map_err(|e| {
            AppError::Io(
                ErrorDetail::with_diagnostic(
                    "error-detail-unexpected-state",
                    format!("cannot serialize the request: {e}"),
                )
                .into_io(std::io::ErrorKind::InvalidData),
            )
        })?;
        // Use the same id and the same body on a resend too (idempotency).
        let id = self.next_id();
        let mut url = format!("{}/cs?id={id}", self.api_base);
        if let Some(sid) = sid {
            url.push_str("&sid=");
            url.push_str(sid);
        }

        let mut hashcash_header: Option<String> = None;
        let mut hashcash_rounds = 0u32;
        let mut failures = 0u32;
        loop {
            check_cancel(cancel)?;
            let mut request = self
                .api
                .post(&url)
                .header(CONTENT_TYPE, "application/json")
                .body(body.clone());
            if let Some(header) = hashcash_header.take() {
                request = request.header("X-Hashcash", header);
            }
            let exchange = async {
                let response = request.send().await?;
                let status = response.status();
                let hashcash = response
                    .headers()
                    .get("x-hashcash")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let text = response.text().await?;
                Ok::<_, reqwest::Error>((status, hashcash, text))
            };
            let (status, hashcash, text) = match with_cancel(exchange, cancel).await? {
                Ok(done) => done,
                Err(error) => {
                    // A connection failure, a timeout and the like. Resending with the same id does
                    // not result in a double execution.
                    failures += 1;
                    if failures >= self.policy.max_attempts {
                        return Err(map_reqwest_error(error, "MEGA request"));
                    }
                    sleep_cancellable(self.policy.backoff(failures), cancel).await?;
                    continue;
                }
            };

            if status.as_u16() == 402 {
                let header = hashcash.ok_or_else(|| {
                    AppError::MegaError(ErrorDetail::with_diagnostic(
                        "error-detail-server-operation-failed",
                        "HTTP 402 without an X-Hashcash challenge",
                    ))
                })?;
                hashcash_rounds += 1;
                if hashcash_rounds > self.policy.max_hashcash_rounds {
                    return Err(AppError::MegaError(ErrorDetail::key(
                        "error-detail-mega-proof-of-work",
                    )));
                }
                let challenge = hashcash::parse_challenge(&header)?;
                let nonce =
                    Self::solve_hashcash(&challenge, self.policy.hashcash_deadline, cancel).await?;
                hashcash_header = Some(hashcash::response_header(&challenge.token, &nonce));
                continue;
            }
            if status.as_u16() == 500 {
                failures += 1;
                if failures >= self.policy.max_attempts {
                    return Err(AppError::MegaError(ErrorDetail::with_diagnostic(
                        "error-detail-server-operation-failed",
                        format!("MEGA request: HTTP {status} (gave up after {failures} attempts)"),
                    )));
                }
                sleep_cancellable(self.policy.backoff(failures), cancel).await?;
                continue;
            }
            if !status.is_success() {
                return Err(map_http_status(status, None, "MEGA request"));
            }

            let value: Value = serde_json::from_str(text.trim())
                .map_err(|_| invalid("MEGA response is not JSON"))?;
            match value {
                Value::Number(number) => {
                    let code = number
                        .as_i64()
                        .ok_or_else(|| invalid("MEGA response is not an integer"))?;
                    match code {
                        -3 | -4 => {
                            failures += 1;
                            if failures >= self.policy.max_attempts {
                                return Err(map_api_error(code, "MEGA request"));
                            }
                            let mut wait = self.policy.backoff(failures);
                            if code == -4 {
                                wait = wait.max(self.policy.ratelimit_min);
                            }
                            sleep_cancellable(wait, cancel).await?;
                        }
                        c if c < 0 => {
                            return Ok(vec![Err(MegaApiError(c)); commands.len()]);
                        }
                        _ => return Err(invalid("MEGA response is a non-negative integer")),
                    }
                }
                Value::Array(items) => {
                    if items.len() != commands.len() {
                        return Err(invalid(format!(
                            "MEGA response has {} results for {} commands",
                            items.len(),
                            commands.len()
                        )));
                    }
                    return Ok(items
                        .into_iter()
                        .map(|item| match item.as_i64() {
                            Some(code) if code < 0 => Err(MegaApiError(code)),
                            _ => Ok(item),
                        })
                        .collect());
                }
                _ => return Err(invalid("MEGA response is neither an array nor an integer")),
            }
        }
    }

    /// Solves the PoW on another thread. The outer cancel flag is copied to the search side's flag
    /// every 50 ms.
    async fn solve_hashcash(
        challenge: &hashcash::Challenge,
        deadline: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Result<[u8; 4]> {
        let flag = std::sync::Arc::new(AtomicBool::new(false));
        let worker_flag = flag.clone();
        let challenge = challenge.clone();
        let handle = tokio::task::spawn_blocking(move || {
            hashcash::solve(&challenge, deadline, Some(worker_flag.as_ref()))
        });
        let mut handle = std::pin::pin!(handle);
        loop {
            tokio::select! {
                joined = &mut handle => {
                    return joined
                        .map_err(|e| {
                            AppError::Io(
                                ErrorDetail::with_diagnostic(
                                    "error-detail-unexpected-state",
                                    format!("hashcash task: {e}"),
                                )
                                .into_io(std::io::ErrorKind::Other),
                            )
                        })?;
                }
                _ = tokio::time::sleep(CANCEL_POLL) => {
                    if is_cancelled(cancel) {
                        flag.store(true, Ordering::Relaxed);
                    }
                }
            }
        }
    }

    // ─── Sign-in ──────────────────────────────────────────────────────

    /// Signs in (the SDK's `MegaClient::login` / `login2` / `CommandPrelogin` / `CommandLogin`).
    ///
    /// 1. Obtain the account version with `us0` (`user`) (v1 / v2; for v2 `s` = salt).
    /// 2. Key derivation. v2: the first 16 bytes of PBKDF2-SHA512 ([`crypto::derive_v2`]) are the
    ///    password key and the last 16 bytes are `uh`. v1: `prepare_key_v1(utf8_to_a32_for_js(pw))`
    ///    is the password key and `stringhash64(lowercase email)` is `uh`. It is a heavy computation,
    ///    so `spawn_blocking`.
    /// 3. `us` (`user`, `uh`, `sek` = 16 random bytes, and `mfa` if any).
    /// 4. Decrypt the response `k` with ECB under the password key → the master key. If there is a
    ///    `csid`, ECB-decrypt `privk` with the master key → the RSA private key → raw-decrypt `csid`,
    ///    and the first 43 bytes are the sid. Bytes 16..27 of the sid are the base64url of the user
    ///    handle, and **it is an error if it does not match** the `u` of the response (the SDK's
    ///    check, which prevents a man in the middle from slipping in the session of another
    ///    account). For `tsid`, an account without an RSA key pair: the sid is `tsid` itself, and if
    ///    the result of ECB-encrypting the first 16 bytes with the master key matches the last 16
    ///    bytes, the password is correct (a mismatch is rejected).
    ///
    /// Results: `-9` (ENOENT) is [`LoginOutcome::Rejected`]. `-26` (EMFAREQUIRED) is
    /// [`LoginOutcome::MfaRequired`] **if `mfa` was not sent**, and `Rejected` **if it was sent**
    /// (a wrong code). `-16` (suspended) and the like are `Err`. On success it is also set as this
    /// client's session.
    pub async fn login(
        &self,
        email: &str,
        password: &str,
        mfa: Option<&str>,
        cancel: Option<&AtomicBool>,
    ) -> Result<LoginOutcome> {
        let email = email.trim().to_lowercase();

        // 1. us0
        let prelogin = self
            .post_commands(None, &[json!({"a": "us0", "user": email})], cancel)
            .await?
            .pop();
        let prelogin = match prelogin {
            Some(Ok(value)) => value,
            Some(Err(code)) if code.is(API_ENOENT) => return Ok(LoginOutcome::Rejected),
            Some(Err(code)) => return Err(code.into_app_error("us0")),
            None => return Err(invalid("us0: empty response")),
        };
        let version = prelogin.get("v").and_then(Value::as_i64).unwrap_or(0);
        let salt = match version {
            1 => Vec::new(),
            2 => {
                let salt = str_field(&prelogin, "s").ok_or_else(|| invalid("us0: no salt"))?;
                b64_decode(salt)?
            }
            _ => {
                return Err(invalid(format!(
                    "us0: unsupported account version {version}"
                )));
            }
        };

        // 2. Key derivation
        let (password_key, uh) = {
            let (password, email) = (password.to_string(), email.clone());
            tokio::task::spawn_blocking(move || {
                derive_login_keys(version, &password, &email, &salt)
            })
            .await
            .map_err(|e| {
                AppError::Io(
                    ErrorDetail::with_diagnostic(
                        "error-detail-unexpected-state",
                        format!("key derivation task: {e}"),
                    )
                    .into_io(std::io::ErrorKind::Other),
                )
            })?
        };

        // 3. us
        let sek: [u8; 16] = rand::random();
        let mut command = json!({
            "a": "us",
            "user": email,
            "uh": b64_encode(&uh),
            "sek": b64_encode(&sek),
        });
        if let Some(code) = mfa {
            command["mfa"] = Value::String(code.to_string());
        }
        let response = self.post_commands(None, &[command], cancel).await?.pop();
        let response = match response {
            Some(Ok(value)) => value,
            Some(Err(code)) if code.is(API_ENOENT) => return Ok(LoginOutcome::Rejected),
            Some(Err(code)) if code.is(API_EMFAREQUIRED) => {
                return Ok(if mfa.is_none() {
                    LoginOutcome::MfaRequired
                } else {
                    // A wrong 2FA code.
                    LoginOutcome::Rejected
                });
            }
            Some(Err(code)) => return Err(code.into_app_error("us")),
            None => return Err(invalid("us: empty response")),
        };

        // 4. Interpreting the response
        let encrypted_master = expect_array16(
            b64_decode(str_field(&response, "k").ok_or_else(|| invalid("us: no k"))?)?,
            "k",
        )?;
        let user_handle = str_field(&response, "u")
            .ok_or_else(|| invalid("us: no u"))?
            .to_string();
        let mut master_key = encrypted_master;
        aes_ecb_decrypt(&password_key, &mut master_key)?;
        let response_sek = match str_field(&response, "sek") {
            Some(text) => Some(expect_array16(b64_decode(text)?, "sek")?),
            None => None,
        };

        let (sid_raw, rsa) = if let Some(tsid) = str_field(&response, "tsid") {
            let sid_raw = b64_decode(tsid)?;
            if !check_tsid(&master_key, &sid_raw) {
                return Ok(LoginOutcome::Rejected);
            }
            (sid_raw, None)
        } else {
            let privk =
                b64_decode(str_field(&response, "privk").ok_or_else(|| invalid("us: no privk"))?)?;
            if privk.len() < 256 {
                return Err(invalid("us: privk is too short"));
            }
            let mut privk = privk;
            aes_ecb_decrypt(&master_key, &mut privk)?;
            let Ok(rsa) = parse_rsa_private_key(&privk) else {
                // If the master key is wrong (= the password is wrong), it becomes a broken key here.
                return Ok(LoginOutcome::Rejected);
            };
            let csid =
                b64_decode(str_field(&response, "csid").ok_or_else(|| invalid("us: no csid"))?)?;
            if csid.len() < 32 {
                return Err(invalid("us: csid is too short"));
            }
            let decrypted = rsa_raw_decrypt_csid(&rsa, &csid)?;
            let sid = sid_from_csid(&decrypted)?;
            if !sid_matches_user(&sid, &user_handle) {
                return Err(invalid("us: the session does not belong to the user"));
            }
            (sid.to_vec(), Some(rsa))
        };
        if sid_raw.len() != SID_LEN {
            return Err(invalid("us: unexpected sid length"));
        }

        let session = MegaSession {
            sid: b64_encode(&sid_raw),
            master_key,
            user_handle,
            rsa,
            session_key: response_sek,
        };
        self.set_session(session.clone());
        Ok(LoginOutcome::LoggedIn(session))
    }

    /// Resumes a session from the saved byte sequence ([`MegaSession::to_blob`]) (the SDK's
    /// `MegaClient::login(string session)` + `checksession` of `CommandLogin`).
    ///
    /// Steps: if it begins with `0x01` and is 60 bytes (v1), it is `ECB(sek, master)` and `sid`; if
    /// 59 bytes, it is the old format (`master || sid`). It attaches `sid` to the URL and sends a `us`
    /// (without `user` / `uh`) that carries only a **new random `sek`**. Decrypting v1's
    /// `ECB(sek, master)` with the `sek` of the response (the one the server kept at sign-in) returns
    /// the master key. The `privk` of the response is decrypted with that master key into the RSA
    /// private key (for `tsid`, there is no RSA and only the master key is verified). `u` is the
    /// user handle.
    ///
    /// `-15` (ESID) means the session has expired: `AppError::Unauthorized` (a new sign-in is needed).
    pub async fn resume_session(
        &self,
        blob: &[u8],
        cancel: Option<&AtomicBool>,
    ) -> Result<MegaSession> {
        let (version, rest) = match blob.len() {
            n if n == 1 + 16 + SID_LEN => {
                if blob[0] != 1 {
                    return Err(invalid_session("unsupported session blob version"));
                }
                (1, &blob[1..])
            }
            n if n == 16 + SID_LEN => (0, blob),
            _ => return Err(invalid_session("unrecognized session blob")),
        };
        let (stored_master, sid_raw) = rest.split_at(16);
        let sid = b64_encode(sid_raw);

        let new_sek: [u8; 16] = rand::random();
        let response = self
            .post_commands(
                Some(&sid),
                &[json!({"a": "us", "sek": b64_encode(&new_sek)})],
                cancel,
            )
            .await?
            .pop();
        let response = match response {
            Some(Ok(value)) => value,
            Some(Err(code)) => return Err(code.into_app_error("us")),
            None => return Err(invalid("us: empty response")),
        };

        let response_sek = match str_field(&response, "sek") {
            Some(text) => Some(expect_array16(b64_decode(text)?, "sek")?),
            None => None,
        };
        let mut master_key = expect_array16(stored_master.to_vec(), "stored master key")?;
        let session_key = if version == 1 {
            let sek = response_sek.ok_or_else(|| invalid("us: no sek in the resume response"))?;
            aes_ecb_decrypt(&sek, &mut master_key)?;
            Some(sek)
        } else {
            response_sek
        };

        let user_handle = str_field(&response, "u")
            .ok_or_else(|| invalid("us: no u"))?
            .to_string();
        let rsa = if let Some(tsid) = str_field(&response, "tsid") {
            if !check_tsid(&master_key, &b64_decode(tsid)?) {
                return Err(AppError::Unauthorized);
            }
            None
        } else if let Some(privk) = str_field(&response, "privk") {
            let mut privk = b64_decode(privk)?;
            if privk.len() < 256 {
                None
            } else {
                aes_ecb_decrypt(&master_key, &mut privk)?;
                // A broken key = the saved master key does not match (the session is old).
                Some(parse_rsa_private_key(&privk).map_err(|_| AppError::Unauthorized)?)
            }
        } else {
            None
        };

        let session = MegaSession {
            sid,
            master_key,
            user_handle,
            rsa,
            session_key,
        };
        self.set_session(session.clone());
        Ok(session)
    }

    /// Logs out (`sml`). On success (or if the session is already invalid = `-15`) it clears this
    /// client's session.
    pub async fn logout(&self, cancel: Option<&AtomicBool>) -> Result<()> {
        match self.api_one(json!({"a": "sml"}), "sml", cancel).await {
            Ok(_) | Err(AppError::Unauthorized) => {
                self.clear_session();
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    // ─── Nodes ───────────────────────────────────────────────────────

    /// Fetches the whole node tree (`f`: `c` = 1, `r` = 1). `ca` = 1 is not attached: it is an
    /// argument that allows server-side caching, and an old tree that lacks the node just created is
    /// returned (measurement).
    pub async fn fetch_nodes(&self, cancel: Option<&AtomicBool>) -> Result<RawFetch> {
        let response = self
            .api_one(json!({"a": "f", "c": 1, "r": 1}), "f", cancel)
            .await?;
        let nodes = response
            .get("f")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("f: no node list"))?
            .iter()
            .filter_map(RawNode::from_value)
            .collect();
        let sn = str_field(&response, "sn").unwrap_or_default().to_string();
        Ok(RawFetch { nodes, sn })
    }

    /// Fetches the action packets after `sn` (`POST {base}/sc?sn=<sn>&sid=<sid>`, with an empty
    /// body; #2757).
    ///
    /// As in the SDK (the sc sending and `procsc` of `MegaClient::exec`), the response is an object of
    /// the form `{"a": [...], "sn": .., "w": .., "ir": 1}`. For a response that is a single negative
    /// number: `-6` (ETOOMANY = `sn` is too old) is [`ActionFetch::Resync`]; `-3` / `-4`, HTTP 500
    /// and a connection failure are resent under the same policy as `cs`; anything else is
    /// [`map_api_error`] (`-15` is `Unauthorized`). A PoW (402) is not demanded in sc (the SDK's sc
    /// route has no handling for it), so if it arrives it is made a failure.
    pub async fn fetch_actions(
        &self,
        sn: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<ActionFetch> {
        let sid = self.current_sid().ok_or(AppError::Unauthorized)?;
        let url = format!("{}/sc?sn={sn}&sid={sid}", self.api_base);
        let mut failures = 0u32;
        loop {
            check_cancel(cancel)?;
            let request = self.api.post(&url).header(CONTENT_TYPE, "application/json");
            let exchange = async {
                let response = request.send().await?;
                let status = response.status();
                let text = response.text().await?;
                Ok::<_, reqwest::Error>((status, text))
            };
            let (status, text) = match with_cancel(exchange, cancel).await? {
                Ok(done) => done,
                Err(error) => {
                    failures += 1;
                    if failures >= self.policy.max_attempts {
                        return Err(map_reqwest_error(error, "MEGA sc"));
                    }
                    sleep_cancellable(self.policy.backoff(failures), cancel).await?;
                    continue;
                }
            };
            if status.as_u16() == 500 {
                failures += 1;
                if failures >= self.policy.max_attempts {
                    return Err(AppError::MegaError(ErrorDetail::with_diagnostic(
                        "error-detail-server-operation-failed",
                        format!("MEGA sc: HTTP {status} (gave up after {failures} attempts)"),
                    )));
                }
                sleep_cancellable(self.policy.backoff(failures), cancel).await?;
                continue;
            }
            if !status.is_success() {
                return Err(map_http_status(status, None, "MEGA sc"));
            }
            let value: Value = serde_json::from_str(text.trim())
                .map_err(|_| invalid("sc: response is not JSON"))?;
            match value {
                Value::Number(number) => {
                    let code = number
                        .as_i64()
                        .ok_or_else(|| invalid("sc: response is not an integer"))?;
                    match code {
                        API_ETOOMANY => return Ok(ActionFetch::Resync),
                        API_EAGAIN | API_ERATELIMIT => {
                            failures += 1;
                            if failures >= self.policy.max_attempts {
                                return Err(map_api_error(code, "sc"));
                            }
                            let mut wait = self.policy.backoff(failures);
                            if code == API_ERATELIMIT {
                                wait = wait.max(self.policy.ratelimit_min);
                            }
                            sleep_cancellable(wait, cancel).await?;
                        }
                        c if c < 0 => return Err(map_api_error(c, "sc")),
                        _ => return Err(invalid("sc: response is a non-negative integer")),
                    }
                }
                Value::Object(_) => {
                    let packets = match value.get("a") {
                        None | Some(Value::Null) => Vec::new(),
                        Some(Value::Array(items)) => items.clone(),
                        Some(_) => return Err(invalid("sc: `a` is not an array")),
                    };
                    return Ok(ActionFetch::Batch(RawActions {
                        packets,
                        sn: str_field(&value, "sn").map(str::to_string),
                        wait_url: str_field(&value, "w").map(str::to_string),
                        incomplete: value.get("ir").and_then(Value::as_i64) == Some(1),
                    }));
                }
                _ => return Err(invalid("sc: response is neither an object nor an integer")),
            }
        }
    }

    /// Obtains the download URL (`g`: `g` = 1, `n`, `ssl` = 2. `v` is not attached = a single URL).
    ///
    /// If the `e` of the response is `-17` (EOVERQUOTA) it is **the transfer quota being exceeded**,
    /// and `tl` (the remaining seconds) goes into the wording (the SDK's
    /// `CommandDirectRead::procresult`). `d` (suspended) is EBLOCKED.
    pub async fn download_url(
        &self,
        handle: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<DownloadTicket> {
        let command = json!({"a": "g", "g": 1, "n": handle, "ssl": 2});
        let response = match self.api(vec![command], cancel).await?.pop() {
            Some(Ok(value)) => value,
            Some(Err(code)) if code.is(API_EOVERQUOTA) => {
                return Err(transfer_quota_error("g", None));
            }
            Some(Err(code)) => return Err(code.into_app_error("g")),
            None => return Err(invalid("g: empty response")),
        };
        if let Some(code) = response.get("e").and_then(Value::as_i64)
            && code < 0
        {
            if code == API_EOVERQUOTA {
                let time_left = response.get("tl").and_then(Value::as_u64);
                return Err(transfer_quota_error("g", time_left));
            }
            return Err(map_api_error(code, "g"));
        }
        if response.get("d").is_some() {
            return Err(map_api_error(super::error::API_EBLOCKED, "g"));
        }
        let url = str_field(&response, "g")
            .ok_or_else(|| invalid("g: no download URL"))?
            .to_string();
        let size = response.get("s").and_then(Value::as_u64).unwrap_or(0);
        Ok(DownloadTicket { url, size })
    }

    /// Obtains the upload URL (`u`: `s`, `ssl` = 2).
    pub async fn upload_url(&self, size: u64, cancel: Option<&AtomicBool>) -> Result<String> {
        let response = self
            .api_one(json!({"a": "u", "s": size, "ssl": 2}), "u", cancel)
            .await?;
        str_field(&response, "p")
            .map(str::to_string)
            .ok_or_else(|| invalid("u: no upload URL"))
    }

    /// Creates nodes (`p`: `t`, `n`, `sm` = 1). `v` = 4 is not attached: the response takes the form
    /// `{"e":[],"fh":[]}` and no new node is returned (measurement). `nodes` are the elements of the
    /// SDK's `n` array (`h` = upload token / `t` / `a` / `k` …), and assembling them is the caller's
    /// job. Returns the new nodes of the response `f`. If `e` (per-node failures; an array `[-9]` or
    /// a sparse object `{"1":-9}`) has a negative number, the first one becomes the error.
    pub async fn put_nodes(
        &self,
        parent: &str,
        nodes: Vec<Value>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<RawNode>> {
        let command = json!({"a": "p", "t": parent, "n": nodes, "sm": 1});
        let response = self.api_one(command, "p", cancel).await?;
        if let Some(errors) = response.get("e") {
            let first = match errors {
                Value::Array(items) => items.iter().filter_map(Value::as_i64).find(|c| *c < 0),
                Value::Object(map) => map.values().filter_map(Value::as_i64).find(|c| *c < 0),
                _ => None,
            };
            if let Some(code) = first {
                return Err(map_api_error(code, "p"));
            }
        }
        Ok(response
            .get("f")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(RawNode::from_value).collect())
            .unwrap_or_default())
    }

    /// Moves a node (`m`).
    pub async fn move_node(
        &self,
        handle: &str,
        new_parent: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<()> {
        self.api_one(json!({"a": "m", "n": handle, "t": new_parent}), "m", cancel)
            .await
            .map(|_| ())
    }

    /// Deletes a node (`d`).
    pub async fn delete_node(&self, handle: &str, cancel: Option<&AtomicBool>) -> Result<()> {
        self.api_one(json!({"a": "d", "n": handle}), "d", cancel)
            .await
            .map(|_| ())
    }

    /// Replaces the attributes of a node (`a`: `n`, `at` = the base64url of the encrypted attributes).
    pub async fn set_node_attributes(
        &self,
        handle: &str,
        attributes_b64: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<()> {
        self.api_one(
            json!({"a": "a", "n": handle, "at": attributes_b64}),
            "a",
            cancel,
        )
        .await
        .map(|_| ())
    }

    // ─── Raw HTTP for transfers (used by M3's transfer.rs) ───────────

    /// Builds (without sending) the range fetch of the download URL (`GET <url>/<start>-<end>`,
    /// inclusive of `end`). It is in the form to hand to the shared streaming part
    /// (`spawn_streaming_download`), and the checks (the 509 transfer quota, the 429 resend) are done
    /// by the receiving side (`transfer::open_reader`). **The URL carries a token, so it is not
    /// output to the log**.
    pub fn download_request(
        &self,
        url: &str,
        start: u64,
        end_inclusive: u64,
    ) -> reqwest::RequestBuilder {
        self.transfer.get(format!(
            "{}/{start}-{end_inclusive}",
            url.trim_end_matches('/')
        ))
    }

    /// Sends a chunk to the upload URL (`POST <url>/<offset>`. `?d=` is not attached).
    ///
    /// Response body: empty or `0` → [`UploadChunkResponse::Continue`]; a base64url token (36
    /// characters in the SDK) → [`UploadChunkResponse::Completed`]; a negative number → an API error.
    pub async fn upload_chunk(
        &self,
        url: &str,
        offset: u64,
        body: Vec<u8>,
    ) -> Result<UploadChunkResponse> {
        let target = format!("{}/{offset}", url.trim_end_matches('/'));
        let response = self
            .upload
            .post(&target)
            .timeout(http_client::upload_timeout_with(
                self.upload_idle,
                body.len() as u64,
            ))
            .body(body)
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, "MEGA upload"))?;
        let status = response.status();
        let time_left = response
            .headers()
            .get("x-mega-time-left")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let text = response
            .text()
            .await
            .map_err(|e| map_reqwest_error(e, "MEGA upload"))?;
        if !status.is_success() {
            return Err(map_http_status(status, time_left, "MEGA upload"));
        }
        parse_upload_response(text.trim())
    }
}

/// Interpretation of the upload response body.
fn parse_upload_response(text: &str) -> Result<UploadChunkResponse> {
    if text.is_empty() || text == "0" {
        return Ok(UploadChunkResponse::Continue);
    }
    if let Ok(code) = text.parse::<i64>() {
        return if code < 0 {
            Err(map_api_error(code, "MEGA upload"))
        } else {
            Err(invalid("MEGA upload: unexpected numeric response"))
        };
    }
    let is_token = (20..=100).contains(&text.len())
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if is_token {
        Ok(UploadChunkResponse::Completed(text.to_string()))
    } else {
        Err(invalid("MEGA upload: unrecognized response"))
    }
}

/// Derives the keys for sign-in. The return value is `(password key, material for uh)`.
fn derive_login_keys(
    version: i64,
    password: &str,
    email_lower: &str,
    salt: &[u8],
) -> ([u8; 16], Vec<u8>) {
    if version == 2 {
        let (key, hash) = crypto::derive_v2(password.as_bytes(), salt);
        (key, hash.to_vec())
    } else {
        let key = prepare_key_v1(&utf8_to_a32_for_js(password));
        let hash = stringhash64(email_lower, &key);
        (key, hash.to_vec())
    }
}

/// Verification of `tsid` (the session of an account without an RSA key pair) (the SDK's
/// `checktsid`): the result of ECB-encrypting the first 16 bytes with the master key matches the
/// last 16 bytes.
fn check_tsid(master_key: &[u8; 16], sid: &[u8]) -> bool {
    if sid.len() != SID_LEN {
        return false;
    }
    let mut head = [0u8; 16];
    head.copy_from_slice(&sid[..16]);
    if aes_ecb_encrypt(master_key, &mut head).is_err() {
        return false;
    }
    head == sid[SID_LEN - 16..]
}

/// Whether bytes 16..27 of the sid (the 11 base64url characters of the user handle) match `u`.
fn sid_matches_user(sid: &[u8; SID_LEN], user_handle: &str) -> bool {
    let Ok(embedded) = std::str::from_utf8(&sid[16..27]) else {
        return false;
    };
    match (b64_decode(embedded), b64_decode(user_handle)) {
        (Ok(a), Ok(b)) => a.len() == 8 && a == b,
        _ => false,
    }
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
