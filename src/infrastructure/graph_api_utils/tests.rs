//! Graph API 共通ユーティリティのテスト（#891）。
//!
//! `build_graph_url` の基本形（ルート / 通常パス / Business）は
//! `onedrive_filesystem/tests.rs` が押さえているため、ここでは重複を避け
//! **エンコードと空セグメントの扱い**だけを補う。

use super::*;
use mockito::Server;

// ─── encode_item_path_for_api ─────────────────────────────────────────────

// セグメント区切りの `/` はエンコードせず残す。丸ごと `urlencoding::encode` すると
// `%2F` になり、Graph 側では 1 個の名前として扱われて必ず 404 になる。
#[test]
fn encode_item_path_keeps_separators() {
    assert_eq!(
        encode_item_path_for_api("folder/sub/a.txt"),
        "folder/sub/a.txt"
    );
}

// 空白・非 ASCII はパーセントエンコードする。
#[test]
fn encode_item_path_escapes_spaces_and_non_ascii() {
    assert_eq!(encode_item_path_for_api("my folder"), "my%20folder");
    assert_eq!(
        encode_item_path_for_api("資料/Book.xlsx"),
        "%E8%B3%87%E6%96%99/Book.xlsx"
    );
}

// URL で意味を持つ記号もセグメント内ならエスケープする（`#` 以降が落ちない）。
#[test]
fn encode_item_path_escapes_url_delimiters() {
    assert_eq!(encode_item_path_for_api("a#b?c.txt"), "a%23b%3Fc.txt");
}

#[test]
fn encode_item_path_of_empty_string_is_empty() {
    assert_eq!(encode_item_path_for_api(""), "");
}

// ─── build_graph_url ──────────────────────────────────────────────────────

// 連続スラッシュや末尾スラッシュで生じる空セグメントは落とす。残すと
// `https://host//Documents` のような URL になる。
#[test]
fn build_graph_url_skips_empty_segments() {
    assert_eq!(
        build_graph_url("https://host", "//Documents//a.txt/"),
        "https://host/Documents/a.txt"
    );
}

// prefix 側の末尾スラッシュも二重にしない。
#[test]
fn build_graph_url_trims_trailing_slash_of_prefix() {
    assert_eq!(
        build_graph_url("https://host/", "a.txt"),
        "https://host/a.txt"
    );
}

// 項目パス側もパーセントエンコードする（RFC 3986 準拠の URL を返す契約）。
#[test]
fn build_graph_url_percent_encodes_segments() {
    assert_eq!(
        build_graph_url("https://host", "my folder/資料.txt"),
        "https://host/my%20folder/%E8%B3%87%E6%96%99.txt"
    );
}

// ─── check_graph_response ─────────────────────────────────────────────────

// 成功時はレスポンスをそのまま通す（後続の `.json()` が読めること）。
#[tokio::test]
async fn check_graph_response_passes_success_through() {
    let mut server = Server::new_async().await;
    let _mock = server
        .mock("GET", "/item")
        .with_status(200)
        .with_body(r#"{"id":"abc"}"#)
        .create_async()
        .await;

    let client = crate::infrastructure::http_client::new_client();
    let response = client
        .get(format!("{}/item", server.url()))
        .send()
        .await
        .unwrap();
    let passed = check_graph_response(response, "Graph API error", AppError::OneDriveError)
        .await
        .expect("2xx は通すべき");

    let json: serde_json::Value = passed.json().await.unwrap();
    assert_eq!(json["id"], "abc", "ボディは未消費のまま渡るべき");
}

// エラー時は `{context}: {body}` に整形し、呼び出し元が指定した variant で返す。
#[tokio::test]
async fn check_graph_response_wraps_error_body_with_context() {
    let mut server = Server::new_async().await;
    let _mock = server
        .mock("GET", "/item")
        .with_status(404)
        .with_body("itemNotFound")
        .create_async()
        .await;

    let client = crate::infrastructure::http_client::new_client();
    let response = client
        .get(format!("{}/item", server.url()))
        .send()
        .await
        .unwrap();
    let err = check_graph_response(
        response,
        "Failed to resolve item ID",
        AppError::SharePointError,
    )
    .await
    .expect_err("404 はエラーになるべき");

    match err {
        AppError::SharePointError(msg) => {
            assert_eq!(msg, "Failed to resolve item ID: itemNotFound");
        }
        other => panic!("make_err が指定した variant で返るべき: {:?}", other),
    }
}

// ─── driveItem の日時（#1748）────────────────────────────────────────────

/// `createdDateTime` を JSON から復元し、`lastModifiedDateTime` と**別々に**解釈すること。
///
/// 2 つを取り違えた実装（`created := last_modified`）は、同じ時刻を申告する応答では
/// 値の一致で緑になってしまう。フィクスチャは意図的に別の時刻にしてある。
#[test]
fn graph_item_parses_created_and_modified_independently() {
    let gi: GraphItem = serde_json::from_str(
        r#"{"name":"memo.txt","size":7,
             "lastModifiedDateTime":"2026-01-02T03:04:05Z",
             "createdDateTime":"2025-11-05T09:02:03Z"}"#,
    )
    .expect("driveItem を復元できるべき");

    let created = gi.created_time().expect("作成日時を解釈できるべき");
    let modified = gi.last_modified_time().expect("更新日時を解釈できるべき");
    assert_eq!(
        created,
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_762_333_323)
    );
    assert_eq!(
        modified,
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_767_323_045)
    );
    assert_ne!(created, modified, "作成日時と更新日時は別々に解決すべき");
}

/// `createdDateTime` を返さない応答でもデシリアライズは通り、作成日時は `None` になる。
///
/// アップロードや copy の応答は最小限のフィールドしか返さない。ここで必須にすると、
/// 作成日時とは無関係の経路が丸ごと壊れる。
#[test]
fn graph_item_without_created_date_time_deserializes_to_none() {
    let gi: GraphItem = serde_json::from_str(
        r#"{"name":"a.txt","size":1,"lastModifiedDateTime":"2026-01-02T03:04:05Z"}"#,
    )
    .expect("createdDateTime が無くても復元できるべき");

    assert_eq!(gi.created_time(), None);
    assert!(gi.last_modified_time().is_some());
}

/// 解釈できない日時文字列は `None`（項目ごと捨てたりはしない）。
#[test]
fn graph_item_rejects_unparsable_created_date_time() {
    let gi: GraphItem = serde_json::from_str(
        r#"{"name":"a.txt","size":1,"lastModifiedDateTime":"2026-01-02T03:04:05Z",
             "createdDateTime":"not a date"}"#,
    )
    .expect("復元自体は通るべき");

    assert_eq!(gi.created_time(), None);
}
