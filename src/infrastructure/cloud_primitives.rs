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
/// # 引数
/// - `request`: URL・メソッド・認証・ヘッダを組み立て済みの
///   `reqwest::RequestBuilder`。スレッドへ move して `send()` される。
/// - `check`: レスポンス検証。成功なら元のレスポンスをそのまま返し、失敗なら
///   各クラウド固有のエラーメッセージを載せた `io::Error` を返す。
pub fn spawn_streaming_download<C, Fut>(
    request: reqwest::RequestBuilder,
    check: C,
) -> Box<dyn Read + Send>
where
    C: FnOnce(reqwest::Response) -> Fut + Send + 'static,
    Fut: Future<Output = io::Result<reqwest::Response>>,
{
    // バウンデッドチャンネル: 最大 4 チャンクを in-flight に留め、メモリ使用量を
    // 抑えつつダウンローダーをライターの一歩先に保つ。
    let (tx, rx) = mpsc::sync_channel::<io::Result<Vec<u8>>>(4);

    std::thread::spawn(move || {
        // 各スレッドが自前の単一スレッドランタイムを持つので、既存のランタイムが
        // アクティブかどうかを気にする必要がない。
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                let _ = tx.send(Err(io::Error::other(format!(
                    "Failed to build Tokio runtime for cloud download: {}",
                    e
                ))));
                return;
            }
        };

        rt.block_on(async move {
            let mut response = match request.send().await {
                Ok(r) => match check(r).await {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                },
                Err(e) => {
                    let _ = tx.send(Err(io::Error::other(e)));
                    return;
                }
            };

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

    Box::new(CloudStreamingReader::new(rx))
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
