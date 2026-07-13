use super::provider::{check_box_response, extract_file_id};
use crate::domain::error::AppError;
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use std::io::{self, Read};
use std::path::Path;

/// バックグラウンドスレッドでダウンロードしながらパイプで読み取るリーダーを返す。
///
/// `GET /files/{id}/content` は `dl.boxcloud.com` の一時 URL へ 302 リダイレクトするが、
/// reqwest の既定ポリシーが追従し（クロスホストのため Authorization は自動的に外れる。
/// リダイレクト先 URL は署名済みで bearer 不要）、最終的にバイト列を取得する。
pub fn open_read(http: &CloudHttp<'_>, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
    let file_id = extract_file_id(path);
    let url = format!("{}/files/{}/content", http.base_url, file_id);
    let request = http.client.get(&url).bearer_auth(http.token);

    Ok(spawn_streaming_download(request, |r| async move {
        check_box_response(r, "open_read")
            .await
            .map_err(|e| io::Error::other(e.to_string()))
    }))
}
