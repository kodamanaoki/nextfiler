//! chunk_uploader のユニットテスト。
//!
//! - `build_content_range`: バイト境界計算の境界値（純粋関数）
//! - `ChunkUploader::run`: オーケストレーション契約（[`MockChunkStrategy`] 使用）
//! - 各プロバイダー戦略: ステータスコード分岐（mockito + 逐次応答サーバー）
//!
//! リトライ遷移（5xx→成功、202→201）は「同一リクエストに異なる応答を順に返す」
//! 必要があるが mockito は応答のシーケンス制御を保証しないため、
//! 最小の逐次応答 TCP サーバー（[`spawn_sequenced_server`]）で検証する。

use super::*;
use crate::tests::mocks::chunk_strategy_mock::MockChunkStrategy;
use mockito::{Matcher, Server};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

// ─── A. build_content_range: バイト境界計算 ──────────────────────────────────

#[test]
fn content_range_first_chunk_with_total() {
    assert_eq!(
        GraphApiChunkStrategy::build_content_range(0, 100, false, Some(250)),
        "bytes 0-99/250"
    );
}

#[test]
fn content_range_middle_chunk_with_total() {
    assert_eq!(
        GraphApiChunkStrategy::build_content_range(100, 100, false, Some(250)),
        "bytes 100-199/250"
    );
}

#[test]
fn content_range_last_chunk_with_remainder() {
    assert_eq!(
        GraphApiChunkStrategy::build_content_range(200, 50, true, Some(250)),
        "bytes 200-249/250"
    );
}

#[test]
fn content_range_last_chunk_exact_multiple() {
    assert_eq!(
        GraphApiChunkStrategy::build_content_range(200, 100, true, Some(300)),
        "bytes 200-299/300"
    );
}

#[test]
fn content_range_single_trailing_byte() {
    assert_eq!(
        GraphApiChunkStrategy::build_content_range(249, 1, true, Some(250)),
        "bytes 249-249/250"
    );
}

#[test]
fn content_range_unknown_total_mid_chunk_uses_star() {
    assert_eq!(
        GraphApiChunkStrategy::build_content_range(0, 100, false, None),
        "bytes 0-99/*"
    );
}

#[test]
fn content_range_unknown_total_last_chunk_fixes_total() {
    // total 未知でも最終チャンクなら offset+len で総サイズを確定させる
    assert_eq!(
        GraphApiChunkStrategy::build_content_range(100, 50, true, None),
        "bytes 100-149/150"
    );
}

// ─── B. ChunkUploader::run: オーケストレーション契約 ─────────────────────────

/// チャンク列を事前投入してチャネルを閉じた状態で `run()` を完走させ、
/// (最終結果, ACK 数) を返すテストハーネス。
///
/// 終端は writer と同じ形で伝える: 最後の 1 件だけ `is_last = true` を立てる。
async fn run_with_chunks(
    strategy: MockChunkStrategy,
    chunks: &[&[u8]],
    total_size: Option<u64>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancellation_token: Option<Arc<AtomicBool>>,
) -> (std::io::Result<()>, usize) {
    let (tx, rx) = tokio::sync::mpsc::channel(chunks.len().max(1));
    for (i, chunk) in chunks.iter().enumerate() {
        tx.send(UploadChunk {
            data: chunk.to_vec(),
            is_last: i + 1 == chunks.len(),
        })
        .await
        .unwrap();
    }
    drop(tx);

    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let (ack_tx, ack_rx) = std::sync::mpsc::channel();
    ChunkUploader::new(strategy)
        .run(
            rx,
            result_tx,
            ack_tx,
            total_size,
            progress_callback,
            cancellation_token,
        )
        .await;

    let result = result_rx
        .try_recv()
        .expect("run() must send exactly one result");
    let acks = ack_rx.try_iter().count();
    (result, acks)
}

/// 複数チャンクで offset が累積し、全バイトが順序どおり strategy へ渡る。
#[tokio::test]
async fn run_accumulates_offsets_and_forwards_all_bytes() {
    let strategy = MockChunkStrategy::new();
    let calls = strategy.calls_handle();

    let (result, _) =
        run_with_chunks(strategy, &[b"aaa", b"bbbb", b"cc"], Some(9), None, None).await;

    assert!(result.is_ok());
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(
        calls.iter().map(|c| c.offset).collect::<Vec<_>>(),
        vec![0, 3, 7]
    );
    let joined: Vec<u8> = calls.iter().flat_map(|c| c.data.clone()).collect();
    assert_eq!(joined, b"aaabbbbcc");
    assert!(calls.iter().all(|c| c.total_size == Some(9)));
}

/// メッセージに載った `is_last` がそのまま strategy へ渡る（#1553）。
#[tokio::test]
async fn run_forwards_is_last_from_the_message() {
    let strategy = MockChunkStrategy::new();
    let calls = strategy.calls_handle();

    let (result, _) = run_with_chunks(strategy, &[b"aa", b"bb", b"cc"], None, None, None).await;

    assert!(result.is_ok());
    let calls = calls.lock().unwrap();
    assert_eq!(
        calls.iter().map(|c| c.is_last).collect::<Vec<_>>(),
        vec![false, false, true]
    );
}

/// 単一チャンクは最初から is_last=true。
#[tokio::test]
async fn run_marks_single_chunk_as_last() {
    let strategy = MockChunkStrategy::new();
    let calls = strategy.calls_handle();

    let (result, _) = run_with_chunks(strategy, &[b"only"], None, None, None).await;

    assert!(result.is_ok());
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].is_last);
}

/// 送信側 drop（チャネル切断）を終端とみなさない（#1553 の回帰防止）。
///
/// 旧実装は `try_recv()` の `Disconnected` を終端の合図にしていたため、writer が
/// 「最終チャンク送信 → Sender drop」の間で起床したかどうかで `is_last` がぶれた。
/// 終端はメッセージだけが決める。
///
/// 切断で抜けた場合は**失敗**であり、確定処理（Box の commit）も走らせない。
/// 呼び出し元がキャンセルや読み取り失敗で `flush()` に到達せず writer を drop した
/// ケースがこれにあたり、成功扱いにすると送信済みパートだけが確定してしまう。
#[tokio::test]
async fn run_does_not_infer_last_from_channel_close() {
    let strategy = MockChunkStrategy::new();
    let calls = strategy.calls_handle();
    let finalize_calls = strategy.finalize_calls_handle();

    let (tx, rx) = tokio::sync::mpsc::channel(2);
    for data in [b"aa".to_vec(), b"bb".to_vec()] {
        tx.send(UploadChunk {
            data,
            is_last: false,
        })
        .await
        .unwrap();
    }
    drop(tx); // 終端フラグを立てないまま切断する

    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let (ack_tx, _ack_rx) = std::sync::mpsc::channel();
    ChunkUploader::new(strategy)
        .run(rx, result_tx, ack_tx, None, None, None)
        .await;

    let err = result_rx
        .try_recv()
        .unwrap()
        .expect_err("最終チャンクを観測していないなら成功報告してはならない");
    assert!(
        err.to_string().contains("before the final chunk"),
        "終端未達であることが分かるエラーにする: {}",
        err
    );
    assert_eq!(
        finalize_calls.load(Ordering::SeqCst),
        0,
        "部分ファイルを commit で確定させてはならない"
    );
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(
        calls.iter().all(|c| !c.is_last),
        "チャネル切断から is_last を推測してはならない"
    );
}

/// 1 チャンクも届かないまま切断された場合も同じ（0 バイト × サイズ不明の経路）。
/// 何も送っていないのに `finalize` で確定させない。
#[tokio::test]
async fn run_reports_failure_when_no_chunk_arrives() {
    let strategy = MockChunkStrategy::new();
    let finalize_calls = strategy.finalize_calls_handle();

    let (tx, rx) = tokio::sync::mpsc::channel::<UploadChunk>(1);
    drop(tx);

    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let (ack_tx, _ack_rx) = std::sync::mpsc::channel();
    ChunkUploader::new(strategy)
        .run(rx, result_tx, ack_tx, None, None, None)
        .await;

    assert!(result_rx.try_recv().unwrap().is_err());
    assert_eq!(finalize_calls.load(Ordering::SeqCst), 0);
}

/// `is_last` のチャンクを送り終えたら、後続がキューに残っていても送信しない。
/// 終端の判断はメッセージ側にあり、受信側はそれ以上読まない。
#[tokio::test]
async fn run_stops_after_the_last_chunk() {
    let strategy = MockChunkStrategy::new();
    let calls = strategy.calls_handle();

    let (tx, rx) = tokio::sync::mpsc::channel(2);
    tx.send(UploadChunk {
        data: b"aa".to_vec(),
        is_last: true,
    })
    .await
    .unwrap();
    tx.send(UploadChunk {
        data: b"bb".to_vec(),
        is_last: false,
    })
    .await
    .unwrap();
    drop(tx);

    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let (ack_tx, _ack_rx) = std::sync::mpsc::channel();
    ChunkUploader::new(strategy)
        .run(rx, result_tx, ack_tx, None, None, None)
        .await;

    assert!(result_rx.try_recv().unwrap().is_ok());
    assert_eq!(calls.lock().unwrap().len(), 1);
}

/// チャンク 1 件成功ごとに ACK が 1 回送られる（writer のアンブロック契約）。
#[tokio::test]
async fn run_sends_one_ack_per_chunk() {
    let strategy = MockChunkStrategy::new();

    let (result, acks) = run_with_chunks(strategy, &[b"aa", b"bb", b"cc"], None, None, None).await;

    assert!(result.is_ok());
    assert_eq!(acks, 3);
}

/// progress コールバックへ各チャンクのバイト数が順に通知される。
#[tokio::test]
async fn run_reports_progress_per_chunk() {
    let strategy = MockChunkStrategy::new();
    let progress: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let progress_cb = {
        let progress = Arc::clone(&progress);
        Arc::new(move |len: u64| progress.lock().unwrap().push(len))
            as Arc<dyn Fn(u64) + Send + Sync>
    };

    let (result, _) = run_with_chunks(
        strategy,
        &[b"a", b"bbb", b"cc"],
        None,
        Some(progress_cb),
        None,
    )
    .await;

    assert!(result.is_ok());
    assert_eq!(*progress.lock().unwrap(), vec![1, 3, 2]);
}

/// キャンセルトークンが立つと Interrupted で中断し、以降のチャンクは送信されない。
#[tokio::test]
async fn run_stops_on_cancellation() {
    let strategy = MockChunkStrategy::new();
    let calls = strategy.calls_handle();
    let finalize_calls = strategy.finalize_calls_handle();
    let token = Arc::new(AtomicBool::new(false));
    // 1 チャンク目の成功通知（progress）でトークンを立て、2 チャンク目の
    // ループ冒頭キャンセルチェックに確実に引っ掛ける
    let progress_cb = {
        let token = Arc::clone(&token);
        Arc::new(move |_| token.store(true, Ordering::Relaxed)) as Arc<dyn Fn(u64) + Send + Sync>
    };

    let (result, acks) = run_with_chunks(
        strategy,
        &[b"aa", b"bb", b"cc"],
        None,
        Some(progress_cb),
        Some(token),
    )
    .await;

    let err = result.expect_err("cancellation must surface as an error");
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(acks, 1);
    // 中断時は finalize を呼ばない
    assert_eq!(finalize_calls.load(Ordering::SeqCst), 0);
}

/// strategy のエラーで中断し、結果へ伝播、後続チャンクと finalize は実行されない。
#[tokio::test]
async fn run_propagates_chunk_error_and_skips_finalize() {
    let strategy = MockChunkStrategy::new().fail_on_call(2, std::io::ErrorKind::Other);
    let calls = strategy.calls_handle();
    let finalize_calls = strategy.finalize_calls_handle();

    let (result, acks) = run_with_chunks(strategy, &[b"aa", b"bb", b"cc"], None, None, None).await;

    assert!(result.is_err());
    assert_eq!(calls.lock().unwrap().len(), 2); // 3 チャンク目は送信されない
    assert_eq!(acks, 1); // ACK は成功した 1 チャンク目の分のみ
    assert_eq!(finalize_calls.load(Ordering::SeqCst), 0);
}

/// 全チャンク成功時に finalize がちょうど 1 回呼ばれる。
#[tokio::test]
async fn run_calls_finalize_exactly_once_on_success() {
    let strategy = MockChunkStrategy::new();
    let finalize_calls = strategy.finalize_calls_handle();

    let (result, _) = run_with_chunks(strategy, &[b"aa", b"bb"], None, None, None).await;

    assert!(result.is_ok());
    assert_eq!(finalize_calls.load(Ordering::SeqCst), 1);
}

/// finalize のエラーが最終結果として伝播する。
#[tokio::test]
async fn run_propagates_finalize_error() {
    let strategy = MockChunkStrategy::new().fail_finalize(std::io::ErrorKind::InvalidData);
    let finalize_calls = strategy.finalize_calls_handle();

    let (result, _) = run_with_chunks(strategy, &[b"aa"], None, None, None).await;

    let err = result.expect_err("finalize failure must surface as an error");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(finalize_calls.load(Ordering::SeqCst), 1);
}

// ─── 逐次応答サーバー（リトライ遷移の検証用） ────────────────────────────────

/// 接続ごとに `responses` から 1 件ずつ順に返す最小 HTTP サーバーを起動し、
/// リクエスト URL を返す。`connection: close` で応答するため、クライアントの
/// リトライは必ず新しい接続 = 次の応答に対応する。
async fn spawn_sequenced_server(responses: Vec<(u16, Vec<(&'static str, String)>)>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        for (status, headers) in responses {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            read_full_request(&mut sock).await;
            let mut resp = format!(
                "HTTP/1.1 {} Mock\r\ncontent-length: 0\r\nconnection: close\r\n",
                status
            );
            for (name, value) in &headers {
                resp.push_str(&format!("{}: {}\r\n", name, value));
            }
            resp.push_str("\r\n");
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    format!("http://{}/seq", addr)
}

/// ヘッダー終端 + Content-Length 分のボディまで読み切る（応答前に切断すると
/// クライアント側が送信エラーになるため）。
async fn read_full_request(sock: &mut tokio::net::TcpStream) {
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 1024];
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
            let content_length = headers
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() - (pos + 4) >= content_length {
                return;
            }
        }
        match sock.read(&mut tmp).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
        }
    }
}

// ─── C. GraphApiChunkStrategy: ステータスコード分岐 ──────────────────────────

/// 2xx で成功し、Content-Range / Content-Length ヘッダーが仕様どおり付く。
#[tokio::test]
async fn graph_success_sends_exact_content_range() {
    let mut server = Server::new_async().await;
    let mock = server
        .mock("PUT", "/upload")
        .match_header("Content-Range", "bytes 0-4/10")
        .match_header("Content-Length", "5")
        .with_status(202)
        .create_async()
        .await;

    let strategy = GraphApiChunkStrategy::new(
        crate::infrastructure::http_client::new_client(),
        format!("{}/upload", server.url()),
        2,
    );
    let result = strategy.upload_chunk(b"hello", 0, false, Some(10)).await;

    assert!(result.is_ok());
    mock.assert_async().await;
}

/// 5xx はリトライされ、成功応答が返れば Ok になる。
#[tokio::test]
async fn graph_retries_server_error_then_succeeds() {
    let url = spawn_sequenced_server(vec![(503, vec![]), (200, vec![])]).await;

    let strategy =
        GraphApiChunkStrategy::new(crate::infrastructure::http_client::new_client(), url, 2);
    let result = strategy.upload_chunk(b"hello", 0, true, Some(5)).await;

    assert!(result.is_ok());
}

/// 5xx が続くと max_attempts 回の試行で打ち切り Err になる。
#[tokio::test]
async fn graph_gives_up_after_max_attempts_on_server_error() {
    let mut server = Server::new_async().await;
    let mock = server
        .mock("PUT", "/upload")
        .with_status(503)
        .expect(2)
        .create_async()
        .await;

    let strategy = GraphApiChunkStrategy::new(
        crate::infrastructure::http_client::new_client(),
        format!("{}/upload", server.url()),
        2,
    );
    let result = strategy.upload_chunk(b"hello", 0, true, Some(5)).await;

    assert!(result.is_err());
    mock.assert_async().await; // リクエスト数 = max_attempts（初回 + リトライ）
}

/// 4xx はリトライせず即失敗する。
#[tokio::test]
async fn graph_fails_immediately_on_client_error() {
    let mut server = Server::new_async().await;
    let mock = server
        .mock("PUT", "/upload")
        .with_status(400)
        .expect(1)
        .create_async()
        .await;

    let strategy = GraphApiChunkStrategy::new(
        crate::infrastructure::http_client::new_client(),
        format!("{}/upload", server.url()),
        3,
    );
    let result = strategy.upload_chunk(b"hello", 0, true, Some(5)).await;

    assert!(result.is_err());
    mock.assert_async().await; // 1 リクエストのみ
}

// ─── D. GoogleDriveChunkStrategy: 308 の扱い ─────────────────────────────────

/// 中間チャンクの 308 Resume Incomplete は「受理・継続」として成功扱い。
#[tokio::test]
async fn gdrive_accepts_308_for_intermediate_chunk() {
    let mut server = Server::new_async().await;
    let _mock = server
        .mock("PUT", "/session")
        .with_status(308)
        .create_async()
        .await;

    let strategy = GoogleDriveChunkStrategy::new(
        crate::infrastructure::http_client::new_client(),
        format!("{}/session", server.url()),
        2,
    );
    // offset+len < total → 中間チャンク
    let result = strategy.upload_chunk(b"hello", 0, false, Some(100)).await;

    assert!(result.is_ok());
}

/// 最終チャンク（is_last=true）への 308 は未完了を意味するため即失敗（リトライなし）。
#[tokio::test]
async fn gdrive_rejects_308_for_final_chunk() {
    let mut server = Server::new_async().await;
    let mock = server
        .mock("PUT", "/session")
        .with_status(308)
        .expect(1)
        .create_async()
        .await;

    let strategy = GoogleDriveChunkStrategy::new(
        crate::infrastructure::http_client::new_client(),
        format!("{}/session", server.url()),
        3,
    );
    let result = strategy.upload_chunk(b"hello", 0, true, None).await;

    assert!(result.is_err());
    mock.assert_async().await;
}

/// ファイル末尾判定は `total_size` ではなく `is_last` だけで決める（#1553）。
/// サイズが既知でも、末尾でないチャンクの 308 は「受理・継続」のまま扱う。
#[tokio::test]
async fn gdrive_final_detection_uses_is_last_not_total_size() {
    let mut server = Server::new_async().await;
    let _mock = server
        .mock("PUT", "/session")
        .with_status(308)
        .create_async()
        .await;

    let strategy = GoogleDriveChunkStrategy::new(
        crate::infrastructure::http_client::new_client(),
        format!("{}/session", server.url()),
        2,
    );
    // offset(5)+len(5) == total(10) でも、writer が末尾と言っていないなら中間チャンク。
    // 旧実装は total_size 優先で最終扱いにしていた（サイズ不明では効かない回避策）。
    let result = strategy.upload_chunk(b"world", 5, false, Some(10)).await;

    assert!(result.is_ok());
}

/// 最終チャンクの 200 で完了する。
#[tokio::test]
async fn gdrive_completes_on_200_for_final_chunk() {
    let mut server = Server::new_async().await;
    let _mock = server
        .mock("PUT", "/session")
        .match_header("Content-Range", "bytes 5-9/10")
        .with_status(200)
        .create_async()
        .await;

    let strategy = GoogleDriveChunkStrategy::new(
        crate::infrastructure::http_client::new_client(),
        format!("{}/session", server.url()),
        2,
    );
    let result = strategy.upload_chunk(b"world", 5, true, Some(10)).await;

    assert!(result.is_ok());
}

// ─── E. BoxChunkStrategy: part 収集と commit ─────────────────────────────────

/// バイト列の SHA-1 を base64 にした Box の Digest ヘッダー期待値。
fn expected_digest(bytes: &[u8]) -> String {
    let mut hasher = Sha1::new();
    hasher.update(bytes);
    format!(
        "sha={}",
        base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
    )
}

fn box_strategy(server_url: &str, max_attempts: u32) -> BoxChunkStrategy {
    BoxChunkStrategy::new(
        crate::infrastructure::http_client::new_client(),
        "test_token".to_string(),
        format!("{}/part", server_url),
        format!("{}/commit", server_url),
        max_attempts,
    )
}

/// part PUT に Digest（パート SHA-1）と Bearer が付き、応答の part が収集され
/// commit ボディへ載る。
#[tokio::test]
async fn box_uploads_part_with_digest_and_collects_it() {
    let mut server = Server::new_async().await;
    let part_mock = server
        .mock("PUT", "/part")
        .match_header("Authorization", "Bearer test_token")
        .match_header("Digest", expected_digest(b"hello").as_str())
        .match_header("Content-Range", "bytes 0-4/5")
        .with_status(200)
        .with_body(r#"{"part": {"part_id": "p1"}}"#)
        .create_async()
        .await;
    let commit_mock = server
        .mock("POST", "/commit")
        .match_body(Matcher::Json(serde_json::json!({
            "parts": [{"part_id": "p1"}]
        })))
        .with_status(201)
        .create_async()
        .await;

    let strategy = box_strategy(&server.url(), 2);
    strategy
        .upload_chunk(b"hello", 0, true, Some(5))
        .await
        .expect("part upload should succeed");
    strategy.finalize().await.expect("commit should succeed");

    part_mock.assert_async().await;
    commit_mock.assert_async().await;
}

/// 複数パートが送信順で commit ボディに載り、Digest はファイル全体の SHA-1 になる。
#[tokio::test]
async fn box_commit_sends_parts_in_order_with_whole_file_digest() {
    let mut server = Server::new_async().await;
    let _p1 = server
        .mock("PUT", "/part")
        .match_header("Digest", expected_digest(b"hello").as_str())
        .with_status(200)
        .with_body(r#"{"part": {"part_id": "p1"}}"#)
        .create_async()
        .await;
    let _p2 = server
        .mock("PUT", "/part")
        .match_header("Digest", expected_digest(b"world").as_str())
        .with_status(200)
        .with_body(r#"{"part": {"part_id": "p2"}}"#)
        .create_async()
        .await;
    let commit_mock = server
        .mock("POST", "/commit")
        .match_header("Digest", expected_digest(b"helloworld").as_str())
        .match_body(Matcher::Json(serde_json::json!({
            "parts": [{"part_id": "p1"}, {"part_id": "p2"}]
        })))
        .with_status(201)
        .create_async()
        .await;

    let strategy = box_strategy(&server.url(), 2);
    strategy
        .upload_chunk(b"hello", 0, false, Some(10))
        .await
        .expect("part 1 should succeed");
    strategy
        .upload_chunk(b"world", 5, true, Some(10))
        .await
        .expect("part 2 should succeed");
    strategy.finalize().await.expect("commit should succeed");

    commit_mock.assert_async().await;
}

/// part PUT 応答に `part` が無ければ失敗する（commit 不能なパートを握り潰さない）。
#[tokio::test]
async fn box_fails_when_part_response_lacks_part_object() {
    let mut server = Server::new_async().await;
    let _mock = server
        .mock("PUT", "/part")
        .with_status(200)
        .with_body("{}")
        .create_async()
        .await;

    let strategy = box_strategy(&server.url(), 2);
    let result = strategy.upload_chunk(b"hello", 0, true, Some(5)).await;

    let err = result.expect_err("missing 'part' must be an error");
    assert!(err.to_string().contains("missing 'part'"));
}

/// commit の 202 Accepted（非同期処理中）は Retry-After 後に再試行し、201 で完了する。
#[tokio::test]
async fn box_commit_retries_on_202_accepted() {
    let url = spawn_sequenced_server(vec![
        (202, vec![("retry-after", "0".to_string())]),
        (201, vec![]),
    ])
    .await;

    let strategy = BoxChunkStrategy::new(
        crate::infrastructure::http_client::new_client(),
        "test_token".to_string(),
        format!("{}/part", url),
        url,
        2,
    );
    let result = strategy.finalize().await;

    assert!(result.is_ok());
}

/// part PUT の 4xx はリトライせず即失敗する。
#[tokio::test]
async fn box_fails_immediately_on_client_error() {
    let mut server = Server::new_async().await;
    let mock = server
        .mock("PUT", "/part")
        .with_status(400)
        .expect(1)
        .create_async()
        .await;

    let strategy = box_strategy(&server.url(), 3);
    let result = strategy.upload_chunk(b"hello", 0, true, Some(5)).await;

    assert!(result.is_err());
    mock.assert_async().await;
}
