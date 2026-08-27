//! クラウド FS 共通のプリミティブ層。
//!
//! 簡易REST三種（Dropbox / Box / Google Drive）と Graph 双子（OneDrive /
//! SharePoint）の双方が土台とする、ダウンロードストリーミング・REST レスポンス
//! 検証・進捗表示名の共通実装を集約する。挙動不変の内部 dedup であり、各 FS は
//! 「ダウンロード用リクエストの組み立て」と「レスポンス検証（固有のエラー整形）」
//! だけを差し込む。

use crate::domain::error::AppError;
use crate::domain::file_system::NameEquivalence;
use std::future::Future;
use std::io::{self, Read};
use std::sync::mpsc;

#[cfg(test)]
mod tests;

/// バックグラウンドスレッドが供給するバイト列を同期的に読み出す `Read` 実装。
///
/// ダウンロードスレッドは所有ランタイム上でバウンデッドチャンネルへチャンクを
/// 送り、`read()` は受信側でブロックする。そのため呼び出し側（例:
/// `cross_fs_copy_items`）はチャンク間の実ネットワーク遅延を体感でき、正確な進捗を
/// 報告できる。
pub struct CloudStreamingReader {
    rx: mpsc::Receiver<io::Result<Vec<u8>>>,
    /// 直近のチャンクのうち、まだ消費し切っていないバイト列。
    pending: Option<Vec<u8>>,
    pending_offset: usize,
}

impl CloudStreamingReader {
    fn new(rx: mpsc::Receiver<io::Result<Vec<u8>>>) -> Self {
        Self {
            rx,
            pending: None,
            pending_offset: 0,
        }
    }
}

impl Read for CloudStreamingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            // まず保留中のチャンクを吐き切る。
            if let Some(chunk) = &self.pending {
                let remaining = chunk.len() - self.pending_offset;
                if remaining > 0 {
                    let to_copy = remaining.min(buf.len());
                    buf[..to_copy].copy_from_slice(
                        &chunk[self.pending_offset..self.pending_offset + to_copy],
                    );
                    self.pending_offset += to_copy;
                    if self.pending_offset >= chunk.len() {
                        self.pending = None;
                        self.pending_offset = 0;
                    }
                    return Ok(to_copy);
                }
            }
            // ダウンロードスレッドから次のチャンクを受け取る。
            match self.rx.recv() {
                Ok(Ok(bytes)) => {
                    self.pending = Some(bytes);
                    self.pending_offset = 0;
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => return Ok(0), // チャンネル終了 = EOF
            }
        }
    }
}

/// ダウンロードを専用スレッド（＋所有する単一スレッドランタイム）で走らせ、
/// `CloudStreamingReader` を返す。
///
/// **応答ヘッダーの検査までは待ってから返す**（#1864）。本文の配送は従来どおり
/// バックグラウンドで、待つのは `send()` と `check` の結果だけ。遅延のままだと、
/// 読めない項目でも `open_read` が成功したように見え、失敗が最初の `read()` まで
/// 表面化しない——`cross_fs_copy_items` はその間に `open_write` を済ませてしまうので、
/// **1 バイトも運べていないのに宛先に 0 バイトの器が残る**。外部への D&D
/// （`IDataObject::GetData`）も同じで、`E_FAIL` を返す機会を過ぎてから落ちる。
///
/// 待ちが増えるわけではない。呼び出し側はどれも開いた直後に読み始めるので、
/// ヘッダー待ちが `read()` から `open_read` へ移るだけ。ずれるのは
/// 「リクエスト送信と `open_write` の重なり」1 往復ぶんで、宛先がローカルなら
/// `open_write` は `File::create` なので実質ゼロ、重なりが効くのは
/// クラウド→クラウドのストリーミング転送だけ。
///
/// # 引数
/// - `request`: URL・メソッド・認証・ヘッダを組み立て済みの
///   `reqwest::RequestBuilder`。スレッドへ move して `send()` される。
/// - `check`: レスポンス検証。成功なら元のレスポンスをそのまま返し、失敗なら
///   各クラウド固有のエラーを返す。
///
/// エラー型を `E: Into<AppError>` で受けるのは、**翻訳できる FS だけが翻訳できる**
/// ようにするため。`io::Error` を組み立てている側（S3 / WebDAV / Graph）は
/// `AppError::Io` へ自動で落ち、`AppError` を持っている側（簡易REST三種）は
/// 種別が保たれる——`io::Error::other(e.to_string())` を挟むと、たとえば
/// [`AppError::Unsupported`] が `AppError::Io("Unsupported operation")` に化け、
/// 表示が `error-io` の「入出力エラーが発生しました: …」になってしまう。
pub fn spawn_streaming_download<C, Fut, E>(
    request: reqwest::RequestBuilder,
    check: C,
) -> Result<Box<dyn Read + Send>, AppError>
where
    C: FnOnce(reqwest::Response) -> Fut + Send + 'static,
    Fut: Future<Output = Result<reqwest::Response, E>>,
    E: Into<AppError>,
{
    spawn_streaming_download_sized(request, check).map(|(reader, _)| reader)
}

/// [`spawn_streaming_download`] に**応答が名乗った本文の長さ**（`Content-Length`）を添えた版
/// （#1874）。
///
/// 長さが要るのは、**一覧のメタデータが本体の量を表していない**ときだけ。Google Drive の
/// ネイティブ形式は `files.list` が返す `size` と `export` の実バイト数が桁で違う（実測
/// 2026-08-26: 25,403 に対し 3,032,344）ので、一覧の値を進捗の分母やアップロードのサイズ
/// ヒントに使うと、進捗が即座に振り切れ、宛先がクラウドなら誤った総量で `Content-Range` を
/// 組むことになる。
///
/// **この値は本文のバイト数と必ず一致する。** `reqwest` の依存 feature に `gzip` / `brotli` /
/// `deflate` が無い（`Cargo.toml`）ため透過解凍が起きず、`Content-Length` が付いていれば
/// それが受け取るバイト数そのものになる。裏返すと、サーバーがチャンク転送で返した場合は
/// **ヘッダーごと無い**ので `None` になる——そのときは推測せず「総量不明」を伝えること。
///
/// 検査（`check`）を通った**後**の応答から読む。403 の本文を長さとして拾わないため。
pub fn spawn_streaming_download_sized<C, Fut, E>(
    request: reqwest::RequestBuilder,
    check: C,
) -> Result<(Box<dyn Read + Send>, Option<u64>), AppError>
where
    C: FnOnce(reqwest::Response) -> Fut + Send + 'static,
    Fut: Future<Output = Result<reqwest::Response, E>>,
    E: Into<AppError>,
{
    // バウンデッドチャンネル: 最大 4 チャンクを in-flight に留め、メモリ使用量を
    // 抑えつつダウンローダーをライターの一歩先に保つ。
    let (tx, rx) = mpsc::sync_channel::<io::Result<Vec<u8>>>(4);
    // 応答ヘッダーの検査結果を返す 1 枠のハンドシェイク（#1864）。本文のチャンネルとは
    // 別にする——同じチャンネルに載せると「エラーは最初の `read()` で表面化する」形に
    // 戻ってしまう。
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<Option<u64>, AppError>>(1);

    std::thread::spawn(move || {
        // 各スレッドが自前の単一スレッドランタイムを持つので、既存のランタイムが
        // アクティブかどうかを気にする必要がない。
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                let _ = ready_tx.send(Err(AppError::Io(io::Error::other(format!(
                    "Failed to build Tokio runtime for cloud download: {}",
                    e
                )))));
                return;
            }
        };

        rt.block_on(async move {
            let mut response = match request.send().await {
                Ok(r) => match check(r).await {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.into()));
                        return;
                    }
                },
                Err(e) => {
                    let _ = ready_tx.send(Err(AppError::Io(io::Error::other(e))));
                    return;
                }
            };
            // ここから先の失敗は本文の途中で起きるので、`read()` の側へ流す。
            if ready_tx.send(Ok(response.content_length())).is_err() {
                return; // 呼び出し側が既に諦めている。
            }
            drop(ready_tx);

            // レスポンスボディをネットワークサイズのチャンクで流す。`chunk()` は
            // reqwest の `stream` フィーチャを必要としない。
            loop {
                match response.chunk().await {
                    Ok(Some(bytes)) => {
                        if tx.send(Ok(bytes.to_vec())).is_err() {
                            break; // リーダーが drop された = 早期中断。
                        }
                    }
                    Ok(None) => break, // EOF
                    Err(e) => {
                        let _ = tx.send(Err(io::Error::other(e)));
                        break;
                    }
                }
            }
            // ここで `tx` が drop されチャンネルが閉じ、リーダーへ EOF を伝える。
        });
    });

    // ハンドシェイクが届かないのはダウンロードスレッドが送る前に落ちたときだけ
    // （ランタイム構築の失敗は上で `Err` を送っている）。黙って成功にはしない。
    match ready_rx.recv() {
        Ok(Ok(len)) => Ok((Box::new(CloudStreamingReader::new(rx)), len)),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(AppError::Io(io::Error::other(
            "cloud download thread ended before the response was checked",
        ))),
    }
}

/// 簡易REST三種（Dropbox / Box / Google Drive）共通の HTTP レスポンス検証。
///
/// 成功時は元のレスポンスをそのまま返し（後続の `.json()` 等が可能）、401 は
/// `AppError::Unauthorized` に落とす。それ以外のエラーは `on_error` にレスポンスと
/// ステータスを渡し、各プロバイダー固有のメッセージ（セパレータ・本文読取フォール
/// バックの差異を含む）へ整形させる。
///
/// # 引数
/// - `response`: `reqwest::Client` が返した HTTP レスポンス
/// - `on_error`: 非 401 エラー時に `AppError` を組み立てるクロージャ
pub async fn check_rest_response<F, Fut>(
    response: reqwest::Response,
    on_error: F,
) -> Result<reqwest::Response, AppError>
where
    F: FnOnce(reqwest::Response, reqwest::StatusCode) -> Fut,
    Fut: Future<Output = AppError>,
{
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    if status.as_u16() == 401 {
        return Err(AppError::Unauthorized);
    }
    Err(on_error(response, status).await)
}

/// 進捗ダイアログ用の表示名を返す。`names[i]` があればそれを、無ければ `fallback`
/// （通常は item_id）を使う。
///
/// Box / Google Drive は `{scheme}://{id}` パスから実名を復元できないため、
/// 呼び出し元が引き回した実名を優先する（#467）。
pub fn display_name_at(names: Option<&[String]>, i: usize, fallback: &str) -> String {
    names
        .and_then(|n| n.get(i))
        .cloned()
        .unwrap_or_else(|| fallback.to_string())
}

/// 所在フォルダーのパスを、検索起点から見た相対表示パスへ直す（#1301 / #1303）。
/// 起点直下なら空文字（「場所」列は空欄）。
///
/// サーバーサイド検索は結果を任意の深さから返すので、走査のように「降りてきた道」を
/// 持っていない。代わりにサービスが返す所在（Graph の item_path、Dropbox の `path_display`）
/// から起点ぶんを落として相対にする。区切りは `/` を前提（クラウドの表記）。
///
/// **セグメント単位で照合する。** 文字列の `strip_prefix` だと起点 `Work` が `Workshop` にも
/// 前方一致し、別フォルダーの所在が `hop/...` という存在しない階層として出る。バイト位置で
/// 切る実装は非 ASCII 名で UTF-8 境界を割る危険もある。
///
/// **照合は `equivalence` に委ねる。** 起点はユーザー入力や保存済みパス由来、所在はサービスの
/// canonical / display 表記由来で、**同じフォルダーでも大小がずれる**。OneDrive / SharePoint /
/// Dropbox は [`NameEquivalence::IgnoreCase`] なので、起点 `/work` に対して応答が `/Work/Sub`
/// でも同じ場所——ここを大小区別で比べると相対化に失敗し、所在が `Sub` ではなく `Work/Sub`
/// に、直下なら空欄ではなく `Work` になる。
///
/// **表示は元の `parent` から切り出す。** 比較のために畳んだキーをそのまま見せると、利用者が
/// パンくずで見ている表記と列の表記が食い違う。
///
/// 起点の外にある所在は切らずにそのまま返す。基底からの相対にはできないが、「どこにあるか」
/// は正しく伝わる（空文字にすると起点直下と区別が付かなくなる）。
pub fn relative_location(base: &str, parent: &str, equivalence: NameEquivalence) -> String {
    let base_segs: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).collect();
    let parent_segs: Vec<&str> = parent.split('/').filter(|s| !s.is_empty()).collect();
    if base_segs.is_empty() {
        return parent_segs.join("/");
    }
    let under_base = parent_segs.len() >= base_segs.len()
        && base_segs
            .iter()
            .zip(&parent_segs)
            .all(|(b, p)| equivalence.name_key(b) == equivalence.name_key(p));
    if under_base {
        parent_segs[base_segs.len()..].join("/")
    } else {
        parent_segs.join("/")
    }
}
