//! A thin WebDAV client built on reqwest (#870).
//!
//! WebDAV (RFC 4918) is an HTTP extension and uses its own verbs (`PROPFIND` / `MKCOL` / `COPY` /
//! `MOVE`) and XML multistatus responses. This module puts them directly on top of the existing
//! reqwest + rustls stack (no high-level crate is placed in between, so that the custom
//! [`ClientConfig`](rustls::ClientConfig) for the certificate TOFU of `davs://` can be applied and
//! the streaming of transfers can be controlled by ourselves).
//!
//! # Why redirects are not followed automatically
//!
//! Apache `mod_dav` and others return a 301 when a collection is addressed without a trailing
//! `/`. reqwest's default policy drops the method to GET on a redirect, which breaks `PROPFIND`.
//! So automatic following is disabled, and the request is **retried once with a trailing `/`
//! added** ([`WebDavClient::send_with_slash_retry`]).
//!
//! The retry is applied only to the verbs whose target can be a collection (`PROPFIND` /
//! `DELETE` / `COPY` / `MOVE`). The URL of `MKCOL` always ends in `/`, and the target of `PUT` /
//! `GET` is a file, so adding a `/` makes no sense at all. When a 3xx is received for those, it
//! is not followed, and [`map_status`] turns it into an error carrying a hint about the cause
//! (the trailing `/` or the base URL) (#962).
//!
//! `DELETE` / `COPY` / `MOVE` **depend on** this retry. Since the `PROPFIND` that checked in
//! advance whether the target is a collection was abolished (#960), this route is the only
//! support for servers that require a trailing `/`.
//!
//! # Authentication (automatic choice between Basic / Digest)
//!
//! If there are credentials, the request is first sent with `Basic`. When the server answers a
//! `401` with `WWW-Authenticate: Digest` attached, that challenge is learned and **the same
//! request is resent just once** ([`WebDavClient::send_authorized`]). From then on, the Digest
//! header is computed every time from the learned challenge. The connection dialog has no field
//! for choosing the method; it follows what the server presents (#961).
//!
//! The Digest `Authorization` contains the method and the request-target, so unlike Basic **a
//! fixed header value cannot be reused**. It is therefore computed every time the request is
//! assembled.

use crate::domain::error::AppError;
use crate::infrastructure::cert_tofu::platform_trust::WindowsChainVerifier;
use crate::infrastructure::cert_tofu::{
    CapturedCert, CertMode, TrustedCertsStore, build_tofu_tls_config,
};
use crate::infrastructure::http_client;
use crate::infrastructure::webdav_filesystem::digest::{
    DigestChallenge, generate_cnonce, select_digest_challenge,
};
use crate::infrastructure::webdav_filesystem::error::{
    location_header, map_reqwest_error, map_status,
};
use crate::infrastructure::webdav_filesystem::propfind::{DavEntry, parse_multistatus};
use base64::Engine as _;
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The default port (HTTP) of plain WebDAV (`webdav://`).
pub const WEBDAV_DEFAULT_PORT_HTTP: u16 = 80;
/// The default port (HTTPS) of TLS WebDAV (`davs://`).
pub const WEBDAV_DEFAULT_PORT_HTTPS: u16 = 443;

/// The properties requested by PROPFIND. `allprop` is heavy because it returns even a server's own
/// properties, so only the 5 needed for the listing are requested explicitly.
///
/// `creationdate` is for the creation-time column (#1748) and is an **optional property of
/// RFC 4918**. A server that does not support it returns just that in a 404 propstat
/// (`parse_multistatus` takes only the values on the 2xx side, so the other properties are
/// intact). It has been measured with wsgidav / Nextcloud that adding it to the request does not
/// make the whole PROPFIND fail.
const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:"><D:prop>
<D:resourcetype/><D:getcontentlength/><D:getlastmodified/><D:displayname/><D:creationdate/>
</D:prop></D:propfind>"#;

/// An HTTP client for one WebDAV server.
///
/// reqwest's internal connection pool handles the reuse of HTTP connections, so this type has no
/// connection lifecycle management (`Clone` is cheap and shares the inner client).
#[derive(Clone)]
pub struct WebDavClient {
    /// For the short exchanges (listing, `PROPFIND`, `MKCOL`, ...): connect and idle limits.
    http: reqwest::Client,
    /// For the streaming transfers (`GET` / `PUT` bodies): a connect limit only. Its stalls are
    /// watched by the transfer itself (#3185).
    transfer: reqwest::Client,
    /// The idle limit given at construction (`read_timeout`). A transfer fails when it makes no
    /// progress for this long.
    idle: Duration,
    /// The origin in the form `https://host:port` (no trailing `/`). It is for requests, so **the
    /// port is always explicit** (the Digest `uri` must match the request-target on the wire, and
    /// making it vary depending on whether the port is omitted would make the computed value not
    /// match). The URL handed to external applications is built separately by
    /// [`web_url`](WebDavClient::web_url).
    origin: String,
    /// The components of the origin. Kept so that the URL for external applications / the browser
    /// (#1030) can omit the default port (the values at hand when `origin` was built are kept as
    /// they are; cutting them back out of the string is more fragile, because the separating `:`
    /// can also appear on the host-name side).
    host: String,
    port: u16,
    secure: bool,
    /// The user name and password. `None` for anonymous access (no `Authorization` is sent).
    credentials: Option<Credentials>,
    /// The Digest challenge learned from the server and the nonce counter. `None` if not learned
    /// (i.e. Basic).
    ///
    /// **State is shared** with clones made by `Clone` (a `WebDavClient` is cloned for every
    /// transfer, so without sharing what is learned, every connection would repeat the 401 round
    /// trip).
    digest: Arc<Mutex<Option<DigestState>>>,
    /// Whether the server's authentication demand has ever been satisfied (whether a response
    /// other than 401 has been received).
    ///
    /// [`refresh_auth_for_transfer`](WebDavClient::refresh_auth_for_transfer) reads it to decide
    /// "whether a probing round trip is needed". Like `digest`, it is shared between clones.
    auth_settled: Arc<AtomicBool>,
    /// The server certificate captured in the TLS handshake (only for `davs://`).
    /// The TOFU probe ([`CertMode::CaptureOnly`]) reads it to decide whether to accept.
    captured: Option<Arc<Mutex<Option<CapturedCert>>>>,
    /// Whether this connection has been invalidated (disconnect / delete; #1593). Once set it
    /// never goes back.
    ///
    /// Like `digest` / `auth_settled`, it is **shared between clones**. The client is cloned for
    /// every transfer, so without sharing, the invalidation would not reach a clone in the middle
    /// of a transfer.
    retired: Arc<AtomicBool>,
    /// The endpoint notation put in the invalidation error (`davs://host:port`).
    endpoint: String,
}

/// The credentials of one connection.
#[derive(Clone)]
struct Credentials {
    user: String,
    password: String,
    /// The header value in the form `Basic base64(user:password)` (RFC 7617). The value is fixed,
    /// so it is built in advance.
    basic: String,
}

/// The learned Digest challenge and the sequence number for that nonce.
struct DigestState {
    challenge: DigestChallenge,
    /// The `nc` sent most recently. It is incremented by 1 before use in the next request
    /// (1-based).
    nc: u32,
}

impl WebDavClient {
    /// Builds a client from the destination and the timeouts.
    ///
    /// If `secure` is true it connects over HTTPS, and the server certificate is verified not by
    /// a public CA but by the fingerprint TOFU (`trusted_certs`) (so that it can connect to a NAS
    /// with a self-signed certificate). No network access is made at this point.
    ///
    /// # How the timeouts are given
    ///
    /// Two inner clients are built (#3185). reqwest's `read_timeout` is not an idle timer: before
    /// the response headers it is one fixed deadline from the start of the send (it cuts an upload
    /// that keeps sending), and in a body it counts a consumer that stops pulling as silence (it
    /// cuts a download into a slow destination).
    ///
    /// - The **API client** (listing, `PROPFIND`, `MKCOL`, ...) carries `connect_timeout` and
    ///   `read_timeout`.
    /// - The **transfer client** (the `GET` / `PUT` bodies handed out by
    ///   [`authorized_request`](Self::authorized_request)) carries `connect_timeout` only. The
    ///   download is bounded per network wait by the shared download loop
    ///   (`CLOUD_IDLE_TIMEOUT`), and the upload fails when its body is not pulled for
    ///   `read_timeout` ([`idle_timeout`](Self::idle_timeout); see `WebDavWriter`).
    ///
    /// **No** limit on the whole request is set on either, because a large file takes a long
    /// time.
    // The identification of the destination (host/port/secure), the authentication
    // (user/password), the TLS verification (trusted_certs/cert_mode) and the two timeouts are
    // all independent concerns, so they are simply listed (the same policy as FTP's
    // `establish`).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        host: &str,
        port: u16,
        secure: bool,
        user: &str,
        password: Option<&str>,
        trusted_certs: Arc<TrustedCertsStore>,
        connect_timeout: Duration,
        read_timeout: Duration,
        cert_mode: CertMode,
    ) -> Result<Self, AppError> {
        let scheme = if secure { "https" } else { "http" };
        let origin = format!("{scheme}://{host}:{port}");

        // Prevents the method from dropping to GET on a redirect (see the module documentation).
        let mut builder = http_client::cloud_api_builder(connect_timeout, read_timeout)
            .redirect(reqwest::redirect::Policy::none());
        let mut transfer_builder = http_client::cloud_transfer_builder(connect_timeout)
            .redirect(reqwest::redirect::Policy::none());
        let mut captured = None;
        if secure {
            // In addition to TOFU, it is also verified against the Windows certificate store, as
            // material for deciding whether a direct Office link may be offered (#1035). The
            // judgment is finished during the handshake and causes no additional round trip.
            let (tls_config, captured_cell) = build_tofu_tls_config(
                trusted_certs,
                host,
                port,
                cert_mode,
                Some(Arc::new(WindowsChainVerifier)),
            );
            // Takes out the contents of the Arc<ClientConfig> (right after the TOFU construction
            // there is only one reference).
            let config = Arc::try_unwrap(tls_config).unwrap_or_else(|arc| (*arc).clone());
            // Both clients share the verifier (an `Arc`), so the certificate they capture lands in
            // the same cell.
            transfer_builder = transfer_builder.use_preconfigured_tls(config.clone());
            builder = builder.use_preconfigured_tls(config);
            captured = Some(captured_cell);
        }
        let http = builder
            .build()
            .map_err(|e| map_reqwest_error(e, "build WebDAV HTTP client"))?;
        let transfer = transfer_builder
            .build()
            .map_err(|e| map_reqwest_error(e, "build WebDAV transfer HTTP client"))?;

        let credentials = password.map(|pass| {
            let raw = format!("{user}:{pass}");
            let encoded = base64::engine::general_purpose::STANDARD.encode(raw);
            Credentials {
                user: user.to_string(),
                password: pass.to_string(),
                basic: format!("Basic {encoded}"),
            }
        });

        Ok(Self {
            http,
            transfer,
            idle: read_timeout,
            origin,
            host: host.to_string(),
            port,
            secure,
            credentials,
            digest: Arc::new(Mutex::new(None)),
            auth_settled: Arc::new(AtomicBool::new(false)),
            captured,
            retired: Arc::new(AtomicBool::new(false)),
            endpoint: format!("{}://{host}:{port}", if secure { "davs" } else { "webdav" }),
        })
    }

    /// Returns the server certificate captured in the TLS handshake (`None` if not connected or
    /// plain text).
    pub fn captured_cert(&self) -> Option<CapturedCert> {
        self.captured.as_ref()?.lock().unwrap().clone()
    }

    /// Whether the TLS was established with a certificate that **could be verified by the Windows
    /// certificate store** (#1035).
    ///
    /// It only reads the result of the most recent handshake's judgment, touching neither the
    /// network nor causing any wait (it is used from `document_url`, which is called at every
    /// execution). A plain-text connection, no handshake yet, and a failed judgment all fall to
    /// false, i.e. to the side that does not hand it to external applications. By the time an item
    /// can be executed the handshake has been done for the enumeration, so in real use it never
    /// becomes "false because there has been no handshake".
    pub fn has_platform_trusted_cert(&self) -> bool {
        self.captured_cert()
            .is_some_and(|captured| captured.platform_trusted)
    }

    /// For tests: plugs in the captured result of a handshake (to verify the judgment without
    /// standing up a TLS server).
    #[cfg(test)]
    pub(crate) fn set_captured_cert_for_test(&self, captured: CapturedCert) {
        let cell = self
            .captured
            .as_ref()
            .expect("only a secure client has a capture cell");
        *cell.lock().unwrap() = Some(captured);
    }

    /// Sends `OPTIONS` to the root to establish only the TLS handshake (for the TOFU probe).
    ///
    /// **The status is not checked.** Even with a 401 the handshake has completed, so the purpose
    /// of capturing the certificate is achieved (verifying the authentication is the job of
    /// [`validate_access`](Self::validate_access)).
    pub async fn probe_handshake(&self) -> Result<(), AppError> {
        let url = format!("{}/", self.origin);
        self.send_authorized(&url, "OPTIONS /", &|u: &str| {
            self.request(Method::OPTIONS, u)
        })
        .await
        .map(|_| ())
    }

    /// Pre-verifies the validity of the credentials and path (`PROPFIND Depth: 0`).
    ///
    /// A lazily connecting file system does not fail at this point even if the credentials are
    /// wrong, and only gets an authentication error in the background initial enumeration. In the
    /// connection dialog flow, this function is used to check **before** saving and caching, and
    /// on failure the error is shown to the user immediately.
    pub async fn validate_access(&self, path: &str) -> Result<(), AppError> {
        self.propfind(path, 0).await.map(|_| ())
    }

    /// Builds an absolute URL for requests from an absolute path on the server (already decoded).
    ///
    /// Each segment is percent-encoded (`/` is kept as the separator). If `as_collection` is true
    /// a trailing `/` is added (to avoid a redirect on collection operations).
    pub fn url_for(&self, path: &str, as_collection: bool) -> String {
        let encoded = encode_path(path);
        let mut url = format!("{}{}", self.origin, encoded);
        if as_collection && !url.ends_with('/') {
            url.push('/');
        }
        url
    }

    /// Builds the URL **handed to external applications / the browser** from an absolute path on
    /// the server (already decoded) (#1030).
    ///
    /// Unlike [`url_for`](Self::url_for), it omits the default port (443 / 80). It is not a
    /// request of NextFiler itself, so there is no constraint of matching the request-target, and
    /// it is also a URL that humans look at (`https://host:443/…` looks suspicious where it is
    /// pasted). Credentials are not included — Office / the browser do not share NextFiler's
    /// credentials, so they have to ask for them themselves.
    pub fn web_url(&self, path: &str) -> String {
        crate::domain::cloud_web_url::webdav_web_url(&self.host, self.port, path, self.secure)
    }

    /// Whether this is a connection with credentials (false for anonymous). Used to decide whether
    /// a URL may be handed to an external application (#1030) — NextFiler's credentials are not
    /// carried over to Office / the browser.
    ///
    /// **It is not "did authentication pass"** (that is the job of `auth_settled`; this only
    /// looks at whether it is configured. It does not touch the network, so it can be used for a
    /// branch at execution).
    pub fn has_credentials(&self) -> bool {
        self.credentials.is_some()
    }

    /// The host name of the destination (#2714; the identity of the original location of the
    /// Virtual Trash).
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The port of the destination (#2714).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The user name of the credentials. An anonymous connection is the empty string (#2714; the
    /// same rule as `user` of `endpoint_profile`).
    pub fn user(&self) -> &str {
        self.credentials.as_ref().map_or("", |c| c.user.as_str())
    }

    /// Whether this is an HTTPS connection (`davs://`).
    pub fn is_secure(&self) -> bool {
        self.secure
    }

    /// **Permanently invalidates this connection** (disconnect / delete; #1593).
    ///
    /// From then on [`request`](Self::request) returns [`AppError::FileSystemRetired`], so no
    /// request through this client (and its clones) reaches the wire. WebDAV has no connection
    /// pool, but in its place **the client holds the credentials**, so merely removing it from the
    /// holder's cache would let tabs and running jobs keep operating through the clones they
    /// still hold.
    pub fn retire(&self) {
        self.retired.store(true, Ordering::Release);
    }

    /// Builds a request builder with the authentication header attached. **Refuses to build if
    /// invalidated.**
    ///
    /// If Digest has been learned, the header is computed **here every time** (because the value
    /// depends on the method and the request-target). If not learned, the fixed Basic value; if
    /// there are no credentials, nothing is attached.
    ///
    /// The return value is a `Result` in order to **enforce the invalidation check by structure**
    /// (#1593). Every request of this client (including streaming transfers) passes through here,
    /// so as long as this is a `Result`, adding a new operation and forgetting to write the check
    /// does not compile. With a guard placed per method, a leak would recur every time an entry
    /// point is added (the same shape as #1274).
    fn request(&self, method: Method, url: &str) -> Result<RequestBuilder, AppError> {
        self.request_on(&self.http, method, url)
    }

    /// [`request`](Self::request) on the given inner client. The invalidation check and the
    /// authentication header live here, so that picking the client cannot bypass them.
    fn request_on(
        &self,
        client: &reqwest::Client,
        method: Method,
        url: &str,
    ) -> Result<RequestBuilder, AppError> {
        if self.retired.load(Ordering::Acquire) {
            return Err(AppError::FileSystemRetired(self.endpoint.clone()));
        }
        let value = self.authorization_value(&method, url);
        let builder = client.request(method, url);
        Ok(match value {
            Some(value) => with_header_bytes(builder, reqwest::header::AUTHORIZATION, &value),
            None => builder,
        })
    }

    /// The value of `Authorization` to attach to this request. `None` for anonymous.
    fn authorization_value(&self, method: &Method, url: &str) -> Option<String> {
        let credentials = self.credentials.as_ref()?;
        let mut guard = self.digest.lock().unwrap();
        let Some(state) = guard.as_mut() else {
            return Some(credentials.basic.clone());
        };
        // While the same nonce is reused, nc is increased monotonically (for the server's replay
        // detection).
        state.nc += 1;
        Some(state.challenge.authorization(
            &credentials.user,
            &credentials.password,
            method.as_str(),
            // The Digest `uri` must match the request-target on the wire.
            url_path(url),
            state.nc,
            &generate_cnonce(),
        ))
    }

    /// Learns a Digest challenge from a 401 response. True if, having learned it, **a resend is
    /// worthwhile**.
    ///
    /// Learning the same nonce again does not change the result (a wrong password is the typical
    /// case). In that case it returns false and surfaces the 401 as it is — otherwise every
    /// request would just grow to 2 round trips.
    fn learn_digest_challenge(&self, response: &Response) -> bool {
        if self.credentials.is_none() {
            // Even if a Digest challenge is returned to anonymous access, there are no credentials
            // to pay with.
            return false;
        }
        let values = response
            .headers()
            .get_all(reqwest::header::WWW_AUTHENTICATE)
            .iter()
            .filter_map(|value| value.to_str().ok());
        let Some(challenge) = select_digest_challenge(values) else {
            return false;
        };
        let mut guard = self.digest.lock().unwrap();
        if guard
            .as_ref()
            .is_some_and(|state| state.challenge.nonce() == challenge.nonce())
        {
            return false;
        }
        *guard = Some(DigestState { challenge, nc: 0 });
        true
    }

    /// Whether a learned Digest is in use (the judgment of whether the nonce must be re-fetched
    /// before a transfer).
    ///
    /// The live verification (`live_server_test`) also reads it to check "did it actually switch
    /// to Digest". The choice between Basic / Digest is left to the server, so the two cannot be
    /// told apart without looking at the result.
    pub(crate) fn uses_digest(&self) -> bool {
        self.digest.lock().unwrap().is_some()
    }

    /// Sends a request, and if the `401` carries a Digest challenge, learns it and resends just
    /// once.
    ///
    /// `build` is a factory for assembling the same request again. The reassembly runs
    /// [`request`](Self::request), and `Authorization` is rebuilt from the challenge that was just
    /// learned. The resend happens only once, and a second 401 is returned as it is.
    async fn send_authorized<F>(
        &self,
        url: &str,
        context: &str,
        build: &F,
    ) -> Result<Response, AppError>
    where
        F: Fn(&str) -> Result<RequestBuilder, AppError>,
    {
        let response = build(url)?
            .send()
            .await
            .map_err(|e| map_reqwest_error(e, context))?;
        if response.status() == StatusCode::UNAUTHORIZED && self.learn_digest_challenge(&response) {
            let retried = build(url)?
                .send()
                .await
                .map_err(|e| map_reqwest_error(e, context))?;
            self.note_auth_outcome(&retried);
            return Ok(retried);
        }
        self.note_auth_outcome(&response);
        Ok(response)
    }

    /// Records that something other than 401 was received (the authentication is satisfied, i.e.
    /// the method has been settled).
    fn note_auth_outcome(&self, response: &Response) {
        if response.status() != StatusCode::UNAUTHORIZED {
            self.auth_settled.store(true, Ordering::Relaxed);
        }
    }

    /// Hands a request builder with the authentication header to the outside (for streaming
    /// transfers).
    ///
    /// A stream cannot be resent after a 401, so pass through
    /// [`refresh_auth_for_transfer`](Self::refresh_auth_for_transfer) beforehand.
    ///
    /// Note that the Digest `nc` is **fixed here**. The sending of the transfer starts after this
    /// (on another thread), so when several transfers are assembled in parallel, `nc` can go out
    /// of order on the wire. A server that checks even the order of `nc` (Apache's
    /// `AuthDigestNcCheck On`; the default is Off) may reject it, but guaranteeing the order would
    /// require serializing the assembly of transfers, which is not worth the cost, so this is
    /// tolerated.
    pub fn authorized_request(
        &self,
        method: Method,
        url: &str,
    ) -> Result<RequestBuilder, AppError> {
        // The transfer client has no `read_timeout` (#3185); the stalls are watched by the caller.
        self.request_on(&self.transfer, method, url)
    }

    /// The idle limit of a transfer: it fails when it makes no progress for this long (#3185).
    pub(crate) fn idle_timeout(&self) -> Duration {
        self.idle
    }

    /// Gets the authentication in order just before a streaming transfer (`GET` / `PUT`).
    ///
    /// A transfer cannot be resent after a 401 (for `PUT` the body has already been consumed from
    /// the sending stream, and for `GET` the common download layer holds only one builder). So a
    /// cheap `OPTIONS` is sent before the transfer. It is sent only in the following 2 cases, and
    /// otherwise causes no round trip.
    ///
    /// - **Digest in use**: a nonce has a lifetime (the default of Apache `mod_auth_digest` is 300
    ///   seconds), and if it expires during a long copy job, **a large upload is thrown away with
    ///   a 401 only after it has been sent to the very end**. If it has expired, the new nonce is
    ///   learned here.
    /// - **Authentication has never yet been passed**: if the transfer is the first request of
    ///   this client, it is sent with Basic and ends in a 401, and since the streaming route does
    ///   not learn, it **fails forever even on retry**. In practice it rarely happens because the
    ///   enumeration / stat (`PROPFIND`) runs before the transfer, but that order is decided by a
    ///   distant caller and is not guaranteed here.
    ///
    /// For anonymous (no credentials) it does nothing. It also discards the response — the purpose
    /// here is only to settle the authentication, and the existence of the target and the
    /// permissions are judged by the transfer itself.
    pub async fn refresh_auth_for_transfer(&self, url: &str) {
        if self.credentials.is_none() {
            return;
        }
        if !self.uses_digest() && self.auth_settled.load(Ordering::Relaxed) {
            // A server confirmed to pass with Basic. A fixed header is enough, so there is no need
            // to probe.
            return;
        }
        let _ = self
            .send_authorized(url, "OPTIONS (auth refresh)", &|u: &str| {
                self.request(Method::OPTIONS, u)
            })
            .await;
    }

    /// Sends a request, and if it is a **redirect that points at a missing trailing `/`**, adds
    /// the `/` and retries just once.
    ///
    /// `build` is a factory for assembling the same request twice with different URLs.
    ///
    /// The retry is limited to when the destination is "the same path + `/`". A 3xx is also
    /// returned for reasons other than a trailing `/` (an http→https upgrade, path rewriting,
    /// etc.), so retrying unconditionally would **overwrite the original 3xx and its `Location`
    /// with the second response and lose the diagnosis**, and would also send a `/`-terminated URL
    /// to a file (and for COPY/MOVE even `Depth: infinity` would be attached). The judgment is
    /// [`is_trailing_slash_redirect`].
    async fn send_with_slash_retry<F>(
        &self,
        url: &str,
        context: &str,
        build: F,
    ) -> Result<Response, AppError>
    where
        F: Fn(&str) -> Result<RequestBuilder, AppError>,
    {
        let response = self.send_authorized(url, context, &build).await?;
        if is_redirect(response.status())
            && !url.ends_with('/')
            && is_trailing_slash_redirect(location_header(&response), url)
        {
            // The typical case of addressing a collection without a trailing `/`. Retry while
            // keeping the method.
            let with_slash = format!("{url}/");
            return self.send_authorized(&with_slash, context, &build).await;
        }
        Ok(response)
    }

    /// Sends `PROPFIND`, parses the multistatus and returns it.
    ///
    /// `depth` is `0` (the target itself only = stat) or `1` (including its direct children = a
    /// listing).
    pub async fn propfind(&self, path: &str, depth: u8) -> Result<Vec<DavEntry>, AppError> {
        let context = format!("PROPFIND {path}");
        // Depth:1 (a listing) is always a collection, so a trailing `/` is added to avoid a
        // redirect.
        let url = self.url_for(path, depth == 1);
        let response = self
            .send_with_slash_retry(&url, &context, |u| {
                Ok(self
                    .request(propfind_method(), u)?
                    .header("Depth", depth.to_string())
                    .header(
                        reqwest::header::CONTENT_TYPE,
                        "application/xml; charset=utf-8",
                    )
                    .body(PROPFIND_BODY))
            })
            .await?;

        let status = response.status();
        if !status.is_success() {
            return Err(map_status(status, location_header(&response), &context));
        }
        let body = response
            .text()
            .await
            .map_err(|e| map_reqwest_error(e, &context))?;
        parse_multistatus(&body)
    }

    /// `MKCOL` (creating a collection).
    pub async fn mkcol(&self, path: &str) -> Result<(), AppError> {
        let context = format!("MKCOL {path}");
        // The target of MKCOL is always a collection. The URL already ends in `/`, so the
        // trailing-`/` retry has no effect.
        let url = self.url_for(path, true);
        let response = self
            .send_authorized(&url, &context, &|u: &str| self.request(mkcol_method(), u))
            .await?;
        expect_success(&response, &context)
    }

    /// Creates an empty file with `PUT`. **It does not create one if it already exists**
    /// (`If-None-Match: *`, RFC 7232 §3.2). If there is one with the same name, the server returns
    /// 412 and the contents do not change — that is turned into `AlreadyExists` (#2627).
    pub async fn put_empty(&self, path: &str) -> Result<(), AppError> {
        let context = format!("PUT {path}");
        // The target is a file, so the trailing-`/` retry is not done (a PUT to a `/`-terminated
        // URL is a different thing).
        let url = self.url_for(path, false);
        let response = self
            .send_authorized(&url, &context, &|u: &str| {
                Ok(self
                    .request(Method::PUT, u)?
                    .header(reqwest::header::CONTENT_LENGTH, "0")
                    .header(reqwest::header::IF_NONE_MATCH, "*")
                    .body(Vec::<u8>::new()))
            })
            .await?;
        if response.status() == reqwest::StatusCode::PRECONDITION_FAILED {
            return Err(AppError::AlreadyExists(path.to_string()));
        }
        expect_success(&response, &context)
    }

    /// `DELETE`. For a collection it is a recursive deletion (per RFC 4918 §9.6).
    ///
    /// It **does not check in advance** whether the target is a collection (#960). For servers
    /// that require a trailing `/`, the `/` is added from the redirect response and the request
    /// is retried (#962), so there is no need to know the kind.
    pub async fn delete(&self, path: &str) -> Result<(), AppError> {
        let context = format!("DELETE {path}");
        let url = self.url_for(path, false);
        let response = self
            .send_with_slash_retry(&url, &context, |u| self.request(Method::DELETE, u))
            .await?;
        expect_success(&response, &context)
    }

    /// `COPY` (server-side copy).
    pub async fn copy(
        &self,
        src: &str,
        dest: &str,
        overwrite: bool,
    ) -> Result<CopyMoveOutcome, AppError> {
        self.copy_or_move(copy_method(), src, dest, overwrite).await
    }

    /// `MOVE` (server-side move / rename).
    pub async fn mv(
        &self,
        src: &str,
        dest: &str,
        overwrite: bool,
    ) -> Result<CopyMoveOutcome, AppError> {
        self.copy_or_move(move_method(), src, dest, overwrite).await
    }

    /// The common implementation of `COPY` / `MOVE`. The destination is passed as an **absolute
    /// URL** in the `Destination` header (RFC 4918 §10.3).
    ///
    /// # Why `Depth` is not sent (#960)
    ///
    /// It used to check with PROPFIND whether the target was a collection, and chose between
    /// `Depth: infinity` / `0`. But RFC 4918 §9.8.3 (COPY) and §9.9.2 (MOVE) define the **default
    /// when `Depth` is omitted as infinity**, and it has no meaning for a non-collection. So if it
    /// is not sent, both are correct, and the round trip for learning the kind becomes entirely
    /// unnecessary.
    ///
    /// Choosing between them was also dangerous: `Depth: 0` means, for a COPY of a collection, a
    /// **different operation** that "does not include what is under it" (§9.8.3), and for MOVE it
    /// is a 400 (§9.9.2 forbids anything other than infinity). Now that the kind check is gone,
    /// leaving it to the default is the only safe choice.
    ///
    /// The source URL is also sent without a `/`, and rescued by the trailing-`/` retry if needed
    /// (#962). However, `Destination` is **derived consistently from the trailing `/` of the
    /// source URL** (so that a request treating only one side as a collection is not sent).
    async fn copy_or_move(
        &self,
        method: Method,
        src: &str,
        dest: &str,
        overwrite: bool,
    ) -> Result<CopyMoveOutcome, AppError> {
        let context = format!("{method} {src} -> {dest}");
        let src_url = self.url_for(src, false);
        let dest_as_file = self.url_for(dest, false);
        let dest_as_collection = self.url_for(dest, true);
        let response = self
            .send_with_slash_retry(&src_url, &context, |u| {
                // A `/` added by the retry is the same as the server having indicated it is a
                // collection.
                let dest_url = if u.ends_with('/') {
                    &dest_as_collection
                } else {
                    &dest_as_file
                };
                let builder = with_header_bytes(
                    self.request(method.clone(), u)?,
                    reqwest::header::HeaderName::from_static("destination"),
                    dest_url,
                );
                Ok(builder.header("Overwrite", if overwrite { "T" } else { "F" }))
            })
            .await?;
        // A 412 with `Overwrite: F` means only "the destination already exists" (RFC 4918 §9.8.5
        // / §9.9.4; this client sends no `If` header, so no other preconditions are involved). It
        // is not made an error but returned to the caller as material for conflict resolution
        // (#960).
        if !overwrite && response.status() == StatusCode::PRECONDITION_FAILED {
            return Ok(CopyMoveOutcome::DestinationExists);
        }
        expect_success(&response, &context).map(|()| CopyMoveOutcome::Completed)
    }
}

/// The result of sending `COPY` / `MOVE` (#960).
///
/// The existence of the destination is not checked with PROPFIND but judged by sending with
/// `Overwrite: F` and seeing whether a 412 comes back, so it must be distinguished as an ordinary
/// result rather than a "failure".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyMoveOutcome {
    /// The transfer completed.
    Completed,
    /// The destination already exists and, because of `Overwrite: F`, nothing was done (412).
    DestinationExists,
}

/// Turns anything other than a success status into an [`AppError`].
///
/// It takes the response rather than the status so that, for a 3xx, the `Location` can be put in
/// the diagnostic message (#962).
fn expect_success(response: &Response, context: &str) -> Result<(), AppError> {
    let status = response.status();
    if status.is_success() {
        Ok(())
    } else {
        Err(map_status(status, location_header(response), context))
    }
}

/// Whether the redirect destination is "the same path with only a trailing `/` added" (i.e. a
/// collection was addressed without a `/`).
///
/// **When it cannot be judged, it is true** (with no hint, trying once with a `/` as before is
/// the most useful). This applies to servers that return no `Location`, and to servers that
/// return a relative reference (`docs/`) or a scheme-relative reference (`//host/path`) (RFC 9110
/// §10.2.2 allows both).
///
/// **Only the path is looked at**; the scheme, host and port are not compared. The retry target is
/// not the `Location` but always `{url}/` on its own origin, so the retry itself is harmless even
/// if the destination's origin differs. Comparing would in fact do harm: Apache behind a TLS
/// terminating proxy builds the `Location` as `http://…/` even when addressed over `davs://`, so
/// rejecting on a scheme difference would make an **operation that would pass with a trailing `/`
/// added fail**. Conversely, for a pure http→https upgrade the retry just returns the same 3xx, so
/// the diagnosis is kept.
///
/// The comparison is done **after percent-decoding per segment**. The sets of characters to
/// escape do not match between client and server (our `encode_path` escapes everything other than
/// unreserved characters, but Apache lets `(` `)` `+` `,` `&` etc. pass through), so a plain
/// string match would make the retry ineffective for real names such as `Report (final)`. The same
/// goes for differences in hexadecimal case.
fn is_trailing_slash_redirect(location: Option<&str>, url: &str) -> bool {
    let Some(location) = location else {
        return true;
    };
    // A scheme-relative reference (`//host/path`) would never match if treated as a path. It
    // cannot be resolved without a base URL, so it is treated as indeterminate.
    if location.starts_with("//") {
        return true;
    }
    let target = url_path(location);
    if !target.starts_with('/') {
        // A relative reference. It cannot be resolved without a base URL, so it is treated as
        // indeterminate.
        return true;
    }
    decode_path_segments(target) == format!("{}/", decode_path_segments(url_path(url)))
}

/// Sets the header `name` to the bytes of `value`.
///
/// A Digest `Authorization` carries the user name as it is (`username="…"`), and `Destination`
/// the host as configured, so a non-ASCII user name or host puts UTF-8 bytes in the header.
/// Since `http` 1.6 a header value made **from a string** refuses them and the request fails
/// before it is sent (#3353); one made from bytes still takes them, which is what was sent up to
/// 1.5. A value that even the bytes cannot carry (a control character) is handed over as the
/// string, so the request still fails when it is sent.
fn with_header_bytes(
    builder: RequestBuilder,
    name: reqwest::header::HeaderName,
    value: &str,
) -> RequestBuilder {
    match reqwest::header::HeaderValue::from_bytes(value.as_bytes()) {
        Ok(header) => builder.header(name, header),
        Err(_) => builder.header(name, value),
    }
}

/// Returns the path part of a URL (without the scheme, authority, query and fragment).
/// A relative URL (`/dav/docs/`) is left as it is. If there is only an authority, `/`.
fn url_path(url: &str) -> &str {
    // Only a `://` that appears **before** the path, query and fragment begin is taken as the
    // scheme separator (so the `://` inside the query of `/dav/docs/?next=http://x/y` is not
    // mistaken for the scheme).
    let path = match url.find("://") {
        Some(scheme_end) if !url[..scheme_end].contains(['/', '?', '#']) => {
            let after_scheme = &url[scheme_end + 3..];
            match after_scheme.find('/') {
                Some(slash) => &after_scheme[slash..],
                None => "/",
            }
        }
        _ => url,
    };
    let path = path.split('?').next().unwrap_or(path);
    path.split('#').next().unwrap_or(path)
}

/// Whether this is a redirect response (used to decide the trailing-`/` completion retry).
fn is_redirect(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

/// WebDAV's own methods. `Method::from_bytes` does not fail for a valid token, so it is settled
/// with `expect`.
fn propfind_method() -> Method {
    Method::from_bytes(b"PROPFIND").expect("PROPFIND is a valid HTTP method token")
}

fn mkcol_method() -> Method {
    Method::from_bytes(b"MKCOL").expect("MKCOL is a valid HTTP method token")
}

fn copy_method() -> Method {
    Method::from_bytes(b"COPY").expect("COPY is a valid HTTP method token")
}

fn move_method() -> Method {
    Method::from_bytes(b"MOVE").expect("MOVE is a valid HTTP method token")
}

/// Percent-encodes each segment of an absolute path on the server (already decoded).
/// The separating `/` is kept. An empty path needs a request target, so it is moved to the root
/// `/`.
pub fn encode_path(path: &str) -> String {
    if path.is_empty() {
        return "/".to_string();
    }
    crate::domain::cloud_web_url::encode_url_path(path)
}

/// Normalizes a server path for comparison (drops the trailing `/`; the root stays `/`).
///
/// **It does not decode.** It is meant to be applied to a server path that is already decoded
/// (the `path` of `VirtualPath::WebDav`), and decoding here would break an item whose name
/// contains `%` (the real name `100%20off` would become `100 off` and no longer match the path
/// derived from the href).
pub fn normalize_server_path(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Normalizes the value of `<href>` into an absolute path on the server (decoded, with no
/// trailing `/`).
///
/// An href can be either an absolute URL (`https://host:port/dav/a`) or an absolute path
/// (`/dav/a`) (IIS returns the former). Only the root keeps its `/`. **The href is assumed to be
/// percent-encoded**, so it is decoded. For an already decoded path, use
/// [`normalize_server_path`].
pub fn href_to_server_path(href: &str) -> String {
    // For an absolute URL (`https://host:port/dav/a`), the scheme + authority are removed.
    // A query and a fragment are not expected to appear in an href, but `url_path` drops them as
    // well.
    normalize_server_path(&decode_path_segments(url_path(href)))
}

/// Percent-decodes the path of a URL per segment (the separators and the trailing `/` are kept).
///
/// It is per segment so that the effect of a segment that fails to decode (invalid UTF-8, etc.)
/// is confined to that segment and the rest of the path is kept (that segment is left encoded;
/// it is material for display and comparison and is not worth failing over). **`%2F` goes back to
/// the separating `/`**, which is no different from decoding the whole.
fn decode_path_segments(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            urlencoding::decode(seg)
                .map(|s| s.into_owned())
                .unwrap_or_else(|_| seg.to_string())
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> WebDavClient {
        let dir = tempfile::tempdir().unwrap();
        WebDavClient::new(
            "cloud.example.com",
            443,
            true,
            "alice",
            Some("secret"),
            Arc::new(TrustedCertsStore::with_path(
                dir.path().join("trusted_certs.json"),
            )),
            Duration::from_secs(20),
            Duration::from_secs(30),
            CertMode::Strict,
        )
        .expect("client builds without network access")
    }

    #[test]
    fn test_url_for_encodes_segments_but_keeps_separators() {
        let c = client();
        assert_eq!(
            c.url_for("/dav/My Docs/資料.txt", false),
            "https://cloud.example.com:443/dav/My%20Docs/%E8%B3%87%E6%96%99.txt"
        );
    }

    #[test]
    fn test_url_for_collection_appends_trailing_slash() {
        let c = client();
        assert_eq!(
            c.url_for("/dav/docs", true),
            "https://cloud.example.com:443/dav/docs/"
        );
        // If it already ends in `/`, it is not added twice.
        assert_eq!(
            c.url_for("/dav/docs/", true),
            "https://cloud.example.com:443/dav/docs/"
        );
        // When it is not treated as a collection, it is not added.
        assert_eq!(
            c.url_for("/dav/a.txt", false),
            "https://cloud.example.com:443/dav/a.txt"
        );
    }

    #[test]
    fn test_url_for_root() {
        let c = client();
        assert_eq!(c.url_for("/", false), "https://cloud.example.com:443/");
    }

    #[test]
    fn test_plain_http_client_uses_http_scheme() {
        let dir = tempfile::tempdir().unwrap();
        let c = WebDavClient::new(
            "nas.local",
            80,
            false,
            "",
            None,
            Arc::new(TrustedCertsStore::with_path(
                dir.path().join("trusted_certs.json"),
            )),
            Duration::from_secs(5),
            Duration::from_secs(5),
            CertMode::Strict,
        )
        .unwrap();
        assert_eq!(c.url_for("/dav", false), "http://nas.local:80/dav");
        // Without credentials (anonymous), no Authorization header is attached.
        assert!(c.credentials.is_none());
        assert!(
            c.authorization_value(&Method::GET, "http://nas.local:80/dav")
                .is_none()
        );
    }

    #[test]
    fn test_basic_auth_header_is_rfc7617_base64() {
        let c = client();
        // The base64 of "alice:secret". While Digest has not been learned, Basic is attached.
        assert_eq!(
            c.authorization_value(&Method::GET, "https://cloud.example.com:443/dav")
                .as_deref(),
            Some("Basic YWxpY2U6c2VjcmV0")
        );
    }

    #[test]
    fn test_encode_path_leaves_slashes_and_encodes_spaces() {
        assert_eq!(encode_path("/a b/c"), "/a%20b/c");
        assert_eq!(encode_path("/"), "/");
        assert_eq!(encode_path(""), "/");
    }

    #[test]
    fn test_href_to_server_path_from_absolute_path() {
        assert_eq!(href_to_server_path("/dav/docs/"), "/dav/docs");
        assert_eq!(href_to_server_path("/dav/a.txt"), "/dav/a.txt");
        assert_eq!(href_to_server_path("/"), "/");
    }

    #[test]
    fn test_href_to_server_path_from_absolute_url() {
        // IIS and others return an absolute URL in href.
        assert_eq!(
            href_to_server_path("https://nas.local:5006/dav/docs/"),
            "/dav/docs"
        );
        assert_eq!(href_to_server_path("http://nas.local/"), "/");
        // Only an authority (no path).
        assert_eq!(href_to_server_path("https://nas.local"), "/");
    }

    #[test]
    fn test_href_to_server_path_decodes_percent_encoding() {
        assert_eq!(
            href_to_server_path("/dav/My%20Docs/%E8%B3%87%E6%96%99.txt"),
            "/dav/My Docs/資料.txt"
        );
    }

    #[test]
    fn test_href_round_trips_with_encode_path() {
        // encode_path → href_to_server_path goes back to the original server path.
        for path in [
            "/dav/My Docs/資料.txt",
            "/dav/a.txt",
            "/remote.php/dav/files/alice",
        ] {
            assert_eq!(href_to_server_path(&encode_path(path)), path);
        }
    }

    #[test]
    fn test_normalize_server_path_does_not_decode() {
        // It is a function applied to a decoded path, so it must not break a real name that
        // contains `%`.
        assert_eq!(normalize_server_path("/100%20off"), "/100%20off");
        assert_eq!(normalize_server_path("/dav/docs/"), "/dav/docs");
        assert_eq!(normalize_server_path("/"), "/");
        assert_eq!(normalize_server_path(""), "/");
    }

    #[test]
    fn test_href_and_normalize_agree_for_percent_in_real_name() {
        // A folder whose real name is `100%20off` (containing a literal %).
        // The server returns the href double-encoded.
        let decoded_path = "/100%20off";
        let href = encode_path(decoded_path); // "/100%2520off"
        assert_eq!(href, "/100%2520off");
        // The route via the href and the route via the decoded path must line up to the same
        // string (otherwise the self entry of Depth:1 cannot be excluded).
        assert_eq!(
            href_to_server_path(&href),
            normalize_server_path(decoded_path)
        );
    }

    #[test]
    fn test_is_redirect_covers_all_four_codes() {
        for code in [
            StatusCode::MOVED_PERMANENTLY,
            StatusCode::FOUND,
            StatusCode::TEMPORARY_REDIRECT,
            StatusCode::PERMANENT_REDIRECT,
        ] {
            assert!(is_redirect(code), "{code} should be a redirect");
        }
        assert!(!is_redirect(StatusCode::OK));
        assert!(!is_redirect(StatusCode::MULTI_STATUS));
    }

    #[test]
    fn test_url_path_strips_authority_query_and_fragment() {
        assert_eq!(url_path("https://nas.local:5006/dav/docs/"), "/dav/docs/");
        assert_eq!(url_path("/dav/docs"), "/dav/docs");
        // Only an authority (no path).
        assert_eq!(url_path("https://nas.local"), "/");
        assert_eq!(url_path("/dav/a?x=1#frag"), "/dav/a");
        // The `://` inside a query is not mistaken for the scheme separator (mod_dir carries the
        // query over).
        assert_eq!(url_path("/dav/docs/?next=http://x/y"), "/dav/docs/");
    }

    #[test]
    fn test_is_trailing_slash_redirect_distinguishes_causes() {
        let url = "http://nas.local:80/dav/docs";
        // The same path + `/` (a collection was addressed without a `/`) → retry.
        assert!(is_trailing_slash_redirect(Some("/dav/docs/"), url));
        // The same judgment even for a server that returns an absolute URL (IIS, etc.).
        assert!(is_trailing_slash_redirect(
            Some("http://nas.local:80/dav/docs/"),
            url
        ));
        // A redirect where the path does not change (an http→https upgrade, etc.; no `/` is added)
        // → do not retry.
        assert!(!is_trailing_slash_redirect(
            Some("https://nas.local/dav/docs"),
            url
        ));
        // A rewrite to a different path → do not retry.
        assert!(!is_trailing_slash_redirect(Some("/dav2/docs/"), url));
        // Some servers return no `Location`. There is no hint, so try as before.
        assert!(is_trailing_slash_redirect(None, url));
    }

    #[test]
    fn test_is_trailing_slash_redirect_tolerates_escaping_differences() {
        // We escape everything other than unreserved characters, but the server's set is looser
        // (Apache lets `(` `)` `+` etc. pass through). A plain string match would make the retry
        // ineffective for real names, so the values are decoded before being matched.
        assert_eq!(
            encode_path("/dav/Report (final)"),
            "/dav/Report%20%28final%29"
        );
        assert!(is_trailing_slash_redirect(
            Some("/dav/Report%20(final)/"),
            "http://nas.local:80/dav/Report%20%28final%29"
        ));
        assert_eq!(encode_path("/dav/plus+dir"), "/dav/plus%2Bdir");
        assert!(is_trailing_slash_redirect(
            Some("/dav/plus+dir/"),
            "http://nas.local:80/dav/plus%2Bdir"
        ));
        // Differences in hexadecimal case are absorbed too.
        assert!(is_trailing_slash_redirect(
            Some("/dav/%e8%b3%87/"),
            "http://nas.local:80/dav/%E8%B3%87"
        ));
        // A relative reference (RFC 9110 §10.2.2) cannot be resolved without a base URL → try it
        // as indeterminate.
        assert!(is_trailing_slash_redirect(
            Some("docs/"),
            "http://nas.local:80/dav/docs"
        ));
        // A scheme-relative one (`//host/path`) is likewise indeterminate.
        assert!(is_trailing_slash_redirect(
            Some("//nas.local/dav/docs/"),
            "http://nas.local:80/dav/docs"
        ));
    }

    #[test]
    fn test_scheme_difference_does_not_block_the_retry() {
        // The judgment looks only at the path. The retry target is not the `Location` but always
        // `{url}/` on its own origin, so the retry is harmless even if the destination's origin
        // differs.
        //
        // Apache behind a TLS terminating proxy builds the `Location` as `http://…/` even when
        // addressed over `davs://`. Rejecting on a scheme difference here would make the DELETE /
        // COPY / MOVE that would pass with a trailing `/` added fail.
        assert!(is_trailing_slash_redirect(
            Some("http://nas.local/dav/docs/"),
            "https://nas.local:443/dav/docs"
        ));
        // The reverse direction (upgrading while also adding a `/`) is retried in the same way. For
        // a pure upgrade the retry just returns the same 3xx, so the diagnosis is kept.
        assert!(is_trailing_slash_redirect(
            Some("https://nas.local/dav/docs/"),
            "http://nas.local:80/dav/docs"
        ));
    }

    #[test]
    fn test_webdav_methods_are_valid_tokens() {
        assert_eq!(propfind_method().as_str(), "PROPFIND");
        assert_eq!(mkcol_method().as_str(), "MKCOL");
        assert_eq!(copy_method().as_str(), "COPY");
        assert_eq!(move_method().as_str(), "MOVE");
    }

    // ─── Handling of redirect responses (#962) ───────────────────────────
    //
    // To verify without a real server, mockito's HTTP mock is used. It connects over
    // `webdav://` (plain text), so neither TLS nor TOFU is involved.

    use crate::infrastructure::webdav_filesystem::test_support::mock_client;

    // ─── retire (#1593) ──────────────────────────────────────────────────

    /// An invalidated client **puts no operation on the wire**.
    ///
    /// What is checked is not only the type of the error but also that "not a single request
    /// reached the mock server". Sending a request carrying credentials and then being refused by
    /// the server would not achieve the purpose of disconnecting / deleting (not letting the
    /// client communicate with the credentials that were supposed to be gone).
    ///
    /// All operations are listed in order to check **from the outside** that the invalidation check
    /// converges on the single place `request()`. If any one of them comes to assemble its request
    /// by another route, this fails.
    #[tokio::test]
    async fn test_retired_client_sends_nothing_for_any_operation() {
        let mut server = mockito::Server::new_async().await;
        // Every method that is used is set up with "0 times". If even one arrives, the `assert`
        // fails.
        let mut untouched = Vec::new();
        for method in [
            "PROPFIND", "MKCOL", "PUT", "DELETE", "COPY", "MOVE", "OPTIONS", "GET",
        ] {
            untouched.push(
                server
                    .mock(method, mockito::Matcher::Any)
                    .expect(0)
                    .create_async()
                    .await,
            );
        }

        let client = mock_client(&server);
        client.retire();

        let dst = client.url_for("/dav/dst", false);
        let results: Vec<Result<(), AppError>> = vec![
            client.propfind("/dav", 1).await.map(|_| ()),
            client.mkcol("/dav/new").await,
            client.put_empty("/dav/new.txt").await,
            client.delete("/dav/old.txt").await,
            client.copy("/dav/src", &dst, false).await.map(|_| ()),
            client.mv("/dav/src", &dst, false).await.map(|_| ()),
            client.probe_handshake().await,
            client
                .authorized_request(Method::GET, &client.url_for("/dav/a.txt", false))
                .map(|_| ()),
        ];
        for result in results {
            assert!(
                matches!(result, Err(AppError::FileSystemRetired(_))),
                "it should fail as invalidated"
            );
        }
        // The preparation of authentication also causes no round trip (it is a route that
        // discards the response, so no error is returned).
        client.refresh_auth_for_transfer(&dst).await;

        for mock in untouched {
            mock.assert_async().await;
        }
    }

    /// PROPFIND **requests** the creation time (#1748).
    ///
    /// It cannot be protected by the response-side tests alone — mockito does not interpret the
    /// request body and returns a response containing `creationdate` even if we do not request
    /// `creationdate`. If the request were dropped, it would silently become empty only on real
    /// servers, so the body actually sent is examined.
    #[tokio::test]
    async fn test_propfind_requests_the_creation_date() {
        let mut server = mockito::Server::new_async().await;
        let m = server
            .mock("PROPFIND", mockito::Matcher::Any)
            // `<D:creationdate/>` is sent as an empty element in the DAV: namespace.
            .match_body(mockito::Matcher::Regex(r"<D:creationdate\s*/>".to_string()))
            .with_status(207)
            .with_body(r#"<multistatus xmlns="DAV:"></multistatus>"#)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client
            .propfind("/dav", 1)
            .await
            .expect("PROPFIND should succeed");

        m.assert_async().await;
    }

    /// The error conveys even **which endpoint was released** (including the distinction between
    /// `webdav://` / `davs://`). If this is empty, it is impossible to tell which one was cut when
    /// several connections are open.
    #[tokio::test]
    async fn test_retired_client_names_the_endpoint_it_released() {
        let client = crate::infrastructure::webdav_filesystem::test_support::secure_client(
            "nas.local",
            5006,
        );
        client.retire();
        match client.propfind("/dav", 1).await {
            Err(AppError::FileSystemRetired(endpoint)) => {
                assert_eq!(endpoint, "davs://nas.local:5006");
            }
            _ => panic!("it should fail as invalidated"),
        }
    }

    /// **It reaches the clones too.** The client is `clone`d for every transfer, so if the flag
    /// were held in a non-shared form, only the client of a transfer that was running at the
    /// moment of invalidation would survive.
    #[tokio::test]
    async fn test_retire_reaches_clones() {
        let server = mockito::Server::new_async().await;
        let client = mock_client(&server);
        let transfer_copy = client.clone();
        client.retire();
        assert!(matches!(
            transfer_copy.propfind("/dav", 1).await,
            Err(AppError::FileSystemRetired(_))
        ));
    }

    /// Even if a DELETE of a collection without a trailing `/` gets a 301, it succeeds by adding
    /// the `/`. (Since the kind is no longer checked in advance (#960), a collection always goes
    /// through this route.)
    #[tokio::test]
    async fn test_delete_retries_with_trailing_slash_on_redirect() {
        let mut server = mockito::Server::new_async().await;
        let redirected = server
            .mock("DELETE", "/dav/docs")
            .with_status(301)
            .with_header("Location", "/dav/docs/")
            .expect(1)
            .create_async()
            .await;
        let succeeded = server
            .mock("DELETE", "/dav/docs/")
            .with_status(204)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client
            .delete("/dav/docs")
            .await
            .expect("the retry with a trailing / added succeeds");

        redirected.assert_async().await;
        succeeded.assert_async().await;
    }

    /// In the retry of COPY, `Destination` is also aligned to end in `/`.
    /// (If only the source got a `/` added, the request would disagree with the destination.)
    #[tokio::test]
    async fn test_copy_retry_aligns_destination() {
        let mut server = mockito::Server::new_async().await;
        let base = format!("http://{}", server.host_with_port());
        let redirected = server
            .mock("COPY", "/dav/src")
            .match_header("Destination", format!("{base}/dav/dst").as_str())
            .match_header("Overwrite", "T")
            .with_status(301)
            .with_header("Location", "/dav/src/")
            .expect(1)
            .create_async()
            .await;
        let succeeded = server
            .mock("COPY", "/dav/src/")
            .match_header("Destination", format!("{base}/dav/dst/").as_str())
            // Even on the retry, the Overwrite instruction (i.e. the result the user chose in
            // conflict resolution) is kept.
            .match_header("Overwrite", "T")
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client
            .copy("/dav/src", "/dav/dst", true)
            .await
            .expect("the retry succeeds");

        redirected.assert_async().await;
        succeeded.assert_async().await;
    }

    /// COPY / MOVE send no `Depth` header (#960).
    ///
    /// Sending it requires knowing whether the target is a collection, and the PROPFIND for that
    /// was an extra round trip per item. RFC 4918 §9.8.3 / §9.9.2 define the default when omitted
    /// as infinity, so **not sending it** is the only correct form that gets by without knowing
    /// the kind. Sending `Depth: 0` would make a COPY of a collection drop what is under it, and
    /// MOVE would get a 400.
    #[tokio::test]
    async fn test_copy_and_move_send_no_depth_header() {
        let mut server = mockito::Server::new_async().await;
        let copied = server
            .mock("COPY", "/dav/src")
            .match_header("Depth", mockito::Matcher::Missing)
            .with_status(201)
            .expect(1)
            .create_async()
            .await;
        let moved = server
            .mock("MOVE", "/dav/src")
            .match_header("Depth", mockito::Matcher::Missing)
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client.copy("/dav/src", "/dav/dst", true).await.unwrap();
        client.mv("/dav/src", "/dav/dst", true).await.unwrap();

        copied.assert_async().await;
        moved.assert_async().await;
    }

    /// MOVE also goes through the same route, and `Overwrite: F` (do not overwrite) correctly goes
    /// out on the wire. A mix-up of the method specification (swapping COPY and MOVE) is caught
    /// only here.
    #[tokio::test]
    async fn test_move_sends_move_method_and_overwrite_false() {
        let mut server = mockito::Server::new_async().await;
        let base = format!("http://{}", server.host_with_port());
        let moved = server
            .mock("MOVE", "/dav/a.txt")
            .match_header("Destination", format!("{base}/dav/b.txt").as_str())
            .match_header("Overwrite", "F")
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        assert_eq!(
            client.mv("/dav/a.txt", "/dav/b.txt", false).await.unwrap(),
            CopyMoveOutcome::Completed
        );

        moved.assert_async().await;
    }

    /// A 412 with `Overwrite: F` is returned not as a failure but as "the destination already
    /// exists" (#960).
    ///
    /// This is the judgment route that replaces the PROPFIND that checked the existence of the
    /// destination, so if it fell to an error, the conflict-resolution prompt would vanish with it
    /// (the transfer would fail without asking the user).
    #[tokio::test]
    async fn test_copy_reports_destination_exists_on_412() {
        let mut server = mockito::Server::new_async().await;
        let attempted = server
            .mock("COPY", "/dav/src")
            .match_header("Overwrite", "F")
            .with_status(412)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        assert_eq!(
            client.copy("/dav/src", "/dav/dst", false).await.unwrap(),
            CopyMoveOutcome::DestinationExists
        );

        attempted.assert_async().await;
    }

    /// A 412 coming back although `Overwrite: T` was sent is not a violation of a precondition
    /// (this client sends no `If` header), so it must be made an error rather than swallowed as
    /// "the destination already exists".
    #[tokio::test]
    async fn test_412_with_overwrite_true_is_an_error() {
        let mut server = mockito::Server::new_async().await;
        let _attempted = server
            .mock("MOVE", "/dav/src")
            .with_status(412)
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client
            .mv("/dav/src", "/dav/dst", true)
            .await
            .expect_err("a 412 with an overwrite instruction is unexplained, so surface it");
        assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
    }

    /// No retry for a redirect unrelated to the trailing `/` (an http→https upgrade, etc.).
    ///
    /// Retrying unconditionally would overwrite the original 3xx and `Location` with the second
    /// response and lose the diagnosis added in #962 (and would also send a `/`-terminated URL to a
    /// file).
    #[tokio::test]
    async fn test_no_retry_when_redirect_is_not_about_trailing_slash() {
        let mut server = mockito::Server::new_async().await;
        let promoted = server
            .mock("DELETE", "/dav/a.txt")
            .with_status(301)
            .with_header("Location", "https://nas.local/dav/a.txt")
            .expect(1)
            .create_async()
            .await;
        // If it retried, this 404 would overwrite the diagnosis.
        let must_not_hit = server
            .mock("DELETE", "/dav/a.txt/")
            .with_status(404)
            .expect(0)
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client
            .delete("/dav/a.txt")
            .await
            .expect_err("the destination is another host, so it fails as a redirect");

        promoted.assert_async().await;
        must_not_hit.assert_async().await;
        let text = err.to_string();
        assert!(text.contains("redirected"), "got {text}");
        assert!(text.contains("https://nas.local/dav/a.txt"), "got {text}");
    }

    /// No retry for a URL that already ends in `/` (a double slash `//` is not sent).
    ///
    /// A 301 that returns no `Location` is used. When the destination is known, the "same path +
    /// `/`" judgment would also stop it, and the trailing-`/` guard itself could not be verified.
    ///
    /// The caller's `to_server_path` does not produce a `/` terminator, but this method takes the
    /// path string as it is (the second attempt of the trailing-`/` retry goes through the same
    /// route too), so the guard is needed.
    #[tokio::test]
    async fn test_no_retry_when_url_already_ends_with_slash() {
        let mut server = mockito::Server::new_async().await;
        let redirected = server
            .mock("DELETE", "/dav/docs/")
            .with_status(301)
            .expect(1)
            .create_async()
            .await;
        let doubled = server
            .mock("DELETE", "/dav/docs//")
            .with_status(404)
            .expect(0)
            .create_async()
            .await;

        let client = mock_client(&server);
        client
            .delete("/dav/docs/")
            .await
            .expect_err("it fails as a redirect");

        redirected.assert_async().await;
        doubled.assert_async().await;
    }

    /// Even for a 301 that returns no `Location`, a URL without a `/` is retried just once as
    /// before (with the destination unknown, trying is the most useful).
    #[tokio::test]
    async fn test_retry_when_redirect_has_no_location() {
        let mut server = mockito::Server::new_async().await;
        let redirected = server
            .mock("DELETE", "/dav/docs")
            .with_status(301)
            .expect(1)
            .create_async()
            .await;
        let succeeded = server
            .mock("DELETE", "/dav/docs/")
            .with_status(204)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client
            .delete("/dav/docs")
            .await
            .expect("even with an unknown destination it tries once with a `/`");

        redirected.assert_async().await;
        succeeded.assert_async().await;
    }

    /// When `Location` cannot be read as ASCII, the destination is omitted and only the hint text
    /// remains (extracting the header value does not panic).
    ///
    /// The server writes the raw bytes itself: mockito builds its headers from strings, which
    /// `http` 1.6 refuses for non-ASCII (#3353).
    #[tokio::test]
    async fn test_non_ascii_location_is_dropped_not_fatal() {
        use crate::infrastructure::http_client::test_servers::{Reply, serve};
        use crate::infrastructure::webdav_filesystem::test_support::plain_client;

        // A raw UTF-8 header value (assuming a NAS that returns a Japanese name).
        let mut response = b"HTTP/1.1 301 Moved Permanently\r\nLocation: ".to_vec();
        response.extend_from_slice("/dav/資料.txt".as_bytes());
        response.extend_from_slice(b"\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        let base = serve(Reply::Raw(response)).await;
        let (host, port) = base
            .trim_start_matches("http://")
            .rsplit_once(':')
            .expect("the endpoint is host:port");

        let client = plain_client(host, port.parse().expect("port is numeric"));
        let err = client
            .put_empty("/dav/a.txt")
            .await
            .expect_err("a redirect surfaces as a failure");
        let text = err.to_string();
        assert!(text.contains("redirected"), "got {text}");
        assert!(!text.contains(" -> "), "the destination is omitted: {text}");
    }

    /// If it is still a 301 after the retry, it becomes an error with a hint about the cause.
    #[tokio::test]
    async fn test_delete_reports_redirect_after_failed_retry() {
        let mut server = mockito::Server::new_async().await;
        let _first = server
            .mock("DELETE", "/dav/docs")
            .with_status(301)
            .with_header("Location", "/dav/docs/")
            .create_async()
            .await;
        let _retry = server
            .mock("DELETE", "/dav/docs/")
            .with_status(301)
            .with_header("Location", "https://nas.local/dav/docs/")
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client
            .delete("/dav/docs")
            .await
            .expect_err("it fails if the second one is also a 301");
        let text = err.to_string();
        assert!(text.contains("redirected"), "got {text}");
        assert!(text.contains("https://nas.local/dav/docs/"), "got {text}");
    }

    /// A response that is neither a success nor a 3xx is still mapped to a kind as before (a
    /// regression guard for `expect_success`).
    #[tokio::test]
    async fn test_failure_status_still_maps_to_kind() {
        let mut server = mockito::Server::new_async().await;
        let _gone = server
            .mock("DELETE", "/dav/gone")
            .with_status(404)
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client
            .delete("/dav/gone")
            .await
            .expect_err("a 404 is a failure");
        assert!(matches!(err, AppError::PathNotFound(_)), "got {err:?}");
    }

    /// PUT does not do the retry that adds a trailing `/` (the target is a file). It is sent only
    /// once and fails with a message carrying the destination.
    #[tokio::test]
    async fn test_put_does_not_retry_with_trailing_slash() {
        let mut server = mockito::Server::new_async().await;
        let redirected = server
            .mock("PUT", "/dav/a.txt")
            .with_status(301)
            .with_header("Location", "https://nas.local/dav/a.txt")
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client
            .put_empty("/dav/a.txt")
            .await
            .expect_err("a redirect surfaces as a failure");

        // No retry was made, i.e. there is only one hit.
        redirected.assert_async().await;
        let text = err.to_string();
        assert!(text.contains("redirected"), "got {text}");
        assert!(text.contains("https://nas.local/dav/a.txt"), "got {text}");
    }

    // ─── Digest authentication (#961) ────────────────────────────────────
    //
    // The challenge parsing and the response computation themselves are pinned by the unit tests
    // of the `digest` module with the RFC test vectors. What is pinned here is the **wiring**,
    // namely "receive a 401 and resend just once", "keep sending while increasing nc", and "make
    // no pointless resend".

    use crate::infrastructure::webdav_filesystem::test_support::anonymous_mock_client;
    use mockito::Matcher;

    /// A Digest value with a non-ASCII user name still makes a request, carrying the UTF-8 bytes
    /// as they are (#3353). Made from the string, `http` 1.6 refuses the value and the request
    /// fails before it is sent.
    #[test]
    fn test_digest_authorization_keeps_a_non_ascii_user_name() {
        let value = r#"Digest username="ユーザー", realm="dav", nonce="n""#.to_string();
        let client = crate::infrastructure::http_client::builder()
            .build()
            .expect("a plain client builds");
        let request = with_header_bytes(
            client.get("http://127.0.0.1/dav/"),
            reqwest::header::AUTHORIZATION,
            &value,
        )
        .build()
        .expect("the request builds with a non-ASCII user name");
        assert_eq!(
            request
                .headers()
                .get(reqwest::header::AUTHORIZATION)
                .map(|v| v.as_bytes()),
            Some(value.as_bytes())
        );
    }

    /// The same through the real path (#3357): a `401` with a Digest challenge is learned and the
    /// request is resent through `request_on`, whose `Authorization` reaches the server with the
    /// non-ASCII user name as UTF-8 bytes. Built from the string, the resend fails before it is
    /// sent and the server sees only the first request.
    #[tokio::test]
    async fn test_non_ascii_digest_user_name_reaches_the_server() {
        use crate::infrastructure::http_client::test_servers::{Reply, serve};

        let seen = Arc::new(Mutex::new(Vec::new()));
        let base = serve(Reply::DigestChallenge {
            challenge: digest_challenge("n0nce"),
            seen: Arc::clone(&seen),
        })
        .await;
        let (host, port) = base
            .trim_start_matches("http://")
            .rsplit_once(':')
            .expect("the endpoint is host:port");
        let dir = tempfile::tempdir().unwrap();
        let client = WebDavClient::new(
            host,
            port.parse().expect("port is numeric"),
            false,
            "ユーザー",
            Some("secret"),
            Arc::new(TrustedCertsStore::with_path(
                dir.path().join("trusted_certs.json"),
            )),
            Duration::from_secs(5),
            Duration::from_secs(5),
            CertMode::Strict,
        )
        .expect("client builds without network access");

        client
            .delete("/dav/a.txt")
            .await
            .expect("it resends with Digest and succeeds");

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "one challenged request and one resend");
        let resent = &seen[1];
        let expected = r#"username="ユーザー""#.as_bytes();
        assert!(
            resent.windows(expected.len()).any(|w| w == expected),
            "the resend carries the user name as UTF-8 bytes: {}",
            String::from_utf8_lossy(resent)
        );
        let lower = String::from_utf8_lossy(resent).to_ascii_lowercase();
        assert!(
            lower.contains("\r\nauthorization: digest "),
            "the resend is Digest: {lower}"
        );
    }

    /// A Digest challenge (`qop=auth` / MD5). Reused across tests.
    fn digest_challenge(nonce: &str) -> String {
        format!(r#"Digest realm="dav", qop="auth", nonce="{nonce}", opaque="op4que""#)
    }

    fn auth_matches(pattern: &str) -> Matcher {
        Matcher::Regex(pattern.to_string())
    }

    /// If a request sent with Basic is rejected with a 401 + Digest challenge, it is learned and
    /// resent just once. The resent `Authorization` carries method-specific values (`uri` is the
    /// request-target).
    #[tokio::test]
    async fn test_retries_once_with_digest_after_401() {
        let mut server = mockito::Server::new_async().await;
        let challenged = server
            .mock("DELETE", "/dav/a.txt")
            .match_header("authorization", auth_matches("^Basic "))
            .with_status(401)
            .with_header("WWW-Authenticate", &digest_challenge("n0nce"))
            .expect(1)
            .create_async()
            .await;
        let accepted = server
            .mock("DELETE", "/dav/a.txt")
            .match_header(
                "authorization",
                auth_matches(r#"^Digest .*username="alice".*nonce="n0nce".*uri="/dav/a\.txt".*opaque="op4que""#),
            )
            .with_status(204)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client
            .delete("/dav/a.txt")
            .await
            .expect("it resends with Digest and succeeds");

        challenged.assert_async().await;
        accepted.assert_async().await;
    }

    /// After learning, subsequent requests are also sent with Digest, and `nc` is increased
    /// monotonically while the same nonce is used (the server's replay detection rejects a
    /// duplicate nc).
    #[tokio::test]
    async fn test_nc_increments_while_the_nonce_is_reused() {
        let mut server = mockito::Server::new_async().await;
        let _challenged = server
            .mock("DELETE", "/dav/a.txt")
            .match_header("authorization", auth_matches("^Basic "))
            .with_status(401)
            .with_header("WWW-Authenticate", &digest_challenge("n0nce"))
            .create_async()
            .await;
        // The resend right after learning is the first one.
        let first = server
            .mock("DELETE", "/dav/a.txt")
            .match_header("authorization", auth_matches("nc=00000001"))
            .with_status(204)
            .expect(1)
            .create_async()
            .await;
        // From the second on, it is sent with Digest from the start without going through a 401
        // (the round trips do not increase).
        let second = server
            .mock("DELETE", "/dav/b.txt")
            .match_header("authorization", auth_matches("nc=00000002"))
            .with_status(204)
            .expect(1)
            .create_async()
            .await;
        let third = server
            .mock("MKCOL", "/dav/sub/")
            .match_header("authorization", auth_matches("nc=00000003"))
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client.delete("/dav/a.txt").await.unwrap();
        client.delete("/dav/b.txt").await.unwrap();
        client.mkcol("/dav/sub").await.unwrap();

        first.assert_async().await;
        second.assert_async().await;
        third.assert_async().await;
    }

    /// No resend on the 401 of a server that presents only `Basic` (an authentication error as
    /// before).
    #[tokio::test]
    async fn test_no_retry_when_server_offers_only_basic() {
        let mut server = mockito::Server::new_async().await;
        let challenged = server
            .mock("DELETE", "/dav/a.txt")
            .with_status(401)
            .with_header("WWW-Authenticate", r#"Basic realm="dav""#)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client
            .delete("/dav/a.txt")
            .await
            .expect_err("it fails as a 401");

        challenged.assert_async().await;
        assert!(
            matches!(err, AppError::AuthenticationError(_)),
            "got {err:?}"
        );
    }

    /// When a 401 continues because of a wrong password, the same nonce is not learned again and
    /// the round trips do not increase. (The resend is cut off after one, and it fails after 2
    /// round trips in total.)
    #[tokio::test]
    async fn test_same_nonce_does_not_cause_further_retries() {
        let mut server = mockito::Server::new_async().await;
        let challenged = server
            .mock("DELETE", "/dav/a.txt")
            .with_status(401)
            .with_header("WWW-Authenticate", &digest_challenge("n0nce"))
            .expect(2)
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client
            .delete("/dav/a.txt")
            .await
            .expect_err("it fails if the credentials are wrong");

        // One with Basic + one resend with Digest. There is no third.
        challenged.assert_async().await;
        assert!(
            matches!(err, AppError::AuthenticationError(_)),
            "got {err:?}"
        );
    }

    /// Anonymous (no credentials) does not resend even on receiving a Digest challenge.
    /// There are no credentials to pay with, so the second attempt would just be the same 401.
    #[tokio::test]
    async fn test_anonymous_client_does_not_retry() {
        let mut server = mockito::Server::new_async().await;
        let challenged = server
            .mock("DELETE", "/dav/a.txt")
            .with_status(401)
            .with_header("WWW-Authenticate", &digest_challenge("n0nce"))
            .expect(1)
            .create_async()
            .await;

        let client = anonymous_mock_client(&server);
        client
            .delete("/dav/a.txt")
            .await
            .expect_err("for anonymous it stays a 401");

        challenged.assert_async().await;
    }

    /// Once a server is known to pass with Basic, the check before a transfer causes no round
    /// trip (an extra `OPTIONS` is not sent every time to a server that is not Digest).
    #[tokio::test]
    async fn test_transfer_refresh_is_a_noop_once_basic_is_settled() {
        let mut server = mockito::Server::new_async().await;
        let _accepted = server
            .mock("DELETE", "/dav/a.txt")
            .with_status(204)
            .create_async()
            .await;
        let untouched = server
            .mock("OPTIONS", Matcher::Any)
            .expect(0)
            .create_async()
            .await;

        let client = mock_client(&server);
        // A 204 comes back with Basic as it is, i.e. the method has been settled.
        client.delete("/dav/a.txt").await.unwrap();
        let url = client.url_for("/dav/b.txt", false);
        client.refresh_auth_for_transfer(&url).await;

        untouched.assert_async().await;
    }

    /// Anonymous (no credentials) does not perform the check before a transfer at all (there are
    /// no credentials to pay with).
    #[tokio::test]
    async fn test_transfer_refresh_is_a_noop_for_anonymous() {
        let mut server = mockito::Server::new_async().await;
        let untouched = server
            .mock("OPTIONS", Matcher::Any)
            .expect(0)
            .create_async()
            .await;

        let client = anonymous_mock_client(&server);
        let url = client.url_for("/dav/a.txt", false);
        client.refresh_auth_for_transfer(&url).await;

        untouched.assert_async().await;
    }

    /// Digest can be learned even when the transfer is the **first** request of that client.
    ///
    /// Streaming (`GET` / `PUT`) cannot be resent after a 401, so failing to learn here would make
    /// it fail forever even on retry. It is closed here, without relying on the call order in
    /// which the enumeration runs first.
    #[tokio::test]
    async fn test_transfer_refresh_learns_digest_when_it_is_the_first_request() {
        let mut server = mockito::Server::new_async().await;
        let challenged = server
            .mock("OPTIONS", "/dav/big.bin")
            .match_header("authorization", auth_matches("^Basic "))
            .with_status(401)
            .with_header("WWW-Authenticate", &digest_challenge("n0nce"))
            .expect(1)
            .create_async()
            .await;
        let accepted = server
            .mock("OPTIONS", "/dav/big.bin")
            .match_header("authorization", auth_matches(r#"nonce="n0nce""#))
            .with_status(200)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        let url = client.url_for("/dav/big.bin", false);
        client.refresh_auth_for_transfer(&url).await;

        challenged.assert_async().await;
        accepted.assert_async().await;
        // Subsequent transfer builders are assembled with Digest.
        assert!(client.uses_digest());
        let header = client
            .authorization_value(&Method::PUT, &url)
            .expect("there are credentials, so Authorization is attached");
        assert!(header.starts_with("Digest "), "got {header}");
    }

    /// While Digest is in use, the nonce is re-fetched with the `OPTIONS` before a transfer, and
    /// subsequent requests are sent with the new nonce (and an nc counted again from 1).
    ///
    /// Without this, when the nonce expires during a long copy job, an upload would be thrown away
    /// with a 401 only after it has been sent to the very end (a stream cannot be resent).
    #[tokio::test]
    async fn test_transfer_refresh_picks_up_a_new_nonce() {
        let mut server = mockito::Server::new_async().await;
        // 1) Digest is learned with the first DELETE.
        let _challenged = server
            .mock("DELETE", "/dav/a.txt")
            .match_header("authorization", auth_matches("^Basic "))
            .with_status(401)
            .with_header("WWW-Authenticate", &digest_challenge("old"))
            .create_async()
            .await;
        let _accepted = server
            .mock("DELETE", "/dav/a.txt")
            .match_header("authorization", auth_matches(r#"nonce="old""#))
            .with_status(204)
            .create_async()
            .await;
        // 2) The OPTIONS before the transfer. The old nonce has expired, and a new one is returned.
        let stale = server
            .mock("OPTIONS", "/dav/big.bin")
            .match_header("authorization", auth_matches(r#"nonce="old""#))
            .with_status(401)
            .with_header(
                "WWW-Authenticate",
                r#"Digest realm="dav", qop="auth", nonce="fresh", stale=true"#,
            )
            .expect(1)
            .create_async()
            .await;
        let refreshed = server
            .mock("OPTIONS", "/dav/big.bin")
            .match_header("authorization", auth_matches(r#"nonce="fresh""#))
            .with_status(200)
            .expect(1)
            .create_async()
            .await;
        // 3) The actual transfer is sent with the new nonce (nc is 2, because it is the second one
        // after the re-fetch).
        let uploaded = server
            .mock("PUT", "/dav/big.bin")
            .match_header(
                "authorization",
                auth_matches(r#"nonce="fresh".*nc=00000002"#),
            )
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client.delete("/dav/a.txt").await.unwrap();
        let url = client.url_for("/dav/big.bin", false);
        client.refresh_auth_for_transfer(&url).await;
        client.put_empty("/dav/big.bin").await.unwrap();

        stale.assert_async().await;
        refreshed.assert_async().await;
        uploaded.assert_async().await;
    }

    /// #2627: an empty PUT attaches `If-None-Match: *`. Without it, an existing file would be
    /// emptied. A request without the header does not match the mock (501) and the test fails.
    #[tokio::test]
    async fn put_empty_sends_if_none_match_star() {
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("PUT", "/dav/new.txt")
            .match_header("if-none-match", "*")
            .with_status(201)
            .expect(1)
            .create_async()
            .await;

        let client = mock_client(&server);
        client.put_empty("/dav/new.txt").await.unwrap();
        mock.assert_async().await;
    }

    /// #2627: a 412 (one with the same name already exists) is `AlreadyExists`. If it fell to a
    /// generic error, the create job could not distinguish "refused without changing the existing
    /// one".
    #[tokio::test]
    async fn put_empty_maps_412_to_already_exists() {
        let mut server = mockito::Server::new_async().await;
        let _m = server
            .mock("PUT", "/dav/a.txt")
            .match_header("if-none-match", "*")
            .with_status(412)
            .create_async()
            .await;

        let client = mock_client(&server);
        let err = client.put_empty("/dav/a.txt").await.unwrap_err();
        assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
    }
}
