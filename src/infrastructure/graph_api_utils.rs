//! Microsoft Graph API の URL 組み立てに共通して使うユーティリティ関数群。
//! OneDrive / SharePoint どちらも Graph API (`graph.microsoft.com`) を使うため、
//! パーセントエンコードや URL 組み立てロジックをここに集約する。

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
