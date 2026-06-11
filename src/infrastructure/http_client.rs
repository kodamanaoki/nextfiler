//! 共有 HTTP クライアント生成。
//!
//! reqwest を `rustls-no-provider` 構成にしているため (ARM64 Windows で
//! aws-lc-sys のビルドを回避する目的)、暗号 provider が未指定となる。
//! `reqwest::Client` を生成する前に ring provider をプロセス既定として
//! 登録しないと TLS 設定の構築で panic するため、本モジュールの
//! コンストラクタ経由で生成を一本化する。

use std::sync::Once;

static INIT: Once = Once::new();

/// rustls の ring provider をプロセス既定として一度だけ登録する。
///
/// 既に他経路で登録済みの場合は `install_default` がエラーを返すが、
/// その場合は無視してよい (登録済みであれば目的は達成されている)。
pub fn ensure_crypto_provider() {
    INIT.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// 既定構成の `reqwest::Client` を生成する。
///
/// ring provider の登録を保証してから生成するため、散在する
/// `reqwest::Client::new()` の置き換えとして用いる。
pub(crate) fn new_client() -> reqwest::Client {
    ensure_crypto_provider();
    reqwest::Client::new()
}
