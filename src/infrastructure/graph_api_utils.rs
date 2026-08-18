//! Microsoft Graph API の URL 組み立てに共通して使うユーティリティ関数群。
//! OneDrive / SharePoint どちらも Graph API (`graph.microsoft.com`) を使うため、
//! パーセントエンコードや URL 組み立てロジックをここに集約する。

use crate::domain::error::AppError;
use serde::Deserialize;
use std::time::SystemTime;

#[cfg(test)]
mod tests;

/// Graph API のコレクション応答（`value` 配列 + `@odata.nextLink` ページング）。
/// OneDrive / SharePoint 双方が使うため単一定義に集約する。
#[derive(Deserialize, Debug)]
pub(crate) struct GraphResponse<T> {
    pub(crate) value: Vec<T>,
    #[serde(rename = "@odata.nextLink")]
    pub(crate) next_link: Option<String>,
}

/// Graph API の driveItem（一覧・メタデータ取得で使う共通フィールド）。
#[derive(Deserialize, Debug)]
pub(crate) struct GraphItem {
    pub(crate) name: String,
    pub(crate) size: u64,
    pub(crate) folder: Option<serde_json::Value>,
    #[serde(rename = "lastModifiedDateTime")]
    pub(crate) last_modified: String,
    /// 作成日時（#1748）。driveItem の既定プロパティなので、**`$select` を付けない限り
    /// 一覧・検索・単一取得のどれでも返る**（本 FS はどの経路でも `$select` を使わない）。
    ///
    /// `Option` にしてあるのは、driveItem を返す応答がすべてこの型で受かるため——
    /// アップロードや copy の応答のように最小限のフィールドしか返らない経路でも
    /// デシリアライズを落とさない。返らなければ作成日時列が `----` になるだけで済む。
    #[serde(rename = "createdDateTime", default)]
    pub(crate) created: Option<String>,
    #[serde(rename = "webUrl")]
    pub(crate) web_url: Option<String>,
    /// 親フォルダーの参照（#1301）。
    ///
    /// 一覧（`/children`）では親が呼び出し側の文脈で分かっているため要らないが、検索
    /// （`/search(q=…)`）はドライブ内の任意の深さから項目を返すため、これが無いと結果の
    /// パスを組み立てられない。**`$select` で明示的に要求しないと返らない**。
    #[serde(rename = "parentReference")]
    pub(crate) parent_reference: Option<GraphParentReference>,
}

impl GraphItem {
    /// `lastModifiedDateTime` を [`SystemTime`] へ解釈する。解釈できなければ `None`。
    pub(crate) fn last_modified_time(&self) -> Option<SystemTime> {
        parse_graph_time(Some(self.last_modified.as_str()))
    }

    /// `createdDateTime` を [`SystemTime`] へ解釈する（#1748）。無いか解釈できなければ `None`。
    pub(crate) fn created_time(&self) -> Option<SystemTime> {
        parse_graph_time(self.created.as_deref())
    }
}

/// Graph が返す ISO 8601 の日時を [`SystemTime`] へ変換する。
///
/// 更新日時と作成日時で**同じ 1 つの関数**を通す。片方だけ別の書き方をすると、綴りを
/// 取り違えても値の形が同じで気付けない（#1748）。
fn parse_graph_time(text: Option<&str>) -> Option<SystemTime> {
    chrono::DateTime::parse_from_rfc3339(text?)
        .ok()
        .map(SystemTime::from)
}

/// driveItem の `parentReference`（#1301）。
#[derive(Deserialize, Debug)]
pub(crate) struct GraphParentReference {
    /// `/drive/root:/Docs/Sub` や `/drives/{drive-id}/root:/Docs/Sub` 形式の親パス。
    /// ドライブルート直下の項目では `/drive/root:` のように `root:` で終わる。
    ///
    /// **検索応答では返らないことがある**（実測 2026-08-08: SharePoint は返さない）。
    /// その場合は [`id`](Self::id) から解決する。
    pub(crate) path: Option<String>,
    /// 親フォルダーの driveItem id。`path` が無いときの手掛かり。
    pub(crate) id: Option<String>,
}

/// `parentReference.path` から、ドライブルート起点の item_path を取り出す（#1301）。
///
/// `/drives/{id}/root:/Docs/Sub` → `Docs/Sub`、`/drive/root:` → `""`（ルート直下）。
/// パスは**パーセントエンコードされて返る**ため、セグメントごとにデコードして
/// `build_result_path` が期待する生の item_path に戻す。
///
/// `root:` を含まない形（`remoteItem` 由来など、このドライブ外の項目）は `None`。呼び出し側は
/// その項目を捨てる——推測でパスを組み立てると、開けも消せもしない項目が結果に並ぶ。
pub(crate) fn item_path_from_parent_reference(parent_path: &str) -> Option<String> {
    let rest = parent_path.split_once("root:")?.1;
    let trimmed = rest.trim_start_matches('/');
    Some(
        trimmed
            .split('/')
            .filter(|s| !s.is_empty())
            .map(|s| {
                urlencoding::decode(s)
                    .map(|d| d.into_owned())
                    .unwrap_or_else(|_| s.to_string())
            })
            .collect::<Vec<_>>()
            .join("/"),
    )
}

/// 非同期 copy 等の進捗モニター応答。
#[derive(Deserialize, Debug)]
pub(crate) struct GraphMonitorResponse {
    #[serde(rename = "percentageComplete")]
    pub(crate) percentage_complete: Option<f64>,
    pub(crate) status: Option<String>,
    pub(crate) error: Option<serde_json::Value>,
}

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
