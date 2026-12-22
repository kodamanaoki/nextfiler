use super::{GraphFileSystem, GraphProvider};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use crate::infrastructure::graph_api_utils;
use crate::infrastructure::http_client::error_text;
use std::io;
use std::path::Path;

/// Streaming download (background-thread approach).
///
/// The metadata resolution (context) is finished synchronously, and the actual HTTP streaming
/// is left to a background thread. This lets `cross_fs_copy_items` experience the real network
/// latency of each chunk, so it can report accurate progress.
pub(crate) fn open_read<P: GraphProvider>(
    fs: &GraphFileSystem<P>,
    path: &Path,
) -> Result<Box<dyn std::io::Read + Send>, AppError> {
    let ctx = block_on_async(fs.provider.resolve_context(fs, path))??;
    let content_root = P::content_root(fs, &ctx);
    let item_path = P::item_path(&ctx);
    let token = fs.get_token()?;

    let url = if item_path.is_empty() {
        format!("{}/root/content", content_root)
    } else {
        format!(
            "{}/root:/{}:/content",
            content_root,
            graph_api_utils::encode_item_path_for_api(item_path)
        )
    };

    let request = fs.transfer_client.get(&url).bearer_auth(&token);

    spawn_streaming_download(request, |r| async move {
        if r.status().is_success() {
            Ok(r)
        } else {
            let err = r
                .text()
                .await
                .unwrap_or_else(|e| format!("(failed to read response body: {})", error_text(&e)));
            Err(ErrorDetail::with_diagnostic(
                "error-detail-download-failed",
                format!("{}: {}", P::SERVICE_NAME, err),
            )
            .into_io(io::ErrorKind::Other))
        }
    })
}
