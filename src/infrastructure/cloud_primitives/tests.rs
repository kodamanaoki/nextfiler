//! Direct tests of the cloud file-system common primitive layer ([`super`]) (#892).
//!
//! Since this is the foundation shared by Dropbox / Box / Google Drive / the Graph twins /
//! WebDAV, the contract of the layer itself is pinned here, rather than relying on the indirect
//! coverage through each file system's tests.
//!
//! About [`check_rest_response`]: unlike what was assumed when the Issue was filed, this layer
//! has **no per-status `AppError` mapping**. There are only three branches — "2xx passes
//! through", "only 401 falls into [`AppError::Unauthorized`]", "everything else is handed off to
//! `on_error`" — and the formatting of the 403/404/409/429/5xx messages is the domain of each
//! provider's `on_error` (e.g. `dropbox_filesystem::provider::check_dropbox_response`).
//! Therefore what is guarded here is the contract **"intercept only 401, and hand everything
//! else the status and the response with its body unconsumed, as is"**, not the individual
//! messages.
//!
//! Note: [`spawn_streaming_download`] runs on its own thread with its own single-thread runtime,
//! so calling it from inside `#[tokio::test]` would nest runtimes (the same type as #705). Write
//! it with a synchronous `#[test]` + a synchronous `Server::new()`. Only the side of
//! [`check_rest_response`], which is an `async fn`, uses `#[tokio::test]` +
//! `Server::new_async()`.

use super::*;
use crate::infrastructure::http_client::new_client;
use mockito::{Mock, Server, ServerGuard};
use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// ─── Common helpers ───────────────────────────────────────────────────────────

/// Sets up a mock that returns `status` and `body`, and returns the real response of a GET to it.
///
/// `ServerGuard` and `Mock` are returned together because **the caller reads the body**
/// (`r.text().await` in `on_error`). Dropping the server first would break reading the body.
async fn respond_with(status: usize, body: &str) -> (ServerGuard, Mock, reqwest::Response) {
    let mut server = Server::new_async().await;
    let mock = server
        .mock("GET", "/probe")
        .with_status(status)
        .with_body(body)
        .create_async()
        .await;
    let url = format!("{}/probe", server.url());
    let response = new_client()
        .get(url)
        .send()
        .await
        .expect("the mock server should respond");
    (server, mock, response)
}

/// A raw TCP server for observing an early drop. It accepts just one connection, and after
/// returning the 200 header it keeps writing an **endless sequence of chunks**.
///
/// The reason for ending flows through the returned channel exactly once:
/// - `Err(_)`: the write failed = the client side cut the connection (= the download was aborted)
/// - `Ok(bytes)`: it managed to write up to the limit = nobody cut it and it kept receiving
///
/// A write timeout is set, so it does not hang even if the other end neither cuts nor receives.
fn serve_endless_body() -> (u16, mpsc::Receiver<io::Result<usize>>) {
    /// 32KiB × 2048 = 64MiB. On a local loopback it is reached in a few seconds even by an
    /// implementation that keeps receiving.
    const MAX_CHUNKS: usize = 2048;
    const CHUNK_SIZE: usize = 32 * 1024;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to the loopback should succeed");
    let port = listener
        .local_addr()
        .expect("local_addr is available once bound")
        .port();
    let (tx, rx) = mpsc::channel();

    std::thread::spawn(move || {
        let (mut stream, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(e) => {
                let _ = tx.send(Err(e));
                return;
            }
        };
        // Skip the request headers (there is no body).
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            match stream.read(&mut byte) {
                Ok(0) => break,
                Ok(_) => head.push(byte[0]),
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            }
        }
        // Insurance against hanging in the abnormal case where the other end neither receives nor
        // cuts.
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

        let mut chunk = format!("{:x}\r\n", CHUNK_SIZE).into_bytes();
        chunk.extend_from_slice(&vec![b'x'; CHUNK_SIZE]);
        chunk.extend_from_slice(b"\r\n");

        let outcome = (|| -> io::Result<usize> {
            stream.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")?;
            for _ in 0..MAX_CHUNKS {
                stream.write_all(&chunk)?;
                stream.flush()?;
            }
            Ok(MAX_CHUNKS * CHUNK_SIZE)
        })();
        let _ = tx.send(outcome);
    });

    (port, rx)
}

/// Builds a [`CloudStreamingReader`] from a channel into which the given sequence of chunks has
/// been fully poured and which has been closed.
///
/// To drive only the state machine of `read()` (`pending` / `pending_offset`) without starting a
/// download thread, the sending side stuffs in everything synchronously and then drops (= secure
/// enough capacity so that sending does not block).
fn reader_over(chunks: Vec<io::Result<Vec<u8>>>) -> CloudStreamingReader {
    let (tx, rx) = mpsc::sync_channel::<io::Result<Vec<u8>>>(chunks.len().max(1));
    for chunk in chunks {
        tx.send(chunk)
            .expect("capacity is secured, so it does not block");
    }
    drop(tx);
    CloudStreamingReader::new(rx)
}

// ─── check_rest_response ──────────────────────────────────────────────────────

/// A 2xx returns the original response as is. The body is unconsumed, and the caller can read it
/// at a later stage (on the premise that each file system goes on with `.json()` / `.text()`).
/// `on_error` is not called.
#[tokio::test]
async fn check_rest_response_returns_success_response_unconsumed() {
    let (_server, _mock, response) = respond_with(200, r#"{"ok":true}"#).await;
    let called = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&called);

    let ok = check_rest_response(response, |_r, _status| async move {
        flag.store(true, Ordering::SeqCst);
        // Do not put a Japanese literal in the arguments of `AppError::*` (#1652). That it is
        // not called is confirmed with the `called` flag, so this text appears neither on screen
        // nor in an assert.
        AppError::InternalError("on_error must not be called".to_string().into())
    })
    .await
    .expect("a 2xx should come back as Ok");

    assert_eq!(ok.status().as_u16(), 200);
    assert_eq!(
        ok.text().await.expect("the body should be unconsumed"),
        r#"{"ok":true}"#
    );
    assert!(
        !called.load(Ordering::SeqCst),
        "on_error is not called for a 2xx"
    );
}

/// A 2xx other than 200 (201 Created / 202 Accepted / 204 No Content) passes through likewise.
/// The decision is `is_success()`, not `== 200`.
#[tokio::test]
async fn check_rest_response_passes_through_all_2xx() {
    for status in [201u16, 202, 204] {
        let (_server, _mock, response) = respond_with(status as usize, "").await;

        let ok = check_rest_response(response, |_r, s| async move {
            AppError::InternalError(format!("on_error must not be called: {}", s).into())
        })
        .await
        .unwrap_or_else(|e| panic!("HTTP {} should come back as Ok: {:?}", status, e));

        assert_eq!(ok.status().as_u16(), status);
    }
}

/// A 401 is intercepted by this layer and becomes [`AppError::Unauthorized`]. The
/// provider-specific `on_error` is **not called** (if it were, the token re-acquisition branch
/// would turn into a message).
#[tokio::test]
async fn check_rest_response_maps_401_to_unauthorized() {
    let (_server, _mock, response) = respond_with(401, "invalid_access_token").await;
    let called = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&called);

    let err = check_rest_response(response, |_r, _status| async move {
        flag.store(true, Ordering::SeqCst);
        // Do not put a Japanese literal in the arguments of `AppError::*` (#1652). That it is
        // not called is confirmed with the `called` flag, so this text appears neither on screen
        // nor in an assert.
        AppError::InternalError("on_error must not be called".to_string().into())
    })
    .await
    .expect_err("a 401 should come back as Err");

    assert!(
        matches!(err, AppError::Unauthorized),
        "a 401 should be Unauthorized but was {:?}",
        err
    );
    assert!(
        !called.load(Ordering::SeqCst),
        "on_error is not called for a 401"
    );
}

/// Errors other than 401 are handed off to `on_error`. The `status` passed matches the original
/// status, and the **body of the response is unconsumed** (each provider puts the body into the
/// message with `r.text()`).
#[tokio::test]
async fn check_rest_response_delegates_other_statuses_to_on_error() {
    for status in [403u16, 404, 409, 429, 500, 503] {
        let body = format!("server said {}", status);
        let (_server, _mock, response) = respond_with(status as usize, &body).await;
        let seen: Arc<Mutex<Option<(u16, String)>>> = Arc::new(Mutex::new(None));
        let sink = Arc::clone(&seen);

        let err = check_rest_response(response, |r, s| async move {
            let text = r.text().await.unwrap_or_default();
            *sink.lock().expect("not poisoned") = Some((s.as_u16(), text.clone()));
            AppError::InternalError(format!("HTTP {} — {}", s, text).into())
        })
        .await
        .unwrap_err();

        let (seen_status, seen_body) = seen
            .lock()
            .expect("not poisoned")
            .clone()
            .unwrap_or_else(|| panic!("on_error should be called for HTTP {}", status));
        assert_eq!(seen_status, status, "status passed to on_error");
        assert_eq!(seen_body, body, "the body should be readable from on_error");
        assert!(
            matches!(&err, AppError::InternalError(m) if m.to_string().contains(&body)),
            "the return value of on_error should come back as is but was {:?}",
            err
        );
    }
}

/// Even for an error response with an empty body, `on_error` is called, and the text can be read
/// as an empty string (the form each provider's `unwrap_or_default()` presupposes).
#[tokio::test]
async fn check_rest_response_delegates_with_empty_body() {
    let (_server, _mock, response) = respond_with(500, "").await;
    let seen: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&seen);

    let err = check_rest_response(response, |r, s| async move {
        let text = r.text().await.unwrap_or_default();
        *sink.lock().expect("not poisoned") = Some(text.clone());
        AppError::InternalError(format!("HTTP {} — {}", s, text).into())
    })
    .await
    .unwrap_err();

    assert_eq!(
        seen.lock().expect("not poisoned").clone(),
        Some(String::new())
    );
    assert!(
        matches!(&err, AppError::InternalError(m) if m.to_string() == "HTTP 500 Internal Server Error — ")
    );
}

/// A 3xx also has `is_success()` false = it is treated as an error and goes to `on_error`.
/// (Without a `Location`, reqwest does not follow, so the 302 can be observed as is.)
#[tokio::test]
async fn check_rest_response_treats_redirect_as_error() {
    let (_server, _mock, response) = respond_with(302, "moved").await;
    let seen = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&seen);

    let _ = check_rest_response(response, |_r, s| async move {
        *sink.lock().expect("not poisoned") = Some(s.as_u16());
        AppError::InternalError(format!("HTTP {}", s).into())
    })
    .await
    .expect_err("a 3xx is not treated as success");

    assert_eq!(seen.lock().expect("not poisoned").clone(), Some(302));
}

// ─── display_name_at ──────────────────────────────────────────────────────────

/// Within range, `names[i]` is used (the real name is shown, not the fallback item_id — #467).
#[test]
fn display_name_at_uses_name_in_range() {
    let names = vec![
        "alpha.txt".to_string(),
        "bravo.txt".to_string(),
        "charlie.txt".to_string(),
    ];
    assert_eq!(display_name_at(Some(&names), 0, "id-0"), "alpha.txt");
    assert_eq!(display_name_at(Some(&names), 1, "id-1"), "bravo.txt");
    assert_eq!(display_name_at(Some(&names), 2, "id-2"), "charlie.txt");
}

/// Out of range (one past the end, an empty slice) gives the fallback. Even if the length of
/// names and the number of items disagree, it does not panic and falls back to showing the
/// item_id.
#[test]
fn display_name_at_falls_back_out_of_range() {
    let names = vec!["alpha.txt".to_string()];
    assert_eq!(display_name_at(Some(&names), 1, "id-1"), "id-1");
    assert_eq!(display_name_at(Some(&names), 99, "id-99"), "id-99");

    let empty: Vec<String> = Vec::new();
    assert_eq!(display_name_at(Some(&empty), 0, "id-0"), "id-0");
}

/// If `names` itself is absent (the route where the caller does not pass the real name around),
/// the fallback.
#[test]
fn display_name_at_falls_back_when_names_absent() {
    assert_eq!(display_name_at(None, 0, "gdrive-id"), "gdrive-id");
    assert_eq!(display_name_at(None, 3, "box-id"), "box-id");
}

// ─── CloudStreamingReader ─────────────────────────────────────────────────────

/// When the buffer is smaller than the chunk, the same chunk is drained over several reads
/// (the addition to `pending_offset` and the remaining-amount calculation).
#[test]
fn reader_splits_chunk_across_small_buffers() {
    let mut reader = reader_over(vec![Ok(b"hello world".to_vec())]);
    let mut buf = [0u8; 4];

    assert_eq!(reader.read(&mut buf).expect("should be readable"), 4);
    assert_eq!(&buf, b"hell");
    assert_eq!(reader.read(&mut buf).expect("should be readable"), 4);
    assert_eq!(&buf, b"o wo");
    assert_eq!(reader.read(&mut buf).expect("should be readable"), 3);
    assert_eq!(&buf[..3], b"rld");
    assert_eq!(reader.read(&mut buf).expect("should be readable"), 0, "EOF");
}

/// Even if the buffer is large enough, one `read` returns one chunk's worth, and `pending` is
/// cleared exactly at the chunk boundary. Concatenating all chunks gives the original byte
/// sequence.
#[test]
fn reader_returns_one_chunk_per_read_and_concatenates() {
    let mut reader = reader_over(vec![
        Ok(b"abc".to_vec()),
        Ok(b"de".to_vec()),
        Ok(b"f".to_vec()),
    ]);
    let mut buf = [0u8; 16];

    assert_eq!(reader.read(&mut buf).expect("should be readable"), 3);
    assert_eq!(&buf[..3], b"abc");
    assert_eq!(reader.read(&mut buf).expect("should be readable"), 2);
    assert_eq!(&buf[..2], b"de");
    assert_eq!(reader.read(&mut buf).expect("should be readable"), 1);
    assert_eq!(&buf[..1], b"f");
    assert_eq!(reader.read(&mut buf).expect("should be readable"), 0, "EOF");

    let mut all = Vec::new();
    reader_over(vec![
        Ok(b"abc".to_vec()),
        Ok(b"de".to_vec()),
        Ok(b"f".to_vec()),
    ])
    .read_to_end(&mut all)
    .expect("should be read to the end");
    assert_eq!(all, b"abcdef");
}

/// Even when an empty chunk arrives, it must not return `Ok(0)`. If `read` returns 0 the caller
/// interprets it as EOF and aborts the download, so the right behavior is to **keep waiting for
/// the following chunks**.
#[test]
fn reader_treats_empty_chunk_as_skip_not_eof() {
    let mut reader = reader_over(vec![Ok(Vec::new()), Ok(b"tail".to_vec())]);
    let mut buf = [0u8; 8];

    assert_eq!(
        reader.read(&mut buf).expect("should be readable"),
        4,
        "an empty chunk does not return a false EOF"
    );
    assert_eq!(&buf[..4], b"tail");
}

/// An error in the middle of the stream is conveyed as is as the `Err` of `read`. The bytes
/// already received are drained first, and then the next `read` becomes the error.
#[test]
fn reader_propagates_stream_error_after_flushing_pending() {
    let mut reader = reader_over(vec![
        Ok(b"partial".to_vec()),
        Err(io::Error::other("boom: connection reset")),
    ]);
    let mut buf = [0u8; 16];

    assert_eq!(
        reader
            .read(&mut buf)
            .expect("the part already received can be read first"),
        7
    );
    assert_eq!(&buf[..7], b"partial");

    let err = reader
        .read(&mut buf)
        .expect_err("the error should propagate");
    assert!(
        err.to_string().contains("boom"),
        "the original message should remain but was {}",
        err
    );

    // The channel is closed by sending the error, so it is EOF from then on.
    assert_eq!(reader.read(&mut buf).expect("should be EOF"), 0);
}

/// When the sending side is dropped, it is EOF. EOF is `Ok(0)` no matter how many times it is
/// read (`read_to_end` does not keep spinning).
#[test]
fn reader_reports_eof_when_sender_dropped() {
    let mut reader = reader_over(Vec::new());
    let mut buf = [0u8; 8];

    assert_eq!(reader.read(&mut buf).expect("EOF"), 0);
    assert_eq!(reader.read(&mut buf).expect("EOF is safe to repeat"), 0);
}

// ─── spawn_streaming_download ─────────────────────────────────────────────────

/// Normal case: the response body is read to the end without gaps or duplicates (even when it
/// is split into multiple chunks).
#[test]
fn spawn_streaming_download_streams_whole_body() {
    // Use a size that surely makes the bounded channel (capacity 4) go around many times.
    let payload: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();

    let mut server = Server::new();
    let mock = server
        .mock("GET", "/file")
        .with_status(200)
        .with_body(payload.clone())
        .expect(1)
        .create();

    let request = new_client().get(format!("{}/file", server.url()));
    let mut reader = spawn_streaming_download(request, |r| async move { Ok::<_, AppError>(r) })
        .expect("it should open if it passes the check");

    let mut got = Vec::new();
    reader
        .read_to_end(&mut got)
        .expect("should be read to the end");

    assert_eq!(got.len(), payload.len());
    assert_eq!(got, payload);
    mock.assert();
}

/// The error returned by `check` (each cloud's own error formatting) surfaces **before the
/// reader is returned** (#1864).
///
/// **The key point is not waiting until `read`.** If it stayed deferred, `cross_fs_copy_items`
/// would finish `open_write`, and a 0-byte container would be left at the destination although
/// not a single byte could be carried.
#[test]
fn spawn_streaming_download_surfaces_check_error_before_returning_reader() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", "/missing")
        .with_status(404)
        .with_body("not found body")
        .create();

    let request = new_client().get(format!("{}/missing", server.url()));
    let err = spawn_streaming_download(request, |r| async move {
        Err::<reqwest::Response, _>(io::Error::other(format!(
            "Dropbox download failed: HTTP {}",
            r.status()
        )))
    })
    .err()
    .expect("the error of check should be conveyed before the reader is returned");
    assert!(
        err.to_string()
            .contains("Dropbox download failed: HTTP 404"),
        "the specific message should remain but was {}",
        err
    );
}

/// On the side where `check` returns an `AppError` (the three simple REST services), **the kind
/// is preserved** (#1864).
///
/// In the days when `io::Error::other(e.to_string())` was put in between, every `AppError`
/// turned into `AppError::Io` and the display became `error-io` ("I/O error occurred: …"), so
/// a failure that should be reported as "unsupported", like a Box web_link, could not be
/// reported.
#[test]
fn spawn_streaming_download_keeps_app_error_variant() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", "/bookmark")
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .create();

    let request = new_client().get(format!("{}/bookmark", server.url()));
    let err = spawn_streaming_download(request, |_r| async move {
        Err::<reqwest::Response, _>(AppError::Unsupported)
    })
    .err()
    .expect("it should be an error");
    assert!(
        matches!(err, AppError::Unsupported),
        "the kind of `AppError` should be preserved but was {:?}",
        err
    );
}

/// A failure of sending the request itself (unable to connect) also becomes an error before the
/// reader is returned. `check` is not called.
///
/// The destination is port 0 = a number that is always invalid as a connection target. There is
/// also the trick of binding a free port and dropping it right away, but then another process
/// could grab it in the gap between the drop and the connect (the connection would succeed by
/// chance and the test would turn red), so a number that nobody can listen on in the first place
/// is used.
#[test]
fn spawn_streaming_download_surfaces_request_error() {
    let called = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&called);

    let request = new_client().get("http://127.0.0.1:0/file");
    let err = spawn_streaming_download(request, move |r| {
        flag.store(true, Ordering::SeqCst);
        async move { Ok::<_, AppError>(r) }
    })
    .err()
    .expect("a refused connection should be an error");
    assert!(!err.to_string().is_empty());
    assert!(
        !called.load(Ordering::SeqCst),
        "check is not called if sending failed"
    );
}

/// If the reader is dropped midway, the download side stops too (it aborts on the failure of
/// `tx.send`).
///
/// **The observation point is the server side.** Merely checking with a mock server that "one
/// more can be streamed" would stay green even if it regressed to an implementation that ignores
/// the send failure and reads the body to the end (pointed out in the review of PR#1221). Here a
/// raw TCP server that keeps writing an endless body is set up, and the test asserts that **the
/// server's write fails because the client side cut the connection**. If it is not aborted, the
/// server can write up to the limit, and the test turns red.
#[test]
fn spawn_streaming_download_stops_downloading_when_reader_dropped() {
    let (port, outcome) = serve_endless_body();

    let mut reader = spawn_streaming_download(
        new_client().get(format!("http://127.0.0.1:{}/endless", port)),
        |r| async move { Ok::<_, AppError>(r) },
    )
    .expect("it should open if it passes the check");
    let mut head = [0u8; 16];
    assert!(
        reader.read(&mut head).expect("the head should be readable") > 0,
        "the stream must have started first"
    );

    drop(reader);

    match outcome
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("the server thread should return a result")
    {
        // Expected: the reader's drop → `tx.send` fails → the download is aborted → the
        // connection drops → the write fails.
        Err(_) => {}
        Ok(wrote) => panic!(
            "{} bytes kept being received even after the reader was dropped = the download has not stopped",
            wrote
        ),
    }
}

// ─── The idle limit of the download loop and the stall watch (#3184) ──────────

use crate::infrastructure::http_client::test_servers::Reply;
use crate::infrastructure::http_client::{cloud_api_client_with, cloud_transfer_client_with};
use crate::infrastructure::rest_cloud_test_support::{finish_within_guard, serve_blocking};
use std::io::Read;

const DOWNLOAD_IDLE: Duration = Duration::from_secs(1);

/// Starts a download of `url` with `client`, reads one byte, **stops reading for 2 s** (a consumer
/// that blocks on a slow destination write), and then reads the rest. Returns the bytes read.
fn read_with_a_pause(client: reqwest::Client, url: String) -> io::Result<usize> {
    let (mut reader, _) = spawn_streaming_download_sized_with_idle(
        client.get(url),
        |r| std::future::ready(Ok::<_, AppError>(r)),
        DOWNLOAD_IDLE,
    )
    .map_err(|e| io::Error::other(e.to_string()))?;
    let mut first = [0u8; 1];
    reader.read_exact(&mut first)?;
    std::thread::sleep(Duration::from_secs(2));
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest)?;
    Ok(1 + rest.len())
}

fn trickle() -> Reply {
    Reply::Trickle {
        len: 12,
        every: Duration::from_millis(100),
    }
}

/// A consumer that stops reading for longer than the idle limit must not fail a download that is
/// still receiving: the idle clock of the download loop runs only while it waits for the network.
#[test]
fn streamed_download_survives_a_consumer_slower_than_the_idle_limit() {
    let (_rt, url) = serve_blocking(trickle());
    let (result, _) = finish_within_guard(move || {
        read_with_a_pause(cloud_transfer_client_with(Duration::from_secs(5)), url)
            .map_err(|e| e.to_string())
    });
    assert_eq!(result, Ok(12));
}

/// The reason the downloads have a client of their own: with the API client's `read_timeout`,
/// reqwest counts the time until the consumer polls the next piece as silence, so the same
/// download fails. If a reqwest upgrade fixes that, this turns red and the transfer client can go.
#[test]
fn read_timeout_counts_a_slow_consumer() {
    let (_rt, url) = serve_blocking(trickle());
    let (result, _) = finish_within_guard(move || {
        read_with_a_pause(
            cloud_api_client_with(Duration::from_secs(5), Duration::from_secs(1)),
            url,
        )
        .map_err(|e| e.to_string())
    });
    assert!(
        result.is_err(),
        "the API client should have cut the download off: {result:?}"
    );
}

/// Without a `read_timeout` on the client, a server that never sends the response headers must
/// still end the download by the idle limit.
#[test]
fn streamed_download_fails_when_the_headers_never_come() {
    let (_rt, url) = serve_blocking(Reply::Silent);
    let (result, elapsed) = finish_within_guard(move || {
        spawn_streaming_download_sized_with_idle(
            cloud_transfer_client_with(Duration::from_secs(5)).get(url),
            |r| std::future::ready(Ok::<_, AppError>(r)),
            DOWNLOAD_IDLE,
        )
        .map(|_| ())
        .map_err(|e| match e {
            AppError::Io(e) => e.kind(),
            _ => io::ErrorKind::Other,
        })
    });
    assert_eq!(result, Err(io::ErrorKind::TimedOut));
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
}

/// Likewise for a body that stops in the middle: the read ends with `TimedOut`.
#[test]
fn streamed_download_fails_when_the_body_stops() {
    let (_rt, url) = serve_blocking(Reply::StallBody { status: 200 });
    let (result, elapsed) = finish_within_guard(move || {
        let (mut reader, _) = spawn_streaming_download_sized_with_idle(
            cloud_transfer_client_with(Duration::from_secs(5)).get(url),
            |r| std::future::ready(Ok::<_, AppError>(r)),
            DOWNLOAD_IDLE,
        )
        .map_err(|_| io::ErrorKind::Other)?;
        let mut all = Vec::new();
        reader.read_to_end(&mut all).map_err(|e| e.kind())
    });
    assert_eq!(result, Err(io::ErrorKind::TimedOut));
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
}

/// An error response whose body stops after the headers still ends the download: the response
/// check reads that body for the message (as the providers' checks do), and the read is bounded
/// by the idle limit like every other wait on the network.
#[test]
fn streamed_download_fails_when_an_error_body_stops() {
    let (_rt, url) = serve_blocking(Reply::StallBody { status: 500 });
    let (result, elapsed) = finish_within_guard(move || {
        spawn_streaming_download_sized_with_idle(
            cloud_transfer_client_with(Duration::from_secs(5)).get(url),
            |r| async move {
                if r.status().is_success() {
                    return Ok(r);
                }
                let message = r.text().await.unwrap_or_default();
                Err(AppError::Io(io::Error::other(message)))
            },
            DOWNLOAD_IDLE,
        )
        .map(|_| ())
        .map_err(|e| match e {
            AppError::Io(io) => io.kind(),
            _ => io::ErrorKind::Other,
        })
    });
    assert_eq!(result, Err(io::ErrorKind::TimedOut));
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
}

/// A future that never touches the clock is cut off after the idle limit.
#[tokio::test]
async fn fail_on_stall_cuts_off_a_future_that_makes_no_progress() {
    let clock = ProgressClock::new();
    let result = fail_on_stall(
        std::future::pending::<()>(),
        &clock,
        Duration::from_millis(300),
    )
    .await;
    assert_eq!(result, Err(StallTimedOut));
}

/// A wait for the source's data is not a stall (#3185): the clock that was told to wait lets a
/// future outlast the idle limit, while a clock that was merely touched does not.
#[tokio::test]
async fn fail_on_stall_does_not_count_a_wait_for_the_source() {
    let waiting = ProgressClock::new();
    waiting.wait_for_source();
    let result = fail_on_stall(
        tokio::time::sleep(Duration::from_millis(300)),
        &waiting,
        Duration::from_millis(100),
    )
    .await;
    assert_eq!(result, Ok(()));

    let touched = ProgressClock::new();
    touched.touch();
    let result = fail_on_stall(
        tokio::time::sleep(Duration::from_millis(300)),
        &touched,
        Duration::from_millis(100),
    )
    .await;
    assert_eq!(result, Err(StallTimedOut));
}

/// A future that keeps touching the clock may run for longer than the idle limit.
#[tokio::test]
async fn fail_on_stall_lets_a_future_that_keeps_progressing_finish() {
    let clock = ProgressClock::new();
    let ticker = clock.clone();
    let work = async move {
        for _ in 0..12 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            ticker.touch();
        }
        "done"
    };
    let result = fail_on_stall(work, &clock, Duration::from_millis(600)).await;
    assert_eq!(result, Ok("done"));
}

/// **Giving up in the same instant the headers are handed over still drops the request**
/// (#3079 / PR#3189 review P2).
///
/// The server answers the headers and then sends no body. `stop` sleeps on its first call, so
/// the headers arrive and the handshake succeeds while the caller is deciding to give up; the
/// caller then never takes the reader. A download thread that stopped watching the give-up
/// notice after the handshake would sit in `chunk()` with the connection open.
#[test]
fn giving_up_while_the_headers_are_handed_over_closes_the_connection() {
    use std::io::Read;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a local listener");
    let url = format!("http://{}/dl", listener.local_addr().unwrap());
    let (closed_tx, closed_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = [0u8; 4096];
        // The request (headers only, no body).
        let _ = stream.read(&mut buf);
        // Answer only after the caller's first wait slice has ended and it is inside `stop`.
        std::thread::sleep(Duration::from_millis(100));
        let _ = stream
            .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
            .and_then(|_| stream.flush());
        let closed = loop {
            match stream.read(&mut buf) {
                Ok(0) => break true,
                Ok(_) => continue,
                Err(e) => {
                    break !matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    );
                }
            }
        };
        let _ = closed_tx.send(closed);
    });

    let first_call = AtomicBool::new(true);
    let stop = || {
        if first_call.swap(false, Ordering::SeqCst) {
            // Long enough for the headers to arrive and the handshake to be sent.
            std::thread::sleep(Duration::from_millis(500));
        }
        Some(AppError::OperationCancelled)
    };
    let client = new_client();
    let result = spawn_streaming_download_sized_until(
        client.get(&url),
        |r: reqwest::Response| async move { Ok::<_, AppError>(r) },
        Duration::from_millis(1),
        &stop,
    );
    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "the caller gave up, so no reader is returned"
    );
    assert_eq!(
        closed_rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT),
        Ok(true),
        "the request whose headers were handed over must still be dropped"
    );
}
