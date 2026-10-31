//! Unit tests of [`transfer`](super).
//!
//! The upload runs on its own thread with its own runtime, so the tests are written synchronously
//! (not `#[tokio::test]`), the same as the `transfer` tests of WebDAV.

use super::*;
use crate::infrastructure::s3_filesystem::client::S3Endpoint;
use crate::infrastructure::s3_filesystem::sigv4::SigningCredentials;

/// A path-style client that points at the mock server.
fn mock_client(server: &mockito::Server) -> Arc<S3Client> {
    let url = url::Url::parse(&server.url()).unwrap();
    Arc::new(
        S3Client::new(
            S3Endpoint {
                host: url.host_str().unwrap().to_string(),
                port: url.port().unwrap(),
                secure: false,
                path_style: true,
            },
            SigningCredentials {
                access_key_id: "AKIAEXAMPLE".to_string(),
                secret_access_key: "secret".to_string(),
                region: "us-east-1".to_string(),
            },
        )
        .unwrap(),
    )
}

fn writer(client: Arc<S3Client>, part_size: usize) -> S3Writer {
    S3Writer::start(
        client,
        "b".to_string(),
        "k.bin".to_string(),
        part_size,
        None,
        None,
    )
}

// ─── How the part size is decided ────────────────────────────────────

#[test]
fn test_part_size_defaults_when_size_is_unknown() {
    assert_eq!(part_size_for(None), DEFAULT_PART_SIZE);
}

#[test]
fn test_part_size_is_at_least_the_s3_minimum() {
    // Even a small file does not go below the minimum part size (if it did, S3 would return
    // EntityTooSmall).
    assert!(part_size_for(Some(1)) >= MIN_PART_SIZE);
    assert!(part_size_for(Some(1024)) >= MIN_PART_SIZE);
}

/// **It does not hit the limit on the number of parts (10,000).** With a fixed 8 MiB it would top
/// out at 80 GiB, and the upload of a large file would fail with `TooManyParts`.
#[test]
fn test_part_size_scales_so_that_parts_fit_the_limit() {
    for size in [
        1_u64,
        100 * 1024 * 1024,
        80 * 1024 * 1024 * 1024,       // 80 GiB
        1024 * 1024 * 1024 * 1024,     // 1 TiB
        5 * 1024 * 1024 * 1024 * 1024, // 5 TiB (S3's maximum object size)
    ] {
        let part = part_size_for(Some(size)) as u64;
        let parts = size.div_ceil(part);
        assert!(
            parts <= MAX_PARTS,
            "size {size} needs {parts} parts of {part} bytes (limit {MAX_PARTS})"
        );
    }
}

// ─── Simple PUT ──────────────────────────────────────────────────────

/// A write that fits in the part size becomes a single `PutObject` (it does not start a multipart
/// upload).
#[test]
fn test_small_upload_uses_a_single_put() {
    let mut server = mockito::Server::new();
    let put = server
        .mock("PUT", "/b/k.bin")
        .match_query(mockito::Matcher::Missing)
        .match_body("hello world")
        .with_status(200)
        .expect(1)
        .create();
    // Pin that no multipart upload happened by "never called".
    let create = server
        .mock("POST", "/b/k.bin")
        .match_query(mockito::Matcher::UrlEncoded("uploads".into(), "".into()))
        .with_status(200)
        .expect(0)
        .create();

    let mut w = writer(mock_client(&server), 1024);
    w.write_all(b"hello world").unwrap();
    w.flush().unwrap();

    put.assert();
    create.assert();
}

/// **The object is created even for a 0-byte file.** If success were returned without sending
/// anything, copying an empty file would fail silently (the same type as #1080, hit on Dropbox).
#[test]
fn test_empty_upload_still_creates_the_object() {
    let mut server = mockito::Server::new();
    let put = server
        .mock("PUT", "/b/k.bin")
        .match_query(mockito::Matcher::Missing)
        .match_header("content-length", "0")
        .with_status(200)
        .expect(1)
        .create();

    let mut w = writer(mock_client(&server), 1024);
    w.flush().unwrap();

    put.assert();
}

/// A server-side error is first learned at `flush` (finalization). It must not be swallowed.
#[test]
fn test_flush_propagates_server_error() {
    let mut server = mockito::Server::new();
    let _m = server
        .mock("PUT", "/b/k.bin")
        .with_status(403)
        .with_body("<Error><Code>AccessDenied</Code><Message>nope</Message></Error>")
        .create();

    let mut w = writer(mock_client(&server), 1024);
    let _ = w.write(b"hello");
    let err = w.flush().expect_err("a 403 is propagated at finalization");
    assert!(err.to_string().contains("AccessDenied"), "got {err}");
}

// ─── Multipart ───────────────────────────────────────────────────────

/// Beyond the part size it switches to a multipart upload and goes through to completion.
#[test]
fn test_large_upload_switches_to_multipart() {
    let mut server = mockito::Server::new();
    let create = server
        .mock("POST", "/b/k.bin")
        .match_query(mockito::Matcher::UrlEncoded("uploads".into(), "".into()))
        .with_status(200)
        .with_body("<InitiateMultipartUploadResult><UploadId>UP1</UploadId></InitiateMultipartUploadResult>")
        .expect(1)
        .create();
    let part1 = server
        .mock("PUT", "/b/k.bin")
        .match_query(mockito::Matcher::AllOf(vec![
            mockito::Matcher::UrlEncoded("partNumber".into(), "1".into()),
            mockito::Matcher::UrlEncoded("uploadId".into(), "UP1".into()),
        ]))
        .with_status(200)
        .with_header("ETag", "\"e1\"")
        .expect(1)
        .create();
    let part2 = server
        .mock("PUT", "/b/k.bin")
        .match_query(mockito::Matcher::AllOf(vec![
            mockito::Matcher::UrlEncoded("partNumber".into(), "2".into()),
            mockito::Matcher::UrlEncoded("uploadId".into(), "UP1".into()),
        ]))
        .with_status(200)
        .with_header("ETag", "\"e2\"")
        .expect(1)
        .create();
    let part3 = server
        .mock("PUT", "/b/k.bin")
        .match_query(mockito::Matcher::AllOf(vec![
            mockito::Matcher::UrlEncoded("partNumber".into(), "3".into()),
            mockito::Matcher::UrlEncoded("uploadId".into(), "UP1".into()),
        ]))
        .with_status(200)
        .with_header("ETag", "\"e3\"")
        .expect(1)
        .create();
    // In the body of the completion request, the part numbers and ETags are in ascending order
    // (a different order gives InvalidPartOrder).
    let complete = server
        .mock("POST", "/b/k.bin")
        .match_query(mockito::Matcher::UrlEncoded("uploadId".into(), "UP1".into()))
        .match_body(mockito::Matcher::Regex(
            r"<Part><PartNumber>1</PartNumber><ETag>&quot;e1&quot;</ETag></Part><Part><PartNumber>2</PartNumber><ETag>&quot;e2&quot;</ETag></Part><Part><PartNumber>3</PartNumber><ETag>&quot;e3&quot;</ETag></Part>".to_string(),
        ))
        .with_status(200)
        .with_body("<CompleteMultipartUploadResult><ETag>\"final\"</ETag></CompleteMultipartUploadResult>")
        .expect(1)
        .create();

    // A part size of 8 bytes and a body of 20 bytes → 3 parts of 8 + 8 + a final 4.
    let mut w = writer(mock_client(&server), 8);
    w.write_all(&[b'x'; 20]).unwrap();
    w.flush().unwrap();

    create.assert();
    part1.assert();
    part2.assert();
    part3.assert();
    complete.assert();
}

/// If the final part is empty (the body is a multiple of the part size), a 0-byte part is not sent
/// (S3 does not accept a 0-byte part).
#[test]
fn test_multipart_does_not_send_an_empty_final_part() {
    let mut server = mockito::Server::new();
    let _create = server
        .mock("POST", "/b/k.bin")
        .match_query(mockito::Matcher::UrlEncoded("uploads".into(), "".into()))
        .with_status(200)
        .with_body("<InitiateMultipartUploadResult><UploadId>UP1</UploadId></InitiateMultipartUploadResult>")
        .create();
    let _part1 = server
        .mock("PUT", "/b/k.bin")
        .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
            "partNumber".into(),
            "1".into(),
        )]))
        .with_status(200)
        .with_header("ETag", "\"e1\"")
        .create();
    let part2 = server
        .mock("PUT", "/b/k.bin")
        .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
            "partNumber".into(),
            "2".into(),
        )]))
        .with_status(200)
        .with_header("ETag", "\"e2\"")
        .expect(1)
        .create();
    // The third **must not be sent** (because the remainder is 0 bytes).
    let part3 = server
        .mock("PUT", "/b/k.bin")
        .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
            "partNumber".into(),
            "3".into(),
        )]))
        .with_status(200)
        .with_header("ETag", "\"e3\"")
        .expect(0)
        .create();
    let _complete = server
        .mock("POST", "/b/k.bin")
        .match_query(mockito::Matcher::UrlEncoded(
            "uploadId".into(),
            "UP1".into(),
        ))
        .with_status(200)
        .with_body("<CompleteMultipartUploadResult/>")
        .create();

    // Write 16 bytes with a part size of 8 → exactly 2 parts of 8 + 8, and the remainder is 0
    // bytes.
    let mut w = writer(mock_client(&server), 8);
    w.write_all(&[b'x'; 16]).unwrap();
    w.flush().unwrap();

    part2.assert();
    part3.assert();
}

/// If the upload of a part fails, it **issues an abort request and leaves no fragment**.
#[test]
fn test_failed_part_aborts_the_multipart_upload() {
    let mut server = mockito::Server::new();
    let _create = server
        .mock("POST", "/b/k.bin")
        .match_query(mockito::Matcher::UrlEncoded("uploads".into(), "".into()))
        .with_status(200)
        .with_body("<InitiateMultipartUploadResult><UploadId>UP1</UploadId></InitiateMultipartUploadResult>")
        .create();
    let _part = server
        .mock("PUT", "/b/k.bin")
        .match_query(mockito::Matcher::Any)
        .with_status(500)
        .with_body("<Error><Code>InternalError</Code><Message>boom</Message></Error>")
        .create();
    let abort = server
        .mock("DELETE", "/b/k.bin")
        .match_query(mockito::Matcher::UrlEncoded(
            "uploadId".into(),
            "UP1".into(),
        ))
        .with_status(204)
        .expect(1)
        .create();

    let mut w = writer(mock_client(&server), 8);
    // The failure surfaces at either write or flush (depending on the timing of the sending).
    let result = w.write_all(&[b'x'; 20]).and_then(|_| w.flush());
    let err = result.expect_err("a failed part is a failed upload");
    assert!(err.to_string().contains("InternalError"), "got {err}");

    abort.assert();
}

// ─── Cancel and state transitions ────────────────────────────────────

#[test]
fn test_cancel_aborts_without_interrupted_kind() {
    let server = mockito::Server::new();
    let mut w = writer(mock_client(&server), 1024);
    w.cancel = Some(Arc::new(AtomicBool::new(true)));

    let err = w.write(b"x").expect_err("an abort error on cancel");
    // Do not use Interrupted, which `write_all` would retry.
    assert_ne!(err.kind(), io::ErrorKind::Interrupted);
    assert!(err.to_string().contains("cancelled"), "got {err}");
}

// ─── A writer dropped without flush ──────────────────────────────────

/// **A writer dropped without ever being written to creates nothing.**
///
/// After creating a writer, the common layer returns without calling `flush()` on a cancel or a
/// read failure. If it finalized here, S3's unconditional overwrite would make **the existing
/// destination 0 bytes** (the same type as #1080).
#[test]
fn test_unused_writer_dropped_without_flush_uploads_nothing() {
    let mut server = mockito::Server::new();
    let put = server
        .mock("PUT", "/b/k.bin")
        .with_status(200)
        .expect(0)
        .create();

    {
        let _w = writer(mock_client(&server), 1024);
    } // dropped here

    // If the upload thread were to send, it would have sent by now.
    std::thread::sleep(std::time::Duration::from_millis(300));
    put.assert();
}

/// **A writer dropped after being partly written is not finalized either.** It does not overwrite
/// the existing one with partial data.
#[test]
fn test_partially_written_writer_dropped_without_flush_uploads_nothing() {
    let mut server = mockito::Server::new();
    let put = server
        .mock("PUT", "/b/k.bin")
        .with_status(200)
        .expect(0)
        .create();

    {
        let mut w = writer(mock_client(&server), 1024);
        w.write_all(b"partial").unwrap();
    } // dropped without flush

    std::thread::sleep(std::time::Duration::from_millis(300));
    put.assert();
}

/// If dropped after a multipart upload was started, it **issues an abort request and leaves no
/// fragment**.
#[test]
fn test_multipart_dropped_without_flush_is_aborted() {
    let mut server = mockito::Server::new();
    let _create = server
        .mock("POST", "/b/k.bin")
        .match_query(mockito::Matcher::UrlEncoded("uploads".into(), "".into()))
        .with_status(200)
        .with_body("<InitiateMultipartUploadResult><UploadId>UP1</UploadId></InitiateMultipartUploadResult>")
        .create();
    let _part = server
        .mock("PUT", "/b/k.bin")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_header("ETag", "\"e1\"")
        .create();
    // The completion must not be sent.
    let complete = server
        .mock("POST", "/b/k.bin")
        .match_query(mockito::Matcher::UrlEncoded(
            "uploadId".into(),
            "UP1".into(),
        ))
        .with_status(200)
        .expect(0)
        .create();
    let abort = server
        .mock("DELETE", "/b/k.bin")
        .match_query(mockito::Matcher::UrlEncoded(
            "uploadId".into(),
            "UP1".into(),
        ))
        .with_status(204)
        .expect(1)
        .create();

    {
        // 20 bytes with a part size of 8 bytes → a multipart upload starts.
        let mut w = writer(mock_client(&server), 8);
        w.write_all(&[b'x'; 20]).unwrap();
    } // dropped without flush

    std::thread::sleep(std::time::Duration::from_millis(500));
    complete.assert();
    abort.assert();
}

#[test]
fn test_write_after_flush_errors() {
    let mut server = mockito::Server::new();
    let _m = server.mock("PUT", "/b/k.bin").with_status(200).create();

    let mut w = writer(mock_client(&server), 1024);
    w.flush().unwrap();
    let err = w.write(b"x").expect_err("a write after finalization fails");
    assert!(err.to_string().contains("already finalized"), "got {err}");
}

#[test]
fn test_flush_is_idempotent() {
    let mut server = mockito::Server::new();
    let put = server
        .mock("PUT", "/b/k.bin")
        .with_status(200)
        .expect(1)
        .create();

    let mut w = writer(mock_client(&server), 1024);
    w.write_all(b"hi").unwrap();
    w.flush().unwrap();
    // The second time it is already finalized, so nothing is sent (re-finalizing from drop is the
    // same).
    w.flush().unwrap();

    put.assert();
}

#[test]
fn test_progress_reports_cumulative_bytes() {
    let mut server = mockito::Server::new();
    let _m = server.mock("PUT", "/b/k.bin").with_status(200).create();

    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = seen.clone();
    let mut w = S3Writer::start(
        mock_client(&server),
        "b".to_string(),
        "k.bin".to_string(),
        1024,
        Some(Arc::new(move |n| sink.lock().unwrap().push(n))),
        None,
    );
    w.write_all(b"hello").unwrap();
    w.write_all(b" world").unwrap();
    w.flush().unwrap();

    assert_eq!(*seen.lock().unwrap(), vec![5, 11]);
}

// ─── Download ────────────────────────────────────────────────────────

#[test]
fn test_open_read_streams_the_body() {
    let mut server = mockito::Server::new();
    let _m = server
        .mock("GET", "/b/k.bin")
        .with_status(200)
        .with_body("payload")
        .create();

    let client = mock_client(&server);
    let mut reader = open_read(
        client.get_object_request("b", "k.bin").unwrap(),
        "GET /b/k.bin".to_string(),
    )
    .expect("a 200 should open");
    let mut body = String::new();
    reader.read_to_string(&mut body).unwrap();
    assert_eq!(body, "payload");
}

/// An error response **does not let the body be read as content**. If it did, S3's error XML would
/// become the file's content as it is. The failure comes out **before the reader is returned**
/// (#1864).
#[test]
fn test_open_read_surfaces_error_instead_of_body() {
    let mut server = mockito::Server::new();
    let _m = server
        .mock("GET", "/b/k.bin")
        .with_status(404)
        .with_body("<Error><Code>NoSuchKey</Code><Message>missing</Message></Error>")
        .create();

    let client = mock_client(&server);
    let err = open_read(
        client.get_object_request("b", "k.bin").unwrap(),
        "GET /b/k.bin".to_string(),
    )
    .err()
    .expect("a 404 is reported as a failure");
    // This is the side that builds the `io::Error`, so it lands in `AppError::Io` (the kind and
    // the `ErrorKind` are preserved up to here).
    let AppError::Io(io_err) = &err else {
        panic!("expected AppError::Io, got {err:?}");
    };
    assert_eq!(io_err.kind(), io::ErrorKind::NotFound);
}
