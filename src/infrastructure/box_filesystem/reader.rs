use super::provider::{check_box_response, extract_file_id, is_web_link};
use crate::domain::error::AppError;
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use std::io::Read;
use std::path::Path;

/// バックグラウンドスレッドでダウンロードしながらパイプで読み取るリーダーを返す。
///
/// `GET /files/{id}/content` は `dl.boxcloud.com` の一時 URL へ 302 リダイレクトするが、
/// reqwest の既定ポリシーが追従し（クロスホストのため Authorization は自動的に外れる。
/// リダイレクト先 URL は署名済みで bearer 不要）、最終的にバイト列を取得する。
///
/// **`web_link`（Box のブックマーク）は `Unsupported` へ落とす**（#1864）。ブックマークに
/// 本体バイトは無く、`/files/{id}/content` はどう投げても 404 になる（実測 2026-08-24）。
/// 一覧では `to_file_item` が folder 以外を `File` として通すので、利用者から見れば普通の
/// ファイルと同じように選べる——クロス FS コピー・外部への D&D／貼り付けの遅延レンダリング・
/// ハッシュ検証・ファイル分割・重複走査が全部ここを通り、直前まで Box の生 JSON がそのまま
/// モーダルに出ていた。
///
/// **種別を先に確かめる形は採らない。** `/files/{id}/content` を投げる前に族を判定すると、
/// 普通のファイルのダウンロードに 1 往復増える。判定は #1847 の `update_modified_time` と
/// 同じく**失敗した後にだけ**走らせる——存在しない id と「在るが files ではない id」を
/// 分けるためのもので、前者は元のエラーのまま返す。
pub fn open_read(http: &CloudHttp<'_>, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
    let file_id = extract_file_id(path);
    let url = format!("{}/files/{}/content", http.base_url, file_id);
    let request = http.client.get(&url).bearer_auth(http.token);

    // 検査はダウンロードスレッド（`'static`）で走るので、`CloudHttp` の借用ではなく
    // 所有値を渡す。
    let client = http.client.clone();
    let base_url = http.base_url.to_string();
    let token = http.token.to_string();

    spawn_streaming_download(request, move |r| async move {
        match check_box_response(r, "open_read").await {
            // 成功経路には 1 往復も足さない。種別を見に行くのは**失敗した後**だけ。
            Err(e) => {
                if is_web_link(&client, &base_url, &token, &file_id).await {
                    Err(AppError::Unsupported)
                } else {
                    Err(e)
                }
            }
            ok => ok,
        }
    })
}
