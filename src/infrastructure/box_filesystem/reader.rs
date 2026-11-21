use super::provider::{check_box_response, extract_file_id, is_web_link};
use crate::domain::error::AppError;
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use std::io::Read;
use std::path::Path;

/// Returns a reader that downloads on a background thread and reads through a pipe.
///
/// `GET /files/{id}/content` redirects with a 302 to a temporary URL on `dl.boxcloud.com`, but
/// reqwest's default policy follows it (the Authorization header is dropped automatically because
/// the host differs; the redirect URL is already signed and needs no bearer), and the bytes are
/// finally retrieved.
///
/// **A `web_link` (a Box bookmark) falls to `Unsupported`** (#1864). A bookmark has no body
/// bytes, and `/files/{id}/content` returns 404 however it is sent (measurement 2026-08-24).
/// In a listing `to_file_item` passes everything but a folder as a `File`, so the user can select
/// it just like an ordinary file — cross-FS copy, lazy rendering of a drag-and-drop/paste to the
/// outside, hash verification, file splitting and duplicate scanning all pass through here, and
/// until then Box's raw JSON was shown as is in a modal.
///
/// **The kind is not checked first.** Determining the family before sending
/// `/files/{id}/content` would add one round trip to the download of an ordinary file. As with
/// `update_modified_time` in #1847, the determination runs **only after a failure** — it exists
/// to tell an id that does not exist from an id that exists but is not a file; the former is
/// returned with the original error.
pub fn open_read(http: &CloudHttp<'_>, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
    let file_id = extract_file_id(path);
    let url = format!("{}/files/{}/content", http.base_url, file_id);
    let request = http.transfer_client.get(&url).bearer_auth(http.token);

    // The check runs on the download thread (`'static`), so pass owned values rather than a
    // borrow of `CloudHttp`.
    let client = http.client.clone();
    let base_url = http.base_url.to_string();
    let token = http.token.to_string();

    spawn_streaming_download(request, move |r| async move {
        match check_box_response(r, "open_read").await {
            // Add no round trip to the success route. The kind is looked up only **after a
            // failure**.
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
