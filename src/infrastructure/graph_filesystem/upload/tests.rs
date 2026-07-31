//! Graph アップロード経路（`do_simple_put` / `create_upload_session` /
//! `background_simple_put_task`）のテスト。
//!
//! 先頭 2 件は `Content-Length` の回帰テスト（#1077）。reqwest 0.13 / hyper 1.9 は
//! **長さ 0 の**ボディに `Content-Length` も `Transfer-Encoding: chunked` も付けない。
//! 0 バイトのファイルをアップロードすると Graph の前段（IIS）が 411 Length Required で
//! 拒否するため、長さを明示している。残りは #891 で追加した転送層のテスト。

use super::{background_simple_put_task, create_upload_session, do_simple_put};
use crate::domain::auth::ServiceType;
use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
use mockito::{Matcher, Server};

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

// ─── do_simple_put: 失敗時のエラー整形（#891）─────────────────────────────

// 失敗時はサーバーの応答本文をエラーに載せる。ステータスだけだと、容量超過なのか
// 権限不足なのかが分からず、ユーザーにも調査者にも手掛かりが残らない。
#[tokio::test]
async fn simple_put_includes_response_body_in_error() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("PUT", "/upload")
        .with_status(507)
        .with_body("quotaLimitReached")
        .create_async()
        .await;

    let client = crate::infrastructure::http_client::new_client();
    let url = format!("{}/upload", server.url());
    let err = do_simple_put(&client, "dummy_token", &url, b"hello".to_vec())
        .await
        .expect_err("非 2xx はエラーになるべき");

    assert!(
        err.to_string().contains("quotaLimitReached"),
        "応答本文がエラーに載るべき: {}",
        err
    );
}

// ─── create_upload_session（#891）─────────────────────────────────────────

// `…:/content` を `…:/createUploadSession` へ書き換えた URL に POST し、
// 応答の `uploadUrl` を返す。書き換えを間違えるとコンテンツ URL へ POST してしまう。
#[tokio::test]
async fn create_upload_session_posts_to_rewritten_url() {
    let mut server = Server::new_async().await;

    let session = server
        .mock("POST", "/drives/d/root:/folder/a.txt:/createUploadSession")
        .match_header("authorization", "Bearer session_token")
        // 上書き前提でセッションを張る（既存ファイルへの書き込みが既定 fail で
        // 弾かれないよう `replace` を明示する）。
        .match_body(Matcher::Json(serde_json::json!({
            "item": { "@microsoft.graph.conflictBehavior": "replace" }
        })))
        .with_status(200)
        .with_body(r#"{"uploadUrl": "https://upload.example.com/session/abc"}"#)
        .expect(1)
        .create_async()
        .await;
    let no_content_post = server
        .mock("POST", "/drives/d/root:/folder/a.txt:/content")
        .expect(0)
        .create_async()
        .await;

    let client = crate::infrastructure::http_client::new_client();
    let auth = auth_service_with_token("session_token", ServiceType::OneDriveBusiness);
    let content_url = format!("{}/drives/d/root:/folder/a.txt:/content", server.url());
    let upload_url = create_upload_session(&client, &auth, &content_url)
        .await
        .expect("セッション作成は成功すべき");

    assert_eq!(upload_url, "https://upload.example.com/session/abc");
    session.assert_async().await;
    no_content_post.assert_async().await;
}

// セッション作成が失敗したら応答本文を載せてエラーにする。
#[tokio::test]
async fn create_upload_session_propagates_http_error() {
    let mut server = Server::new_async().await;

    let _session = server
        .mock("POST", "/drives/d/root:/a.txt:/createUploadSession")
        .with_status(403)
        .with_body("accessDenied")
        .create_async()
        .await;

    let client = crate::infrastructure::http_client::new_client();
    let auth = auth_service_with_token("session_token", ServiceType::OneDriveBusiness);
    let content_url = format!("{}/drives/d/root:/a.txt:/content", server.url());
    let err = create_upload_session(&client, &auth, &content_url)
        .await
        .expect_err("403 はエラーになるべき");

    assert!(
        err.to_string().contains("accessDenied"),
        "応答本文がエラーに載るべき: {}",
        err
    );
}

// 200 でも `uploadUrl` が無ければエラー。空文字を uploadUrl として扱うと、
// 以降のチャンク PUT が不正な URL へ飛び続ける。
#[tokio::test]
async fn create_upload_session_fails_when_upload_url_is_missing() {
    let mut server = Server::new_async().await;

    let _session = server
        .mock("POST", "/drives/d/root:/a.txt:/createUploadSession")
        .with_status(200)
        .with_body(r#"{"expirationDateTime": "2026-07-31T00:00:00Z"}"#)
        .create_async()
        .await;

    let client = crate::infrastructure::http_client::new_client();
    let auth = auth_service_with_token("session_token", ServiceType::OneDriveBusiness);
    let content_url = format!("{}/drives/d/root:/a.txt:/content", server.url());

    assert!(
        create_upload_session(&client, &auth, &content_url)
            .await
            .is_err(),
        "uploadUrl の無い応答はエラーになるべき"
    );
}

// ─── background_simple_put_task（#891）────────────────────────────────────

// 送信側が値を送らずに drop された場合（空 flush）は HTTP を投げずに Ok で終わる。
// ここで PUT を投げると、書き込みを伴わない open_write → drop が毎回 1 往復する。
#[tokio::test]
async fn background_simple_put_task_skips_http_when_sender_is_dropped() {
    let mut server = Server::new_async().await;
    let no_put = server
        .mock("PUT", Matcher::Any)
        .expect(0)
        .create_async()
        .await;

    let (bytes_tx, bytes_rx) = tokio::sync::oneshot::channel::<Vec<u8>>();
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    drop(bytes_tx);

    background_simple_put_task(
        bytes_rx,
        result_tx,
        crate::infrastructure::http_client::new_client(),
        "dummy_token".to_string(),
        format!("{}/upload", server.url()),
    )
    .await;

    let result = result_rx
        .try_recv()
        .expect("タスクは必ず結果を 1 件返すべき");
    assert!(result.is_ok(), "空 flush は成功扱い: {:?}", result.err());
    no_put.assert_async().await;
}

// 受け取ったバイト列がそのまま PUT され、結果が返る。
#[tokio::test]
async fn background_simple_put_task_forwards_received_bytes() {
    let mut server = Server::new_async().await;
    let put = server
        .mock("PUT", "/upload")
        .match_header("authorization", "Bearer dummy_token")
        .match_body(Matcher::Exact("payload".to_string()))
        .with_status(201)
        .expect(1)
        .create_async()
        .await;

    let (bytes_tx, bytes_rx) = tokio::sync::oneshot::channel::<Vec<u8>>();
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    bytes_tx.send(b"payload".to_vec()).unwrap();

    background_simple_put_task(
        bytes_rx,
        result_tx,
        crate::infrastructure::http_client::new_client(),
        "dummy_token".to_string(),
        format!("{}/upload", server.url()),
    )
    .await;

    let result = result_rx
        .try_recv()
        .expect("タスクは必ず結果を 1 件返すべき");
    assert!(
        result.is_ok(),
        "アップロードは成功すべき: {:?}",
        result.err()
    );
    put.assert_async().await;
}
