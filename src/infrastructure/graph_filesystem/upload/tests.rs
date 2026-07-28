//! 一括 PUT アップロード（`do_simple_put`）の `Content-Length` 回帰テスト（#1077）。
//!
//! reqwest 0.13 / hyper 1.9 は**長さ 0 の**ボディに `Content-Length` も
//! `Transfer-Encoding: chunked` も付けない。0 バイトのファイルをアップロードすると
//! Graph の前段（IIS）が 411 Length Required で拒否するため、長さを明示している。

use super::do_simple_put;
use mockito::Server;

// 0 バイトのファイル（空ボディ）でも `Content-Length: 0` を送ること。
// ヘッダーが欠けると mock が不一致になり `do_simple_put` が Err を返す＝回帰を検出できる。
#[tokio::test]
async fn simple_put_sends_content_length_for_empty_body() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("PUT", "/upload")
        .match_header("authorization", "Bearer dummy_token")
        .match_header("content-length", "0")
        .with_status(201)
        .create_async()
        .await;

    // `reqwest::Client::new()` を直に呼ぶと rustls の provider 未登録で panic する
    // （`rustls-no-provider` 構成のため）。生成は必ず `http_client` 経由にする。
    let client = crate::infrastructure::http_client::new_client();
    let url = format!("{}/upload", server.url());
    do_simple_put(&client, "dummy_token", &url, Vec::new())
        .await
        .expect("空ファイルのアップロードは成功すべき");

    _mock.assert_async().await;
}

// 中身のあるファイルでは実長が入り、明示ヘッダーが二重にならないこと
// （二重なら値が "5, 5" になり match_header("5") が外れる）。
#[tokio::test]
async fn simple_put_sends_actual_length_for_non_empty_body() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("PUT", "/upload")
        .match_header("content-length", "5")
        .match_body(mockito::Matcher::Exact("hello".to_string()))
        .with_status(201)
        .create_async()
        .await;

    // `reqwest::Client::new()` を直に呼ぶと rustls の provider 未登録で panic する
    // （`rustls-no-provider` 構成のため）。生成は必ず `http_client` 経由にする。
    let client = crate::infrastructure::http_client::new_client();
    let url = format!("{}/upload", server.url());
    do_simple_put(&client, "dummy_token", &url, b"hello".to_vec())
        .await
        .expect("通常のアップロードは成功すべき");

    _mock.assert_async().await;
}
