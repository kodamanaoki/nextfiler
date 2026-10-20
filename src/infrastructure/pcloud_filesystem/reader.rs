use super::models::FileLink;
use crate::domain::error::AppError;
use crate::infrastructure::cloud_primitives::{check_rest_response, spawn_streaming_download};
use std::io::Read;

/// `getfilelink` が返したホスト・パスから本体のダウンロード URL を組む。
///
/// pCloud は `hosts` を**スキーム無しのホスト名**で返すので `https://` を前置する。
/// すでにスキーム付き（`http://127.0.0.1:…` など。テストのモックサーバー）ならそのまま使う。
pub(super) fn download_url(link: &FileLink) -> Result<String, AppError> {
    let host = link
        .hosts
        .first()
        .ok_or_else(|| AppError::PCloudError("getfilelink: no hosts in response".to_string()))?;
    if host.starts_with("http://") || host.starts_with("https://") {
        Ok(format!("{host}{}", link.path))
    } else {
        Ok(format!("https://{host}{}", link.path))
    }
}

/// バックグラウンドスレッドでダウンロードしながらパイプで読み取るリーダーを返す。
///
/// **認証ヘッダーは付けない。** `getfilelink` の URL は署名済みで、`Range` にも 206 で応える。
pub fn open_read(
    client: &reqwest::Client,
    link: &FileLink,
) -> Result<Box<dyn Read + Send>, AppError> {
    let request = client.get(download_url(link)?);
    spawn_streaming_download(request, |r| async move {
        check_rest_response(r, |r, status| async move {
            let body = r
                .text()
                .await
                .unwrap_or_else(|e| format!("(failed to read body: {})", e));
            AppError::PCloudError(format!("download: HTTP {status} - {body}"))
        })
        .await
    })
}
