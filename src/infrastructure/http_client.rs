//! Construction of the shared HTTP client.
//!
//! TLS uses rustls's aws-lc-rs provider (#3353; ring until then, whose provider rustls 0.23.48
//! deprecated). rustls picks a process default on its own only when exactly one provider is
//! compiled in, so the provider is registered explicitly before a `reqwest::Client` is created
//! (otherwise building the TLS configuration can panic), and construction goes through the
//! constructors of this module.
//!
//! Since construction is funneled through one place, settings that should apply to every client
//! also live here. Currently, besides registering the crypto provider, it carries the retry
//! policy for the connect stage ([`retry_policy`]), and the timeouts of the cloud file systems'
//! clients ([`cloud_api_client`] / [`cloud_upload_client`] / [`cloud_transfer_client`], #3184, and
//! their builders for the clients that add settings of their own, #3185).
//! Calling `reqwest::Client::builder()` directly drops both, so always go through [`builder`].

use crate::domain::error::IoDetail;
use std::sync::Once;
use std::time::Duration;

static INIT: Once = Once::new();

/// The rustls crypto provider every TLS connection of the app uses (HTTPS, FTPS and the
/// certificate TOFU). The one place that names the backend.
pub(crate) fn crypto_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::aws_lc_rs::default_provider()
}

/// Registers [`crypto_provider`] as the process default, only once.
///
/// If it has already been registered by another route, `install_default` returns an error,
/// but that can be ignored (the goal has been achieved if it is already registered).
pub fn ensure_crypto_provider() {
    INIT.call_once(|| {
        let _ = crypto_provider().install_default();
    });
}

/// Returns a `ClientBuilder` carrying the settings common to every client.
///
/// Because the crypto provider registration and the retry policy are taken care of here, always go
/// through this instead of calling `reqwest::Client::builder()` directly. Individual timeouts and
/// redirect policies are added by the caller.
pub(crate) fn builder() -> reqwest::ClientBuilder {
    ensure_crypto_provider();
    reqwest::Client::builder().retry(retry_policy())
}

/// Creates a `reqwest::Client` with the default configuration.
///
/// Used as a replacement for the scattered `reqwest::Client::new()` calls.
pub(crate) fn new_client() -> reqwest::Client {
    builder()
        .build()
        .expect("an HTTP client with the default configuration should be creatable")
}

/// The limit on establishing a connection to a cloud vendor's API (#3184).
pub(crate) const CLOUD_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a cloud vendor's API may stay silent before a request fails (#3184).
///
/// The same 60 s as the token requests (#3142). An operation whose answer the server computes for
/// longer — a recursive delete or a copy of a whole folder — does not go through this limit; see
/// [`HEAVY_OPERATION_TIMEOUT`].
pub(crate) const CLOUD_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// The deadline of a request the server answers only once it has finished work proportional to a
/// folder's contents (a recursive delete, a folder copy or move), sent on
/// [`cloud_transfer_client`] with `RequestBuilder::timeout` (#3184).
///
/// Failing such a request at the idle limit would report a failure for an operation the server
/// goes on to complete, so it gets a generous bound instead: long enough for a large folder, short
/// enough that a dead connection still ends.
pub(crate) const HEAVY_OPERATION_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The slowest upload rate that the deadline of [`upload_timeout`] still lets through, in bytes per
/// second (64 kbit/s).
const MIN_UPLOAD_RATE: u64 = 8 * 1024;

/// The client of a cloud file system's small requests: listings and metadata (#3184).
///
/// `read_timeout` bounds the wait for the headers (as one fixed deadline) and each wait for the
/// next piece of the body. It is wrong for the two kinds of transfer:
///
/// - **Uploads** — the header deadline runs while the body is still being sent; see
///   [`cloud_upload_client`].
/// - **Streamed downloads** — the body timer runs from the last piece handed out, not from when
///   the next one is asked for, so a consumer that blocks for longer (a copy whose destination is
///   sending a chunk on a slow uplink) fails the download although data keeps arriving. Downloads
///   go through [`cloud_transfer_client`] and are bounded per piece of network wait instead.
pub(crate) fn cloud_api_client() -> reqwest::Client {
    cloud_api_client_with(CLOUD_CONNECT_TIMEOUT, CLOUD_IDLE_TIMEOUT)
}

/// [`cloud_api_client`] with the limits given (tests shorten them).
pub(crate) fn cloud_api_client_with(connect: Duration, idle: Duration) -> reqwest::Client {
    cloud_api_builder(connect, idle)
        .build()
        .expect("an HTTP client with timeouts should be creatable")
}

/// The client of a cloud file system's uploads (#3184).
///
/// It has **no** `read_timeout`: from the start of a request until the response headers, reqwest
/// runs that timeout as one fixed deadline that the body being sent does not reset (measured: an
/// upload streamed over 3 s failed at 1 s with `read_timeout(1 s)`). An upload longer than the
/// idle limit would be cut off while it is still sending.
///
/// Instead the whole request is bounded: by [`CLOUD_IDLE_TIMEOUT`] by default, which suits the
/// small requests of an upload (opening a session), and by [`upload_timeout`] of the body's length
/// on every request that carries one — `RequestBuilder::timeout` replaces the client's default.
/// A body request that forgets the override fails at the idle limit instead of hanging.
pub(crate) fn cloud_upload_client() -> reqwest::Client {
    cloud_upload_client_with(CLOUD_CONNECT_TIMEOUT, CLOUD_IDLE_TIMEOUT)
}

/// [`cloud_upload_client`] with the limits given (tests shorten them).
pub(crate) fn cloud_upload_client_with(connect: Duration, idle: Duration) -> reqwest::Client {
    cloud_upload_builder(connect, idle)
        .build()
        .expect("an HTTP client with timeouts should be creatable")
}

/// The client of a cloud file system's downloads and heavy operations (#3184).
///
/// It has only a connect timeout, so **every request on it must carry its own bound**:
///
/// - a streamed download is bounded by
///   [`spawn_streaming_download`](crate::infrastructure::cloud_primitives::spawn_streaming_download),
///   which allows [`CLOUD_IDLE_TIMEOUT`] for the headers and for each wait on the network — the
///   time the consumer takes is not counted;
/// - a heavy operation carries `RequestBuilder::timeout(HEAVY_OPERATION_TIMEOUT)`.
pub(crate) fn cloud_transfer_client() -> reqwest::Client {
    cloud_transfer_client_with(CLOUD_CONNECT_TIMEOUT)
}

/// [`cloud_transfer_client`] with the connect limit given (tests shorten it).
pub(crate) fn cloud_transfer_client_with(connect: Duration) -> reqwest::Client {
    cloud_transfer_builder(connect)
        .build()
        .expect("an HTTP client with a connect timeout should be creatable")
}

/// The builder of [`cloud_api_client`] with the limits given, for a client that needs more
/// settings of its own (a redirect policy, a TLS configuration) (#3185).
pub(crate) fn cloud_api_builder(connect: Duration, idle: Duration) -> reqwest::ClientBuilder {
    builder().connect_timeout(connect).read_timeout(idle)
}

/// The builder of [`cloud_upload_client`] with the limits given (#3185). Every request on it that
/// carries a body must override the default deadline with [`upload_timeout`].
pub(crate) fn cloud_upload_builder(connect: Duration, idle: Duration) -> reqwest::ClientBuilder {
    builder().connect_timeout(connect).timeout(idle)
}

/// The builder of [`cloud_transfer_client`] with the connect limit given (#3185). Every request
/// on it must carry its own bound (see [`cloud_transfer_client`]).
pub(crate) fn cloud_transfer_builder(connect: Duration) -> reqwest::ClientBuilder {
    builder().connect_timeout(connect)
}

/// The deadline of one upload request whose body is `body_len` bytes: the idle allowance for the
/// answer plus the time the body takes at [`MIN_UPLOAD_RATE`].
///
/// Set it with `RequestBuilder::timeout` on every request of [`cloud_upload_client`] that carries
/// a body. It is a bound, not a stall detector: a 4 MiB chunk gets about 9.5 minutes, a 20 MiB
/// single upload about 43 minutes. A single request whose body is a whole file of any size (pCloud)
/// would get hours, so that one also watches its body for a stall of [`CLOUD_IDLE_TIMEOUT`].
pub(crate) fn upload_timeout(body_len: u64) -> Duration {
    upload_timeout_with(CLOUD_IDLE_TIMEOUT, body_len)
}

/// [`upload_timeout`] with the idle allowance given (tests shorten it).
pub(crate) fn upload_timeout_with(idle: Duration, body_len: u64) -> Duration {
    idle + Duration::from_secs(body_len.div_ceil(MIN_UPLOAD_RATE))
}

/// A policy that retries only connections for which a local port could not be allocated (#1692).
///
/// Windows picks the local port of an outgoing connection automatically, but allocation
/// occasionally fails when a large number of connections are opened in a short time. Two kinds
/// show up in measurement.
///
/// - `WSAENOBUFS` (10055) — the stage is `tcp bind local error`. This is the one that appears
///   under normal load.
/// - `WSAEADDRINUSE` (10048) — the stage is `tcp connect error`. It appears when there are many
///   destinations and the ports are saturated.
///
/// Both succeed if the connection is opened again right afterwards (measured with raw sockets).
/// Left alone, the whole set of tests that use HTTP draws a lottery at a rate of a few per
/// 400,000 connections, and one full run in 20 to 30 turns red somewhere. In production the same
/// route can also produce a false error, so it is absorbed here, the one place client creation was
/// funneled through.
///
/// The key point is that the decision is the **logical AND of two conditions** in
/// [`should_retry`].
///
/// 1. **The failure is in the connection-establishment stage** ([`is_connect_stage`])
/// 2. The chain contains one of the OS error numbers above ([`has_local_socket_shortage`])
///
/// Either one alone is not enough. `WSAENOBUFS` is not a number dedicated to "the local bind
/// failed"; it is **also returned when sending on an established socket**. If it were matched by
/// the number alone, a create / move / delete POST that reached the server and then failed with
/// the same number would be retried, and could be executed twice. "Not a single byte of the
/// request has been sent" holds only for the connect stage, so that premise itself is made a
/// condition.
///
/// Conversely, failures such as `ConnectionRefused` ("the other end is not there") are not
/// matched, because tests that wait for such a failure would be kept waiting, and a real fault
/// would be hidden.
///
/// In measurement a single retry caught all of them (5/5), but the limit is stated explicitly as
/// 2, the same as the default. In addition, reqwest's own budget (up to 20% extra load by
/// default) applies, so even if the other end keeps being down, retries do not become a storm.
/// reqwest excludes streaming sends whose body cannot be cloned from retrying, so uploads are not
/// sent twice either.
///
/// Note that this project disables reqwest's `http2` / `http3`, so the default policy (retrying
/// protocol NACKs) effectively retries nothing. Nothing is lost by replacing it.
fn retry_policy() -> reqwest::retry::Builder {
    reqwest::retry::for_host(AnyHost)
        .classify_fn(|req_rep| {
            let err = req_rep.error();
            if should_retry(is_connect_stage(err), err) {
                req_rep.retryable()
            } else {
                req_rep.success()
            }
        })
        .max_retries_per_request(2)
}

/// Whether the failure is in the connection-establishment stage. The stage decision is left to
/// reqwest itself (it checks whether a `hyper_util` connection error is in the chain).
fn is_connect_stage(err: Option<&(dyn std::error::Error + 'static)>) -> bool {
    err.and_then(|e| e.downcast_ref::<reqwest::Error>())
        .is_some_and(reqwest::Error::is_connect)
}

/// Whether a retry is allowed. The reason it is the logical AND of two conditions is written in
/// [`retry_policy`].
fn should_retry(connect_stage: bool, err: Option<&(dyn std::error::Error + 'static)>) -> bool {
    connect_stage && has_local_socket_shortage(err)
}

/// A gatekeeper that makes the scope of `retry::for_host` independent of the host.
///
/// The other ends range widely over the cloud vendors, WebDAV, S3-compatible services and test
/// mocks, so narrowing by host is pointless. Implementing `retry::scope::Scope` ourselves would
/// require adding the `http` crate as a direct dependency to write the argument type, so we pass
/// an "always true" comparator, which avoids adding a dependency.
struct AnyHost;

impl PartialEq<&str> for AnyHost {
    fn eq(&self, _: &&str) -> bool {
        true
    }
}

/// WinSock's `WSAEADDRINUSE`. It maps to `std::io::ErrorKind::AddrInUse`.
const WSAEADDRINUSE: i32 = 10048;
/// WinSock's `WSAENOBUFS`. There is no corresponding [`std::io::ErrorKind`] and it falls into
/// `Uncategorized`, so it cannot be told apart by `ErrorKind`. That is why it is checked by the
/// raw OS error number.
const WSAENOBUFS: i32 = 10055;

/// Whether the error chain contains an I/O error meaning "a local port could not be allocated".
///
/// A reqwest error arrives wrapped as `reqwest::Error` → hyper-util's connection error →
/// `std::io::Error`, so `source()` has to be followed to extract the `io::Error`.
fn has_local_socket_shortage(err: Option<&(dyn std::error::Error + 'static)>) -> bool {
    let mut current = err;
    while let Some(e) = current {
        if let Some(io) = e.downcast_ref::<std::io::Error>()
            && matches!(io.raw_os_error(), Some(WSAEADDRINUSE | WSAENOBUFS))
        {
            return true;
        }
        current = e.source();
    }
    false
}

/// The text of a reqwest error for a message, **without the URL of the request** and with its cause
/// (#3486).
///
/// The `Display` of `reqwest::Error` ends with ` for url (…)`. Some of those URLs need no sign-in —
/// the upload sessions of Graph and Google Drive, the links of pCloud and Seafile, the copy monitor
/// of Graph — and the text of an error reaches the screen and the operation log. **Never format a
/// `reqwest::Error` of a cloud file system any other way** (`tests/http_error_url_test.rs` checks).
///
/// Without the URL that `Display` is the same for a refused connection, a dropped one and a
/// timeout, so the chain of `source()` is appended, which names them. A source can be a
/// `reqwest::Error` with a URL of its own (a redirect that is not followed), so the URL is cut from
/// every link of the chain rather than only from the first (`Error::without_url`).
///
/// A JSON error goes through [`json_error_text`].
///
/// The chain ends at an error of our own request-body streams ([`IoDetail`]): its text is a catalog
/// key, which must not be shown.
pub(crate) fn error_text(error: &reqwest::Error) -> String {
    let mut text = String::new();
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(e) = current {
        let ours = e
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::get_ref)
            .is_some_and(|inner| inner.is::<IoDetail>());
        if ours {
            break;
        }
        if !text.is_empty() {
            text.push_str(": ");
        }
        match e.downcast_ref::<serde_json::Error>() {
            Some(json) => text.push_str(&json_error_text(json)),
            None => {
                let part = e.to_string();
                // reqwest writes the URL last.
                text.push_str(part.split(" for url (").next().unwrap_or_default());
            }
        }
        current = e.source();
    }
    text
}

/// The text of a JSON error of a response, **without the value it rejects** (#3486): serde quotes a
/// value of an unexpected type, and a value of a response can be a link that needs no sign-in. Such
/// an error is named by its position, if it has one (`serde_json::from_value` gives none).
pub(crate) fn json_error_text(error: &serde_json::Error) -> String {
    if !error.is_data() {
        return error.to_string();
    }
    match error.line() {
        0 => "unexpected data".to_string(),
        line => format!("unexpected data at line {line} column {}", error.column()),
    }
}

#[cfg(test)]
pub(crate) mod test_servers;

#[cfg(test)]
mod error_text_tests;

#[cfg(test)]
mod timeout_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    /// A container that only has a `source()`. It imitates how reqwest wraps errors.
    #[derive(Debug)]
    struct Wrapper(Box<dyn std::error::Error + Send + Sync + 'static>);

    impl std::fmt::Display for Wrapper {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("wrapper")
        }
    }

    impl std::error::Error for Wrapper {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(self.0.as_ref())
        }
    }

    fn wrap(depth: usize, inner: io::Error) -> Wrapper {
        let mut e: Box<dyn std::error::Error + Send + Sync + 'static> = Box::new(inner);
        for _ in 1..depth {
            e = Box::new(Wrapper(e));
        }
        Wrapper(e)
    }

    /// Pins that trying to tell `WSAENOBUFS` apart by `ErrorKind` does not work.
    ///
    /// Since this is the one that actually appears, a decision written with `ErrorKind` becomes a
    /// classifier that "never fires under normal load" (that happened once in the implementation
    /// of #1692). This records the reason for checking the raw OS error number.
    #[test]
    fn wsaenobufs_has_no_dedicated_error_kind() {
        let raw = io::Error::from_raw_os_error(WSAENOBUFS);
        assert_ne!(raw.kind(), io::ErrorKind::AddrInUse);
        assert_ne!(raw.kind(), io::ErrorKind::OutOfMemory);
        assert_eq!(raw.raw_os_error(), Some(WSAENOBUFS));
    }

    #[test]
    fn a_nested_addr_in_use_is_a_local_shortage() {
        let e = wrap(3, io::Error::from_raw_os_error(WSAEADDRINUSE));
        assert!(has_local_socket_shortage(Some(&e)));
    }

    #[test]
    fn a_nested_no_buffer_space_is_a_local_shortage() {
        let e = wrap(3, io::Error::from_raw_os_error(WSAENOBUFS));
        assert!(has_local_socket_shortage(Some(&e)));
    }

    /// Retrying needs **both** the "connect stage" and the "local port shortage".
    ///
    /// The key point is especially to reject **not the connect stage × the same OS error
    /// number**. `WSAENOBUFS` is also returned when sending on an established socket, so matching
    /// by the number alone would retry a create / move / delete POST after it has reached the
    /// server, and could execute it twice.
    #[test]
    fn retrying_needs_both_the_connect_stage_and_a_local_shortage() {
        let shortage = wrap(3, io::Error::from_raw_os_error(WSAENOBUFS));
        let other = wrap(3, io::Error::from_raw_os_error(10061));

        assert!(should_retry(true, Some(&shortage)));
        assert!(
            !should_retry(false, Some(&shortage)),
            "must not retry even if the same number appears at the send stage"
        );
        assert!(!should_retry(true, Some(&other)));
        assert!(!should_retry(false, Some(&other)));
        assert!(!should_retry(true, None));
    }

    /// The side that is not matched is also pinned by the numbers the OS actually returns, not by
    /// a synthesized `ErrorKind`.
    ///
    /// - `WSAECONNREFUSED` (10061) — the other end is not there. It stays absent after a retry,
    ///   and tests that wait for the failure would be kept waiting for the limit number of times.
    /// - `WSAETIMEDOUT` (10060) — the other end does not respond. **Retrying itself is safe
    ///   because this is the connect stage**, but it is left out because the wait of a user who
    ///   specified an unreachable host would grow by the limit number of times.
    #[test]
    fn errors_from_the_far_end_are_not_a_local_shortage() {
        for code in [10061, 10060] {
            let e = wrap(3, io::Error::from_raw_os_error(code));
            assert!(
                !has_local_socket_shortage(Some(&e)),
                "os error {code} is matched as transient"
            );
        }
    }

    #[test]
    fn a_chain_without_a_matching_code_is_not_a_local_shortage() {
        let e = wrap(3, io::Error::from(io::ErrorKind::TimedOut));
        assert!(!has_local_socket_shortage(Some(&e)));
    }

    #[test]
    fn no_error_is_not_a_local_shortage() {
        assert!(!has_local_socket_shortage(None));
    }

    /// Pins that the stage decision **can be made on a real `reqwest::Error`**.
    ///
    /// `is_connect_stage` goes through a downcast and then calls `is_connect()`. If this breaks,
    /// the classifier decides "not the connect stage" and **never fires** (a form we stepped on
    /// once in #1692, slipping through while staying green). A `reqwest::Error` cannot be built
    /// from a synthesized error, so it is measured with a real one.
    ///
    /// The destination is port 0. It is defined as **not assignable to a service**, so there is
    /// no room for someone to be listening and for the connection to succeed (choosing "a port
    /// that looks free right now" would itself become an environment-dependent red — the same
    /// form as what this PR sets out to remove).
    #[tokio::test]
    async fn a_real_connect_failure_is_seen_as_the_connect_stage() {
        let err = new_client()
            .get("http://127.0.0.1:0/")
            .send()
            .await
            .expect_err("cannot connect to port 0");
        let as_dyn: &(dyn std::error::Error + 'static) = &err;
        assert!(
            is_connect_stage(Some(as_dyn)),
            "should be seen as a connect-stage failure: {err:?}"
        );
        // The stage matches but the number differs, so no retry (a refusal only means the other
        // end is absent).
        assert!(!should_retry(is_connect_stage(Some(as_dyn)), Some(as_dyn)));
    }
}
