//! Test helpers for WebDAV (test builds only).
//!
//! Both `client` and `transfer` need a client pointed at a mockito mock server. The construction
//! arguments (the certificate TOFU store, the timeouts and the [`CertMode`]) are kept in one place
//! so that the assumptions of only one of them cannot drift.

use crate::infrastructure::cert_tofu::{CapturedCert, CertMode, CertStatus, TrustedCertsStore};
use crate::infrastructure::webdav_filesystem::client::WebDavClient;
use std::sync::Arc;
use std::time::Duration;

/// Builds a plain-text (`webdav://`) client pointed at a mockito mock server.
///
/// Being plain text, it involves neither TLS nor TOFU (`trusted_certs` is not used).
pub(crate) fn mock_client(server: &mockito::Server) -> WebDavClient {
    mock_client_with_password(server, Some("secret"))
}

/// A client without credentials (anonymous). For verifying the route that sends no `Authorization`
/// at all.
pub(crate) fn anonymous_mock_client(server: &mockito::Server) -> WebDavClient {
    mock_client_with_password(server, None)
}

/// A client pointed at a nonexistent HTTPS destination (i.e. it never connects). It exists to
/// verify decisions that change only for `davs://` without standing up a TLS server.
pub(crate) fn secure_client(host: &str, port: u16) -> WebDavClient {
    secure_client_with_password(host, port, Some("secret"))
}

/// [`secure_client`] with the captured result of a TLS handshake plugged in (#1035).
///
/// `platform_trusted` is "whether the certificate could be verified by the Windows certificate
/// store". It exists only to check the `davs://` branches without standing up a TLS server, and
/// the TOFU check result is set to [`CertStatus::Match`] to match the state in which the
/// connection was established. A `password` of `None` means an anonymous connection (only an
/// anonymous one can produce a direct Office link).
pub(crate) fn secure_client_with_platform_trust(
    host: &str,
    port: u16,
    password: Option<&str>,
    platform_trusted: bool,
) -> WebDavClient {
    let client = secure_client_with_password(host, port, password);
    client.set_captured_cert_for_test(CapturedCert {
        fingerprint: "SHA256:AA".to_string(),
        status: CertStatus::Match,
        platform_trusted,
        subject: String::new(),
        issuer: String::new(),
        self_signed: false,
    });
    client
}

fn secure_client_with_password(host: &str, port: u16, password: Option<&str>) -> WebDavClient {
    let dir = tempfile::tempdir().expect("tempdir");
    WebDavClient::new(
        host,
        port,
        true,
        "alice",
        password,
        Arc::new(TrustedCertsStore::with_path(
            dir.path().join("trusted_certs.json"),
        )),
        Duration::from_secs(5),
        Duration::from_secs(5),
        CertMode::Strict,
    )
    .expect("client builds without network access")
}

fn mock_client_with_password(server: &mockito::Server, password: Option<&str>) -> WebDavClient {
    let host_with_port = server.host_with_port();
    let (host, port) = host_with_port
        .rsplit_once(':')
        .expect("mockito returns host:port");
    plain_client_with_password(host, port.parse().expect("port is numeric"), password)
}

/// [`mock_client`] pointed at any plain-text endpoint, such as a
/// [`test_servers`](crate::infrastructure::http_client::test_servers) one that answers with bytes
/// mockito cannot produce (#3353).
pub(crate) fn plain_client(host: &str, port: u16) -> WebDavClient {
    plain_client_with_password(host, port, Some("secret"))
}

/// [`plain_client`] signing in as `user`, such as a non-ASCII name (#3357).
pub(crate) fn plain_client_as(host: &str, port: u16, user: &str) -> WebDavClient {
    plain_client_for(host, port, user, Some("secret"))
}

fn plain_client_with_password(host: &str, port: u16, password: Option<&str>) -> WebDavClient {
    plain_client_for(host, port, "alice", password)
}

fn plain_client_for(host: &str, port: u16, user: &str, password: Option<&str>) -> WebDavClient {
    let dir = tempfile::tempdir().expect("tempdir");
    WebDavClient::new(
        host,
        port,
        false,
        user,
        password,
        Arc::new(TrustedCertsStore::with_path(
            dir.path().join("trusted_certs.json"),
        )),
        Duration::from_secs(5),
        Duration::from_secs(5),
        CertMode::Strict,
    )
    .expect("client builds without network access")
}
