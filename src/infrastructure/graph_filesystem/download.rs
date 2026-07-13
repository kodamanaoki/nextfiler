use super::{GraphFileSystem, GraphProvider};
use crate::domain::error::AppError;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use crate::infrastructure::graph_api_utils;
use std::io;
use std::path::Path;

/// ストリーミングダウンロード（バックグラウンドスレッド方式）。
///
/// メタデータ解決（context）は同期的に済ませ、実 HTTP ストリーミングは
/// バックグラウンドスレッドへ委ねる。これにより `cross_fs_copy_items` が
/// チャンク毎の実ネットワーク遅延を体感でき、正確な進捗を報告できる。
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

    let request = fs.client.get(&url).bearer_auth(&token);

    Ok(spawn_streaming_download(request, |r| async move {
        if r.status().is_success() {
            Ok(r)
        } else {
            let err = r
                .text()
                .await
                .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
            Err(io::Error::other(format!(
                "Failed to download from {}: {}",
                P::SERVICE_NAME,
                err
            )))
        }
    }))
}
