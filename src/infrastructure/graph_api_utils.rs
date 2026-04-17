//! Microsoft Graph API の URL 組み立てに共通して使うユーティリティ関数群。
//! OneDrive / SharePoint どちらも Graph API (`graph.microsoft.com`) を使うため、
//! パーセントエンコードや URL 組み立てロジックをここに集約する。

use crate::domain::error::AppError;

/// Graph API URL の `/drives/{id}/root:/{path}` 等で使う item_path を
/// パーセントエンコードする。パスセグメントを `/` で分割し、各セグメントを
/// 個別にエンコードしてから `/` で再結合する。
pub fn encode_item_path_for_api(item_path: &str) -> String {
    item_path
        .split('/')
        .map(|s| urlencoding::encode(s).into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Graph API レスポンスのステータスを確認し、エラーの場合はエラーを返す。
///
/// 成功時は元のレスポンスをそのまま返す（後続の `.json()` やヘッダ参照が可能）。
/// エラー時はレスポンスボディを読んで `make_err("{context}: {body}")` を返す。
///
/// # 引数
/// - `response`: `reqwest::Client` が返した HTTP レスポンス
/// - `context`: エラーメッセージの前置詞（例: `"Graph API error"`, `"Failed to copy item"`）
/// - `make_err`: `AppError::OneDriveError` や `AppError::SharePointError` など
pub async fn check_graph_response<F>(
    response: reqwest::Response,
    context: &str,
    make_err: F,
) -> Result<reqwest::Response, AppError>
where
    F: Fn(String) -> AppError,
{
    if !response.status().is_success() {
        let err_body = response
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
        return Err(make_err(format!("{}: {}", context, err_body)));
    }
    Ok(response)
}

/// `url_prefix` と `item_path`（デコード済み）から VirtualPath URL を組み立てる。
/// パスセグメントをパーセントエンコードして RFC 3986 準拠の URL を返す。
/// 空セグメントはスキップする。
pub fn build_graph_url(url_prefix: &str, item_path: &str) -> String {
    if item_path.is_empty() {
        url_prefix.to_string()
    } else {
        let encoded = item_path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(|s| urlencoding::encode(s).into_owned())
            .collect::<Vec<_>>()
            .join("/");
        format!("{}/{}", url_prefix.trim_end_matches('/'), encoded)
    }
}
