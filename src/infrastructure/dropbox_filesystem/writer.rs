use super::DropboxProvider;
use super::models::url_to_api_path;
use super::provider::check_dropbox_response;
use crate::domain::error::AppError;
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

// 4MB 以上のデータをアップロードするときは Upload Session に切り替えてチャンクごとに
// 進捗を報告する。write_all がチャンク境界でブロックするため、呼び出し側のループ内の
// processed_bytes カウンタが実際のアップロード済みバイト数を自動的に反映する。
const CHUNK_SIZE: usize = 4 * 1024 * 1024; // 4MB

pub fn open_write(
    provider: &DropboxProvider,
    http: &CloudHttp<'_>,
    path: &Path,
    _size_hint: Option<u64>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    _cancellation_token: Option<Arc<AtomicBool>>,
) -> Result<Box<dyn Write + Send>, AppError> {
    let api_path = url_to_api_path(&path.to_string_lossy());
    let token = http.token.to_string();
    let client = http.client.clone();
    let content_base_url = provider.content_base_url.clone();

    Ok(Box::new(DropboxWriter {
        api_path,
        token,
        client,
        content_base_url,
        buf: Vec::new(),
        progress_callback,
        session_id: None,
        session_offset: 0,
    }))
}

struct DropboxWriter {
    api_path: String,
    token: String,
    client: reqwest::Client,
    content_base_url: String,
    buf: Vec<u8>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    /// Upload Session の ID。None の場合はセッション未開始。
    session_id: Option<String>,
    /// セッションに既にアップロード済みのバイト数。
    session_offset: u64,
}

impl DropboxWriter {
    /// バッファから CHUNK_SIZE バイトを取り出して Upload Session にアップロードする。
    /// 初回呼び出し時はセッションを開始し、以降は追記する。
    fn upload_chunk_blocking(&mut self) -> io::Result<()> {
        let chunk: Vec<u8> = self.buf.drain(..CHUNK_SIZE).collect();
        let offset = self.session_offset;
        let token = self.token.clone();
        let client = self.client.clone();
        let content_base_url = self.content_base_url.clone();

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(io::Error::other)?;

        let new_session_id = if let Some(sid) = self.session_id.take() {
            // 既存セッションにチャンクを追記する
            rt.block_on(async move {
                let arg = serde_json::json!({
                    "cursor": { "session_id": sid, "offset": offset },
                    "close": false,
                });
                let url = format!("{}/files/upload_session/append_v2", content_base_url);
                let resp = client
                    .post(&url)
                    .bearer_auth(&token)
                    .header("Dropbox-API-Arg", super::header_safe_json(&arg))
                    .header("Content-Type", "application/octet-stream")
                    .body(chunk)
                    .send()
                    .await
                    .map_err(io::Error::other)?;
                check_dropbox_response(resp, "upload_session/append_v2")
                    .await
                    .map_err(io::Error::other)?;
                Ok::<String, io::Error>(sid)
            })?
        } else {
            // 新規セッションを開始して最初のチャンクを送信する
            rt.block_on(async move {
                let arg = serde_json::json!({ "close": false });
                let url = format!("{}/files/upload_session/start", content_base_url);
                let resp = client
                    .post(&url)
                    .bearer_auth(&token)
                    .header("Dropbox-API-Arg", super::header_safe_json(&arg))
                    .header("Content-Type", "application/octet-stream")
                    .body(chunk)
                    .send()
                    .await
                    .map_err(io::Error::other)?;
                let response = check_dropbox_response(resp, "upload_session/start")
                    .await
                    .map_err(io::Error::other)?;
                let bytes = response.bytes().await.map_err(io::Error::other)?;
                let json: serde_json::Value =
                    serde_json::from_slice(&bytes).map_err(io::Error::other)?;
                let session_id = json["session_id"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("missing session_id in upload_session/start"))?
                    .to_string();
                Ok::<String, io::Error>(session_id)
            })?
        };

        self.session_id = Some(new_session_id);
        self.session_offset += CHUNK_SIZE as u64;
        Ok(())
    }
}

impl Write for DropboxWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        // バッファが CHUNK_SIZE に達したら中間チャンクをアップロードする。
        // この呼び出しは HTTP リクエストが完了するまでブロックするため、
        // 呼び出し元のループで file_processed_bytes += n を更新する時点では
        // チャンクが Dropbox に確実に届いている。
        if self.buf.len() >= CHUNK_SIZE {
            self.upload_chunk_blocking()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let data = std::mem::take(&mut self.buf);
        let session_offset = self.session_offset;
        let total = session_offset + data.len() as u64;
        let api_path = self.api_path.clone();
        let token = self.token.clone();
        let client = self.client.clone();
        let content_base_url = self.content_base_url.clone();
        let progress_callback = self.progress_callback.clone();
        let session_id = self.session_id.take();

        if session_id.is_none() && data.is_empty() {
            return Ok(());
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(io::Error::other)?;

        rt.block_on(async move {
            if let Some(session_id) = session_id {
                // セッションを終了して残りのデータをアップロードする
                let arg = serde_json::json!({
                    "cursor": { "session_id": session_id, "offset": session_offset },
                    "commit": {
                        "path": api_path,
                        "mode": "overwrite",
                        "autorename": false,
                        "mute": true,
                    }
                });
                let url = format!("{}/files/upload_session/finish", content_base_url);
                let resp = client
                    .post(&url)
                    .bearer_auth(&token)
                    .header("Dropbox-API-Arg", super::header_safe_json(&arg))
                    .header("Content-Type", "application/octet-stream")
                    .body(data)
                    .send()
                    .await
                    .map_err(io::Error::other)?;
                check_dropbox_response(resp, "upload_session/finish")
                    .await
                    .map_err(io::Error::other)?;
            } else {
                // セッション未開始（小さいファイル）はシンプルアップロードを使用する
                let arg = serde_json::json!({
                    "path": api_path,
                    "mode": "overwrite",
                    "autorename": false,
                    "mute": true,
                });
                let url = format!("{}/files/upload", content_base_url);
                let resp = client
                    .post(&url)
                    .bearer_auth(&token)
                    .header("Dropbox-API-Arg", super::header_safe_json(&arg))
                    .header("Content-Type", "application/octet-stream")
                    .body(data)
                    .send()
                    .await
                    .map_err(io::Error::other)?;
                check_dropbox_response(resp, "upload")
                    .await
                    .map_err(io::Error::other)?;
            }

            if let Some(cb) = progress_callback {
                cb(total);
            }
            Ok(())
        })
    }
}

impl Drop for DropboxWriter {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}
