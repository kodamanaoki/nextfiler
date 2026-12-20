use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, RefreshError, ServiceType};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::auth::oauth_callback_page::{self, CallbackOutcome};
use base64::Engine;
use rand::RngExt;
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime};

/// The listener port of the pCloud token flow (#2534). It must match the Redirect URI
/// `http://localhost:48486` of the app registration exactly.
const PCLOUD_CALLBACK_PORT: u16 = 48486;
/// The fixed listener ports of Dropbox and Box: both match the redirect URI exactly, port included.
const DROPBOX_CALLBACK_PORT: u16 = 48484;
const BOX_CALLBACK_PORT: u16 = 48485;
/// The upper limit for waiting on the read of one callback connection, in both flows. The
/// connections are handled one at a time, so a connection that sends nothing (a browser's
/// preconnect, or another account connecting to the port, #3218) would otherwise hold the
/// authorization response behind it until the overall deadline.
const CALLBACK_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// The most bytes of one callback request that are read (the request line and headers).
const CALLBACK_REQUEST_LIMIT: usize = 4096;
/// The overall deadline of one sign-in, from opening the browser to the authorization response.
const CALLBACK_DEADLINE: Duration = Duration::from_secs(120);
/// How many ephemeral ports are tried when the IPv6 loopback side of one is already taken.
const EPHEMERAL_BIND_ATTEMPTS: usize = 8;
/// `WSAEAFNOSUPPORT`: the IPv6 stack is not there at all.
const WSAEAFNOSUPPORT: i32 = 10047;
/// The upper limit of one request to an authorization or user-info endpoint (#3142). The token
/// refreshes are serialized per service (`AuthService`'s refresh gate) and the on-demand one runs
/// on the file operations' path, so a request with no answer (a half-open connection after resume
/// from sleep) must end: without a limit it held the gate, and every operation of the service
/// waiting on it, until a restart. Far longer than an answer takes.
const TOKEN_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// The HTTP client of every request this provider sends: the common settings plus a timeout
/// ([`TOKEN_REQUEST_TIMEOUT`]; tests pass a short one).
fn token_client(timeout: Duration) -> reqwest::Client {
    crate::infrastructure::http_client::builder()
        .timeout(timeout)
        .build()
        .expect("an HTTP client with a timeout should be creatable")
}

/// The lifetime of an access token whose response gives none that can be used.
const DEFAULT_TOKEN_LIFETIME: Duration = Duration::from_secs(3600);

/// When the access token of a token response expires, from its `expires_in` (seconds).
///
/// A lifetime that is missing, unreadable, or leads past the last instant a `SystemTime` holds
/// (the year 30828 on Windows; the plain addition panics there, #3430) counts as
/// [`DEFAULT_TOKEN_LIFETIME`]: at worst the token is refreshed more often than needed.
fn token_expiry(json: &serde_json::Value) -> SystemTime {
    let now = SystemTime::now();
    json.get("expires_in")
        .and_then(|v| v.as_u64())
        .and_then(|secs| now.checked_add(Duration::from_secs(secs)))
        .unwrap_or(now + DEFAULT_TOKEN_LIFETIME)
}

/// The refresh token a debug build sends to `NEXTFILER_DEBUG_TOKEN_REFRESH_URL` instead of the
/// real one (#3164 review): measuring a request with no answer needs no credentials.
const DEBUG_REFRESH_TOKEN: &str = "nextfiler-debug-refresh-token";

/// Whether `url` is `http(s)` to a loopback address — the only place a debug build sends its
/// refresh to (#3164 review), so a mistyped variable cannot send a request off the machine.
fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    match parsed.host() {
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// The listener of an OAuth callback: **both loopback addresses on one port** (#3218).
///
/// The redirect URI says `http://localhost:<port>`, and a browser may resolve `localhost` to `::1`
/// before `127.0.0.1` (`getaddrinfo` does on Windows). A listener on `127.0.0.1` alone leaves
/// `[::1]:<port>` free for another account on the machine, and the authorization response — for
/// pCloud the access token itself — goes to whoever holds it. So both addresses are bound, and if
/// either is taken the sign-in fails here, before the browser is opened.
///
/// A wildcard listener (`[::]` / `0.0.0.0`) on the same port does not take the callback: Windows
/// hands a connection to the most specific binding, whichever was bound first (measured).
struct CallbackListener {
    v4: tokio::net::TcpListener,
    /// `None` only when the machine has no IPv6 stack, where nobody can listen on `::1` either.
    v6: Option<tokio::net::TcpListener>,
    port: u16,
}

impl CallbackListener {
    /// Binds `127.0.0.1:port` and `[::1]:port`. `port == 0` picks an ephemeral port, and one
    /// whose IPv6 side is already taken is given up for another.
    async fn bind(port: u16) -> Result<Self, AppError> {
        let attempts = if port == 0 {
            EPHEMERAL_BIND_ATTEMPTS
        } else {
            1
        };
        let mut last_error = None;
        for _ in 0..attempts {
            let v4_addr = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port));
            let v4 = tokio::net::TcpListener::bind(v4_addr)
                .await
                .map_err(|e| Self::bind_error(v4_addr, &e))?;
            let port = v4
                .local_addr()
                .map_err(|e| Self::bind_error(v4_addr, &e))?
                .port();
            let v6_addr = std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port));
            match tokio::net::TcpListener::bind(v6_addr).await {
                Ok(v6) => {
                    return Ok(Self {
                        v4,
                        v6: Some(v6),
                        port,
                    });
                }
                Err(e) if Self::ipv6_is_unavailable(&e) => return Ok(Self { v4, v6: None, port }),
                Err(e) => last_error = Some(Self::bind_error(v6_addr, &e)),
            }
        }
        Err(last_error.expect("at least one bind attempt is made"))
    }

    /// Whether binding `::1` failed because the machine has no IPv6 loopback at all, rather than
    /// because someone holds the port.
    ///
    /// Not measured (this machine always has `::1`); it rests on the Winsock contract: a port held
    /// by someone else is `WSAEADDRINUSE` (`AddrInUse`) or `WSAEACCES` (`PermissionDenied`, the
    /// `SO_REUSEADDR` attempt measured in #3218), both of which abort. `WSAEADDRNOTAVAIL` says the
    /// address is not one of this machine's and `WSAEAFNOSUPPORT` that there is no IPv6 stack, and
    /// then no other account can listen on `::1` either.
    fn ipv6_is_unavailable(error: &std::io::Error) -> bool {
        error.kind() == std::io::ErrorKind::AddrNotAvailable
            || error.raw_os_error() == Some(WSAEAFNOSUPPORT)
    }

    fn bind_error(addr: std::net::SocketAddr, error: &std::io::Error) -> AppError {
        AppError::AuthenticationError(format!("{addr}: {error}").into())
    }

    fn port(&self) -> u16 {
        self.port
    }

    /// The next connection on either address. `TcpListener::accept` is cancel-safe, so the
    /// losing side of the `select!` loses no connection.
    ///
    /// A connection the peer reset or aborted before it was accepted (Windows `accept` reports it
    /// as `WSAECONNRESET`) is skipped: like a connection that sends nothing, it must not let
    /// someone else end the sign-in (#3218). Only a failure of the listener itself is returned.
    async fn accept(&self) -> std::io::Result<tokio::net::TcpStream> {
        loop {
            let accepted = match &self.v6 {
                Some(v6) => tokio::select! {
                    accepted = self.v4.accept() => accepted,
                    accepted = v6.accept() => accepted,
                },
                None => self.v4.accept().await,
            };
            match accepted {
                Ok((stream, _)) => return Ok(stream),
                Err(e) if Self::is_failure_of_one_connection(&e) => continue,
                Err(e) => return Err(e),
            }
        }
    }

    /// Whether an `accept` error concerns only the connection being accepted, not the listener.
    fn is_failure_of_one_connection(error: &std::io::Error) -> bool {
        matches!(
            error.kind(),
            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
        )
    }
}

/// The classification of one connection that arrived in the token flow
/// ([`OAuthTokenProvider::classify_implicit_request`]).
#[derive(Debug, PartialEq, Eq)]
enum ImplicitRequest {
    /// Right after the redirect. Return the relay page and keep listening.
    Relay,
    /// Not an authorization response (`/favicon.ico` and the like). Return 404 and keep listening.
    Ignore,
    /// An authorization response. The outcome is decided.
    Done(CallbackOutcome),
}

/// The OAuth error codes of a token endpoint that prove **the refresh token itself** dead (RFC
/// 6749 §5.2: invalid, expired or revoked): the only answer that clears the stored token (#3167,
/// #3174). A refusal of the client (`invalid_client`, `unauthorized_client`) is not one: the
/// client credentials can be put right (a client secret not yet updated in the settings) and the
/// same refresh token then works, so it is [`RefreshError::Declined`] and the token is kept
/// (#3174 review).
const REFRESH_REJECTION_CODES: &[&str] = &["invalid_grant"];

/// The OAuth error codes that say the endpoint cannot answer **for now** (RFC 6749 §4.1.2.1):
/// the same refresh may succeed later, so a running session is kept (#3173). Any other code that
/// is not a rejection is [`RefreshError::Declined`]: retrying will not cure it.
const REFRESH_TRANSIENT_CODES: &[&str] = &["temporarily_unavailable", "server_error"];

#[derive(Default)]
pub struct OAuthTokenProvider;

impl OAuthTokenProvider {
    pub fn new() -> Self {
        Self
    }

    /// Generates a PKCE code_verifier (a random string of 43-128 characters).
    fn generate_code_verifier() -> String {
        let mut rng = rand::rng();
        let bytes: Vec<u8> = (0..32).map(|_| rng.random::<u8>()).collect();
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    }

    /// Generates the S256 code_challenge from the code_verifier.
    fn generate_code_challenge(verifier: &str) -> String {
        let hash = Sha256::digest(verifier.as_bytes());
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hash)
    }

    /// Interprets one HTTP request of the callback.
    ///
    /// The point is that it **does not return a `Result`** (#1659). When the issue was filed this
    /// was `Result<String, AppError>`, and when the caller bailed out with `?`, the `stream` was
    /// dropped without reaching `write_all`, so the browser received an empty response and showed
    /// something like "This page isn't working". Making it a total function cannot even express the
    /// state "there is nothing to return", and a page always corresponds to one of the
    /// [`CallbackOutcome`]s (the `match` of `oauth_callback_page::response_for` is exhaustive).
    ///
    /// **A code whose `state` is missing or differs is made a failure** (#3220, the login CSRF of
    /// RFC 6749 §10.12): someone else's code sent to the listening port would sign the app in to
    /// their account. PKCE makes such a code fail at the exchange, but Box has no PKCE. A decline
    /// or error response saves nothing, so `state` is not asked of it.
    fn interpret_callback(request: &str, expected_state: &str) -> CallbackOutcome {
        // Extract the parameters from the form GET /?code=AUTH_CODE&...
        let first_line = request.lines().next().unwrap_or("");
        let path = first_line.split_whitespace().nth(1).unwrap_or("");
        let url = match url::Url::parse(&format!("http://localhost{}", path)) {
            Ok(url) => url,
            Err(e) => return CallbackOutcome::Failed(e.to_string()),
        };
        let param = |name: &str| {
            url.query_pairs()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.to_string())
        };

        if let Some(code) = param("code") {
            if param("state").as_deref() != Some(expected_state) {
                return CallbackOutcome::Failed("state mismatch".to_string());
            }
            return CallbackOutcome::Success(code);
        }
        // Declining or canceling on the consent screen. `access_denied` is a value defined in the
        // authorization error response of RFC 6749 §4.1.2.1, and Microsoft / Google / Dropbox / Box
        // all return it. It is a normal operation of the user's own will, so it is treated
        // separately from a failure.
        if param("error").as_deref() == Some("access_denied") {
            return CallbackOutcome::Denied;
        }
        // Some services have no `error_description`, so `error` is looked at next. If neither is
        // present, the code is simply not there (including the case where the request is not even an
        // authorization response).
        CallbackOutcome::Failed(
            param("error_description")
                .or_else(|| param("error"))
                .unwrap_or_else(|| "authorization code not found".to_string()),
        )
    }

    /// Maps the interpretation result to the app-side error type.
    ///
    /// Only the decline becomes `AuthenticationCancelled` because its `severity()` is `Notice`
    /// (an informational toast), and its surface differs from the `Blocking` (modal) of
    /// `AuthenticationError`. Showing a modal for a "decline" the user pressed themselves is poor
    /// form.
    fn outcome_into_result(outcome: CallbackOutcome) -> Result<String, AppError> {
        match outcome {
            CallbackOutcome::Success(code) => Ok(code),
            CallbackOutcome::Denied => Err(AppError::AuthenticationCancelled),
            CallbackOutcome::Failed(detail) => Err(AppError::AuthenticationError(
                ErrorDetail::with_diagnostic("error-detail-sign-in-failed", detail),
            )),
        }
    }

    /// Whether one request of the authorization code flow is the authorization response: the
    /// redirect target `/` carrying `code` or `error` (#3218). Anything else — `/favicon.ico`, a
    /// bare `/`, a request from someone else probing the port — must not settle the sign-in.
    fn is_authorization_response(request: &str) -> bool {
        let first_line = request.lines().next().unwrap_or("");
        let path = first_line.split_whitespace().nth(1).unwrap_or("");
        let Ok(url) = url::Url::parse(&format!("http://localhost{}", path)) else {
            return false;
        };
        url.path() == "/" && url.query_pairs().any(|(k, _)| k == "code" || k == "error")
    }

    /// Reads one callback request, **up to the end of its headers**, within `read_timeout` for the
    /// whole request and at most [`CALLBACK_REQUEST_LIMIT`] bytes. Returns `None` when no complete
    /// request line arrived (a silent, timed-out, broken or closed connection).
    ///
    /// One `read` is not enough: TCP may deliver the request line in pieces, and classifying the
    /// first piece would answer a real callback with 404 — or exchange a truncated code (#3218
    /// review). Reading on to the blank line, not just the request line, matters too: closing a
    /// socket with unread data makes Windows reset the connection instead of closing it, and the
    /// browser would show a connection error rather than the page. Once the request line is
    /// complete, a deadline or the size limit ends the read with what has arrived.
    async fn read_request(
        stream: &mut tokio::net::TcpStream,
        read_timeout: Duration,
    ) -> Option<String> {
        let deadline = tokio::time::Instant::now() + read_timeout;
        // A callback GET has no body, so whatever followed the blank line is dropped.
        let (head, _) = Self::read_head(stream, deadline).await?;
        Some(String::from_utf8_lossy(&head).into_owned())
    }

    /// Reads up to the end of the headers by `deadline`, within [`CALLBACK_REQUEST_LIMIT`] bytes.
    /// Returns the headers (with the blank line) and the bytes already read past them — the start
    /// of a body that arrived in the same chunk. `None` when no complete request line arrived.
    async fn read_head(
        stream: &mut tokio::net::TcpStream,
        deadline: tokio::time::Instant,
    ) -> Option<(Vec<u8>, Vec<u8>)> {
        use tokio::io::AsyncReadExt;

        let mut head = Vec::new();
        let mut rest = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            if let Some(end) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                rest = head.split_off(end + 4);
                break;
            }
            if head.len() >= CALLBACK_REQUEST_LIMIT {
                break;
            }
            let room = (CALLBACK_REQUEST_LIMIT - head.len()).min(chunk.len());
            match tokio::time::timeout_at(deadline, stream.read(&mut chunk[..room])).await {
                Ok(Ok(0)) | Err(_) => break,
                Ok(Ok(n)) => head.extend_from_slice(&chunk[..n]),
                Ok(Err(_)) => return None,
            }
        }
        // Without the end of the request line the target may be cut short.
        if !head.contains(&b'\n') {
            return None;
        }
        Some((head, rest))
    }

    /// Reads one request of the token flow: the headers as [`read_request`](Self::read_request)
    /// does, then the body its `Content-Length` announces (#3219: the relay page `POST`s the
    /// fragment to `/cb`).
    ///
    /// The whole request stays within one `read_timeout` and [`CALLBACK_REQUEST_LIMIT`] bytes, so
    /// a sender that announces more than it sends, or more than the limit, cannot hold the listener.
    ///
    /// **Only a complete request is returned** (#3219 review). The body carries the token, so a
    /// part of it must not be classified: a connection cut inside the `access_token` value after
    /// `state` arrived would settle the sign-in with a truncated token. Headers that do not end
    /// within the limit or the deadline, a body that does not reach its `Content-Length` (deadline,
    /// end of stream, read error), and a body announced beyond the limit all return `None`, and the
    /// listener moves on to the next connection — the same as an unfinished request line.
    async fn read_request_with_body(
        stream: &mut tokio::net::TcpStream,
        read_timeout: Duration,
    ) -> Option<(String, String)> {
        use tokio::io::AsyncReadExt;

        let deadline = tokio::time::Instant::now() + read_timeout;
        let (head, mut body) = Self::read_head(stream, deadline).await?;
        if !head.ends_with(b"\r\n\r\n") {
            return None;
        }
        let room = CALLBACK_REQUEST_LIMIT.saturating_sub(head.len());
        let head = String::from_utf8_lossy(&head).into_owned();
        let announced = head
            .lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if announced > room {
            return None;
        }
        let mut chunk = [0u8; 1024];
        while body.len() < announced {
            let want = (announced - body.len()).min(chunk.len());
            match tokio::time::timeout_at(deadline, stream.read(&mut chunk[..want])).await {
                Ok(Ok(0)) | Err(_) | Ok(Err(_)) => return None,
                Ok(Ok(n)) => body.extend_from_slice(&chunk[..n]),
            }
        }
        body.truncate(announced);
        Some((head, String::from_utf8_lossy(&body).into_owned()))
    }

    /// Handles one connection of the authorization code flow. Returns `Some` only for the
    /// authorization response, and **only after returning its page to the browser**.
    ///
    /// Once an authorization response is read there is **not a single `?` before the write**: the
    /// regression of #1659 was exactly the "bail out before writing" shape, so do not add an early
    /// `return` after the classification — the socket-level tests in `tests` fail on it. A
    /// connection that sends nothing within `read_timeout`, fails to read, or is not an
    /// authorization response (answered with 404) leaves the outcome open (#3218).
    async fn serve_code_connection(
        stream: &mut tokio::net::TcpStream,
        expected_state: &str,
        read_timeout: Duration,
    ) -> Option<Result<String, AppError>> {
        use tokio::io::AsyncWriteExt;

        // No request arrived, so there is nobody to answer.
        let request = Self::read_request(stream, read_timeout).await?;
        let (response, result) = if Self::is_authorization_response(&request) {
            let outcome = Self::interpret_callback(&request, expected_state);
            (
                oauth_callback_page::response_for(&outcome),
                Some(Self::outcome_into_result(outcome)),
            )
        } else {
            (oauth_callback_page::not_found_response(), None)
        };
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.flush().await;
        result
    }

    /// Keeps accepting connections until the authorization response of the code flow arrives, and
    /// returns the authorization code (#3218). The deadline is applied from outside by the caller.
    async fn await_authorization_code(
        listener: &CallbackListener,
        expected_state: &str,
        read_timeout: Duration,
    ) -> Result<String, AppError> {
        loop {
            let mut stream = listener
                .accept()
                .await
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
            if let Some(result) =
                Self::serve_code_connection(&mut stream, expected_state, read_timeout).await
            {
                return result;
            }
        }
    }

    /// Classifies one connection that arrived in the token (implicit) flow (pCloud, #2534).
    ///
    /// - `GET /` without a query … right after the redirect. The token is in the fragment and has
    ///   not arrived yet, so the relay page is returned to have it posted to `/cb`
    ///   ([`ImplicitRequest::Relay`]).
    /// - `POST /cb` … an authorization response whose parameters are the fragment, sent as the
    ///   body (`body`). The outcome is decided here.
    /// - `GET /` with a query … an authorization response too: an entry for services that return
    ///   errors in the query rather than the fragment.
    /// - Anything else (`/favicon.ico` and the like) … not an authorization response. Keep
    ///   listening. **That includes `GET /cb?access_token=…`**: nothing navigates there since
    ///   #3219, and a token is not taken from a URL the browser history records.
    ///
    /// **A token whose `state` does not match is made a failure.** If someone else sent a token to
    /// the listening port, they could make the app save another person's account as the user's own
    /// (the CSRF of RFC 6749 §10.12). A decline or error response saves nothing, so `state` is not
    /// asked of it.
    fn classify_implicit_request(
        request: &str,
        body: &str,
        expected_state: &str,
    ) -> ImplicitRequest {
        let first_line = request.lines().next().unwrap_or("");
        let mut parts = first_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let path = parts.next().unwrap_or("");
        let url = match url::Url::parse(&format!("http://localhost{}", path)) {
            Ok(url) => url,
            Err(e) => return ImplicitRequest::Done(CallbackOutcome::Failed(e.to_string())),
        };
        let params: Vec<(String, String)> = match (method, url.path()) {
            ("GET", "/") if url.query().is_none() => return ImplicitRequest::Relay,
            ("GET", "/") => url.query_pairs().into_owned().collect(),
            ("POST", "/cb") => url::form_urlencoded::parse(body.as_bytes())
                .into_owned()
                .collect(),
            _ => return ImplicitRequest::Ignore,
        };
        let param = |name: &str| {
            params
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
        };
        if let Some(token) = param("access_token") {
            if param("state").as_deref() != Some(expected_state) {
                return ImplicitRequest::Done(CallbackOutcome::Failed(
                    "state mismatch".to_string(),
                ));
            }
            return ImplicitRequest::Done(CallbackOutcome::Success(token));
        }
        if param("error").as_deref() == Some("access_denied") {
            return ImplicitRequest::Done(CallbackOutcome::Denied);
        }
        ImplicitRequest::Done(CallbackOutcome::Failed(
            param("error_description")
                .or_else(|| param("error"))
                .unwrap_or_else(|| "access token not found".to_string()),
        ))
    }

    /// Handles one connection of the token flow. Returns `Some` only for a connection whose outcome
    /// is decided.
    ///
    /// Like [`serve_code_connection`](Self::serve_code_connection), once a request is read it
    /// leaves **only after writing a response to the browser, whatever the classification** (there
    /// is no `?` before the write).
    async fn serve_implicit_connection(
        stream: &mut tokio::net::TcpStream,
        expected_state: &str,
        read_timeout: Duration,
    ) -> Option<Result<String, AppError>> {
        use tokio::io::AsyncWriteExt;

        // A deadline expiry or a broken connection carries no request, so it moves on to the next
        // connection: a connection reset by someone else must not end the sign-in either (#3218).
        let (request, body) = Self::read_request_with_body(stream, read_timeout).await?;
        let request = Self::classify_implicit_request(&request, &body, expected_state);
        let (response, result) = match request {
            ImplicitRequest::Relay => (oauth_callback_page::relay_response(), None),
            ImplicitRequest::Ignore => (oauth_callback_page::not_found_response(), None),
            ImplicitRequest::Done(outcome) => (
                oauth_callback_page::response_for(&outcome),
                Some(Self::outcome_into_result(outcome)),
            ),
        };
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.flush().await;
        result
    }

    /// Keeps accepting connections until the authorization response arrives, and returns the token
    /// (pCloud, #2534).
    ///
    /// The token flow needs two connections — "the redirect (`/`) → the relay page's `POST` to
    /// `/cb`" — and in between the browser may also come to fetch `/favicon.ico`. The deadline
    /// is applied from outside by the caller.
    async fn await_implicit_token(
        listener: &CallbackListener,
        expected_state: &str,
        read_timeout: Duration,
    ) -> Result<String, AppError> {
        loop {
            let mut stream = listener
                .accept()
                .await
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
            if let Some(result) =
                Self::serve_implicit_connection(&mut stream, expected_state, read_timeout).await
            {
                return result;
            }
        }
    }

    /// The pCloud sign-in (token flow, #2534).
    ///
    /// The exchange of an authorization code (`oauth2_token`) needs a `client_secret` and has no
    /// PKCE, so it cannot be used. The token flow completes with `client_id` alone. The redirect
    /// URI must match the app registration exactly, so the port is fixed (next after 48484 Dropbox
    /// / 48485 Box).
    ///
    /// The `hostname` in the response (`api` / `eapi`) is **not saved**. So that no
    /// service-specific field has to be added to the token, the FS side tries `userinfo` against
    /// both hosts to decide the region
    /// ([`PCLOUD_API_HOSTS`](crate::domain::auth::PCLOUD_API_HOSTS)).
    async fn login_pcloud(config: &AuthConfig) -> Result<AuthToken, AppError> {
        // Bound before the browser is opened: a port taken on either loopback address ends the
        // sign-in here (#3218).
        let listener = CallbackListener::bind(PCLOUD_CALLBACK_PORT).await?;
        let redirect_uri = format!("http://localhost:{}", PCLOUD_CALLBACK_PORT);
        let state = Self::generate_code_verifier();
        let auth_url = format!(
            "{}?client_id={}&response_type=token&redirect_uri={}&state={}",
            Self::auth_endpoint_url(config)?,
            urlencoding::encode(&config.client_id),
            urlencoding::encode(&redirect_uri),
            state,
        );
        Self::open_browser(&auth_url)?;

        let access_token = tokio::time::timeout(
            CALLBACK_DEADLINE,
            Self::await_implicit_token(&listener, &state, CALLBACK_READ_TIMEOUT),
        )
        .await
        .map_err(|_| {
            AppError::AuthenticationError(ErrorDetail::key("error-detail-auth-timeout"))
        })??;

        let mut token = AuthToken {
            access_token,
            refresh_token: None,
            expires_at: Some(SystemTime::now() + crate::domain::auth::PCLOUD_TOKEN_LIFETIME),
            user_display_name: None,
            user_email: None,
            organization_name: None,
        };
        if let Ok((name, email, org)) =
            Self::fetch_user_info(&config.service_type, &token.access_token).await
        {
            token.user_display_name = name;
            token.user_email = email;
            token.organization_name = org;
        }
        Ok(token)
    }

    /// Fetches the email address from pCloud `userinfo`.
    ///
    /// The account's region is unknown, so both hosts are tried in turn. The other host returns
    /// `result: 2094`, so the one with `result: 0` is taken. If neither works, an empty result is
    /// returned (user info is unrelated to the validity of the token).
    async fn fetch_pcloud_user_info(
        access_token: &str,
    ) -> Result<(Option<String>, Option<String>, Option<String>), AppError> {
        let client = token_client(TOKEN_REQUEST_TIMEOUT);
        for host in crate::domain::auth::PCLOUD_API_HOSTS {
            let response = client
                .get(format!("https://{host}/userinfo"))
                .bearer_auth(access_token)
                .send()
                .await
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
            let Ok(json) = response.json::<serde_json::Value>().await else {
                continue;
            };
            if json.get("result").and_then(|v| v.as_u64()) == Some(0) {
                let email = json.get("email").and_then(|v| v.as_str()).map(String::from);
                return Ok((None, email, None));
            }
        }
        Ok((None, None, None))
    }

    /// Returns the token endpoint URL. A Microsoft tenant id that would change its meaning is
    /// an error (#3298).
    fn token_endpoint_url(config: &AuthConfig) -> Result<String, AppError> {
        Ok(match config.service_type {
            ServiceType::GoogleDrive => "https://oauth2.googleapis.com/token".to_string(),
            ServiceType::Dropbox => "https://api.dropboxapi.com/oauth2/token".to_string(),
            ServiceType::Box => "https://api.box.com/oauth2/token".to_string(),
            _ => format!(
                "https://login.microsoftonline.com/{}/oauth2/v2.0/token",
                config.tenant_segment()?
            ),
        })
    }

    /// The endpoint a debug build is told to exchange refresh tokens at instead of the token
    /// endpoint, `NEXTFILER_DEBUG_TOKEN_REFRESH_URL` (#3164): one that accepts and never answers
    /// checks on a real machine that a refresh with no answer ends with
    /// [`TOKEN_REQUEST_TIMEOUT`]. It applies to every refresh (on-demand, forced and background)
    /// of every service, and only to the refresh: the sign-in exchanges keep the real endpoint.
    fn debug_refresh_url() -> Option<String> {
        #[cfg(debug_assertions)]
        if let Ok(url) = std::env::var("NEXTFILER_DEBUG_TOKEN_REFRESH_URL") {
            return Some(url);
        }
        None
    }

    /// The refresh of a debug build pointed at `url` by `NEXTFILER_DEBUG_TOKEN_REFRESH_URL`
    /// (#3164 review). It only measures how the request ends, so it **never carries the real
    /// credentials and never succeeds**: the form holds a dummy refresh token and no client
    /// secret, a URL off the machine is not contacted at all, and whatever the endpoint answers —
    /// a token, a refusal, or nothing until `timeout` — comes back as `Unavailable`. Adopting an
    /// answer would overwrite the session in memory and in the storage every instance shares;
    /// a refusal would clear it.
    async fn debug_refresh(config: &AuthConfig, url: &str, timeout: Duration) -> RefreshError {
        let unavailable =
            |detail: ErrorDetail| RefreshError::Unavailable(AppError::AuthenticationError(detail));
        if !is_loopback_url(url) {
            log::warn!("NEXTFILER_DEBUG_TOKEN_REFRESH_URL is not a loopback URL; not sent: {url}");
            return unavailable(ErrorDetail::with_diagnostic(
                "error-detail-server-operation-failed",
                format!("debug refresh URL is not a loopback URL: {url}"),
            ));
        }
        log::warn!("Token refresh sent to {url} (NEXTFILER_DEBUG_TOKEN_REFRESH_URL)");
        let config = AuthConfig {
            client_secret: None,
            ..config.clone()
        };
        // Neither a redirect nor a proxy may take the request off the machine (#3164 review): the
        // URL was checked, the connection must be to it.
        let client = crate::infrastructure::http_client::builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .expect("an HTTP client without redirects and proxies should be creatable");
        match Self::exchange_refresh_token_with(&client, &config, DEBUG_REFRESH_TOKEN, url).await {
            Err(
                RefreshError::Unavailable(e)
                | RefreshError::Rejected(e)
                | RefreshError::Declined(e),
            ) => RefreshError::Unavailable(e),
            Ok(_) => unavailable(ErrorDetail::with_diagnostic(
                "error-detail-server-operation-failed",
                format!("the debug refresh endpoint answered with a token; not adopted: {url}"),
            )),
        }
    }

    /// Returns the authorization endpoint URL. A Microsoft tenant id that would change its
    /// meaning is an error (#3298).
    fn auth_endpoint_url(config: &AuthConfig) -> Result<String, AppError> {
        Ok(match config.service_type {
            ServiceType::GoogleDrive => "https://accounts.google.com/o/oauth2/v2/auth".to_string(),
            ServiceType::Dropbox => "https://www.dropbox.com/oauth2/authorize".to_string(),
            ServiceType::Box => "https://account.box.com/api/oauth2/authorize".to_string(),
            ServiceType::PCloud => "https://my.pcloud.com/oauth2/authorize".to_string(),
            _ => format!(
                "https://login.microsoftonline.com/{}/oauth2/v2.0/authorize",
                config.tenant_segment()?
            ),
        })
    }

    /// Whether the authorization code flow uses PKCE (code_challenge / code_verifier).
    ///
    /// It is `false` for Box because Box does not support PKCE (authorize defines no
    /// code_challenge parameter, and trust is secured by the client_secret as a confidential
    /// client). The other services use PKCE as well.
    fn uses_pkce(config: &AuthConfig) -> bool {
        !matches!(config.service_type, ServiceType::Box)
    }

    /// The authorization URL of the code flow. Every service gets `state` (#3220).
    fn code_auth_url(
        config: &AuthConfig,
        redirect_uri: &str,
        state: &str,
        challenge: &str,
    ) -> Result<String, AppError> {
        let extra_params = match config.service_type {
            ServiceType::GoogleDrive => "&access_type=offline&prompt=consent",
            ServiceType::Dropbox => "&token_access_type=offline",
            _ => "",
        };
        // Box does not support PKCE, so code_challenge is not sent.
        let pkce_params = if Self::uses_pkce(config) {
            format!("&code_challenge={}&code_challenge_method=S256", challenge)
        } else {
            String::new()
        };
        Ok(format!(
            "{}?\
             client_id={}&response_type=code&redirect_uri={}&scope={}&state={}{}{}",
            Self::auth_endpoint_url(config)?,
            urlencoding::encode(&config.client_id),
            urlencoding::encode(redirect_uri),
            urlencoding::encode(&config.scopes.join(" ")),
            state,
            pkce_params,
            extra_params
        ))
    }

    /// Exchanges the authorization_code for a token.
    async fn exchange_code_for_token(
        config: &AuthConfig,
        code: &str,
        code_verifier: &str,
        redirect_uri: &str,
    ) -> Result<AuthToken, AppError> {
        let token_url = Self::token_endpoint_url(config)?;

        let client = token_client(TOKEN_REQUEST_TIMEOUT);
        let scope = config.scopes.join(" ");
        let mut params = vec![
            ("client_id", config.client_id.as_str()),
            ("scope", scope.as_str()),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("grant_type", "authorization_code"),
        ];
        // Box does not support PKCE, so code_verifier is not sent (sending it is expected to be
        // harmless, but there is no official guarantee of verification, so it is omitted to match
        // the documented behavior).
        if Self::uses_pkce(config) {
            params.push(("code_verifier", code_verifier));
        }
        let secret_owned;
        if let Some(secret) = &config.client_secret {
            secret_owned = secret.clone();
            params.push(("client_secret", secret_owned.as_str()));
        }

        let response = client
            .post(&token_url)
            .form(&params)
            .send()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        if let Some(error) = json.get("error") {
            let desc = json
                .get("error_description")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error");
            return Err(AppError::AuthenticationError(ErrorDetail::with_diagnostic(
                "error-detail-sign-in-failed",
                format!("{}: {}", error, desc),
            )));
        }

        let access_token = json["access_token"].as_str().unwrap_or("").to_string();
        let refresh_token = json
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .map(String::from);
        let expires_at = Some(token_expiry(&json));

        let mut token = AuthToken {
            access_token,
            refresh_token,
            expires_at,
            user_display_name: None,
            user_email: None,
            organization_name: None,
        };

        // Fetch the user info (a failure is ignored because the token itself is still valid).
        let user_info = Self::fetch_user_info(&config.service_type, &token.access_token).await;
        if let Ok((name, email, org)) = user_info {
            token.user_display_name = name;
            token.user_email = email;
            token.organization_name = org;
        }

        Ok(token)
    }

    /// Fetches the user info from the endpoint that corresponds to the service type.
    async fn fetch_user_info(
        service_type: &ServiceType,
        access_token: &str,
    ) -> Result<(Option<String>, Option<String>, Option<String>), AppError> {
        match service_type {
            ServiceType::GoogleDrive => Self::fetch_google_user_info(access_token).await,
            ServiceType::Dropbox => Self::fetch_dropbox_user_info(access_token).await,
            ServiceType::Box => Self::fetch_box_user_info(access_token).await,
            ServiceType::PCloud => Self::fetch_pcloud_user_info(access_token).await,
            _ => {
                Self::fetch_user_info_with_base("https://graph.microsoft.com/v1.0", access_token)
                    .await
            }
        }
    }

    /// Fetches the user info from the Dropbox users/get_current_account endpoint.
    async fn fetch_dropbox_user_info(
        access_token: &str,
    ) -> Result<(Option<String>, Option<String>, Option<String>), AppError> {
        let client = token_client(TOKEN_REQUEST_TIMEOUT);
        let response = client
            .post("https://api.dropboxapi.com/2/users/get_current_account")
            .bearer_auth(access_token)
            .header("Content-Type", "application/json")
            .body("null")
            .send()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        if !response.status().is_success() {
            return Ok((None, None, None));
        }

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        let name = json
            .get("name")
            .and_then(|v| v.get("display_name"))
            .and_then(|v| v.as_str())
            .map(String::from);
        let email = json.get("email").and_then(|v| v.as_str()).map(String::from);

        Ok((name, email, None))
    }

    /// Fetches the user info from the Box `GET /2.0/users/me` endpoint.
    async fn fetch_box_user_info(
        access_token: &str,
    ) -> Result<(Option<String>, Option<String>, Option<String>), AppError> {
        let client = token_client(TOKEN_REQUEST_TIMEOUT);
        let response = client
            .get("https://api.box.com/2.0/users/me?fields=name,login")
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        if !response.status().is_success() {
            return Ok((None, None, None));
        }

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        let name = json.get("name").and_then(|v| v.as_str()).map(String::from);
        // The `login` of Box is the primary email address.
        let email = json.get("login").and_then(|v| v.as_str()).map(String::from);

        Ok((name, email, None))
    }

    /// Fetches the user info from the Google OAuth2 userinfo endpoint.
    async fn fetch_google_user_info(
        access_token: &str,
    ) -> Result<(Option<String>, Option<String>, Option<String>), AppError> {
        let client = token_client(TOKEN_REQUEST_TIMEOUT);
        let response = client
            .get("https://www.googleapis.com/oauth2/v2/userinfo")
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        if !response.status().is_success() {
            return Ok((None, None, None));
        }

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        let name = json.get("name").and_then(|v| v.as_str()).map(String::from);
        let email = json.get("email").and_then(|v| v.as_str()).map(String::from);

        Ok((name, email, None))
    }

    async fn fetch_user_info_with_base(
        base_url: &str,
        access_token: &str,
    ) -> Result<(Option<String>, Option<String>, Option<String>), AppError> {
        let client = token_client(TOKEN_REQUEST_TIMEOUT);
        let url = format!(
            "{}/me?$select=displayName,mail,userPrincipalName,companyName",
            base_url
        );
        let response = client
            .get(&url)
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        if !response.status().is_success() {
            return Ok((None, None, None));
        }

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        let display_name = json
            .get("displayName")
            .and_then(|v| v.as_str())
            .map(String::from);
        let email = json
            .get("mail")
            .and_then(|v| v.as_str())
            .or_else(|| json.get("userPrincipalName").and_then(|v| v.as_str()))
            .map(String::from);
        let organization_name = json
            .get("companyName")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from);

        Ok((display_name, email, organization_name))
    }

    /// Opens the browser with ShellExecuteW.
    fn open_browser(url: &str) -> Result<(), AppError> {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::PCWSTR;

        let url_wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
        let open_wide: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();

        let result = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(open_wide.as_ptr()),
                PCWSTR(url_wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };

        if result.0 as usize <= 32 {
            Err(AppError::AuthenticationError(ErrorDetail::key(
                "error-detail-browser-launch-failed",
            )))
        } else {
            Ok(())
        }
    }

    /// Renews the token with the refresh_token.
    async fn refresh_token_async(
        config: &AuthConfig,
        refresh_token: &str,
    ) -> Result<AuthToken, RefreshError> {
        // A tenant id that cannot form the URL is a refusal that retrying will not cure; the stored
        // token stays, since it may still be valid once the setting is put right (#3298). Checked
        // before the debug endpoint is chosen, so that override never sends a refresh for it.
        let token_url = Self::token_endpoint_url(config).map_err(RefreshError::Declined)?;
        if let Some(url) = Self::debug_refresh_url() {
            return Err(Self::debug_refresh(config, &url, TOKEN_REQUEST_TIMEOUT).await);
        }
        let mut token =
            Self::exchange_refresh_token(config, refresh_token, &token_url, TOKEN_REQUEST_TIMEOUT)
                .await?;

        // Fetch the user info (a failure is ignored because the token itself is still valid).
        let user_info = Self::fetch_user_info(&config.service_type, &token.access_token).await;
        if let Ok((name, email, org)) = user_info {
            token.user_display_name = name;
            token.user_email = email;
            token.organization_name = org;
        }

        Ok(token)
    }

    /// Exchanges the refresh token at `token_url` and returns an AuthToken without user info.
    /// Attaching the user info is done by the caller. Taking token_url as an argument makes it
    /// possible to swap in a mock endpoint in tests.
    async fn exchange_refresh_token(
        config: &AuthConfig,
        refresh_token: &str,
        token_url: &str,
        timeout: Duration,
    ) -> Result<AuthToken, RefreshError> {
        Self::exchange_refresh_token_with(&token_client(timeout), config, refresh_token, token_url)
            .await
    }

    /// [`exchange_refresh_token`](Self::exchange_refresh_token) through a given client (the debug
    /// refresh passes one that stays on the machine).
    async fn exchange_refresh_token_with(
        client: &reqwest::Client,
        config: &AuthConfig,
        refresh_token: &str,
        token_url: &str,
    ) -> Result<AuthToken, RefreshError> {
        let scope = config.scopes.join(" ");
        let mut params = vec![
            ("client_id", config.client_id.as_str()),
            ("scope", scope.as_str()),
            ("refresh_token", refresh_token),
            ("grant_type", "refresh_token"),
        ];
        let secret_owned;
        if let Some(secret) = &config.client_secret {
            secret_owned = secret.clone();
            params.push(("client_secret", secret_owned.as_str()));
        }
        // Every failure is `Unavailable` unless the endpoint answered with a refusal: only a
        // rejection lets the caller delete the stored token (#3167), and only an unavailable
        // refresh keeps a running session (#3173).
        let unavailable =
            |detail: ErrorDetail| RefreshError::Unavailable(AppError::AuthenticationError(detail));
        let response = client
            .post(token_url)
            .form(&params)
            .send()
            .await
            .map_err(|e| unavailable(e.to_string().into()))?;
        let status = response.status();
        // Read the raw bytes: `text()` would replace invalid UTF-8, letting a corrupted body parse
        // as an OAuth refusal and delete the stored token.
        let body = response
            .bytes()
            .await
            .map_err(|e| unavailable(e.to_string().into()))?;
        let json: serde_json::Value = serde_json::from_slice(&body).map_err(|e| {
            unavailable(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                format!("HTTP {status}: {e}"),
            ))
        })?;

        if let Some(error) = json.get("error") {
            let desc = json
                .get("error_description")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let err = AppError::AuthenticationError(ErrorDetail::with_diagnostic(
                "error-detail-sign-in-failed",
                format!("{}: {}", error, desc),
            ));
            let code = error.as_str();
            let temporary = status.is_server_error()
                || status == reqwest::StatusCode::TOO_MANY_REQUESTS
                || code.is_some_and(|code| REFRESH_TRANSIENT_CODES.contains(&code));
            return Err(if temporary {
                RefreshError::Unavailable(err)
            } else if code.is_some_and(|code| REFRESH_REJECTION_CODES.contains(&code)) {
                RefreshError::Rejected(err)
            } else {
                // An answer, but not one of the codes above (a provider-specific code such as
                // `interaction_required`, `invalid_scope`, or an `error` that is not a string).
                RefreshError::Declined(err)
            });
        }
        if !status.is_success() {
            return Err(unavailable(ErrorDetail::with_diagnostic(
                "error-detail-server-operation-failed",
                format!("HTTP {status}"),
            )));
        }

        let access_token = json["access_token"].as_str().unwrap_or("").to_string();
        // The refresh token grant of Dropbox does not return the refresh_token again in the
        // response. When it is absent from the response, the existing refresh token is carried over
        // (dropping it would make a new sign-in mandatory at the next renewal and at the restore on
        // the next startup).
        let new_refresh_token = json
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .map(String::from)
            .or_else(|| Some(refresh_token.to_string()));
        let expires_at = Some(token_expiry(&json));

        Ok(AuthToken {
            access_token,
            refresh_token: new_refresh_token,
            expires_at,
            user_display_name: None,
            user_email: None,
            organization_name: None,
        })
    }

    /// Drives async work synchronously in a way that does not depend on the kind of runtime of the
    /// caller.
    ///
    /// `login` / `refresh` are also called from deep inside a synchronous FS call (a context where
    /// the ambient runtime is not necessarily multi-thread, such as on the current-thread runtime
    /// created by the fallback of `block_on_async`). `tokio::task::block_in_place` assumes a
    /// multi-thread runtime and panics on a current-thread one. To avoid this, an independent
    /// current-thread runtime is created on a dedicated OS thread and `block_on` is run there.
    /// (The same shape as the thread + dedicated runtime pattern of `async_utils::block_on_async`)
    fn block_on_dedicated<F, T>(future: F) -> Result<T, AppError>
    where
        F: std::future::Future<Output = Result<T, AppError>> + Send,
        T: Send,
    {
        std::thread::scope(|s| {
            s.spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                rt.block_on(future)
            })
            .join()
            .map_err(|e| {
                let msg = e
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| e.downcast_ref::<String>().map(|s| s.as_str()))
                    .unwrap_or("<unknown panic>");
                AppError::AuthenticationError(ErrorDetail::with_diagnostic(
                    "error-detail-unexpected-state",
                    format!("auth async thread panicked: {msg}"),
                ))
            })?
        })
    }
}

impl AuthTokenProvider for OAuthTokenProvider {
    fn login(&self, config: &AuthConfig, _parent: Option<isize>) -> Result<AuthToken, AppError> {
        Self::block_on_dedicated(async {
            // pCloud cannot use the authorization code flow (a secret is required, no PKCE), so it
            // takes a separate route.
            if config.service_type == ServiceType::PCloud {
                return Self::login_pcloud(config).await;
            }
            let verifier = Self::generate_code_verifier();
            let challenge = Self::generate_code_challenge(&verifier);
            let state = Self::generate_code_verifier();

            // 1. Start the local server (started first to obtain the port), on both loopback
            // addresses (#3218).
            // Dropbox / Box match the redirect_uri exactly, port included (there is no special
            // case allowing any port on localhost), so a fixed port is used. The user must register
            // the same redirect URI (http://localhost:<port>) in the Developer Console.
            let port = match config.service_type {
                ServiceType::Dropbox => DROPBOX_CALLBACK_PORT,
                ServiceType::Box => BOX_CALLBACK_PORT,
                _ => 0,
            };
            let listener = CallbackListener::bind(port).await?;
            let redirect_uri = format!("http://localhost:{}", listener.port());

            // 2. Build the authentication URL and open the browser.
            let auth_url = Self::code_auth_url(config, &redirect_uri, &state, &challenge)?;
            Self::open_browser(&auth_url)?;

            // 3. Wait for the authorization response (120-second timeout). Its connection always
            // gets a page, whether success, decline or failure (#1659); connections that are not
            // the authorization response do not settle the sign-in (#3218).
            let code = tokio::time::timeout(
                CALLBACK_DEADLINE,
                Self::await_authorization_code(&listener, &state, CALLBACK_READ_TIMEOUT),
            )
            .await
            .map_err(|_| {
                AppError::AuthenticationError(ErrorDetail::key("error-detail-auth-timeout"))
            })??;

            // 4. Token exchange.
            Self::exchange_code_for_token(config, &code, &verifier, &redirect_uri).await
        })
    }

    fn refresh(&self, config: &AuthConfig, refresh_token: &str) -> Result<AuthToken, RefreshError> {
        // A failure to drive the refresh at all (no runtime, a panic) says nothing about the
        // refresh token, so it is `Unavailable`.
        Self::block_on_dedicated(async {
            Ok(Self::refresh_token_async(config, refresh_token).await)
        })
        .map_err(RefreshError::Unavailable)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockito::Server;

    fn google_test_config() -> AuthConfig {
        AuthConfig {
            client_id: "test-client".to_string(),
            client_secret: None,
            tenant_id: String::new(),
            scopes: vec!["scope-a".to_string()],
            service_type: ServiceType::GoogleDrive,
        }
    }

    /// **A request the server never answers ends with an error** (#3142 review). The refresh
    /// gate is held across the request, so a request without a limit would block the service's
    /// refreshes and its file operations until a restart. The server here accepts the connection
    /// and never answers.
    #[tokio::test]
    async fn token_client_gives_up_on_a_server_that_never_answers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _silent = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream); // keep it open, answer nothing
            }
        });
        let started = std::time::Instant::now();
        let result = token_client(Duration::from_millis(300))
            .post(format!("http://{addr}/token"))
            .send()
            .await;
        let err = result.expect_err("a request with no answer must not succeed");
        assert!(err.is_timeout(), "{err}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// The debug refresh goes only to the machine itself (#3164 review).
    #[test]
    fn debug_refresh_url_must_be_loopback() {
        for url in [
            "http://127.0.0.1:48999/token",
            "http://localhost:1/token",
            "https://[::1]/token",
            "http://127.1.2.3/token",
        ] {
            assert!(is_loopback_url(url), "{url}");
        }
        for url in [
            "https://oauth2.googleapis.com/token",
            "http://192.168.0.10/token",
            "http://localhost.example.com/token",
            "ftp://127.0.0.1/token",
            "127.0.0.1:48999",
            "",
        ] {
            assert!(!is_loopback_url(url), "{url}");
        }
    }

    /// Answers one request with `status`, the extra header lines `headers` (each ending in
    /// `\r\n`) and `body`, and hands back the request it received.
    async fn answer_once(
        status: &'static str,
        headers: String,
        body: &'static str,
    ) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/token", listener.local_addr().unwrap());
        let served = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            // Read the head, then the body up to its Content-Length.
            loop {
                let n = stream.read(&mut buf).await.unwrap();
                request.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&request).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length || n == 0 {
                        break;
                    }
                }
            }
            let response = format!(
                "HTTP/1.1 {status}\r\n{headers}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&request).to_string()
        });
        (url, served)
    }

    /// **The debug refresh never adopts an answer and never sends the real credentials** (#3164
    /// review). A token it adopted would overwrite the session in memory and in the shared
    /// storage; a refusal would clear it; and the real refresh token or client secret would leave
    /// through a mistyped URL.
    #[tokio::test]
    async fn debug_refresh_never_adopts_an_answer_nor_sends_credentials() {
        let mut config = google_test_config();
        config.client_secret = Some("real-client-secret".to_string());
        let answers = [
            (
                "200 OK",
                r#"{"access_token":"debug-at","refresh_token":"debug-rt","expires_in":3600}"#,
            ),
            (
                "400 Bad Request",
                r#"{"error":"invalid_grant","error_description":"expired"}"#,
            ),
        ];
        for (status, body) in answers {
            let (url, served) = answer_once(status, String::new(), body).await;

            let err = OAuthTokenProvider::debug_refresh(&config, &url, TOKEN_REQUEST_TIMEOUT).await;

            assert!(
                matches!(err, RefreshError::Unavailable(_)),
                "{status}: {err}"
            );
            let request = served.await.unwrap();
            assert!(request.contains(DEBUG_REFRESH_TOKEN), "{request}");
            assert!(!request.contains("client_secret"), "{request}");
            assert!(!request.contains("real-client-secret"), "{request}");
        }
    }

    /// **The debug refresh does not follow a redirect** (#3164 review): the loopback check is on
    /// the URL, so a listener redirecting elsewhere would otherwise take the request off the
    /// machine. Here the redirect target is another local listener, which must get no connection.
    #[tokio::test]
    async fn debug_refresh_does_not_follow_a_redirect() {
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let location = format!(
            "location: http://{}/token\r\n",
            target.local_addr().unwrap()
        );
        let (url, served) = answer_once("307 Temporary Redirect", location, "").await;

        let err =
            OAuthTokenProvider::debug_refresh(&google_test_config(), &url, TOKEN_REQUEST_TIMEOUT)
                .await;

        assert!(matches!(err, RefreshError::Unavailable(_)), "{err}");
        served.await.unwrap();
        // A followed redirect would have connected before `debug_refresh` returned.
        let followed = tokio::time::timeout(Duration::from_millis(200), target.accept()).await;
        assert!(followed.is_err(), "the redirect was followed");
    }

    /// A debug refresh URL off the machine is not contacted at all.
    #[tokio::test]
    async fn debug_refresh_off_the_machine_is_not_sent() {
        let started = std::time::Instant::now();
        let err = OAuthTokenProvider::debug_refresh(
            &google_test_config(),
            "https://oauth2.googleapis.com/token",
            TOKEN_REQUEST_TIMEOUT,
        )
        .await;
        assert!(matches!(err, RefreshError::Unavailable(_)), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a request was sent"
        );
    }

    #[tokio::test]
    async fn test_exchange_refresh_token_parses_token() {
        let mut server = Server::new_async().await;
        let _m = server
            .mock("POST", "/token")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"access_token":"fresh-access","refresh_token":"new-refresh","expires_in":1234}"#)
            .create_async()
            .await;

        let token = OAuthTokenProvider::exchange_refresh_token(
            &google_test_config(),
            "old-refresh",
            &format!("{}/token", server.url()),
            TOKEN_REQUEST_TIMEOUT,
        )
        .await
        .unwrap();

        assert_eq!(token.access_token, "fresh-access");
        assert_eq!(token.refresh_token.as_deref(), Some("new-refresh"));
        // Attaching the user info is the caller's responsibility and is not done here.
        assert!(token.user_display_name.is_none());
    }

    /// A lifetime that leads past the last instant a `SystemTime` holds (the year 30828 on
    /// Windows) is no lifetime: it gets the default, like a missing or unreadable one, where the
    /// plain addition panicked (#3430). A long one that fits is kept as it is.
    #[test]
    fn an_expiry_past_the_system_time_limit_falls_back_to_the_default() {
        // 30828-09-14, the last second a `SystemTime` holds, in seconds from 1970.
        const LAST_SECS: u64 = 910_692_730_085;
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let lifetime = |value: serde_json::Value| {
            let before = SystemTime::now();
            let expiry = token_expiry(&serde_json::json!({ "expires_in": value }));
            let after = SystemTime::now();
            // The clock moves between the two readings, so the lifetime is bracketed.
            (
                expiry.duration_since(after).unwrap_or_default(),
                expiry.duration_since(before).unwrap(),
            )
        };
        let is = |value: serde_json::Value, secs: u64| {
            let (low, high) = lifetime(value.clone());
            let expected = Duration::from_secs(secs);
            assert!(
                low <= expected && expected <= high,
                "{value}: {low:?}..{high:?}"
            );
        };
        is(serde_json::json!(1234), 1234);
        // An hour inside the limit, then just past it.
        is(
            serde_json::json!(LAST_SECS - now - 3600),
            LAST_SECS - now - 3600,
        );
        is(serde_json::json!(LAST_SECS - now + 1), 3600);
        is(serde_json::json!(u64::MAX), 3600);
        is(serde_json::json!("soon"), 3600);
        is(serde_json::Value::Null, 3600);
    }

    /// The refresh itself succeeds with such a response (#3430).
    #[tokio::test]
    async fn test_exchange_refresh_token_survives_a_huge_expires_in() {
        let mut server = Server::new_async().await;
        let _m = server
            .mock("POST", "/token")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"access_token":"fresh-access","expires_in":18446744073709551615}"#)
            .create_async()
            .await;

        let token = OAuthTokenProvider::exchange_refresh_token(
            &google_test_config(),
            "old-refresh",
            &format!("{}/token", server.url()),
            TOKEN_REQUEST_TIMEOUT,
        )
        .await
        .unwrap();

        assert_eq!(token.access_token, "fresh-access");
        assert!(!token.needs_refresh());
    }

    #[tokio::test]
    async fn test_exchange_refresh_token_keeps_old_refresh_when_absent() {
        // When the response has no refresh_token, the existing value is carried over.
        let mut server = Server::new_async().await;
        let _m = server
            .mock("POST", "/token")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"access_token":"fresh-access","expires_in":3600}"#)
            .create_async()
            .await;

        let token = OAuthTokenProvider::exchange_refresh_token(
            &google_test_config(),
            "old-refresh",
            &format!("{}/token", server.url()),
            TOKEN_REQUEST_TIMEOUT,
        )
        .await
        .unwrap();

        assert_eq!(token.refresh_token.as_deref(), Some("old-refresh"));
    }

    /// Exchanges against a mock token endpoint answering `status` with `body`.
    async fn exchange_against(status: usize, content_type: &str, body: &str) -> RefreshError {
        let mut server = Server::new_async().await;
        let _m = server
            .mock("POST", "/token")
            .with_status(status)
            .with_header("content-type", content_type)
            .with_body(body)
            .create_async()
            .await;

        OAuthTokenProvider::exchange_refresh_token(
            &google_test_config(),
            "old-refresh",
            &format!("{}/token", server.url()),
            TOKEN_REQUEST_TIMEOUT,
        )
        .await
        .unwrap_err()
    }

    // The refusal of a dead refresh token is the only answer that lets session restore delete the
    // stored token (#3167).
    #[tokio::test]
    async fn test_exchange_refresh_token_classifies_invalid_grant_as_rejected() {
        let err = exchange_against(
            400,
            "application/json",
            r#"{"error":"invalid_grant","error_description":"expired"}"#,
        )
        .await;

        assert!(err.is_rejected(), "{err}");
        assert!(matches!(
            err.into_app_error(),
            AppError::AuthenticationError(_)
        ));
    }

    // A refusal of the client, not of the refresh token: fixing the client credentials makes the
    // same refresh token work again, so the stored token must not be cleared (#3174 review).
    #[tokio::test]
    async fn test_exchange_refresh_token_classifies_invalid_client_as_declined() {
        let err = exchange_against(
            401,
            "application/json",
            r#"{"error":"invalid_client","error_description":"unknown client"}"#,
        )
        .await;

        assert!(matches!(err, RefreshError::Declined(_)), "{err}");
    }

    #[tokio::test]
    async fn test_exchange_refresh_token_classifies_unauthorized_client_as_declined() {
        let err = exchange_against(
            400,
            "application/json",
            r#"{"error":"unauthorized_client","error_description":"not allowed"}"#,
        )
        .await;

        assert!(matches!(err, RefreshError::Declined(_)), "{err}");
    }

    // Only a string `error` is an OAuth error code; an object (the shape of Graph API errors) is
    // not a verdict on the refresh token, but it is an answer: retrying will not cure it (#3173).
    #[tokio::test]
    async fn test_exchange_refresh_token_classifies_non_string_error_as_declined() {
        let err = exchange_against(
            400,
            "application/json",
            r#"{"error":{"code":"invalid_grant","message":"m"}}"#,
        )
        .await;

        assert!(matches!(err, RefreshError::Declined(_)), "{err}");
    }

    // A refusal the user can cure only by signing in again (Microsoft's conditional access): a
    // running session must not keep retrying it as a network failure (#3173), and the stored
    // token is not proven dead either (#3167).
    #[tokio::test]
    async fn test_exchange_refresh_token_classifies_other_oauth_error_as_declined() {
        for code in ["interaction_required", "invalid_scope", "invalid_request"] {
            let err = exchange_against(
                400,
                "application/json",
                &format!(r#"{{"error":"{code}","error_description":"d"}}"#),
            )
            .await;

            assert!(matches!(err, RefreshError::Declined(_)), "{code}: {err}");
        }
    }

    // Too many requests is a "not now", whatever code comes with it (#3173).
    #[tokio::test]
    async fn test_exchange_refresh_token_classifies_429_as_unavailable() {
        let err = exchange_against(
            429,
            "application/json",
            r#"{"error":"invalid_request","error_description":"slow down"}"#,
        )
        .await;

        assert!(err.is_unavailable(), "{err}");
    }

    // A body that is not valid UTF-8 is corrupted, not a verdict, even when it spells a refusal
    // code: replacing the invalid bytes would make it parse as `invalid_grant`.
    #[tokio::test]
    async fn test_exchange_refresh_token_classifies_invalid_utf8_body_as_unavailable() {
        let mut body = br#"{"error":"invalid_grant","error_description":""#.to_vec();
        body.extend_from_slice(&[0xff, 0xfe]);
        body.extend_from_slice(br#""}"#);
        let mut server = Server::new_async().await;
        let _m = server
            .mock("POST", "/token")
            .with_status(400)
            .with_header("content-type", "application/json")
            .with_body(body)
            .create_async()
            .await;

        let err = OAuthTokenProvider::exchange_refresh_token(
            &google_test_config(),
            "old-refresh",
            &format!("{}/token", server.url()),
            TOKEN_REQUEST_TIMEOUT,
        )
        .await
        .unwrap_err();

        assert!(err.is_unavailable(), "{err}");
    }

    // A gateway's HTML error page says nothing about the refresh token (#3167).
    #[tokio::test]
    async fn test_exchange_refresh_token_classifies_5xx_html_as_unavailable() {
        let err = exchange_against(503, "text/html", "<html>Service Unavailable</html>").await;

        assert!(err.is_unavailable(), "{err}");
    }

    // An OAuth error answered with a 5xx is not a verdict on the token even with a rejection code.
    #[tokio::test]
    async fn test_exchange_refresh_token_classifies_5xx_oauth_error_as_unavailable() {
        let err = exchange_against(500, "application/json", r#"{"error":"invalid_grant"}"#).await;

        assert!(err.is_unavailable(), "{err}");
    }

    #[tokio::test]
    async fn test_exchange_refresh_token_classifies_temporarily_unavailable_as_unavailable() {
        let err = exchange_against(
            400,
            "application/json",
            r#"{"error":"temporarily_unavailable","error_description":"try later"}"#,
        )
        .await;

        assert!(err.is_unavailable(), "{err}");
    }

    // A non-success answer without an OAuth error used to be read as a token with an empty access
    // token; it is a failure that keeps the stored token.
    #[tokio::test]
    async fn test_exchange_refresh_token_classifies_error_status_without_oauth_error_as_unavailable()
     {
        let err = exchange_against(429, "application/json", r#"{"message":"slow down"}"#).await;

        assert!(err.is_unavailable(), "{err}");
    }

    // A token endpoint that accepts the connection and never answers (a half-open TCP after sleep
    // or a VPN switch) ends in the request timeout, which says nothing about the refresh token.
    #[tokio::test]
    async fn test_exchange_refresh_token_classifies_timeout_as_unavailable() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _silent = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream); // keep it open, answer nothing
            }
        });

        let err = OAuthTokenProvider::exchange_refresh_token(
            &google_test_config(),
            "old-refresh",
            &format!("http://{addr}/token"),
            Duration::from_millis(300),
        )
        .await
        .unwrap_err();

        assert!(err.is_unavailable(), "{err}");
    }

    // The failure observed on 2026-11-21: the request never reached the token endpoint (#3167).
    #[tokio::test]
    async fn test_exchange_refresh_token_classifies_send_failure_as_unavailable() {
        // A port that was bound and released: nothing listens there, so the connection is refused.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("bind an ephemeral port")
            .port();

        let err = OAuthTokenProvider::exchange_refresh_token(
            &google_test_config(),
            "old-refresh",
            &format!("http://127.0.0.1:{port}/token"),
            TOKEN_REQUEST_TIMEOUT,
        )
        .await
        .unwrap_err();

        assert!(err.is_unavailable(), "{err}");
    }

    #[test]
    fn test_refresh_drive_from_current_thread_runtime_does_not_panic() {
        // Regression test for Issue #602.
        // The refresh of a cloud FS restored from a session is driven from a current-thread
        // runtime deep inside a synchronous FS call. The old implementation's block_in_place
        // assumed a multi-thread runtime and panicked in this context. Moving to
        // block_on_dedicated guarantees that it returns a result without panicking even when driven
        // from within a current-thread runtime.
        let mut server = Server::new();
        let _m = server
            .mock("POST", "/token")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"access_token":"fresh-access","expires_in":3600}"#)
            .create();
        let token_url = format!("{}/token", server.url());
        let config = google_test_config();

        // Reproduce the call context that used to fail: drive it from inside the block_on of a
        // current-thread runtime.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = rt.block_on(async {
            OAuthTokenProvider::block_on_dedicated(async {
                Ok(OAuthTokenProvider::exchange_refresh_token(
                    &config,
                    "old-refresh",
                    &token_url,
                    TOKEN_REQUEST_TIMEOUT,
                )
                .await)
            })
        });

        let token = result
            .expect("the refresh should run without panicking")
            .expect("the refresh should succeed");
        assert_eq!(token.access_token, "fresh-access");
    }

    #[tokio::test]
    async fn test_fetch_user_info_success() {
        let mut server = Server::new_async().await;
        let url = server.url();

        let _m = server
            .mock(
                "GET",
                "/me?$select=displayName,mail,userPrincipalName,companyName",
            )
            .match_header("authorization", "Bearer test-token")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "displayName": "Test User",
                "mail": "test@example.com"
            }"#,
            )
            .create_async()
            .await;

        let (name, email, org) = OAuthTokenProvider::fetch_user_info_with_base(&url, "test-token")
            .await
            .unwrap();

        assert_eq!(name, Some("Test User".to_string()));
        assert_eq!(email, Some("test@example.com".to_string()));
        assert_eq!(org, None);
    }

    #[tokio::test]
    async fn test_fetch_user_info_upn_fallback() {
        let mut server = Server::new_async().await;
        let url = server.url();

        let _m = server
            .mock(
                "GET",
                "/me?$select=displayName,mail,userPrincipalName,companyName",
            )
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "displayName": "Test User",
                "userPrincipalName": "upn@example.com"
            }"#,
            )
            .create_async()
            .await;

        let (name, email, org) = OAuthTokenProvider::fetch_user_info_with_base(&url, "test-token")
            .await
            .unwrap();

        assert_eq!(name, Some("Test User".to_string()));
        assert_eq!(email, Some("upn@example.com".to_string()));
        assert_eq!(org, None);
    }

    #[tokio::test]
    async fn test_fetch_user_info_error_graceful() {
        let mut server = Server::new_async().await;
        let url = server.url();

        let _m = server
            .mock(
                "GET",
                "/me?$select=displayName,mail,userPrincipalName,companyName",
            )
            .with_status(401)
            .create_async()
            .await;

        let (name, email, org) = OAuthTokenProvider::fetch_user_info_with_base(&url, "test-token")
            .await
            .unwrap();

        assert_eq!(name, None);
        assert_eq!(email, None);
        assert_eq!(org, None);
    }

    #[tokio::test]
    async fn test_fetch_user_info_company_name() {
        let mut server = Server::new_async().await;
        let url = server.url();

        let _m = server
            .mock(
                "GET",
                "/me?$select=displayName,mail,userPrincipalName,companyName",
            )
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "displayName": "Test User",
                "mail": "test@contoso.com",
                "companyName": "Contoso"
            }"#,
            )
            .create_async()
            .await;

        let (name, email, org) = OAuthTokenProvider::fetch_user_info_with_base(&url, "test-token")
            .await
            .unwrap();

        assert_eq!(name, Some("Test User".to_string()));
        assert_eq!(email, Some("test@contoso.com".to_string()));
        assert_eq!(org, Some("Contoso".to_string()));
    }

    #[test]
    fn test_token_endpoint_url_sharepoint() {
        use crate::domain::auth::ServiceType;
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "contoso".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        assert_eq!(
            OAuthTokenProvider::token_endpoint_url(&config).unwrap(),
            "https://login.microsoftonline.com/contoso/oauth2/v2.0/token"
        );
    }

    #[test]
    fn test_token_endpoint_url_onedrive_business() {
        use crate::domain::auth::ServiceType;
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "mybiz".to_string(),
            scopes: vec![],
            service_type: ServiceType::OneDriveBusiness,
        };
        assert_eq!(
            OAuthTokenProvider::token_endpoint_url(&config).unwrap(),
            "https://login.microsoftonline.com/mybiz/oauth2/v2.0/token"
        );
    }

    #[test]
    fn test_token_endpoint_url_onedrive_personal_uses_consumers() {
        use crate::domain::auth::ServiceType;
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "anything".to_string(),
            scopes: vec![],
            service_type: ServiceType::OneDrivePersonal,
        };
        assert_eq!(
            OAuthTokenProvider::token_endpoint_url(&config).unwrap(),
            "https://login.microsoftonline.com/consumers/oauth2/v2.0/token"
        );
    }

    #[test]
    fn test_auth_endpoint_url_onedrive_personal_uses_consumers() {
        use crate::domain::auth::ServiceType;
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "anything".to_string(),
            scopes: vec![],
            service_type: ServiceType::OneDrivePersonal,
        };
        assert_eq!(
            OAuthTokenProvider::auth_endpoint_url(&config).unwrap(),
            "https://login.microsoftonline.com/consumers/oauth2/v2.0/authorize"
        );
    }

    #[test]
    fn test_token_endpoint_url_google_drive() {
        use crate::domain::auth::ServiceType;
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "unused".to_string(),
            scopes: vec![],
            service_type: ServiceType::GoogleDrive,
        };
        assert_eq!(
            OAuthTokenProvider::token_endpoint_url(&config).unwrap(),
            "https://oauth2.googleapis.com/token"
        );
    }

    #[test]
    fn test_auth_endpoint_url_google_drive() {
        use crate::domain::auth::ServiceType;
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "unused".to_string(),
            scopes: vec![],
            service_type: ServiceType::GoogleDrive,
        };
        assert_eq!(
            OAuthTokenProvider::auth_endpoint_url(&config).unwrap(),
            "https://accounts.google.com/o/oauth2/v2/auth"
        );
    }

    fn box_test_config() -> AuthConfig {
        AuthConfig::for_box(
            Some("box-client".to_string()),
            Some("box-secret".to_string()),
        )
    }

    #[test]
    fn test_token_endpoint_url_box() {
        assert_eq!(
            OAuthTokenProvider::token_endpoint_url(&box_test_config()).unwrap(),
            "https://api.box.com/oauth2/token"
        );
    }

    #[test]
    fn test_auth_endpoint_url_box() {
        assert_eq!(
            OAuthTokenProvider::auth_endpoint_url(&box_test_config()).unwrap(),
            "https://account.box.com/api/oauth2/authorize"
        );
    }

    #[test]
    fn test_box_does_not_use_pkce() {
        // Box does not support PKCE, so code_challenge / code_verifier are not sent.
        assert!(!OAuthTokenProvider::uses_pkce(&box_test_config()));
    }

    #[test]
    fn test_non_box_services_use_pkce() {
        use crate::domain::auth::ServiceType;
        for st in [
            ServiceType::SharePoint,
            ServiceType::OneDriveBusiness,
            ServiceType::OneDrivePersonal,
            ServiceType::GoogleDrive,
            ServiceType::Dropbox,
        ] {
            let config = AuthConfig {
                client_id: "c".to_string(),
                client_secret: None,
                tenant_id: "t".to_string(),
                scopes: vec![],
                service_type: st,
            };
            assert!(OAuthTokenProvider::uses_pkce(&config));
        }
    }

    // -----------------------------------------------------------------------
    // Interpreting the callback and responding to it (#1659)
    // -----------------------------------------------------------------------

    /// A request in the shape a browser sends.
    fn get_request(query: &str) -> String {
        format!("GET /{query} HTTP/1.1\r\nHost: localhost\r\n\r\n")
    }

    #[test]
    fn a_callback_with_a_code_is_a_success() {
        assert_eq!(
            OAuthTokenProvider::interpret_callback(&get_request("?code=AUTH_CODE&state=S"), "S"),
            CallbackOutcome::Success("AUTH_CODE".to_string())
        );
    }

    /// Declining or canceling on the consent screen. **Not mixed with a failure** (the surface
    /// differs).
    #[test]
    fn a_declined_consent_is_told_apart_from_a_failure() {
        let request = get_request("?error=access_denied&error_description=The+user+denied");
        assert_eq!(
            OAuthTokenProvider::interpret_callback(&request, "S"),
            CallbackOutcome::Denied
        );
    }

    /// An error on the service side is a failure. It carries `error_description` as the detail.
    #[test]
    fn a_provider_error_is_a_failure_carrying_its_description() {
        let request = get_request("?error=server_error&error_description=boom");
        assert_eq!(
            OAuthTokenProvider::interpret_callback(&request, "S"),
            CallbackOutcome::Failed("boom".to_string())
        );
    }

    /// Even for a service that does not return `error_description`, the value of `error` remains as
    /// the detail.
    ///
    /// The implementation at the time of filing looked only at `error_description`, so this shape
    /// turned into "authorization code not found" and the cause vanished.
    #[test]
    fn a_provider_error_without_a_description_still_names_the_error() {
        assert_eq!(
            OAuthTokenProvider::interpret_callback(
                &get_request("?error=temporarily_unavailable"),
                "S"
            ),
            CallbackOutcome::Failed("temporarily_unavailable".to_string())
        );
    }

    /// A request with neither a code nor `error`. `interpret_callback` stays total for it, but the
    /// code flow never hands it one: `is_authorization_response` answers it with 404 first (#3218).
    #[test]
    fn a_callback_without_a_code_is_a_failure() {
        assert_eq!(
            OAuthTokenProvider::interpret_callback(&get_request(""), "S"),
            CallbackOutcome::Failed("authorization code not found".to_string())
        );
    }

    /// **A code whose `state` is missing or differs does not sign in** (#3220). Dropping the
    /// comparison turns this red.
    #[test]
    fn a_code_with_a_missing_or_different_state_is_a_failure() {
        for query in [
            "?code=AUTH_CODE",
            "?code=AUTH_CODE&state=",
            "?code=AUTH_CODE&state=OTHER",
            "?code=AUTH_CODE&state=s",
        ] {
            assert_eq!(
                OAuthTokenProvider::interpret_callback(&get_request(query), "S"),
                CallbackOutcome::Failed("state mismatch".to_string()),
                "{query}"
            );
        }
    }

    /// A decline or error response saves nothing, so it keeps its own outcome without a matching
    /// `state` (#3220). Asking `state` of every response turns this red.
    #[test]
    fn a_decline_or_error_is_reported_without_a_state() {
        for state in ["", "&state=OTHER"] {
            assert_eq!(
                OAuthTokenProvider::interpret_callback(
                    &get_request(&format!("?error=access_denied{state}")),
                    "S"
                ),
                CallbackOutcome::Denied,
                "{state:?}"
            );
            assert_eq!(
                OAuthTokenProvider::interpret_callback(
                    &get_request(&format!("?error=server_error{state}")),
                    "S"
                ),
                CallbackOutcome::Failed("server_error".to_string()),
                "{state:?}"
            );
        }
    }

    /// One configuration per service that signs in through `code_auth_url`.
    fn code_flow_test_configs() -> [AuthConfig; 5] {
        [
            AuthConfig::from_microsoft_business_config(&None),
            AuthConfig::from_onedrive_personal_config(&None),
            google_test_config(),
            AuthConfig::from_dropbox_config(&None),
            box_test_config(),
        ]
    }

    /// Every code-flow service is sent the `state` it is checked against, Box — which has no
    /// PKCE — included (#3220). Leaving it out of the URL would refuse every sign-in.
    #[test]
    fn every_code_flow_sends_the_state() {
        for config in code_flow_test_configs() {
            let service = config.service_type;
            let url = OAuthTokenProvider::code_auth_url(
                &config,
                "http://localhost:1",
                "THE-STATE",
                "THE-CHALLENGE",
            )
            .unwrap();
            let url = url::Url::parse(&url).expect("the authorization URL should parse");
            let params: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
            assert_eq!(
                params.get("state").map(String::as_str),
                Some("THE-STATE"),
                "{service:?}"
            );
            assert_eq!(
                params.contains_key("code_challenge"),
                service != ServiceType::Box,
                "{service:?}"
            );
        }
    }

    /// A client id holding URL-reserved characters reaches every code-flow service as one
    /// value (#3279): no parameter is added and no fragment is cut off. Inserting the id without
    /// encoding turns this red.
    #[test]
    fn every_code_flow_encodes_the_client_id() {
        const CLIENT_ID: &str = "a&b=c#d e+f%";
        for mut config in code_flow_test_configs() {
            config.client_id = CLIENT_ID.to_string();
            let service = config.service_type;
            let url = OAuthTokenProvider::code_auth_url(
                &config,
                "http://localhost:1",
                "THE-STATE",
                "THE-CHALLENGE",
            )
            .unwrap();
            let url = url::Url::parse(&url).expect("the authorization URL should parse");
            assert_eq!(url.fragment(), None, "{service:?}");
            let params: Vec<(String, String)> = url.query_pairs().into_owned().collect();
            let client_ids: Vec<&str> = params
                .iter()
                .filter(|(k, _)| k == "client_id")
                .map(|(_, v)| v.as_str())
                .collect();
            assert_eq!(client_ids, [CLIENT_ID], "{service:?}");
            assert!(
                !params.iter().any(|(k, _)| k == "b"),
                "{service:?}: {params:?}"
            );
            assert!(
                params.iter().any(|(k, v)| k == "state" && v == "THE-STATE"),
                "{service:?}"
            );
        }
    }

    /// A mismatched `state` is refused through the listener as well, and the browser gets the
    /// failure page (#3220). Not handing `expected_state` down to the comparison turns this red.
    #[tokio::test]
    async fn a_mismatched_state_is_refused_over_the_socket() {
        use crate::tests::wait::ASYNC_RESULT_TIMEOUT;

        let listener = CallbackListener::bind(0)
            .await
            .expect("should be able to bind to loopback");
        let browser = tokio::spawn(exchange(
            loopback_v4(listener.port()),
            get_request("?code=AUTH_CODE&state=S"),
        ));
        let result = tokio::time::timeout(
            ASYNC_RESULT_TIMEOUT,
            OAuthTokenProvider::await_authorization_code(
                &listener,
                "EXPECTED",
                ASYNC_RESULT_TIMEOUT,
            ),
        )
        .await
        .expect("a mismatched state settles the sign-in");
        assert!(
            matches!(result, Err(AppError::AuthenticationError(_))),
            "{result:?}"
        );
        let page = tokio::time::timeout(ASYNC_RESULT_TIMEOUT, browser)
            .await
            .expect("the browser role should finish reading")
            .expect("the browser role panicked");
        assert_eq!(
            page,
            oauth_callback_page::response_for(&CallbackOutcome::Failed(String::new()))
        );
    }

    /// Only a decline maps to `AuthenticationCancelled` (`Notice`).
    ///
    /// This mapping exists so that a blocking modal is not shown for a "decline" the user pressed
    /// themselves, and how it looks on the app side is decided here.
    #[test]
    fn only_a_declined_consent_maps_to_the_cancelled_error() {
        use crate::domain::error::ErrorSeverity;

        let cancelled = OAuthTokenProvider::outcome_into_result(CallbackOutcome::Denied)
            .expect_err("a decline should be returned as an error");
        assert!(matches!(cancelled, AppError::AuthenticationCancelled));
        assert_eq!(
            cancelled.severity(),
            ErrorSeverity::Notice,
            "a decline should be an informational toast (not a modal)"
        );

        let failed =
            OAuthTokenProvider::outcome_into_result(CallbackOutcome::Failed("boom".to_string()))
                .expect_err("a failure should be returned as an error");
        assert!(matches!(failed, AppError::AuthenticationError(_)));

        assert_eq!(
            OAuthTokenProvider::outcome_into_result(CallbackOutcome::Success("c".to_string()))
                .expect("a success should return the code"),
            "c"
        );
    }

    /// **Over the socket, the browser receives a page even on a failure route** (the main point of
    /// #1659).
    ///
    /// The implementation at the time of filing bailed out with `?` when it could not extract the
    /// authorization code, and dropped the `stream` without reaching `write_all`. The browser
    /// received an empty response and showed something like "This page isn't working". **A test of
    /// a pure function cannot catch this shape** — that a page exists and that it is written to the
    /// socket are separate matters, so a reading side is actually put in place to check.
    ///
    /// Adding an early `return` before the write in `serve_code_connection` turns this red.
    #[tokio::test]
    async fn every_outcome_reaches_the_browser_over_the_socket() {
        use crate::tests::wait::ASYNC_RESULT_TIMEOUT;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // (query to send, expected result) — pass success, decline and failure through one by one.
        let cases = [
            ("?code=AUTH_CODE&state=S", Ok("AUTH_CODE".to_string())),
            ("?error=access_denied", Err("cancelled")),
            ("?error=server_error&error_description=boom", Err("error")),
        ];

        for (query, expected) in cases {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("should be able to bind to loopback");
            let addr = listener.local_addr().expect("should get the address");

            // The role of the user's browser. Send the request and read what comes back to the end.
            let browser = tokio::spawn(async move {
                let mut client = tokio::net::TcpStream::connect(addr)
                    .await
                    .expect("should be able to connect");
                client
                    .write_all(get_request(query).as_bytes())
                    .await
                    .expect("should be able to send the request");
                let mut received = String::new();
                client
                    .read_to_string(&mut received)
                    .await
                    .expect("should be able to read the response");
                received
            });

            let (mut stream, _) = tokio::time::timeout(ASYNC_RESULT_TIMEOUT, listener.accept())
                .await
                .expect("the callback connection should arrive")
                .expect("accept should succeed");
            let result =
                OAuthTokenProvider::serve_code_connection(&mut stream, "S", ASYNC_RESULT_TIMEOUT)
                    .await
                    .expect("an authorization response settles the sign-in");
            // Close this side first so that the peer can read EOF.
            drop(stream);

            let received = tokio::time::timeout(ASYNC_RESULT_TIMEOUT, browser)
                .await
                .expect("the browser role should finish reading the response")
                .expect("the browser role panicked");

            assert!(
                received.starts_with("HTTP/1.1 200 OK\r\n"),
                "{query}: the browser did not receive a response (the symptom at filing): {received:?}"
            );
            assert!(
                received.contains("<!DOCTYPE html>") && received.trim_end().ends_with("</html>"),
                "{query}: the body did not arrive to the end: {received:?}"
            );

            match expected {
                Ok(code) => assert_eq!(result.expect("should succeed"), code, "{query}"),
                Err("cancelled") => assert!(
                    matches!(result, Err(AppError::AuthenticationCancelled)),
                    "{query}: a decline became {result:?}"
                ),
                Err(_) => assert!(
                    matches!(result, Err(AppError::AuthenticationError(_))),
                    "{query}: a failure became {result:?}"
                ),
            }
        }
    }

    // -----------------------------------------------------------------------
    // Token (implicit) flow (pCloud, #2534)
    // -----------------------------------------------------------------------

    fn get_path(path: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: localhost:48486\r\n\r\n")
    }

    /// The headers of the relay page's `POST /cb` (#3219). The body is passed separately to
    /// `classify_implicit_request`, as `read_request_with_body` splits it off.
    fn post_cb(body: &str) -> String {
        format!(
            "POST /cb HTTP/1.1\r\nHost: localhost:48486\r\nContent-Type: text/plain;charset=UTF-8\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
    }

    /// To the `/` right after the redirect, the relay page is returned and listening continues.
    ///
    /// The token is in the fragment and does not reach the server. If the outcome were decided here
    /// (a shape that ends with one connection), it would become a "failure" before the token is
    /// read.
    #[test]
    fn the_redirect_without_a_query_is_relayed() {
        assert_eq!(
            OAuthTokenProvider::classify_implicit_request(&get_path("/"), "", "S"),
            ImplicitRequest::Relay
        );
    }

    /// **The relay page does not put the token in a URL** (#3219).
    ///
    /// The page used to navigate to `/cb?<fragment>`, and that URL — with the token in its query —
    /// stayed in the browser history. It now posts the fragment as a body and rewrites the address
    /// bar to the bare `/`. Going back to a navigation turns this red.
    #[test]
    fn the_relay_page_posts_the_fragment_instead_of_navigating() {
        let page = oauth_callback_page::relay_response();
        for navigation in [
            "location.replace",
            "location.href",
            "location.assign",
            "/cb?",
        ] {
            assert!(
                !page.contains(navigation),
                "the relay page navigates with `{navigation}`: {page}"
            );
        }
        assert!(
            page.contains("fetch('/cb', {method: 'POST', body: fragment, credentials: 'omit'})"),
            "the relay page does not post the fragment to /cb without cookies: {page}"
        );
        assert!(
            page.contains(".catch("),
            "a failed post leaves the relay page blank: {page}"
        );
        assert!(
            page.contains("history.replaceState(null, '', '/')"),
            "the relay page does not clear the fragment from the address bar: {page}"
        );
    }

    /// The token and `state` are read from the body of the relay's `POST /cb`.
    #[test]
    fn the_posted_fragment_carries_the_token() {
        let body = "access_token=TOKEN&token_type=bearer&userid=1&state=S&locationid=1&hostname=api.pcloud.com";
        assert_eq!(
            OAuthTokenProvider::classify_implicit_request(&post_cb(body), body, "S"),
            ImplicitRequest::Done(CallbackOutcome::Success("TOKEN".to_string()))
        );
    }

    /// **A token in the query of `/cb` is not taken** (#3219).
    ///
    /// Nothing navigates there any more, and a token taken from a URL is one the browser history
    /// has recorded. Accepting it would leave the old form working beside the new one.
    #[test]
    fn a_token_in_the_query_of_cb_is_not_accepted() {
        for path in [
            "/cb?access_token=TOKEN&state=S",
            "/cb?error=access_denied",
            "/cb",
        ] {
            assert_eq!(
                OAuthTokenProvider::classify_implicit_request(&get_path(path), "", "S"),
                ImplicitRequest::Ignore,
                "{path}"
            );
        }
    }

    /// A token whose `state` is different (or absent) is not accepted.
    ///
    /// If a third party's token were sent to the listening port, another person's account would be
    /// saved as the user's own.
    #[test]
    fn a_token_with_a_foreign_state_is_rejected() {
        for body in ["access_token=TOKEN&state=OTHER", "access_token=TOKEN"] {
            assert_eq!(
                OAuthTokenProvider::classify_implicit_request(&post_cb(body), body, "S"),
                ImplicitRequest::Done(CallbackOutcome::Failed("state mismatch".to_string())),
                "{body}"
            );
        }
    }

    /// A decline settles as a decline, and a relay without a token settles as a failure for lack of
    /// a token.
    ///
    /// The relay page **always** posts to `/cb`, so listening ends even when the fragment is empty
    /// (the user is not made to wait until the deadline).
    #[test]
    fn the_posted_request_settles_without_a_token() {
        let body = "error=access_denied";
        assert_eq!(
            OAuthTokenProvider::classify_implicit_request(&post_cb(body), body, "S"),
            ImplicitRequest::Done(CallbackOutcome::Denied)
        );
        assert_eq!(
            OAuthTokenProvider::classify_implicit_request(&post_cb(""), "", "S"),
            ImplicitRequest::Done(CallbackOutcome::Failed(
                "access token not found".to_string()
            ))
        );
        assert_eq!(
            OAuthTokenProvider::classify_implicit_request(
                &get_path("/?error=access_denied"),
                "",
                "S"
            ),
            ImplicitRequest::Done(CallbackOutcome::Denied),
            "services that return the error in the query are accepted too"
        );
    }

    /// A request that is not an authorization response is ignored and listening continues.
    #[test]
    fn unrelated_requests_are_ignored() {
        assert_eq!(
            OAuthTokenProvider::classify_implicit_request(&get_path("/favicon.ico"), "", "S"),
            ImplicitRequest::Ignore
        );
    }

    /// **Over the socket**, it receives the 3 connections `/favicon.ico` → `/` → `POST /cb` in
    /// order and returns the token.
    ///
    /// An implementation that cuts listening off after one connection (the authorization code
    /// flow's shape before #3218) would settle on the first `/favicon.ico` or `/`, and this turns
    /// red. The body of the `POST` is sent **in a separate write after the headers**, so an
    /// implementation that reads only what arrived with the headers misses the token and turns red
    /// too (#3219). It also checks that a response is written to each connection.
    #[tokio::test]
    async fn the_implicit_flow_accepts_until_the_token_arrives() {
        use crate::tests::wait::ASYNC_RESULT_TIMEOUT;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = CallbackListener::bind(0)
            .await
            .expect("should be able to bind to loopback");
        let addr = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, listener.port()));

        let browser = tokio::spawn(async move {
            let body = "access_token=TOKEN&state=S";
            let requests = [
                (get_path("/favicon.ico"), ""),
                (get_path("/"), ""),
                (post_cb(body), body),
            ];
            let mut responses = Vec::new();
            for (head, body) in requests {
                let mut client = tokio::net::TcpStream::connect(addr)
                    .await
                    .expect("should be able to connect");
                // Without Nagle the headers go out as their own segment before the body.
                client
                    .set_nodelay(true)
                    .expect("should be able to set nodelay");
                client
                    .write_all(head.as_bytes())
                    .await
                    .expect("should be able to send the request");
                if !body.is_empty() {
                    client.flush().await.expect("should be able to flush");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    client
                        .write_all(body.as_bytes())
                        .await
                        .expect("should be able to send the body");
                }
                let mut received = String::new();
                client
                    .read_to_string(&mut received)
                    .await
                    .expect("should be able to read the response");
                responses.push(received);
            }
            responses
        });

        let result = tokio::time::timeout(
            ASYNC_RESULT_TIMEOUT,
            OAuthTokenProvider::await_implicit_token(&listener, "S", ASYNC_RESULT_TIMEOUT),
        )
        .await
        .expect("it should settle on the 3rd connection");
        assert_eq!(result.expect("it should return the token"), "TOKEN");

        let responses = tokio::time::timeout(ASYNC_RESULT_TIMEOUT, browser)
            .await
            .expect("the browser role should finish reading")
            .expect("the browser role panicked");
        assert!(
            responses[0].starts_with("HTTP/1.1 404"),
            "{:?}",
            responses[0]
        );
        assert!(
            responses[1].contains("history.replaceState"),
            "{:?}",
            responses[1]
        );
        assert!(
            responses[2].starts_with("HTTP/1.1 200 OK\r\n") && responses[2].contains("</html>"),
            "{:?}",
            responses[2]
        );
    }

    /// Sends `head` and then `sent` to a fresh loopback connection and keeps it open and silent
    /// for [`ASYNC_RESULT_TIMEOUT`](crate::tests::wait::ASYNC_RESULT_TIMEOUT). Returns what
    /// `read_request_with_body` returned within `outer`, or `None` when `outer` ran out first.
    async fn read_body_from_a_silent_sender(
        head: &'static str,
        sent: String,
        outer: Duration,
    ) -> Option<Option<(String, String)>> {
        use crate::tests::wait::ASYNC_RESULT_TIMEOUT;
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("should be able to bind to loopback");
        let addr = listener.local_addr().expect("should have an address");
        let client = tokio::spawn(async move {
            let mut client = tokio::net::TcpStream::connect(addr)
                .await
                .expect("should be able to connect");
            client
                .write_all(head.as_bytes())
                .await
                .expect("should be able to send the headers");
            let _ = client.write_all(sent.as_bytes()).await;
            // The peer stays open and silent, far longer than the outer limit.
            tokio::time::sleep(ASYNC_RESULT_TIMEOUT).await;
            drop(client);
        });
        let (mut stream, _) = listener.accept().await.expect("should accept");
        let read = tokio::time::timeout(
            outer,
            OAuthTokenProvider::read_request_with_body(&mut stream, Duration::from_millis(300)),
        )
        .await
        .ok();
        client.abort();
        read
    }

    /// **A body that never reaches its `Content-Length` ends at the deadline, unclassified**
    /// (#3219 and its review).
    ///
    /// The body is read within the same read deadline as the headers: if the body loop waited
    /// without it, the read would last until the silent peer leaves (60 seconds here) and the outer
    /// limit would run out first. And what arrived is **not** returned — a part of the body could
    /// hold a truncated token.
    #[tokio::test]
    async fn a_body_that_never_arrives_ends_at_the_deadline_unclassified() {
        let read = read_body_from_a_silent_sender(
            "POST /cb HTTP/1.1\r\nHost: localhost\r\nContent-Length: 100\r\n\r\n",
            "state=S&access_token=TOK".to_string(),
            Duration::from_secs(30),
        )
        .await
        .expect("the read should end at its deadline, not wait for the announced body");
        assert_eq!(
            read, None,
            "an incomplete body was returned for classification"
        );
    }

    /// **A body announced beyond the request limit is not read at all** (#3219 review): it could
    /// only be classified cut short.
    #[tokio::test]
    async fn a_body_beyond_the_request_limit_is_refused() {
        let sent = "access_token=TOKEN&state=S&".to_string() + &"x".repeat(CALLBACK_REQUEST_LIMIT);
        let read = read_body_from_a_silent_sender(
            "POST /cb HTTP/1.1\r\nHost: localhost\r\ncontent-length: 1000000\r\n\r\n",
            sent,
            Duration::from_secs(30),
        )
        .await
        .expect("the read should end without waiting");
        assert_eq!(read, None, "a body beyond the limit was returned cut short");
    }

    /// **Over the socket**, a `POST /cb` cut off inside the token does not settle the sign-in, and
    /// the listener goes on to the complete one (#3219 review).
    ///
    /// The cut request carries the right `state` before a partial `access_token`: classifying what
    /// arrived would save the truncated `TO` as the account's token.
    #[tokio::test]
    async fn a_cut_off_post_does_not_settle_the_sign_in() {
        use crate::tests::wait::ASYNC_RESULT_TIMEOUT;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = CallbackListener::bind(0)
            .await
            .expect("should be able to bind to loopback");
        let addr = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, listener.port()));

        let browser = tokio::spawn(async move {
            let full = "state=S&access_token=TOKEN";
            let mut cut = tokio::net::TcpStream::connect(addr)
                .await
                .expect("should be able to connect");
            cut.write_all(post_cb(full).as_bytes())
                .await
                .expect("should be able to send the headers");
            // Shorter than `full`, which the headers announce.
            cut.write_all(b"state=S&access_token=TO")
                .await
                .expect("should be able to send part of the body");
            // The connection ends before the announced length.
            drop(cut);

            let mut client = tokio::net::TcpStream::connect(addr)
                .await
                .expect("should be able to connect");
            client
                .write_all((post_cb(full) + full).as_bytes())
                .await
                .expect("should be able to send the request");
            let mut received = String::new();
            client
                .read_to_string(&mut received)
                .await
                .expect("should be able to read the response");
            received
        });

        let result = tokio::time::timeout(
            ASYNC_RESULT_TIMEOUT,
            OAuthTokenProvider::await_implicit_token(&listener, "S", ASYNC_RESULT_TIMEOUT),
        )
        .await
        .expect("it should settle on the complete request");
        assert_eq!(
            result.expect("it should return the token"),
            "TOKEN",
            "the cut-off request settled the sign-in"
        );
        let response = tokio::time::timeout(ASYNC_RESULT_TIMEOUT, browser)
            .await
            .expect("the browser role should finish reading")
            .expect("the browser role panicked");
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response:?}");
    }

    // -----------------------------------------------------------------------
    // Both loopback addresses and the per-connection read deadline (#3218)
    // -----------------------------------------------------------------------

    /// Holds a listener on `[::1]` (an ephemeral port), or returns `None` on a machine without an
    /// IPv6 loopback, where nobody can take the callback there either.
    fn hold_ipv6_loopback() -> Option<std::net::TcpListener> {
        match std::net::TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, 0)) {
            Ok(listener) => Some(listener),
            Err(e) => {
                eprintln!("skipped: no IPv6 loopback on this machine ({e})");
                None
            }
        }
    }

    /// The role of the browser: sends `request` to `addr` and reads the answer to the end.
    async fn exchange(addr: std::net::SocketAddr, request: String) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut client = tokio::net::TcpStream::connect(addr)
            .await
            .expect("should be able to connect");
        client
            .write_all(request.as_bytes())
            .await
            .expect("should be able to send the request");
        let mut received = String::new();
        client
            .read_to_string(&mut received)
            .await
            .expect("should be able to read the response");
        received
    }

    fn loopback_v4(port: u16) -> std::net::SocketAddr {
        std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port))
    }

    fn loopback_v6(port: u16) -> std::net::SocketAddr {
        std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port))
    }

    /// A port already held on `[::1]` (another account waiting for the callback there) makes the
    /// bind fail — before the browser would be opened — instead of leaving that address to it.
    ///
    /// A listener on `127.0.0.1` alone (the shape at filing) binds fine next to it, and this turns
    /// red.
    #[tokio::test]
    async fn a_listener_on_the_ipv6_loopback_fails_the_bind() {
        let Some(squatter) = hold_ipv6_loopback() else {
            return;
        };
        let port = squatter
            .local_addr()
            .expect("should get the address")
            .port();

        match CallbackListener::bind(port).await {
            // Something else on the machine happens to hold 127.0.0.1 on the same port: the IPv6
            // side was never tried, so this run proves nothing either way.
            Err(AppError::AuthenticationError(detail))
                if detail.to_string().starts_with(&format!("127.0.0.1:{port}")) =>
            {
                eprintln!("skipped: 127.0.0.1:{port} is taken too ({detail})");
            }
            Err(AppError::AuthenticationError(detail)) => assert!(
                detail.to_string().contains(&format!("[::1]:{port}")),
                "the error should name the taken address: {detail}"
            ),
            Err(other) => panic!("the bind failed with an unexpected error: {other:?}"),
            Ok(_) => panic!("the bind succeeded next to a listener on [::1]:{port}"),
        }
    }

    /// The same in the other order: a port held on `127.0.0.1` fails the bind too.
    #[tokio::test]
    async fn a_listener_on_the_ipv4_loopback_fails_the_bind() {
        let squatter = std::net::TcpListener::bind(loopback_v4(0)).expect("bind 127.0.0.1");
        let port = squatter
            .local_addr()
            .expect("should get the address")
            .port();

        assert!(
            matches!(
                CallbackListener::bind(port).await,
                Err(AppError::AuthenticationError(_))
            ),
            "the bind succeeded next to a listener on 127.0.0.1:{port}"
        );
    }

    /// The callback is received whichever loopback address the browser resolved `localhost` to.
    ///
    /// Accepting only on `127.0.0.1` would leave the `[::1]` connection unanswered, and this turns
    /// red at the deadline.
    #[tokio::test]
    async fn the_callback_arrives_on_both_loopback_families() {
        use crate::tests::wait::ASYNC_RESULT_TIMEOUT;

        if hold_ipv6_loopback().is_none() {
            return;
        }
        let listener = CallbackListener::bind(0)
            .await
            .expect("should be able to bind to loopback");
        let port = listener.port();

        for addr in [loopback_v6(port), loopback_v4(port)] {
            let browser = tokio::spawn(exchange(addr, get_request("?code=AUTH_CODE&state=S")));
            let code = tokio::time::timeout(
                ASYNC_RESULT_TIMEOUT,
                OAuthTokenProvider::await_authorization_code(&listener, "S", ASYNC_RESULT_TIMEOUT),
            )
            .await
            .unwrap_or_else(|_| panic!("the callback on {addr} was not received"));
            assert_eq!(code.expect("should succeed"), "AUTH_CODE", "{addr}");
            let page = tokio::time::timeout(ASYNC_RESULT_TIMEOUT, browser)
                .await
                .expect("the browser role should finish reading")
                .expect("the browser role panicked");
            assert!(page.starts_with("HTTP/1.1 200 OK\r\n"), "{addr}: {page:?}");
        }
    }

    /// A connection that sends nothing (a preconnect, or another account connecting to the port)
    /// does not hold the authorization response behind it: its read gives up at the deadline.
    ///
    /// Without a per-connection read deadline the code flow waits on the silent connection, and
    /// this turns red at the outer deadline.
    #[tokio::test]
    async fn a_silent_connection_does_not_hold_the_code_flow() {
        use crate::tests::wait::ASYNC_RESULT_TIMEOUT;

        let listener = CallbackListener::bind(0)
            .await
            .expect("should be able to bind to loopback");
        let addr = loopback_v4(listener.port());

        let browser = tokio::spawn(async move {
            // Kept open, silent, until the callback behind it has been answered.
            let silent = tokio::net::TcpStream::connect(addr)
                .await
                .expect("should be able to connect");
            let page = exchange(addr, get_request("?code=AUTH_CODE&state=S")).await;
            drop(silent);
            page
        });

        let code = tokio::time::timeout(
            ASYNC_RESULT_TIMEOUT,
            OAuthTokenProvider::await_authorization_code(
                &listener,
                "S",
                Duration::from_millis(200),
            ),
        )
        .await
        .expect("the silent connection held the callback behind it");
        assert_eq!(code.expect("should succeed"), "AUTH_CODE");
        let page = tokio::time::timeout(ASYNC_RESULT_TIMEOUT, browser)
            .await
            .expect("the browser role should finish reading")
            .expect("the browser role panicked");
        assert!(page.starts_with("HTTP/1.1 200 OK\r\n"), "{page:?}");
    }

    /// Requests that are not the authorization response get 404 and leave the sign-in open; the
    /// authorization response behind them settles it.
    ///
    /// The shape at filing settled on the first connection — `/favicon.ico` became a failed
    /// sign-in — and this turns red.
    #[tokio::test]
    async fn the_code_flow_waits_past_requests_that_are_not_the_authorization_response() {
        use crate::tests::wait::ASYNC_RESULT_TIMEOUT;

        let listener = CallbackListener::bind(0)
            .await
            .expect("should be able to bind to loopback");
        let addr = loopback_v4(listener.port());

        let browser = tokio::spawn(async move {
            let mut pages = Vec::new();
            for path in ["/favicon.ico", "/", "/?code=AUTH_CODE&state=S"] {
                pages.push(exchange(addr, get_path(path)).await);
            }
            pages
        });

        let code = tokio::time::timeout(
            ASYNC_RESULT_TIMEOUT,
            OAuthTokenProvider::await_authorization_code(&listener, "S", ASYNC_RESULT_TIMEOUT),
        )
        .await
        .expect("it should settle on the 3rd connection");
        assert_eq!(code.expect("should succeed"), "AUTH_CODE");
        let pages = tokio::time::timeout(ASYNC_RESULT_TIMEOUT, browser)
            .await
            .expect("the browser role should finish reading")
            .expect("the browser role panicked");
        assert!(pages[0].starts_with("HTTP/1.1 404"), "{:?}", pages[0]);
        assert!(pages[1].starts_with("HTTP/1.1 404"), "{:?}", pages[1]);
        assert!(
            pages[2].starts_with("HTTP/1.1 200 OK\r\n"),
            "{:?}",
            pages[2]
        );
    }

    /// A callback whose request line arrives in pieces is read whole before it is classified.
    ///
    /// Classifying the first `read` (the shape before the #3218 review) answers `GET /?co` with
    /// 404 and closes, so the code behind it never arrives and this turns red at the deadline.
    #[tokio::test]
    async fn a_request_split_across_segments_is_read_whole() {
        use crate::tests::wait::ASYNC_RESULT_TIMEOUT;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = CallbackListener::bind(0)
            .await
            .expect("should be able to bind to loopback");
        let addr = loopback_v4(listener.port());

        let browser = tokio::spawn(async move {
            let mut client = tokio::net::TcpStream::connect(addr)
                .await
                .expect("should be able to connect");
            client.set_nodelay(true).expect("should set TCP_NODELAY");
            for piece in [
                "GET /?co",
                "de=AUTH_CODE&state=S HTTP/1.1\r\nHost: local",
                "host\r\n\r\n",
            ] {
                client
                    .write_all(piece.as_bytes())
                    .await
                    .expect("should be able to send a piece");
                client.flush().await.expect("should flush");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let mut received = String::new();
            client
                .read_to_string(&mut received)
                .await
                .expect("should be able to read the response");
            received
        });

        let code = tokio::time::timeout(
            ASYNC_RESULT_TIMEOUT,
            OAuthTokenProvider::await_authorization_code(&listener, "S", ASYNC_RESULT_TIMEOUT),
        )
        .await
        .expect("the split callback was not received");
        assert_eq!(code.expect("should succeed"), "AUTH_CODE");
        let page = tokio::time::timeout(ASYNC_RESULT_TIMEOUT, browser)
            .await
            .expect("the browser role should finish reading")
            .expect("the browser role panicked");
        assert!(page.starts_with("HTTP/1.1 200 OK\r\n"), "{page:?}");
    }

    /// A request line that never ends within the deadline is not classified: its target may be cut
    /// short, and a truncated code must not reach the token exchange.
    #[tokio::test]
    async fn an_unfinished_request_line_is_not_classified() {
        use crate::tests::wait::ASYNC_RESULT_TIMEOUT;
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind(loopback_v4(0))
            .await
            .expect("should be able to bind to loopback");
        let addr = listener.local_addr().expect("should get the address");
        let mut client = tokio::net::TcpStream::connect(addr)
            .await
            .expect("should be able to connect");
        client
            .write_all(b"GET /?code=AUTH_CO")
            .await
            .expect("should be able to send the request");

        let (mut stream, _) = tokio::time::timeout(ASYNC_RESULT_TIMEOUT, listener.accept())
            .await
            .expect("the connection should arrive")
            .expect("accept should succeed");
        let request =
            OAuthTokenProvider::read_request(&mut stream, Duration::from_millis(200)).await;
        assert_eq!(request, None);
        drop(client);
    }

    /// A connection reset or aborted before `accept` took it is skipped; a failure of the listener
    /// itself still ends the wait. Returning every `accept` error (the shape before #3218 review)
    /// would let another account end the sign-in by resetting a connection, and this turns red.
    #[test]
    fn only_a_failure_of_one_connection_is_skipped_by_accept() {
        use std::io::{Error, ErrorKind};

        for kind in [ErrorKind::ConnectionReset, ErrorKind::ConnectionAborted] {
            assert!(
                CallbackListener::is_failure_of_one_connection(&Error::from(kind)),
                "{kind:?}"
            );
        }
        // WSAECONNRESET as Windows `accept` reports it.
        assert!(CallbackListener::is_failure_of_one_connection(
            &Error::from_raw_os_error(10054)
        ));
        for kind in [
            ErrorKind::InvalidInput,
            ErrorKind::PermissionDenied,
            ErrorKind::OutOfMemory,
            ErrorKind::Other,
        ] {
            assert!(
                !CallbackListener::is_failure_of_one_connection(&Error::from(kind)),
                "{kind:?}"
            );
        }
    }

    /// Only `/` carrying `code` or `error` is the authorization response of the code flow.
    #[test]
    fn only_the_redirect_with_a_code_or_an_error_is_the_authorization_response() {
        for path in [
            "/?code=C",
            "/?code=C&state=S",
            "/?error=access_denied",
            "/?error=server_error&error_description=boom",
        ] {
            assert!(
                OAuthTokenProvider::is_authorization_response(&get_path(path)),
                "{path}"
            );
        }
        for path in ["/", "/?", "/?foo=1", "/favicon.ico", "/cb?code=C", ""] {
            assert!(
                !OAuthTokenProvider::is_authorization_response(&get_path(path)),
                "{path}"
            );
        }
        assert!(!OAuthTokenProvider::is_authorization_response(""));
    }

    #[test]
    fn test_auth_endpoint_url_pcloud() {
        assert_eq!(
            OAuthTokenProvider::auth_endpoint_url(&AuthConfig::for_pcloud()).unwrap(),
            "https://my.pcloud.com/oauth2/authorize"
        );
    }

    fn microsoft_business_with_tenant(tenant_id: &str) -> AuthConfig {
        AuthConfig {
            tenant_id: tenant_id.to_string(),
            ..AuthConfig::from_microsoft_business_config(&None)
        }
    }

    /// A tenant id that would change the meaning of the sign-in URL builds neither endpoint URL
    /// nor the authorization URL the browser is sent to (#3298).
    #[test]
    fn an_invalid_tenant_id_builds_no_endpoint_url() {
        for tenant in crate::domain::auth::INVALID_TENANT_IDS {
            let config = microsoft_business_with_tenant(tenant);
            assert!(
                OAuthTokenProvider::token_endpoint_url(&config).is_err(),
                "{tenant:?}"
            );
            assert!(
                OAuthTokenProvider::auth_endpoint_url(&config).is_err(),
                "{tenant:?}"
            );
            assert!(
                OAuthTokenProvider::code_auth_url(&config, "http://localhost:1", "S", "C").is_err(),
                "{tenant:?}"
            );
        }
    }

    #[test]
    fn microsoft_endpoint_urls_carry_a_valid_tenant_id_unchanged() {
        for tenant in crate::domain::auth::VALID_TENANT_IDS {
            let config = microsoft_business_with_tenant(tenant);
            assert_eq!(
                OAuthTokenProvider::auth_endpoint_url(&config).unwrap(),
                format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/authorize")
            );
            assert_eq!(
                OAuthTokenProvider::token_endpoint_url(&config).unwrap(),
                format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token")
            );
        }
    }

    /// A refresh under a tenant id that cannot form the token URL is `Declined`, not `Rejected`:
    /// the stored token stays, as it may work once the setting is put right (#3298).
    #[tokio::test]
    async fn a_refresh_with_an_invalid_tenant_id_is_declined() {
        let err =
            OAuthTokenProvider::refresh_token_async(&microsoft_business_with_tenant("a?x=1"), "rt")
                .await
                .unwrap_err();
        assert!(matches!(err, RefreshError::Declined(_)), "{err}");
    }
}
