//! Unit tests of chunk_uploader.
//!
//! - `build_content_range`: boundary values of the byte-boundary calculation (a pure function)
//! - `ChunkUploader::run`: the orchestration contract (uses [`MockChunkStrategy`])
//! - Each provider strategy: status-code branches (mockito + a sequenced-response server)
//!
//! Retry transitions (5xx → success, 202 → 201) need "different responses returned in turn for
//! the same request", but mockito does not guarantee control over the sequence of responses, so
//! they are verified with a minimal sequenced-response TCP server ([`spawn_sequenced_server`]).

use super::*;
use crate::tests::mocks::chunk_strategy_mock::MockChunkStrategy;
use mockito::{Matcher, Server};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

// ─── A. build_content_range: byte-boundary calculation ────────────────────────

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
    // Even with an unknown total, the last chunk fixes the total size as offset+len
    assert_eq!(
        GraphApiChunkStrategy::build_content_range(100, 50, true, None),
        "bytes 100-149/150"
    );
}

// ─── B. ChunkUploader::run: orchestration contract ────────────────────────────

/// A test harness that pre-loads a sequence of chunks, closes the channel, runs `run()` to
/// completion, and returns (final result, number of ACKs).
///
/// The end is conveyed in the same form as the writer does: only the last one gets
/// `is_last = true`.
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

/// With multiple chunks the offset accumulates, and all bytes are passed to the strategy in
/// order.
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

/// The `is_last` carried in the message is passed to the strategy as is (#1553).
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

/// A single chunk is is_last=true from the start.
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

/// The sender being dropped (the channel disconnecting) is not taken to be the end (a regression
/// guard for #1553).
///
/// The old implementation used `Disconnected` from `try_recv()` as the signal of the end, so
/// `is_last` wobbled depending on whether the writer woke up between "send the last chunk" and
/// "drop the Sender". Only the message decides the end.
///
/// Leaving through a disconnect is a **failure**, and finalization (Box's commit) is not run
/// either. The case where the caller dropped the writer without reaching `flush()` because of
/// cancellation or a read failure falls under this, and treating it as success would finalize
/// only the parts that were already sent.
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
    drop(tx); // Disconnect without raising the end flag

    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let (ack_tx, _ack_rx) = std::sync::mpsc::channel();
    ChunkUploader::new(strategy)
        .run(rx, result_tx, ack_tx, None, None, None)
        .await;

    let err = result_rx
        .try_recv()
        .unwrap()
        .expect_err("must not report success if the last chunk was not observed");
    assert!(
        err.to_string().contains("before the final chunk"),
        "make it an error that shows the end was not reached: {}",
        err
    );
    assert_eq!(
        finalize_calls.load(Ordering::SeqCst),
        0,
        "must not finalize a partial file with commit"
    );
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(
        calls.iter().all(|c| !c.is_last),
        "must not infer is_last from the channel disconnecting"
    );
}

/// The same holds when the channel is disconnected without a single chunk having arrived (the
/// route of 0 bytes × unknown size). Nothing was sent, so `finalize` must not finalize.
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

/// Once the `is_last` chunk has been sent, nothing further is sent even if followers remain in
/// the queue. The decision of the end lies on the message side, and the receiving side reads no
/// more.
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

/// One ACK is sent per successful chunk (the unblock contract of the writer).
#[tokio::test]
async fn run_sends_one_ack_per_chunk() {
    let strategy = MockChunkStrategy::new();

    let (result, acks) = run_with_chunks(strategy, &[b"aa", b"bb", b"cc"], None, None, None).await;

    assert!(result.is_ok());
    assert_eq!(acks, 3);
}

/// The byte count of each chunk is notified to the progress callback in order.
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

/// When the cancellation token is raised, it aborts with Interrupted, and later chunks are not
/// sent.
#[tokio::test]
async fn run_stops_on_cancellation() {
    let strategy = MockChunkStrategy::new();
    let calls = strategy.calls_handle();
    let finalize_calls = strategy.finalize_calls_handle();
    let token = Arc::new(AtomicBool::new(false));
    // Raise the token on the success notification (progress) of the 1st chunk, so that it is
    // reliably caught by the cancellation check at the top of the loop for the 2nd chunk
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
    // finalize is not called on abort
    assert_eq!(finalize_calls.load(Ordering::SeqCst), 0);
}

/// The cancel site carries the catalog key and keeps the `Interrupted` kind it had before the
/// wording moved to the catalogs (#2974).
#[tokio::test]
async fn cancelled_upload_keeps_the_interrupted_kind() {
    let token = Arc::new(AtomicBool::new(true));
    let (result, _acks) = run_with_chunks(
        MockChunkStrategy::new(),
        &[b"aa", b"bb"],
        None,
        None,
        Some(token),
    )
    .await;

    let err = result.expect_err("a raised token must abort the upload");
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
    assert_eq!(
        err.to_string(),
        ErrorDetail::key("error-detail-upload-cancelled").to_string()
    );
}

/// It aborts on a strategy error and propagates it to the result; later chunks and finalize are
/// not executed.
#[tokio::test]
async fn run_propagates_chunk_error_and_skips_finalize() {
    let strategy = MockChunkStrategy::new().fail_on_call(2, std::io::ErrorKind::Other);
    let calls = strategy.calls_handle();
    let finalize_calls = strategy.finalize_calls_handle();

    let (result, acks) = run_with_chunks(strategy, &[b"aa", b"bb", b"cc"], None, None, None).await;

    assert!(result.is_err());
    assert_eq!(calls.lock().unwrap().len(), 2); // the 3rd chunk is not sent
    assert_eq!(acks, 1); // only the ACK for the 1st chunk, which succeeded
    assert_eq!(finalize_calls.load(Ordering::SeqCst), 0);
}

/// finalize is called exactly once when all chunks succeed.
#[tokio::test]
async fn run_calls_finalize_exactly_once_on_success() {
    let strategy = MockChunkStrategy::new();
    let finalize_calls = strategy.finalize_calls_handle();

    let (result, _) = run_with_chunks(strategy, &[b"aa", b"bb"], None, None, None).await;

    assert!(result.is_ok());
    assert_eq!(finalize_calls.load(Ordering::SeqCst), 1);
}

/// A finalize error propagates as the final result.
#[tokio::test]
async fn run_propagates_finalize_error() {
    let strategy = MockChunkStrategy::new().fail_finalize(std::io::ErrorKind::InvalidData);
    let finalize_calls = strategy.finalize_calls_handle();

    let (result, _) = run_with_chunks(strategy, &[b"aa"], None, None, None).await;

    let err = result.expect_err("finalize failure must surface as an error");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(finalize_calls.load(Ordering::SeqCst), 1);
}

// ─── Sequenced-response server (for verifying retry transitions) ──────────────

/// Starts a minimal HTTP server that returns one item of `responses` per connection, in order,
/// and returns the request URL. It responds with `connection: close`, so a retry by the client
/// is always a new connection = it corresponds to the next response.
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

/// Reads through to the end of the headers + a body of Content-Length (because disconnecting
/// before responding would cause a send error on the client side).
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

// ─── C. GraphApiChunkStrategy: status-code branches ───────────────────────────

/// It succeeds on 2xx, and the Content-Range / Content-Length headers are attached as the
/// specification says.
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

/// A 5xx is retried, and it becomes Ok if a success response comes back.
#[tokio::test]
async fn graph_retries_server_error_then_succeeds() {
    let url = spawn_sequenced_server(vec![(503, vec![]), (200, vec![])]).await;

    let strategy =
        GraphApiChunkStrategy::new(crate::infrastructure::http_client::new_client(), url, 2);
    let result = strategy.upload_chunk(b"hello", 0, true, Some(5)).await;

    assert!(result.is_ok());
}

/// If 5xx continues, it gives up after max_attempts attempts and becomes Err.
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
    mock.assert_async().await; // number of requests = max_attempts (first try + retries)
}

/// A 4xx fails immediately without a retry.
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
    mock.assert_async().await; // only 1 request
}

// ─── D. GoogleDriveChunkStrategy: handling of 308 ─────────────────────────────

/// A 308 Resume Incomplete for an intermediate chunk is treated as success, meaning "accepted,
/// continue".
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
    // offset+len < total → intermediate chunk
    let result = strategy.upload_chunk(b"hello", 0, false, Some(100)).await;

    assert!(result.is_ok());
}

/// A 308 for the last chunk (is_last=true) means incomplete, so it fails immediately (no retry).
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

/// The decision of the end of the file is made only by `is_last`, not by `total_size` (#1553).
/// Even when the size is known, a 308 for a chunk that is not the end is still treated as
/// "accepted, continue".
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
    // Even with offset(5)+len(5) == total(10), it is an intermediate chunk unless the writer
    // said it is the end. The old implementation gave total_size priority and treated it as the
    // last (a workaround that does not work for unknown sizes).
    let result = strategy.upload_chunk(b"world", 5, false, Some(10)).await;

    assert!(result.is_ok());
}

/// It completes with a 200 for the last chunk.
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

// ─── E. BoxChunkStrategy: collecting parts and commit ─────────────────────────

/// The expected value of Box's Digest header: the SHA-1 of a byte sequence in base64.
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

/// The part PUT carries the Digest (the part SHA-1) and the Bearer, and the part of the response
/// is collected and goes into the commit body.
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

/// Multiple parts go into the commit body in sending order, and the Digest is the SHA-1 of the
/// whole file.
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

/// It fails if the part PUT response lacks `part` (a part that cannot be committed is not
/// swallowed).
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

/// A 202 Accepted for commit (still processing asynchronously) is retried after Retry-After and
/// completes with a 201.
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

/// A 4xx for the part PUT fails immediately without a retry.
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

// ─── Timeouts of the cloud clients (#3184) ────────────────────────────────────

/// A chunk whose answer arrives later than the idle limit of the upload client must still be
/// accepted: the chunk request carries its own deadline from the chunk length
/// (`upload_timeout`), which replaces the client's default of the idle limit (1 s here).
#[tokio::test]
async fn graph_chunk_upload_survives_a_reply_slower_than_the_idle_timeout() {
    use crate::infrastructure::http_client::test_servers::{Reply, serve};
    let url = serve(Reply::After {
        delay: std::time::Duration::from_secs(2),
        status: 200,
        body: "{}".to_string(),
    })
    .await;
    let client = crate::infrastructure::http_client::cloud_upload_client_with(
        std::time::Duration::from_secs(5),
        std::time::Duration::from_secs(1),
    );

    let strategy = GraphApiChunkStrategy::new(client, format!("{url}/upload"), 1);
    let result = strategy.upload_chunk(b"hello", 0, true, Some(5)).await;

    assert!(
        result.is_ok(),
        "the slow reply should be waited for: {result:?}"
    );
}

/// The Google Drive chunk request carries its own deadline too (see the Graph twin above).
#[tokio::test]
async fn google_drive_chunk_upload_survives_a_reply_slower_than_the_idle_timeout() {
    use crate::infrastructure::http_client::test_servers::{Reply, serve};
    let url = serve(Reply::After {
        delay: std::time::Duration::from_secs(2),
        status: 200,
        body: "{}".to_string(),
    })
    .await;
    let client = crate::infrastructure::http_client::cloud_upload_client_with(
        std::time::Duration::from_secs(5),
        std::time::Duration::from_secs(1),
    );

    let strategy = GoogleDriveChunkStrategy::new(client, format!("{url}/upload"), 1);
    let result = strategy.upload_chunk(b"hello", 0, true, Some(5)).await;

    assert!(
        result.is_ok(),
        "the slow reply should be waited for: {result:?}"
    );
}

/// The Box part request carries its own deadline too.
#[tokio::test]
async fn box_chunk_upload_survives_a_reply_slower_than_the_idle_timeout() {
    use crate::infrastructure::http_client::test_servers::{Reply, serve};
    let url = serve(Reply::After {
        delay: std::time::Duration::from_secs(2),
        status: 200,
        body: r#"{"part":{"part_id":"P1"}}"#.to_string(),
    })
    .await;
    let client = crate::infrastructure::http_client::cloud_upload_client_with(
        std::time::Duration::from_secs(5),
        std::time::Duration::from_secs(1),
    );

    let strategy = BoxChunkStrategy::new(
        client,
        "dummy_token".to_string(),
        format!("{url}/part"),
        format!("{url}/commit"),
        1,
    );
    let result = strategy.upload_chunk(b"hello", 0, false, Some(5)).await;

    assert!(
        result.is_ok(),
        "the slow reply should be waited for: {result:?}"
    );
}

// ─── F. The URL of an upload session stays out of the error (#3486) ───────────

/// The session URL needs no sign-in, so it must not reach the message of a failed upload.
#[tokio::test]
async fn a_dropped_connection_does_not_put_the_session_url_in_the_error() {
    use crate::infrastructure::http_client::{
        new_client, test_servers::Reply, test_servers::serve,
    };

    let base = serve(Reply::Raw(Vec::new())).await;
    let url = format!("{base}/up?sig=not-a-real-signature");
    let graph = GraphApiChunkStrategy::new(new_client(), url.clone(), 1)
        .upload_chunk(b"hello", 0, true, Some(5))
        .await;
    let drive = GoogleDriveChunkStrategy::new(new_client(), url.clone(), 1)
        .upload_chunk(b"hello", 0, true, Some(5))
        .await;
    let session = BoxChunkStrategy::new(new_client(), "t".to_string(), url.clone(), url, 1);
    let part = session.upload_chunk(b"hello", 0, true, Some(5)).await;
    let commit = session.finalize().await;

    for (name, result) in [
        ("graph", graph),
        ("drive", drive),
        ("box part", part),
        ("box commit", commit),
    ] {
        let text = result.expect_err(name).to_string();
        assert!(!text.contains("not-a-real-signature"), "{name}: {text}");
        assert!(!text.contains(&base), "{name}: {text}");
        assert!(text.contains("connection closed"), "{name}: {text}");
    }
}
