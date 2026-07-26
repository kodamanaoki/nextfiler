//! WebDAV のテスト用ヘルパー（テストビルドのみ）。
//!
//! `client` と `transfer` の双方が mockito のモックサーバーへ向いたクライアントを必要とする。
//! 構築引数（証明書 TOFU ストア・タイムアウト・[`CertMode`]）を 1 箇所に置き、
//! 片方だけ前提がずれるのを防ぐ。

use crate::infrastructure::cert_tofu::{CapturedCert, CertMode, CertStatus, TrustedCertsStore};
use crate::infrastructure::webdav_filesystem::client::WebDavClient;
use std::sync::Arc;
use std::time::Duration;

/// mockito のモックサーバーへ向いた平文（`webdav://`）クライアントを作る。
///
/// 平文のため TLS / TOFU は絡まない（`trusted_certs` は使われない）。
pub(crate) fn mock_client(server: &mockito::Server) -> WebDavClient {
    mock_client_with_password(server, Some("secret"))
}

/// 資格情報を持たない（匿名）クライアント。`Authorization` を一切送らない経路の検証用。
pub(crate) fn anonymous_mock_client(server: &mockito::Server) -> WebDavClient {
    mock_client_with_password(server, None)
}

/// 実在しない HTTPS 接続先へ向いた（＝接続はしない）クライアント。`davs://` でだけ変わる
/// 判断を、TLS サーバーを立てずに検証するためのもの。
pub(crate) fn secure_client(host: &str, port: u16) -> WebDavClient {
    secure_client_with_password(host, port, Some("secret"))
}

/// [`secure_client`] に、TLS ハンドシェイクの捕捉結果を差し込んだもの（#1035）。
///
/// `platform_trusted` は「Windows 証明書ストアで検証できた証明書か」。TLS サーバーを立てずに
/// `davs://` の分岐だけを確かめるためのもので、TOFU の照合結果は接続が成立した状態に合わせて
/// [`CertStatus::Match`] にしておく。`password` が `None` なら匿名接続（Office 直リンクを
/// 出しうるのは匿名のときだけ）。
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
    let dir = tempfile::tempdir().expect("tempdir");
    let host_with_port = server.host_with_port();
    let (host, port) = host_with_port
        .rsplit_once(':')
        .expect("mockito returns host:port");
    WebDavClient::new(
        host,
        port.parse().expect("port is numeric"),
        false,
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
