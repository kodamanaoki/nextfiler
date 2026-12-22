use super::models::FileLink;
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::cloud_primitives::{check_rest_response, spawn_streaming_download};
use crate::infrastructure::http_client::error_text;
use std::io::Read;

/// Builds the download URL of the content from the host and path that `getfilelink` returned.
///
/// pCloud returns `hosts` as **host names without a scheme**, so `https://` is prepended. If a
/// scheme is already present (`http://127.0.0.1:…` and the like, the mock server of the tests), it
/// is used as is.
pub(super) fn download_url(link: &FileLink) -> Result<String, AppError> {
    let host = link.hosts.first().ok_or_else(|| {
        AppError::PCloudError(ErrorDetail::with_diagnostic(
            "error-detail-server-response-invalid",
            "getfilelink: no hosts in response",
        ))
    })?;
    if host.starts_with("http://") || host.starts_with("https://") {
        Ok(format!("{host}{}", link.path))
    } else {
        Ok(format!("https://{host}{}", link.path))
    }
}

/// Returns a reader that downloads on a background thread and is read through a pipe.
///
/// **No authentication header is attached.** The `getfilelink` URL is already signed, and it also
/// answers `Range` with 206.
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
                .unwrap_or_else(|e| format!("(failed to read body: {})", error_text(&e)));
            AppError::PCloudError(ErrorDetail::with_diagnostic(
                "error-detail-download-failed",
                format!("download: HTTP {status} - {body}"),
            ))
        })
        .await
    })
}
