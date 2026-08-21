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
    let api_path = url_to_api_path(&path.to_string_lossy())?;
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
        uploaded: false,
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
    /// これまでに 1 度でもアップロード要求を**送ったか**（成否は問わない、#1080）。
    ///
    /// 0 バイトのファイルでも実体を作るため未送信なら空ボディでも送るが、確定処理は
    /// `Drop` からも走るため、このフラグが無いと送信済みのファイルを空ボディで上書きして
    /// しまう。**失敗も「送った」に含める**のが要点で、成功時だけ立てると転送が失敗した
    /// あとに `Drop` が空ボディを送り、失敗したはずの宛先に 0 バイトのファイルができる。
    ///
    /// 「そもそも 1 度も書かれずに捨てられた writer」の判別は
    /// [`finish`](Self::finish) の `explicit` が担う（役割が別なので両方要る）。
    uploaded: bool,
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

        // 送信を試みた時点で立てる（チャンクが失敗しても `Drop` の `flush` が空ボディを
        // 送らないため）。
        self.uploaded = true;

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
        // 明示的な `flush()`＝呼び出し元が「これで確定」と言った合図。空ファイルの確定を
        // 許すのはこの経路だけで、`Drop` からの後始末では許さない（#1080）。
        self.finish(true)
    }
}

impl DropboxWriter {
    /// `flush()` と `Drop` に共通する確定処理。
    ///
    /// `explicit` は明示的な `flush()` 由来かどうか。**未使用の writer が `Drop` される経路と
    /// 区別するために必要**で、`cross_fs_copy_items` は writer を作った直後・最初の `write` の
    /// 前にキャンセル判定と `reader.read()` を行うため、そこで中断すると 1 バイトも書かれない
    /// まま `Drop` に来る。ここを送ってしまうと、新規コピーでは空の残骸が残り、既存ファイルへの
    /// 上書きコピーでは**中断したはずの操作が宛先を 0 バイトにしてしまう**（`mode: overwrite`）。
    fn finish(&mut self, explicit: bool) -> io::Result<()> {
        let data = std::mem::take(&mut self.buf);
        let session_offset = self.session_offset;
        let total = session_offset + data.len() as u64;
        let api_path = self.api_path.clone();
        let token = self.token.clone();
        let client = self.client.clone();
        let content_base_url = self.content_base_url.clone();
        let progress_callback = self.progress_callback.clone();
        let session_id = self.session_id.take();

        // 送るものが何も無い場合でも、**明示的な `flush()` で、まだ 1 度も送っていなければ**
        // 空ボディを送る（#1080）。Dropbox は書き込み前の実体作成を要求しない
        // （`requires_create_before_write` が false）ため、ここで送らないと 0 バイトのファイルを
        // コピーしたときに HTTP を 1 度も出さず、Dropbox 側にファイルが作られないまま成功扱いに
        // なる。逆に送ってはいけないのが次の 2 つで、どちらも既存ファイルの 0 バイト上書きを招く:
        // 送信済み（`Drop` からの 2 度目）と、明示的な `flush()` を経ていない未使用 writer の後始末。
        if session_id.is_none() && data.is_empty() && (self.uploaded || !explicit) {
            return Ok(());
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(io::Error::other)?;

        // ボディの長さは明示する（#1080）。最後のチャンクは空になりうるが、reqwest は
        // 長さ 0 のボディに長さヘッダーを付けないため、長さを要求するサーバーでは
        // 411 Length Required になる（Graph の前段 IIS が実際にそうだった＝#1077）。
        let body_len = data.len();

        // 送信を試みた時点で立てる（失敗しても `Drop` の 2 度目の `flush` で空ボディを
        // 送らないため）。
        self.uploaded = true;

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
                    .header(reqwest::header::CONTENT_LENGTH, body_len)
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
                    .header(reqwest::header::CONTENT_LENGTH, body_len)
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
        // 後始末なので `explicit = false`。書き残したデータやセッションがあれば確定するが、
        // 1 バイトも書かれていない未使用 writer では何も送らない（#1080）。
        let _ = self.finish(false);
    }
}
