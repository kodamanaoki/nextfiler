//! WebDAV のテスト用ヘルパー（テストビルドのみ）。
//!
//! `client` と `transfer` の双方が mockito のモックサーバーへ向いたクライアントを必要とする。
//! 構築引数（証明書 TOFU ストア・タイムアウト・[`CertMode`]）を 1 箇所に置き、
//! 片方だけ前提がずれるのを防ぐ。

use crate::infrastructure::cert_tofu::{CertMode, TrustedCertsStore};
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
