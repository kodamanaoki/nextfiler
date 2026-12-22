//! Unit tests of [`transfer`](super).
//!
//! Transfers run on their own thread with their own runtime, so the tests are written
//! synchronously (not `#[tokio::test]`), the same as the `transfer` tests of S3 / WebDAV.

use super::*;
use crate::infrastructure::seafile_filesystem::client::SeafileEndpoint;
use mockito::{Matcher, Server};
use std::net::TcpListener;
use std::time::Duration;

fn client_for(host: &str, port: u16, token: Option<&str>) -> SeafileClient {
    SeafileClient::new(
        SeafileEndpoint {
            host: host.to_string(),
            port,
            secure: false,
        },
        token.map(str::to_string),
    )
    .unwrap()
}

fn mock_client(server: &Server, token: Option<&str>) -> SeafileClient {
    let url = url::Url::parse(&server.url()).unwrap();
    client_for(url.host_str().unwrap(), url.port().unwrap(), token)
}

fn start_writer(client: &SeafileClient, size_hint: Option<u64>) -> SeafileWriter {
    SeafileWriter::start(client, "r1", "/dir", "a b.txt", size_hint, None, None).unwrap()
}

/// The upload URL under `base`, used in the response of `upload-link`.
fn link_body(base: &str) -> String {
    format!("\"{base}/seafhttp/upload-api/tok\"")
}

// ─── Upload ───────────────────────────────────────────────────────────

/// `flush` POSTs the multipart to `?ret-json=1`. The form has `parent_dir` (the same value as when
/// the link was obtained), `replace=1` and `file` (filename = the name of the write destination,
/// and the body).
#[test]
fn test_writer_flush_posts_multipart_with_replace() {
    let mut server = Server::new();
    let link = server
        .mock("GET", "/api2/repos/r1/upload-link/")
        .match_query(Matcher::UrlEncoded("p".into(), "/dir".into()))
        .with_status(200)
        .with_body(link_body(&server.url()))
        .create();
    let post = server
        .mock("POST", "/seafhttp/upload-api/tok")
        .match_query(Matcher::UrlEncoded("ret-json".into(), "1".into()))
        .match_header(
            "content-type",
            Matcher::Regex("^multipart/form-data; boundary=".into()),
        )
        .match_body(Matcher::Regex(
            r#"(?s)name="parent_dir"\r\n\r\n/dir\r\n.*name="replace"\r\n\r\n1\r\n.*name="file"; filename="a b.txt".*hello world"#
                .into(),
        ))
        .with_status(200)
        .with_body(r#"[{"id":"x","name":"a b.txt","size":11}]"#)
        .expect(1)
        .create();

    let client = mock_client(&server, Some("tkn"));
    let mut writer = start_writer(&client, None);
    writer.write_all(b"hello ").unwrap();
    writer.write_all(b"world").unwrap();
    writer.flush().unwrap();

    link.assert();
    post.assert();
}

/// If the size is known it is sent with a length (not chunked).
#[test]
fn test_writer_with_size_hint_sends_content_length() {
    let mut server = Server::new();
    let _link = server
        .mock("GET", "/api2/repos/r1/upload-link/")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(link_body(&server.url()))
        .create();
    let post = server
        .mock("POST", "/seafhttp/upload-api/tok")
        .match_query(Matcher::Any)
        .match_header("content-length", Matcher::Regex(r"^\d+$".into()))
        .match_header("transfer-encoding", Matcher::Missing)
        .with_status(200)
        .with_body(r#"[{"id":"x","name":"a","size":3}]"#)
        .expect(1)
        .create();

    let client = mock_client(&server, Some("tkn"));
    let mut writer = start_writer(&client, Some(3));
    writer.write_all(b"abc").unwrap();
    writer.flush().unwrap();
    post.assert();
}

/// A 0-byte file can also be created (`flush` without writing anything).
#[test]
fn test_writer_empty_file_flush_succeeds() {
    let mut server = Server::new();
    let _link = server
        .mock("GET", "/api2/repos/r1/upload-link/")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(link_body(&server.url()))
        .create();
    let post = server
        .mock("POST", "/seafhttp/upload-api/tok")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"[{"id":"x","name":"a","size":0}]"#)
        .expect(1)
        .create();
    let client = mock_client(&server, Some("tkn"));
    let mut writer = start_writer(&client, Some(0));
    writer.flush().unwrap();
    post.assert();
}

/// A failure (such as the 403 of a read-only share) surfaces at `flush`.
#[test]
fn test_writer_flush_propagates_server_error() {
    let mut server = Server::new();
    let _link = server
        .mock("GET", "/api2/repos/r1/upload-link/")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(link_body(&server.url()))
        .create();
    let _post = server
        .mock("POST", "/seafhttp/upload-api/tok")
        .match_query(Matcher::Any)
        .with_status(403)
        .with_body(r#"{"error_msg":"Permission denied."}"#)
        .create();
    let client = mock_client(&server, Some("tkn"));
    let mut writer = start_writer(&client, None);
    // Even if the server responds first, it can show up as an error on the `write` side, so catch
    // either.
    let result = writer.write_all(b"x").and_then(|()| writer.flush());
    let err = result.expect_err("the 403 propagates");
    assert!(err.to_string().contains("403"), "{err}");
}

/// Even a 200 is treated as a failure unless it is a JSON array (something else is answering).
#[test]
fn test_writer_flush_rejects_non_array_success_body() {
    let mut server = Server::new();
    let _link = server
        .mock("GET", "/api2/repos/r1/upload-link/")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(link_body(&server.url()))
        .create();
    let _post = server
        .mock("POST", "/seafhttp/upload-api/tok")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body("<html>proxy</html>")
        .create();
    let client = mock_client(&server, Some("tkn"));
    let mut writer = start_writer(&client, None);
    writer.write_all(b"x").unwrap();
    let err = writer
        .flush()
        .expect_err("a 200 that is not an array is a failure");
    let expected =
        ErrorDetail::with_diagnostic("error-detail-server-response-invalid", "").to_string();
    let expected_key = expected.split(' ').next().unwrap();
    assert!(err.to_string().starts_with(expected_key), "{err}");
    assert!(err.to_string().contains("expected a JSON array"), "{err}");
}

/// If the upload link cannot be obtained (a 404 because the parent does not exist), `start` fails.
#[test]
fn test_writer_start_fails_when_upload_link_unavailable() {
    let mut server = Server::new();
    let _link = server
        .mock("GET", "/api2/repos/r1/upload-link/")
        .match_query(Matcher::Any)
        .with_status(404)
        .with_body(r#"{"error_msg":"Folder /dir/ not found."}"#)
        .create();
    let client = mock_client(&server, Some("tkn"));
    let err = SeafileWriter::start(&client, "r1", "/dir", "a", None, None, None)
        .err()
        .expect("it cannot be opened if the link cannot be obtained");
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
}

/// Measurement: the link already contains a token, so Authorization is not needed. The API token
/// is not sent to the link destination (it is attached to obtaining the `upload-link` but not to
/// the POST).
#[test]
fn test_upload_sends_no_authorization_to_link() {
    let mut server = Server::new();
    let link = server
        .mock("GET", "/api2/repos/r1/upload-link/")
        .match_query(Matcher::Any)
        .match_header("authorization", "Token tkn")
        .with_status(200)
        .with_body(link_body(&server.url()))
        .expect(1)
        .create();
    let post = server
        .mock("POST", "/seafhttp/upload-api/tok")
        .match_query(Matcher::Any)
        .match_header("authorization", Matcher::Missing)
        .with_status(200)
        .with_body(r#"[{"id":"x","name":"a","size":1}]"#)
        .expect(1)
        .create();
    let client = mock_client(&server, Some("tkn"));
    let mut writer = start_writer(&client, None);
    writer.write_all(b"x").unwrap();
    writer.flush().unwrap();
    link.assert();
    post.assert();
}

/// **If dropped without `flush`, nothing is committed** (the body is not closed normally).
///
/// The common layer drops the writer without `flush` on cancellation or a read failure. If the body
/// were closed here, the server would replace the existing file with the partial content as a
/// completed upload. With a raw TCP listener it observes that "the data arrived, but the
/// connection was closed with neither the chunked terminator (`0\r\n\r\n`) nor the closing
/// boundary of the multipart".
#[test]
fn test_writer_drop_without_flush_does_not_commit() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let upload_port = listener.local_addr().unwrap().port();
    let (seen_tx, seen_rx) = mpsc::channel::<()>();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut received = Vec::new();
        let mut buf = [0u8; 4096];
        let mut signalled = false;
        let ended_by_timeout = loop {
            match stream.read(&mut buf) {
                Ok(0) => break false,
                Ok(n) => {
                    received.extend_from_slice(&buf[..n]);
                    if !signalled && String::from_utf8_lossy(&received).contains("partial-data") {
                        signalled = true;
                        let _ = seen_tx.send(());
                    }
                }
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut =>
                {
                    break true;
                }
                // The peer cut the connection (RST and the like).
                Err(_) => break false,
            }
        };
        (received, ended_by_timeout)
    });

    let mut api = Server::new();
    let _link = api
        .mock("GET", "/api2/repos/r1/upload-link/")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(link_body(&format!("http://127.0.0.1:{upload_port}")))
        .create();
    let client = mock_client(&api, Some("tkn"));

    let mut writer = start_writer(&client, None);
    writer.write_all(b"partial-data").unwrap();
    seen_rx
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("the data should reach the server");
    drop(writer);

    let (received, ended_by_timeout) = handle.join().unwrap();
    assert!(
        !ended_by_timeout,
        "the connection should be closed by the drop, but the wait ran out without it being closed"
    );
    let text = String::from_utf8_lossy(&received);
    assert!(
        !text.ends_with("0\r\n\r\n"),
        "the chunked terminator must not be sent (it would commit): {text:?}"
    );
    assert!(
        !text.contains("--\r\n"),
        "the closing boundary of the multipart must not be sent: {text:?}"
    );
}

/// Nothing is committed even if dropped without ever writing (an empty file does not overwrite).
#[test]
fn test_writer_drop_without_any_write_posts_nothing_complete() {
    let mut server = Server::new();
    let _link = server
        .mock("GET", "/api2/repos/r1/upload-link/")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(link_body(&server.url()))
        .create();
    let post = server
        .mock("POST", "/seafhttp/upload-api/tok")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body("[]")
        .expect(0)
        .create();
    let client = mock_client(&server, Some("tkn"));
    let writer = start_writer(&client, None);
    drop(writer);
    // After giving the upload thread time to handle the abort, confirm that "there is no completed
    // POST".
    std::thread::sleep(Duration::from_millis(500));
    post.assert();
}

/// Cancellation aborts with an error that is not `Interrupted` and does not commit.
#[test]
fn test_cancel_aborts_without_interrupted_kind() {
    let mut server = Server::new();
    let _link = server
        .mock("GET", "/api2/repos/r1/upload-link/")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(link_body(&server.url()))
        .create();
    let client = mock_client(&server, Some("tkn"));
    let cancel = Arc::new(AtomicBool::new(true));
    let mut writer =
        SeafileWriter::start(&client, "r1", "/dir", "a", None, None, Some(cancel)).unwrap();
    let err = writer
        .write(b"x")
        .expect_err("an abort error on cancellation");
    assert_ne!(err.kind(), io::ErrorKind::Interrupted);
    assert!(err.to_string().contains("cancelled"), "{err}");
    let err = writer
        .write(b"x")
        .expect_err("a write after the abort fails");
    assert!(err.to_string().contains("cancelled"), "{err}");
}

/// The progress is reported as the cumulative number of bytes.
#[test]
fn test_write_reports_cumulative_progress() {
    let mut server = Server::new();
    let _link = server
        .mock("GET", "/api2/repos/r1/upload-link/")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(link_body(&server.url()))
        .create();
    let _post = server
        .mock("POST", "/seafhttp/upload-api/tok")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body("[]")
        .create();
    let client = mock_client(&server, Some("tkn"));
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = seen.clone();
    let mut writer = SeafileWriter::start(
        &client,
        "r1",
        "/dir",
        "a",
        None,
        Some(Arc::new(move |n| sink.lock().unwrap().push(n))),
        None,
    )
    .unwrap();
    writer.write_all(b"hello").unwrap();
    writer.write_all(b" world").unwrap();
    writer.flush().unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![5, 11]);
}

#[test]
fn test_flush_is_idempotent_and_write_after_flush_fails() {
    let mut server = Server::new();
    let _link = server
        .mock("GET", "/api2/repos/r1/upload-link/")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(link_body(&server.url()))
        .create();
    let _post = server
        .mock("POST", "/seafhttp/upload-api/tok")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body("[]")
        .create();
    let client = mock_client(&server, Some("tkn"));
    let mut writer = start_writer(&client, None);
    writer.flush().unwrap();
    writer.flush().unwrap();
    let err = writer
        .write(b"x")
        .expect_err("a write after the commit fails");
    assert!(err.to_string().contains("already finalized"), "{err}");
}

// ─── Download ─────────────────────────────────────────────────────────

/// The body can be read as a stream from the link. Authorization is not attached to the GET to the
/// link (it is attached to obtaining `download_link`).
#[test]
fn test_reader_streams_download_link_without_authorization() {
    let payload: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let mut server = Server::new();
    let link = server
        .mock("GET", "/api2/repos/r1/file/")
        .match_query(Matcher::UrlEncoded("p".into(), "/dir/a b.bin".into()))
        .match_header("authorization", "Token tkn")
        .with_status(200)
        .with_body(format!("\"{}/seafhttp/files/tok/a b.bin\"", server.url()))
        .expect(1)
        .create();
    let file = server
        .mock("GET", "/seafhttp/files/tok/a%20b.bin")
        .match_header("authorization", Matcher::Missing)
        .with_status(200)
        .with_body(payload.clone())
        .expect(1)
        .create();

    let client = mock_client(&server, Some("tkn"));
    let mut reader = open_reader(&client, "r1", "/dir/a b.bin").unwrap();
    let mut got = Vec::new();
    reader.read_to_end(&mut got).unwrap();
    assert_eq!(got, payload);
    link.assert();
    file.assert();
}

/// A failure at the link destination (such as a 403 for an expired link) surfaces before the reader
/// is returned.
#[test]
fn test_reader_surfaces_link_failure_before_returning_reader() {
    let mut server = Server::new();
    let _link = server
        .mock("GET", "/api2/repos/r1/file/")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(format!("\"{}/seafhttp/files/tok/x\"", server.url()))
        .create();
    let _file = server
        .mock("GET", "/seafhttp/files/tok/x")
        .with_status(403)
        .with_body("Access token not found")
        .create();
    let client = mock_client(&server, Some("tkn"));
    let err = open_reader(&client, "r1", "/x")
        .err()
        .expect("the 403 is conveyed before the reader is returned");
    assert!(matches!(err, AppError::Io(_)), "{err:?}");
    assert!(err.to_string().contains("403"), "{err}");
}

/// If the download link cannot be obtained (it does not exist / a folder: 404), `PathNotFound`.
#[test]
fn test_reader_missing_file_is_path_not_found() {
    let mut server = Server::new();
    let _link = server
        .mock("GET", "/api2/repos/r1/file/")
        .match_query(Matcher::Any)
        .with_status(404)
        .with_body(r#"{"error_msg":"File /x not found."}"#)
        .create();
    let client = mock_client(&server, Some("tkn"));
    let err = open_reader(&client, "r1", "/x").err().expect("404");
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
}

// ─── Timeouts of the transfers (#3185) ─────────────────────────────────
//
// Every client is built with connect = 5 s and idle (`read_timeout`) = 1 s against a loopback
// server.

use crate::infrastructure::http_client::test_servers::Reply;
use crate::infrastructure::rest_cloud_test_support::{finish_within_guard, serve_blocking};

/// A client against the loopback endpoint at `base` (`http://host:port`) with idle = 1 s.
fn timeout_client(base: &str) -> SeafileClient {
    let url = url::Url::parse(base).unwrap();
    SeafileClient::with_timeouts(
        SeafileEndpoint {
            host: url.host_str().unwrap().to_string(),
            port: url.port().unwrap(),
            secure: false,
        },
        Some("tkn".to_string()),
        Duration::from_secs(5),
        Duration::from_secs(1),
    )
    .unwrap()
}

fn uploaded() -> Reply {
    Reply::After {
        delay: Duration::ZERO,
        status: 200,
        body: "[]".to_string(),
    }
}

/// Starts the upload against `base` without the upload-link round trip.
fn timeout_writer(base: &str, len: u64) -> SeafileWriter {
    let client = timeout_client(base);
    let request = client
        .link_request(Method::POST, &format!("{base}/seafhttp/upload-api/tok"))
        .unwrap();
    SeafileWriter::start_upload(
        request,
        Some(len),
        client.idle_timeout(),
        "/dir".to_string(),
        "a.txt".to_string(),
        None,
        None,
    )
}

/// An upload that keeps sending for longer than the idle limit is not cut: before, the client's
/// `read_timeout` was a fixed deadline from the start of the send.
#[test]
fn seafile_upload_keeps_sending_past_the_idle_timeout() {
    let (_rt, url) = serve_blocking(uploaded());
    let chunk = vec![7u8; 4096];
    let (result, _) = finish_within_guard(move || {
        let mut writer = timeout_writer(&url, 6 * 4096);
        for _ in 0..6 {
            writer.write_all(&chunk)?;
            std::thread::sleep(Duration::from_millis(400));
        }
        writer.flush()
    });
    result.expect("an upload that keeps sending should not be cut");
}

/// A source that pauses longer than the idle limit does not fail the upload: the wait for the
/// writer's data is not counted as a stall.
#[test]
fn seafile_upload_waits_for_a_slow_source() {
    let (_rt, url) = serve_blocking(uploaded());
    let chunk = vec![7u8; 8192];
    let (result, _) = finish_within_guard(move || {
        let mut writer = timeout_writer(&url, 2 * 8192);
        writer.write_all(&chunk)?;
        std::thread::sleep(Duration::from_millis(1500));
        writer.write_all(&chunk)?;
        writer.flush()
    });
    result.expect("a slow source should be waited for");
}

/// A server that never answers fails the upload as `TimedOut` by the idle limit.
#[test]
fn seafile_upload_fails_when_the_server_stops_answering() {
    let (_rt, url) = serve_blocking(Reply::Silent);
    let (result, elapsed) = finish_within_guard(move || {
        let mut writer = timeout_writer(&url, 5);
        writer.write_all(b"hello")?;
        writer.flush()
    });
    let err = result.expect_err("a silent server should fail the upload");
    assert_eq!(err.kind(), io::ErrorKind::TimedOut, "got {err}");
    assert!(
        elapsed < Duration::from_secs(5),
        "it should end by the idle limit, took {elapsed:?}"
    );
}

/// A connection that stops taking the body fails the upload by the idle limit: once the socket
/// buffers are full the body is no longer pulled, and the writer's last hand-over starts the count.
/// The body is far larger than the buffers, so the stall comes in the middle of the body rather
/// than in the wait for the answer.
#[test]
fn seafile_upload_fails_when_the_connection_stops_taking_the_body() {
    const TOTAL: usize = 32 * 1024 * 1024;
    let (_rt, url) = serve_blocking(Reply::Deaf);
    let (result, elapsed) = finish_within_guard(move || {
        let chunk = vec![7u8; 64 * 1024];
        let mut writer = timeout_writer(&url, TOTAL as u64);
        let mut sent = 0;
        for _ in 0..TOTAL / chunk.len() {
            if let Err(e) = writer.write_all(&chunk) {
                return (sent, Err(e));
            }
            sent += chunk.len();
        }
        (sent, writer.flush())
    });
    let (sent, result) = result;
    assert!(
        sent < TOTAL,
        "the stall should come in the middle of the body, all {sent} bytes were taken"
    );
    let err = result.expect_err("a connection that takes no data should fail the upload");
    assert_eq!(err.kind(), io::ErrorKind::TimedOut, "got {err}");
    assert!(
        elapsed < Duration::from_secs(5),
        "it should end by the idle limit, took {elapsed:?}"
    );
}

/// An answer whose body keeps arriving for longer than the idle limit is read to its end (PR#3196
/// review): the answer is bounded per piece, not by the clock of the request's body. The trickled
/// body is not a JSON array, so the upload fails as an invalid response — but not as a timeout.
#[test]
fn seafile_upload_reads_an_answer_that_keeps_arriving() {
    let (_rt, url) = serve_blocking(Reply::Trickle {
        len: 15,
        every: Duration::from_millis(200),
    });
    let (result, _) = finish_within_guard(move || {
        let mut writer = timeout_writer(&url, 5);
        writer.write_all(b"hello")?;
        writer.flush()
    });
    let err = result.expect_err("a body of `x`s is not the expected JSON array");
    assert_ne!(
        err.kind(),
        io::ErrorKind::TimedOut,
        "an answer that keeps arriving should not time out: {err}"
    );
}

/// A successful answer cut short fails the upload, even when what arrived is a JSON array
/// (PR#3196 review): `[]` followed by a closed connection, with 8 bytes announced.
#[test]
fn seafile_upload_fails_when_a_successful_answer_is_cut_short() {
    let (_rt, url) = serve_blocking(Reply::ShortBody {
        status: 200,
        announced: 8,
        body: "[]".to_string(),
    });
    let (result, _) = finish_within_guard(move || {
        let mut writer = timeout_writer(&url, 5);
        writer.write_all(b"hello")?;
        writer.flush()
    });
    result.expect_err("an answer cut short should not count as an upload that succeeded");
}

/// An answer whose body stops in the middle fails the upload as `TimedOut` by the idle limit.
#[test]
fn seafile_upload_fails_when_the_answer_stops() {
    let (_rt, url) = serve_blocking(Reply::StallBody { status: 200 });
    let (result, elapsed) = finish_within_guard(move || {
        let mut writer = timeout_writer(&url, 5);
        writer.write_all(b"hello")?;
        writer.flush()
    });
    let err = result.expect_err("an answer that stops should fail the upload");
    assert_eq!(err.kind(), io::ErrorKind::TimedOut, "got {err}");
    assert!(
        elapsed < Duration::from_secs(5),
        "it should end by the idle limit, took {elapsed:?}"
    );
}

/// A consumer that pauses longer than the idle limit does not cut the download: the transfer
/// client has no `read_timeout` (which counts the consumer's pause as silence).
#[test]
fn seafile_download_survives_a_slow_consumer() {
    let (_rt, url) = serve_blocking(Reply::Trickle {
        len: 20,
        every: Duration::from_millis(20),
    });
    let (result, _) = finish_within_guard(move || {
        let client = timeout_client(&url);
        let request = client
            .link_request(Method::GET, &format!("{url}/seafhttp/files/tok/a.txt"))
            .map_err(|e| e.to_string())?;
        let mut reader = spawn_streaming_download(request, |response| async move {
            if response.status().is_success() {
                Ok(response)
            } else {
                Err(io::Error::other("unexpected status"))
            }
        })
        .map_err(|e| e.to_string())?;
        let mut first = [0u8; 1];
        reader.read_exact(&mut first).map_err(|e| e.to_string())?;
        std::thread::sleep(Duration::from_millis(1500));
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).map_err(|e| e.to_string())?;
        Ok::<usize, String>(1 + rest.len())
    });
    assert_eq!(result.expect("the slow consumer should be waited for"), 20);
}

// ─── The transfer link stays out of the error (#3486) ──────────────────────

/// Checks that the message names the cause and not the link (`tok` stands for its token).
fn assert_link_left_out(text: &str, base: &str) {
    assert!(!text.contains("/seafhttp/"), "{text}");
    assert!(!text.contains(base), "{text}");
    assert!(text.contains("connection closed"), "{text}");
}

#[test]
fn a_failed_upload_does_not_put_the_link_in_the_error() {
    let (_rt, base) = serve_blocking(Reply::Raw(Vec::new()));
    let url = base.clone();
    let (result, _) = finish_within_guard(move || {
        let mut writer = timeout_writer(&url, 5);
        writer.write_all(b"hello")?;
        writer.flush()
    });
    let error = result.expect_err("a dropped connection should fail the upload");
    assert_link_left_out(&error.to_string(), &base);
}

#[test]
fn a_failed_download_does_not_put_the_link_in_the_error() {
    let (_rt, base) = serve_blocking(Reply::Raw(Vec::new()));
    let mut server = Server::new();
    let _link = server
        .mock("GET", "/api2/repos/r1/file/")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(format!("\"{base}/seafhttp/files/tok/a.txt\""))
        .create();
    let Err(error) = open_reader(&mock_client(&server, Some("tkn")), "r1", "/a.txt") else {
        panic!("a dropped connection should fail the download");
    };
    assert_link_left_out(&error.to_string(), &base);
}
