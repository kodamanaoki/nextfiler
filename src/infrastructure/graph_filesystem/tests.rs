//! Tests of the transfer layer shared by the Graph twins (the dispatch of `open_write`,
//! [`writer`] and [`download`]) (#891).
//!
//! They are verified through [`TestProvider`], a minimal implementation of [`GraphProvider`].
//! The actual providers of OneDrive / SharePoint involve path parsing (moving `Documents` to the
//! url_prefix side, the pipe form `site|drive|path`, etc.), so the expected URLs would get
//! dragged along by provider-specific circumstances. What is to be verified here is **the
//! provider-independent transfer layer**, so it is wired directly to a provider that returns
//! `item_path` as it is.
//!
//! The HTTP specification of a single chunk (the boundary calculation of Content-Range, 5xx
//! retries, immediate failure on 4xx) belongs to the tests (#700) of
//! [`crate::infrastructure::chunk_uploader::GraphApiChunkStrategy`] on the `chunk_uploader`
//! side. These look at the **connection** of writer → background task → HTTP.
//!
//! Note: `open_write` / `open_read` use `block_on_async` internally, so calling them inside a
//! `#[tokio::test]` hangs through double driving of the runtime. Write them as a synchronous
//! `#[test]` + a synchronous `Server::new()` (measured in #705).

use super::*;
use crate::domain::file_system::VecSink;
use crate::infrastructure::upload_config::SESSION_CHUNK_SIZE;
use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
use mockito::{Matcher, Server};
use std::io::{Read, Write};

// ─── Minimal provider ─────────────────────────────────────────────────────

/// A minimal [`GraphProvider`] that treats `item_path` as the path string itself.
///
/// content_root is `{base_url}/drives/testdrive`, so the URLs built by the transfer layer take a
/// form that can be followed at a glance, like `/drives/testdrive/root:/{item_path}:/content`.
struct TestProvider;

const TEST_TOKEN: &str = "test_token";

impl GraphProvider for TestProvider {
    type Ctx = String;

    const SERVICE_NAME: &'static str = "TestGraph";

    fn make_error(msg: crate::domain::error::ErrorDetail) -> AppError {
        AppError::InternalError(msg)
    }

    fn should_refresh_on_unauthorized() -> bool {
        false
    }

    fn is_sharing_url(_url: &str) -> bool {
        false
    }

    async fn resolve_context_impl(
        &self,
        _fs: &GraphFileSystem<Self>,
        path: &Path,
        _token: Option<&str>,
    ) -> Result<Self::Ctx, AppError> {
        Ok(path.to_string_lossy().into_owned())
    }

    fn item_path(ctx: &Self::Ctx) -> &str {
        ctx
    }

    fn content_root(fs: &GraphFileSystem<Self>, _ctx: &Self::Ctx) -> String {
        format!("{}/drives/testdrive", fs.base_url)
    }

    fn build_result_path(_ctx: &Self::Ctx, item_path: &str) -> PathBuf {
        PathBuf::from(item_path)
    }

    async fn dest_parent_reference(
        _fs: &GraphFileSystem<Self>,
        _src_ctx: &Self::Ctx,
        _dest_ctx: &Self::Ctx,
    ) -> Result<serde_json::Value, AppError> {
        // It is only put in the request body of the copy (used by the tests of #1387). Move is
        // not verified.
        Ok(serde_json::json!({ "parentReference": { "path": "dst" } }))
    }

    async fn list_sharing_url(
        _fs: &GraphFileSystem<Self>,
        _url: &str,
        _token: &str,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FileItem>, AppError> {
        unreachable!("TestProvider does not verify sharing links")
    }
}

fn test_fs(base_url: &str) -> GraphFileSystem<TestProvider> {
    let auth_service = auth_service_with_token(TEST_TOKEN, crate::domain::auth::ServiceType::Box);
    GraphFileSystem::with_provider(auth_service, TestProvider).with_base_url(base_url)
}

/// The path to be transferred. `item_path` goes into the URL as it is.
fn target() -> PathBuf {
    PathBuf::from("folder/a.txt")
}

const CONTENT_PATH: &str = "/drives/testdrive/root:/folder/a.txt:/content";
const SESSION_PATH: &str = "/drives/testdrive/root:/folder/a.txt:/createUploadSession";

// ─── open_write: dispatch at the 4 MB threshold ───────────────────────────

/// Exactly 4 MB (`SIMPLE_UPLOAD_LIMIT`) goes to the single-PUT side. If the check slipped to
/// `>=`, a needless upload session would be opened, so it is pinned at the boundary value.
#[test]
fn open_write_uses_simple_put_at_threshold() {
    let mut server = Server::new();
    let no_session = server.mock("POST", SESSION_PATH).expect(0).create();
    let put = server
        .mock("PUT", CONTENT_PATH)
        .match_header("authorization", &format!("Bearer {}", TEST_TOKEN) as &str)
        .match_body(Matcher::Exact("hello".to_string()))
        .with_status(201)
        .expect(1)
        .create();

    let fs = test_fs(&server.url());
    let mut writer = fs
        .open_write(&target(), Some(SIMPLE_UPLOAD_LIMIT as u64), None, None)
        .expect("exactly 4 MB should open on the single-PUT route");
    writer.write_all(b"hello").unwrap();
    writer.flush().expect("the PUT should complete on flush");

    put.assert();
    no_session.assert();
}

/// Over 4 MB uses an upload session. The creation request is sent to the URL with `:/content`
/// rewritten to `:/createUploadSession`, carrying `conflictBehavior: replace`.
#[test]
fn open_write_uses_upload_session_above_threshold() {
    let mut server = Server::new();
    let base = server.url();
    let session = server
        .mock("POST", SESSION_PATH)
        .match_header("authorization", &format!("Bearer {}", TEST_TOKEN) as &str)
        .match_body(Matcher::Json(serde_json::json!({
            "item": { "@microsoft.graph.conflictBehavior": "replace" }
        })))
        .with_status(200)
        .with_body(format!(r#"{{"uploadUrl": "{}/session"}}"#, base))
        .expect(1)
        .create();
    let no_put = server.mock("PUT", CONTENT_PATH).expect(0).create();

    let fs = test_fs(&base);
    let mut writer = fs
        .open_write(&target(), Some(SIMPLE_UPLOAD_LIMIT as u64 + 1), None, None)
        .expect("over 4 MB should open on the upload-session route");
    // Close without writing anything. The session is opened but not a single byte has been
    // sent, so the upload is not complete, i.e. flush returns a failure (#1553).
    // Returning success would falsely claim "it was written" (there is no file on the server).
    writer
        .flush()
        .expect_err("success must not be returned if not a single byte was sent");

    session.assert();
    no_put.assert();
}

/// An unknown size (`size_hint = None`) falls to the "might exceed 4 MB" side and uses an upload
/// session. If it fell to the single PUT, a large file would always fail.
#[test]
fn open_write_uses_upload_session_when_size_is_unknown() {
    let mut server = Server::new();
    let base = server.url();
    let session = server
        .mock("POST", SESSION_PATH)
        .with_status(200)
        .with_body(format!(r#"{{"uploadUrl": "{}/session"}}"#, base))
        .expect(1)
        .create();

    let fs = test_fs(&base);
    let mut writer = fs
        .open_write(&target(), None, None, None)
        .expect("it should open even with an unknown size");
    // What is to be seen here is the choice of route (that a POST is sent). The content is empty,
    // so flush itself fails (the same reason as the test above, #1553).
    let _ = writer.flush();

    session.assert();
}

/// Content cannot be written to the drive root itself. It becomes an error before any HTTP is
/// sent.
///
/// The point is to make `size_hint` `None` (i.e. the upload-session branch). The single-PUT
/// branch does not send HTTP at open time in the first place, so with `Some(1)` the 0-call
/// assertion would pass even without the guard and would verify nothing about "stopped before
/// sending".
#[test]
fn open_write_rejects_drive_root_before_any_request() {
    let mut server = Server::new();
    let no_request = server.mock("POST", Matcher::Any).expect(0).create();
    let no_put = server.mock("PUT", Matcher::Any).expect(0).create();

    let fs = test_fs(&server.url());
    let result = fs.open_write(Path::new(""), None, None, None);

    assert!(result.is_err(), "open_write to the drive root should fail");
    no_request.assert();
    no_put.assert();
}

/// If creating the upload session fails, `open_write` fails on the spot. If a writer were
/// returned, the writing side would keep sending chunks that have nowhere to go.
#[test]
fn open_write_propagates_upload_session_failure() {
    let mut server = Server::new();
    let _session = server
        .mock("POST", SESSION_PATH)
        .with_status(403)
        .with_body("accessDenied")
        .create();

    let fs = test_fs(&server.url());
    let result = fs.open_write(&target(), None, None, None);

    // `Box<dyn Write + Send>` does not implement Debug, so `expect_err` cannot be used.
    let Err(err) = result else {
        panic!("a session creation failure should be a failure of open_write");
    };
    assert!(
        err.to_string().contains("accessDenied"),
        "the response body of the server should be in the error: {}",
        err
    );
}

// ─── GraphWriter: single-PUT mode ─────────────────────────────────────────

/// Multiple `write()` calls accumulate in the buffer and are sent just once by `flush()`.
#[test]
fn simple_put_writer_buffers_writes_and_sends_once_on_flush() {
    let mut server = Server::new();
    let put = server
        .mock("PUT", CONTENT_PATH)
        .match_body(Matcher::Exact("hello world".to_string()))
        .with_status(201)
        .expect(1)
        .create();

    let fs = test_fs(&server.url());
    let mut writer = fs.open_write(&target(), Some(11), None, None).unwrap();
    writer.write_all(b"hello ").unwrap();
    writer.write_all(b"world").unwrap();
    writer.flush().unwrap();

    put.assert();
}

/// From the second time on, `flush()` sends nothing and returns `Ok` immediately (it is called
/// twice by the drop of a `BufWriter` and the like).
#[test]
fn simple_put_writer_flush_is_idempotent() {
    let mut server = Server::new();
    let put = server
        .mock("PUT", CONTENT_PATH)
        .with_status(201)
        .expect(1)
        .create();

    let fs = test_fs(&server.url());
    let mut writer = fs.open_write(&target(), Some(5), None, None).unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();
    writer.flush().expect("the second flush should return Ok");

    put.assert(); // sent exactly once
}

/// A `write()` after `flush()` has no send route, so it is `BrokenPipe`.
/// If it silently returned `Ok`, the bytes that were supposed to be written would vanish.
#[test]
fn simple_put_writer_rejects_write_after_flush() {
    let mut server = Server::new();
    let _put = server.mock("PUT", CONTENT_PATH).with_status(201).create();

    let fs = test_fs(&server.url());
    let mut writer = fs.open_write(&target(), Some(5), None, None).unwrap();
    writer.write_all(b"hello").unwrap();
    writer.flush().unwrap();

    let err = writer
        .write(b"more")
        .expect_err("a write after flush should fail");
    assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
}

/// If the PUT fails, `flush()` becomes an error and the response body is conveyed.
#[test]
fn simple_put_writer_propagates_http_failure_on_flush() {
    let mut server = Server::new();
    let _put = server
        .mock("PUT", CONTENT_PATH)
        .with_status(500)
        .with_body("quotaExceeded")
        .create();

    let fs = test_fs(&server.url());
    let mut writer = fs.open_write(&target(), Some(5), None, None).unwrap();
    writer.write_all(b"hello").unwrap();

    let err = writer
        .flush()
        .expect_err("a PUT failure should be a failure of flush");
    assert!(
        err.to_string().contains("quotaExceeded"),
        "the response body of the server should be in the error: {}",
        err
    );
}

// ─── GraphWriter: upload-session mode ─────────────────────────────────────

/// Opens a session and returns a writer whose `uploadUrl` is `{server}/session`.
///
/// If `size_hint` is 4 MB or less, `open_write` **dispatches to the single-PUT side**. If a
/// "session test" were written without noticing that, it would go green while actually
/// passing through a different route. The premise is asserted here to stop the mix-up.
fn open_session_writer(
    server: &mut Server,
    fs: &GraphFileSystem<TestProvider>,
    size_hint: Option<u64>,
) -> Box<dyn Write + Send> {
    assert!(
        size_hint.is_none_or(|s| s as usize > SIMPLE_UPLOAD_LIMIT),
        "with this size_hint a single PUT is chosen instead of an upload session"
    );
    let base = server.url();
    server
        .mock("POST", SESSION_PATH)
        .with_status(200)
        .with_body(format!(r#"{{"uploadUrl": "{}/session"}}"#, base))
        .create();
    fs.open_write(&target(), size_hint, None, None)
        .expect("the upload session should open")
}

/// A write that spans `SESSION_CHUNK_SIZE` is split exactly at the boundary, and the remainder
/// is sent by `flush()`. The `Content-Range` of each chunk is awaited by an individual mock, so
/// if the boundary is off, the corresponding mock is not called and `assert()` fails.
#[test]
fn upload_session_splits_at_chunk_boundary_and_flushes_remainder() {
    // To get onto the session route it must exceed `SIMPLE_UPLOAD_LIMIT` (4 MB).
    // `SESSION_CHUNK_SIZE` is 1.25 MiB, so the minimum is 4 full chunks
    // (3 chunks = 3.75 MiB would be dispatched to the single-PUT side).
    const FULL_CHUNKS: usize = 4;
    const REMAINDER: usize = 100;
    let total = SESSION_CHUNK_SIZE * FULL_CHUNKS + REMAINDER;
    assert!(total > SIMPLE_UPLOAD_LIMIT, "premise of the session route");

    let mut server = Server::new();
    let chunk_range =
        |offset: usize, len: usize| format!("bytes {}-{}/{}", offset, offset + len - 1, total);
    let mut chunk_mocks: Vec<mockito::Mock> = (0..FULL_CHUNKS)
        .map(|i| {
            server
                .mock("PUT", "/session")
                .match_header(
                    "Content-Range",
                    chunk_range(i * SESSION_CHUNK_SIZE, SESSION_CHUNK_SIZE).as_str(),
                )
                .with_status(202)
                .expect(1)
                .create()
        })
        .collect();
    // The remainder is the final chunk sent by `flush()`.
    chunk_mocks.push(
        server
            .mock("PUT", "/session")
            .match_header(
                "Content-Range",
                chunk_range(SESSION_CHUNK_SIZE * FULL_CHUNKS, REMAINDER).as_str(),
            )
            .with_status(201)
            .expect(1)
            .create(),
    );

    let fs = test_fs(&server.url());
    let mut writer = open_session_writer(&mut server, &fs, Some(total as u64));
    writer.write_all(&vec![b'x'; total]).unwrap();
    writer.flush().unwrap();

    for mock in &chunk_mocks {
        mock.assert();
    }
}

/// If less than `SESSION_CHUNK_SIZE` is written with the size still unknown, just one chunk is
/// sent by `flush()`, and since it is the final chunk the total size is settled as
/// `offset + len` (it is not left as `*`).
#[test]
fn upload_session_finalizes_total_size_when_size_is_unknown() {
    let mut server = Server::new();
    let chunk = server
        .mock("PUT", "/session")
        .match_header("Content-Range", "bytes 0-99/100")
        .with_status(201)
        .expect(1)
        .create();

    let fs = test_fs(&server.url());
    let mut writer = open_session_writer(&mut server, &fs, None);
    writer.write_all(&[b'x'; 100]).unwrap();
    writer.flush().unwrap();

    chunk.assert();
}

/// When driven with a known size × a multiple × `write_all` in the same 8 KiB steps as the
/// real app, the 4 chunks are sent in order and exactly at the boundaries (mocking the
/// conditions that reproduce on a real machine).
///
/// To resemble the real server, the intermediate chunks return 202 Accepted and only the final
/// chunk returns 201 Created. If an unexpected `Content-Range` is sent, no mock matches and
/// mockito returns 501, so it also verifies that "no extra chunk was sent".
#[test]
fn upload_session_sends_exact_chunks_when_driven_in_small_writes() {
    const CHUNKS: usize = 4;
    const WRITE_UNIT: usize = 8192; // the same step as the copy loop of job_manager
    let total = SESSION_CHUNK_SIZE * CHUNKS;

    let mut server = Server::new();
    let mocks: Vec<mockito::Mock> = (0..CHUNKS)
        .map(|i| {
            let offset = i * SESSION_CHUNK_SIZE;
            server
                .mock("PUT", "/session")
                .match_header(
                    "Content-Range",
                    format!(
                        "bytes {}-{}/{}",
                        offset,
                        offset + SESSION_CHUNK_SIZE - 1,
                        total
                    )
                    .as_str(),
                )
                .with_status(if i + 1 == CHUNKS { 201 } else { 202 })
                .expect(1)
                .create()
        })
        .collect();

    let fs = test_fs(&server.url());
    let mut writer = open_session_writer(&mut server, &fs, Some(total as u64));
    let unit = vec![b'x'; WRITE_UNIT];
    for _ in 0..(total / WRITE_UNIT) {
        writer.write_all(&unit).unwrap();
    }
    writer.flush().unwrap();

    for mock in &mocks {
        mock.assert();
    }
}

/// Even with an unknown size × a write amount that is a multiple of `SESSION_CHUNK_SIZE`, the
/// total size is settled by the final chunk (preventing a regression of #1553).
///
/// The old implementation inferred the end from the channel being disconnected, so for a
/// multiple, the writer still held the Sender at the moment it sent the final chunk, the peek
/// always returned `Empty`, and `is_last` became false **deterministically** (i.e. the total
/// size was sent still as `*`).
#[test]
fn upload_session_finalizes_total_size_on_exact_chunk_multiple() {
    const CHUNKS: usize = 2;
    let total = SESSION_CHUNK_SIZE * CHUNKS;

    let mut server = Server::new();
    // The intermediate chunk does not yet know the total size, so it is `*`.
    let first = server
        .mock("PUT", "/session")
        .match_header(
            "Content-Range",
            format!("bytes 0-{}/*", SESSION_CHUNK_SIZE - 1).as_str(),
        )
        .with_status(202)
        .expect(1)
        .create();
    // The final chunk settles the total size as offset + len.
    let last = server
        .mock("PUT", "/session")
        .match_header(
            "Content-Range",
            format!("bytes {}-{}/{}", SESSION_CHUNK_SIZE, total - 1, total).as_str(),
        )
        .with_status(201)
        .expect(1)
        .create();

    let fs = test_fs(&server.url());
    let mut writer = open_session_writer(&mut server, &fs, None);
    writer.write_all(&vec![b'x'; total]).unwrap();
    writer.flush().unwrap();

    first.assert();
    last.assert();
}

/// If sending a chunk fails, it is conveyed to the writing side. The background task breaks and
/// the ACK channel closes, so the ACK wait of `write()` returns with an error.
#[test]
fn upload_session_propagates_chunk_failure_to_writer() {
    let mut server = Server::new();
    let _chunk = server
        .mock("PUT", "/session")
        .with_status(400)
        .with_body("invalidRange")
        .create();

    let fs = test_fs(&server.url());
    let mut writer = open_session_writer(&mut server, &fs, None);

    // It is sent the moment one chunk's worth has been written, and the failure is returned at
    // that ACK wait. In case write becomes Ok because of a mix-up in the send timing, the
    // judgment includes flush.
    let result = writer
        .write_all(&vec![b'x'; SESSION_CHUNK_SIZE])
        .and_then(|()| writer.flush());

    assert!(
        result.is_err(),
        "a chunk send failure should be conveyed to the writing side"
    );
}

// ─── download: open_read ──────────────────────────────────────────────────

/// An ordinary file is fetched from `…/root:/{item_path}:/content`, and the body can be read as
/// it is.
#[test]
fn open_read_streams_content_from_item_url() {
    let mut server = Server::new();
    let get = server
        .mock("GET", CONTENT_PATH)
        .match_header("authorization", &format!("Bearer {}", TEST_TOKEN) as &str)
        .with_status(200)
        .with_body("downloaded bytes")
        .expect(1)
        .create();

    let fs = test_fs(&server.url());
    let mut reader = fs.open_read(&target()).unwrap();
    let mut body = String::new();
    reader.read_to_string(&mut body).unwrap();

    assert_eq!(body, "downloaded bytes");
    get.assert();
}

/// The drive root (`item_path` is empty) uses `root/content` rather than `root:/…:/content`.
/// If the empty item_path were filled in as it is, it would give the invalid URL
/// `root:/:/content`.
#[test]
fn open_read_uses_root_content_at_drive_root() {
    let mut server = Server::new();
    let get = server
        .mock("GET", "/drives/testdrive/root/content")
        .with_status(200)
        .with_body("root content")
        .expect(1)
        .create();

    let fs = test_fs(&server.url());
    let mut reader = fs.open_read(Path::new("")).unwrap();
    let mut body = String::new();
    reader.read_to_string(&mut body).unwrap();

    assert_eq!(body, "root content");
    get.assert();
}

/// item_path is percent-encoded segment by segment (`/` remains as the separator).
#[test]
fn open_read_percent_encodes_item_path_segments() {
    let mut server = Server::new();
    let get = server
        .mock(
            "GET",
            "/drives/testdrive/root:/my%20folder/%E8%B3%87%E6%96%99.txt:/content",
        )
        .with_status(200)
        .with_body("encoded")
        .expect(1)
        .create();

    let fs = test_fs(&server.url());
    let mut reader = fs.open_read(Path::new("my folder/資料.txt")).unwrap();
    let mut body = String::new();
    reader.read_to_string(&mut body).unwrap();

    assert_eq!(body, "encoded");
    get.assert();
}

/// A download error surfaces **in the return of `open_read`** (#1864).
///
/// Previously `open_read` succeeded by merely starting a background thread, and the failure was
/// delayed until the first `read()`. In the meantime `cross_fs_copy_items` had already finished
/// `open_write`, so **a 0-byte container was left at the destination even though not a single
/// byte had been carried** — the original doc of this test, which said "it looks as if an empty
/// file could be copied", was pointing at exactly that state.
#[test]
fn open_read_surfaces_error_status_before_returning_reader() {
    let mut server = Server::new();
    let _get = server
        .mock("GET", CONTENT_PATH)
        .with_status(404)
        .with_body("itemNotFound")
        .create();

    let fs = test_fs(&server.url());
    let err = fs
        .open_read(&target())
        .err()
        .expect("an error response should fail in the return of open_read");

    let msg = err.to_string();
    assert!(
        msg.contains(TestProvider::SERVICE_NAME) && msg.contains("itemNotFound"),
        "the service name and the response body should be in the error: {}",
        msg
    );
}

// ─── Creation time (#1748) ────────────────────────────────────────────────

/// **A provider without the synchronous 401 retry (OneDrive) fetches the token for a parent
/// lookup itself** (#3187 review). Sending the search page's token instead, a page started with
/// a token about to expire — its refresh failed then and works now — would keep sending it after
/// it expired, and the lookup's 401 would fail the whole page.
#[tokio::test]
async fn parent_lookup_without_401_retry_fetches_its_own_token() {
    let mut server = Server::new_async().await;
    let lookup = server
        .mock("GET", "/drives/testdrive/items/p1")
        .match_header("authorization", &format!("Bearer {}", TEST_TOKEN) as &str)
        .with_status(200)
        .with_body(
            r#"{"id": "p1", "name": "Sub", "size": 0,
                 "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                 "parentReference": { "path": "/drives/testdrive/root:/folder" }}"#,
        )
        .expect(1)
        .create_async()
        .await;

    let fs = test_fs(&server.url());
    let content_root = TestProvider::content_root(&fs, &String::new());
    let path = fs
        .item_path_by_id(&content_root, "p1", "the-page-token-that-has-expired")
        .await
        .expect("the parent lookup should succeed");

    lookup.assert_async().await;
    assert_eq!(path, "folder/Sub");
}

/// A single-item fetch also carries `createdDateTime`. Unless all 3 routes are aligned with
/// listing and search, the creation time is missing for the one item right after the
/// properties display or navigation.
#[tokio::test]
async fn get_item_supplies_created_time_separately_from_modified() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", "/drives/testdrive/root:/folder/a.txt")
        .with_status(200)
        .with_body(
            r#"{"id": "1", "name": "a.txt", "size": 7,
                 "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                 "createdDateTime": "2025-11-05T09:02:03Z"}"#,
        )
        .create_async()
        .await;

    let fs = test_fs(&server.url());
    let item = fs
        .get_item_async(&target())
        .await
        .expect("a single-item fetch should succeed");

    assert_eq!(
        item.created,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_762_333_323))
    );
    assert_eq!(
        item.last_modified,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_767_323_045))
    );
    assert_ne!(
        item.created, item.last_modified,
        "the creation time and modification time should be resolved separately"
    );
}

// ─── Server-side search (#1301) ───────────────────────────────────────────

/// The UNIX seconds of the modification time reported by the fixture (`2026-01-02T03:04:05Z`).
const HIT_MODIFIED_EPOCH: u64 = 1_767_323_045;

/// The driveItem for one search result. `parent` goes into `parentReference.path` as it is.
fn search_hit(name: &str, parent: &str) -> String {
    format!(
        r#"{{"id": "1", "name": "{name}", "size": 7,
             "lastModifiedDateTime": "2026-01-02T03:04:05Z",
             "createdDateTime": "2025-11-05T09:02:03Z",
             "parentReference": {{ "path": "{parent}" }}}}"#
    )
}

/// The UNIX seconds of the creation time reported by [`search_hit`] (`2025-11-05T09:02:03Z`)
/// (#1748). It is deliberately **a different time** from [`HIT_MODIFIED_EPOCH`].
const HIT_CREATED_EPOCH: u64 = 1_762_333_323;

/// Search hits `…/root:/{item_path}:/search(q='…')`.
///
/// **`$select` is not attached.** Which side supplies the material for the result path
/// (`parentReference.path` / `webUrl`) differs by service, so narrowing would discard every
/// item on the side that is not returned. In the measurement SharePoint did not return `path`
/// even when `$select=parentReference` was specified explicitly.
#[test]
fn search_requests_the_subtree_endpoint() {
    let mut server = Server::new();
    let m = server
        .mock(
            "GET",
            Matcher::Regex(
                r"^/drives/testdrive/root:/folder:/search\(q='report'\)\?\$top=200$".to_string(),
            ),
        )
        .match_header("authorization", &format!("Bearer {}", TEST_TOKEN) as &str)
        .with_status(200)
        .with_body(format!(
            r#"{{"value": [{}]}}"#,
            search_hit("report.txt", "/drives/testdrive/root:/folder/Sub")
        ))
        .expect(1)
        .create();

    let fs = test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("folder"),
        &SearchQuery::new("report"),
        &mut sink,
        None,
    )
    .expect("the search should succeed");

    m.assert();
    assert_eq!(sink.items.len(), 1);
    assert_eq!(sink.items[0].name, "report.txt");
    // The path of the result is the item_path restored from `parentReference.path`. If this is
    // mixed up, it type-checks but becomes an item that cannot be opened.
    assert_eq!(sink.items[0].path, PathBuf::from("folder/Sub/report.txt"));
    assert_eq!(sink.items[0].size, 7);
    assert_eq!(sink.items[0].file_type, FileType::File);
    assert_eq!(
        sink.items[0].last_modified,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(HIT_MODIFIED_EPOCH))
    );
    // The creation time (#1748). `$select` is not attached, so it is returned as a default
    // property.
    assert_eq!(
        sink.items[0].created,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(HIT_CREATED_EPOCH))
    );
    assert_ne!(
        sink.items[0].created, sink.items[0].last_modified,
        "the creation time and modification time should be resolved separately"
    );
}

/// From the drive root as the origin it is `…/root/search(q='…')` (not the `root:` form).
/// For an item directly under the root, `parentReference.path` ends with `root:` and the
/// item_path is just the name.
#[test]
fn search_from_drive_root_uses_the_root_endpoint() {
    let mut server = Server::new();
    let m = server
        .mock(
            "GET",
            Matcher::Regex(r"^/drives/testdrive/root/search\(q='memo'\)".to_string()),
        )
        .with_status(200)
        .with_body(format!(
            r#"{{"value": [{}]}}"#,
            search_hit("memo.txt", "/drives/testdrive/root:")
        ))
        .expect(1)
        .create();

    let fs = test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(Path::new(""), &SearchQuery::new("memo"), &mut sink, None)
        .expect("a search from the root as the origin should succeed too");

    m.assert();
    assert_eq!(sink.items[0].path, PathBuf::from("memo.txt"));
}

/// If there is an `@odata.nextLink`, it goes to fetch the rest and streams **page by page** to
/// the sink. If everything were accumulated until all the pages are in, it would not be a
/// progressive display.
#[test]
fn search_follows_next_link_and_pushes_each_page() {
    /// A sink that keeps the batch boundaries. It shows whether everything arrived at once or
    /// page by page.
    #[derive(Default)]
    struct BatchSink {
        batches: Vec<Vec<String>>,
    }
    impl ListingSink for BatchSink {
        fn push_batch(&mut self, items: Vec<FileItem>) {
            self.batches
                .push(items.into_iter().map(|i| i.name).collect());
        }
    }

    let mut server = Server::new();
    let base = server.url();
    let _p1 = server
        .mock(
            "GET",
            Matcher::Regex(r"^/drives/testdrive/root:/folder:/search".to_string()),
        )
        .with_status(200)
        .with_body(format!(
            r#"{{"value": [{}], "@odata.nextLink": "{}/page2"}}"#,
            search_hit("a.txt", "/drives/testdrive/root:/folder"),
            base
        ))
        .create();
    // `$select` is supplemented onto the nextLink (`next_link_keeps_the_parent_reference_select`),
    // so it is matched by prefix rather than by exact path.
    let _p2 = server
        .mock("GET", Matcher::Regex(r"^/page2".to_string()))
        .with_status(200)
        .with_body(format!(
            r#"{{"value": [{}]}}"#,
            search_hit("b.txt", "/drives/testdrive/root:/folder")
        ))
        .create();

    let fs = test_fs(&server.url());
    let mut sink = BatchSink::default();
    fs.search(Path::new("folder"), &SearchQuery::new("x"), &mut sink, None)
        .unwrap();

    assert_eq!(
        sink.batches,
        vec![vec!["a.txt".to_string()], vec!["b.txt".to_string()]],
        "it should push page by page"
    );
}

/// Items whose parent is unknown are discarded. If a path were guessed for a response that lacks
/// `parentReference` (a `remoteItem` of another drive, etc.), items that can neither be opened
/// nor deleted would line up in the results.
#[test]
fn search_drops_items_without_a_resolvable_parent() {
    let mut server = Server::new();
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"^/drives/testdrive/root:/folder:/search".to_string()),
        )
        .with_status(200)
        .with_body(format!(
            r#"{{"value": [
                {{"id": "1", "name": "orphan.txt", "size": 1,
                  "lastModifiedDateTime": "2026-01-02T03:04:05Z"}},
                {{"id": "2", "name": "elsewhere.txt", "size": 1,
                  "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                  "parentReference": {{ "path": "/drives/other/items/xyz" }}}},
                {}
            ]}}"#,
            search_hit("ok.txt", "/drives/testdrive/root:/folder")
        ))
        .create();

    let fs = test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(Path::new("folder"), &SearchQuery::new("x"), &mut sink, None)
        .unwrap();

    let names: Vec<&str> = sink.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, vec!["ok.txt"]);
}

/// `parentReference.path` is returned percent-encoded. If it were joined without decoding, it
/// would become the non-existent path `My%20Docs/a.txt`, which can neither be opened nor
/// deleted.
#[test]
fn search_decodes_percent_encoded_parent_paths() {
    let mut server = Server::new();
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"^/drives/testdrive/root:/folder:/search".to_string()),
        )
        .with_status(200)
        .with_body(format!(
            r#"{{"value": [{}]}}"#,
            search_hit("a.txt", "/drives/testdrive/root:/My%20Docs")
        ))
        .create();

    let fs = test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(Path::new("folder"), &SearchQuery::new("a"), &mut sink, None)
        .unwrap();

    assert_eq!(sink.items[0].path, PathBuf::from("My Docs/a.txt"));
}

/// **`webUrl` is not used for the result path** (#1301).
///
/// SharePoint sometimes returns an actual URL that can be used as it is, but for an item
/// without an extension and the like it returns a form URL such as
/// `…/Forms/AllItems.aspx?ID=137`. If this were made the result path, it could not be opened
/// and the kind column would become `ASPX?ID=137` (confirmed in-app). Items whose parent cannot
/// be traced are discarded.
#[test]
fn search_never_falls_back_to_the_web_url() {
    let mut server = Server::new();
    let _m = server
        .mock(
            "GET",
            Matcher::Regex(r"^/drives/testdrive/root:/folder:/search".to_string()),
        )
        .with_status(200)
        .with_body(format!(
            r#"{{"value": [
                {{"id": "1", "name": "New File", "size": 1,
                  "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                  "webUrl": "https://example.invalid/Shared%20Documents/Forms/AllItems.aspx?ID=137"}},
                {}
            ]}}"#,
            search_hit("ok.txt", "/drives/testdrive/root:/folder")
        ))
        .create();

    let fs = test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(Path::new("folder"), &SearchQuery::new("x"), &mut sink, None)
        .unwrap();

    let names: Vec<&str> = sink.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, vec!["ok.txt"]);
}

/// A single quote in the search term is the literal boundary of OData. Passing it through would
/// break the query, so it is escaped by doubling it and then URL-encoded.
#[test]
fn search_escapes_single_quotes_in_the_needle() {
    assert_eq!(
        search_url("https://x/drives/d", "", "it's"),
        "https://x/drives/d/root/search(q='it%27%27s')"
    );
}

/// `content:` is passed to the server as it is as the search term (`q` also covers the file
/// body). When written alongside a name condition, **the content term takes priority** — the
/// name can be applied accurately to the results, but the content can be verified only by
/// asking the server.
#[test]
fn search_sends_the_content_needle_when_both_are_given() {
    let mut server = Server::new();
    let m = server
        .mock("GET", Matcher::Regex(r"search\(q='needle'\)".to_string()))
        .with_status(200)
        .with_body(r#"{"value": []}"#)
        .expect(1)
        .create();

    let fs = test_fs(&server.url());
    let mut sink = VecSink::default();
    fs.search(
        Path::new("folder"),
        &SearchQuery::parse_omnibar_text("report content:needle"),
        &mut sink,
        None,
    )
    .unwrap();

    m.assert();
}

/// It declares that it cannot give a display name (#1791).
///
/// The boundary path of a Graph twin is a URL of the form `https://{site}/{library}/{item_path}`,
/// and its segments are percent-encoded. The trait default `Path::file_name()` returns that as
/// it is, so callers had ended up decoding it individually. To fall through to the domain side
/// that holds the actual name (`VirtualPath::file_name()`), this is `None`.
#[test]
fn display_name_is_not_taken_from_the_encoded_boundary_path() {
    let fs = test_fs("http://localhost");
    assert_eq!(
        fs.get_display_name(Path::new(
            "https://contoso.sharepoint.com/sites/team/Shared%20Documents"
        )),
        None
    );
    assert_eq!(
        fs.get_display_name(Path::new("https://onedrive.live.com/root")),
        None
    );
}

/// The boundary of the capability declaration. A condition with not a single search term and the
/// empty-folder condition are not taken on (for the former the service specification is
/// ambiguous about how `q=''` is handled, and the latter cannot be expressed by the search API).
#[test]
fn search_capability_declines_queries_it_cannot_express() {
    let fs = test_fs("http://localhost");
    let base = Path::new("folder");
    assert!(fs.supports_search(base, &SearchQuery::new("report")));
    assert!(fs.supports_search(base, &SearchQuery::parse_omnibar_text("content:needle")));
    // With only the kind and modification time there is no term to send.
    assert!(!fs.supports_search(base, &SearchQuery::parse_omnibar_text("type:image")));
    assert!(!fs.supports_search(base, &SearchQuery::parse_omnibar_text("after:2026-01-01")));
    // An empty folder cannot be decided without looking at the recursive structure underneath.
    assert!(!fs.supports_search(
        base,
        &SearchQuery::parse_omnibar_text("report empty:folders")
    ));
}
// ─── #1794 / PR #1816 review P1: a name containing `/` is rejected at the boundary ──

/// The entry point that yields a `Ctx` rejects a segment that has `/` inside its name.
///
/// Even if the domain side keeps the segment boundaries, Graph's API paths are separated by
/// `/`, so on the inner side of the boundary `["a/b"]` and `["a", "b"]` are flattened into the
/// same `a/b`. If a hierarchy `a/b` **actually exists**, `…/a%2Fb` points at that different
/// hierarchy, and not only the listing but also rename / delete / copy / move touch an item
/// other than the one the user intended. "The server cannot put `/` in a name" does not rule
/// out the collision — because what collides is the spelling on the input side.
#[test]
fn a_name_containing_a_separator_is_rejected_at_the_boundary() {
    // Rejected: in both the item position and the library position.
    for path in [
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a%2Fb",
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Dir/a%2Fb",
        "https://contoso.sharepoint.com/sites/Team/a%2Fb",
        "https://contoso-my.sharepoint.com/personal/u/Documents/a%2Fb",
        "https://onedrive.live.com/Documents/a%2Fb",
    ] {
        let err = reject_name_containing_a_separator::<TestProvider>(Path::new(path))
            .expect_err(&format!("a name containing `/` should be rejected: {path}"));
        assert!(
            err.to_string().contains("a/b"),
            "the message should show which name is the problem: {err}"
        );
    }

    // Allowed: ordinary names, other characters that need escaping, spaces, non-ASCII.
    for path in [
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Dir/Q1.xlsx",
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/What%3Fnext",
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a%23b",
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/My%20Work",
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/%E6%97%A5%E6%9C%AC%E8%AA%9E",
        // A boundary path may join a child as it is (the form of #1079). It passes as long as it
        // contains no `/`.
        "https://contoso.sharepoint.com/Shared%20Documents/Folder1/New File",
        // A sharing link (`:f:` contains no `/`, so it passes. Resolution is on a separate route,
        // #772).
        "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
        // The old pipe-separated form of SharePoint is not a URL, so it passes.
        "testsite|testdrive|folder/file.txt",
    ] {
        assert!(
            reject_name_containing_a_separator::<TestProvider>(Path::new(path)).is_ok(),
            "an ordinary path should pass: {path}"
        );
    }
}

/// The gate sits on `resolve_context` — **it cannot be bypassed unless the hook is called
/// directly**.
///
/// If the gate were copied into each verb, the rest would be left behind as soon as one was
/// fixed (#1753), so it is placed at the single entry point that yields a `Ctx`. This contrast
/// (`resolve_context` fails and `resolve_context_impl` passes through) proves that the gate sits
/// on the "entry point".
#[test]
fn the_gate_sits_on_the_only_entry_that_yields_a_ctx() {
    let server = Server::new();
    let fs = test_fs(&server.url());
    let path = Path::new("https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a%2Fb");

    let gated =
        crate::infrastructure::async_utils::block_on_async(fs.provider.resolve_context(&fs, path));
    assert!(
        matches!(gated, Ok(Err(_))),
        "resolve_context goes through the gate, so it should fail: {gated:?}"
    );

    let ungated = crate::infrastructure::async_utils::block_on_async(
        fs.provider.resolve_context_impl(&fs, path, None),
    );
    assert!(
        matches!(ungated, Ok(Ok(_))),
        "the hook itself has no gate (i.e. the gate is on the resolve_context side): {ungated:?}"
    );
}

// ─── Material for the verification after copy (#1387) ─────────────────────

/// The material for "unverified" in the verification after copy (#1387) is **only the items
/// that were actually sent**. If items skipped because of a conflict were included, things that
/// were not carried would become the problem rows.
///
/// It fails against a mutation that includes everything (even if `a.txt` is skipped, it would be
/// listed in `server_copied`).
#[test]
fn copied_items_exclude_skipped_conflicts() {
    use crate::domain::file_system::WritableFileSystem;
    use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};

    let mut server = Server::new();
    // a.txt is at the destination, so it is skipped. b.txt is not, so it is sent.
    let item_json = r#"{"id": "1", "name": "a.txt", "size": 7,
                 "lastModifiedDateTime": "2026-01-02T03:04:05Z"}"#;
    let _a_dest = server
        .mock("GET", "/drives/testdrive/root:/dst/a.txt")
        .with_status(200)
        .with_body(item_json)
        .create();
    let _a_src = server
        .mock("GET", "/drives/testdrive/root:/src/a.txt")
        .with_status(200)
        .with_body(item_json)
        .create();
    let _b_dest = server
        .mock("GET", "/drives/testdrive/root:/dst/b.txt")
        .with_status(404)
        .create();
    let copy = server
        .mock("POST", "/drives/testdrive/root:/src/b.txt:/copy")
        .with_status(200)
        .with_body("{}")
        .expect(1)
        .create();

    let fs = test_fs(&server.url());
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, true);
    let (outcome, res) = fs.copy_items_partial(
        &[PathBuf::from("src/a.txt"), PathBuf::from("src/b.txt")],
        None,
        None,
        Path::new("dst"),
        None,
        &mut conflict,
        None,
        None,
        true,
    );

    assert!(res.is_ok(), "{res:?}");
    copy.assert();
    assert_eq!(
        outcome.server_copied,
        Some(vec![PathBuf::from("src/b.txt")])
    );
}

// ─── create_file: exclusive creation (#2627) ──────────────────────────────

const CREATE_PATH: &str = "/drives/testdrive/root:/folder/a.txt:/content";

/// The empty PUT carries `@microsoft.graph.conflictBehavior=fail`. Without it an existing item of
/// the same name would be overwritten with an empty one, so if the query is missing it does not
/// match the mock (501) and the test fails.
#[test]
fn create_file_sends_conflict_behavior_fail() {
    let mut server = Server::new();
    let put = server
        .mock("PUT", CREATE_PATH)
        .match_query(Matcher::UrlEncoded(
            "@microsoft.graph.conflictBehavior".into(),
            "fail".into(),
        ))
        .with_status(201)
        .with_body("{}")
        .expect(1)
        .create();

    let fs = test_fs(&server.url());
    let created = fs
        .create_file(Path::new("folder"), "a.txt", None)
        .expect("a new name can be created");
    put.assert();
    assert_eq!(created, PathBuf::from("folder/a.txt"));
}

/// 409 + `nameAlreadyExists` is `AlreadyExists`.
#[test]
fn create_file_maps_name_already_exists_to_already_exists() {
    let mut server = Server::new();
    let _put = server
        .mock("PUT", CREATE_PATH)
        .match_query(Matcher::Any)
        .with_status(409)
        .with_body(r#"{"error":{"code":"nameAlreadyExists","message":"exists"}}"#)
        .create();

    let fs = test_fs(&server.url());
    let err = fs
        .create_file(Path::new("folder"), "a.txt", None)
        .unwrap_err();
    assert!(matches!(err, AppError::AlreadyExists(_)), "{err:?}");
}

/// Even for a 409, a different code is not made `AlreadyExists` (e.g. `resourceLocked`).
#[test]
fn create_file_does_not_map_other_409_to_already_exists() {
    let mut server = Server::new();
    let _put = server
        .mock("PUT", CREATE_PATH)
        .match_query(Matcher::Any)
        .with_status(409)
        .with_body(r#"{"error":{"code":"resourceLocked","message":"locked"}}"#)
        .create();

    let fs = test_fs(&server.url());
    let err = fs
        .create_file(Path::new("folder"), "a.txt", None)
        .unwrap_err();
    assert!(!matches!(err, AppError::AlreadyExists(_)), "{err:?}");
    assert!(err.to_string().contains("resourceLocked"), "{err}");
}

#[test]
fn declares_exclusive_create() {
    let server = Server::new();
    assert!(test_fs(&server.url()).supports_exclusive_create());
}

// ─── Pure functions for the recycleBin key and matching (#2750) ───────────

/// Reads keys with 3 fields (Personal; the old form remaining in the persistent history) and
/// with 5 fields apart. Fails against: an implementation that does not read the 5th field, or
/// one that fabricates a bin for a 3-field key.
#[test]
fn split_trash_key_reads_three_and_five_fields() {
    let three = split_trash_key(Path::new("ID1|ROOT|a/b.txt"));
    assert_eq!(three.id, "ID1");
    assert_eq!(three.parent_id.as_deref(), Some("ROOT"));
    assert_eq!(three.item_path.as_deref(), Some("a/b.txt"));
    assert_eq!(three.bin, None);

    let five = split_trash_key(Path::new("ID1|ROOT|a/b.txt|h.sharepoint.com,S,W|R1"));
    assert_eq!(five.id, "ID1");
    assert_eq!(five.item_path.as_deref(), Some("a/b.txt"));
    assert_eq!(
        five.bin,
        Some(SiteBinItem {
            site: "h.sharepoint.com,S,W".to_string(),
            id: "R1".to_string(),
        })
    );
}

/// Builds the original parent in the same form as `deletedFromLocation` (decoded, no leading
/// `/`) from the drive's webUrl and the item_path. Fails against: an implementation that does
/// not decode `%20`, leaves a leading `/`, includes the item name, or adds a `/` after the
/// library name for an item directly under the root.
#[test]
fn deleted_from_location_joins_library_and_parent() {
    let lib = "https://h/sites/S/Shared%20Documents";
    assert_eq!(
        deleted_from_location(lib, "a.txt").as_deref(),
        Some("sites/S/Shared Documents")
    );
    assert_eq!(
        deleted_from_location(lib, "d/a.txt").as_deref(),
        Some("sites/S/Shared Documents/d")
    );
    assert_eq!(deleted_from_location("https://h/", "a.txt"), None);
}

/// Returns only the rows that were not there before the deletion and that are at the original
/// parent's location. Fails against: an implementation that returns a new row without looking at
/// the location, or one that returns a row that was already there just because the location
/// matches.
#[test]
fn new_bin_items_at_requires_matching_location() {
    let probe = SiteBinProbe {
        site: "s".to_string(),
        name: "a.txt".to_string(),
        location: "p".to_string(),
        before: ["X".to_string()].into_iter().collect(),
    };
    let row = |id: &str, loc: &str| (id.to_string(), Some(loc.to_string()));
    // A row that was already there is excluded even if the location matches.
    assert!(new_bin_items_at(&probe, &[row("X", "p")]).is_empty());
    // Even a new row is excluded if the location differs (or is absent).
    assert!(new_bin_items_at(&probe, &[row("R1", "q")]).is_empty());
    assert!(new_bin_items_at(&probe, &[("R1".to_string(), None)]).is_empty());
    assert_eq!(
        new_bin_items_at(&probe, &[row("X", "p"), row("R1", "q"), row("R2", "p")]),
        vec!["R2".to_string()]
    );
    assert_eq!(
        new_bin_items_at(&probe, &[row("R1", "p"), row("R2", "p")]),
        vec!["R1".to_string(), "R2".to_string()]
    );
}

/// A per-item failure that the recycleBin restore carries in `value[0].error` (HTTP 207) keeps the
/// item name and the server's own message under the shared restore key. Fails against: an
/// implementation that drops the name or the message, or that goes back to a hard-coded sentence.
#[tokio::test]
async fn restore_failure_carries_the_name_and_the_server_message() {
    let mut server = mockito::Server::new_async().await;
    let _mock = server
        .mock("POST", "/beta/sites/s1/recycleBin/items/restore")
        .with_status(207)
        .with_body(r#"{"value":[{"error":{"message":"the parent is gone"}}]}"#)
        .create_async()
        .await;

    let fs = test_fs(&server.url());
    let bin = SiteBinItem {
        site: "s1".to_string(),
        id: "bin1".to_string(),
    };
    let err = fs
        .restore_from_site_bin(TEST_TOKEN, &bin, "report.txt")
        .await
        .expect_err("a per-item error should fail the restore");

    match err {
        AppError::InternalError(detail) => {
            let text = detail.to_string();
            assert!(
                text.contains(&ErrorDetail::key("error-detail-restore-failed").to_string()),
                "the restore key is lost: {text}"
            );
            assert!(text.contains("report.txt"), "the item name is lost: {text}");
            assert!(
                text.contains("the parent is gone"),
                "the server's message is lost: {text}"
            );
        }
        other => panic!("unexpected variant: {other:?}"),
    }
}

// ─── Timeouts of the cloud clients (#3184) ────────────────────────────────────

use crate::infrastructure::http_client::test_servers::Reply;
use crate::infrastructure::rest_cloud_test_support::{finish_within_guard, serve_blocking};

/// A reply that arrives later than the shortened idle limit (1 s) of these tests.
fn slow_reply(status: u16, body: &str) -> Reply {
    Reply::After {
        delay: std::time::Duration::from_secs(2),
        status,
        body: body.to_string(),
    }
}

/// A listing on an endpoint that never answers must fail by the client's own idle limit (1 s
/// here) instead of waiting forever. The call is guarded, so a client without a timeout fails
/// the test by the guard rather than hanging it.
#[test]
fn graph_listing_on_a_silent_endpoint_fails_within_the_idle_timeout() {
    let (_rt, url) = serve_blocking(Reply::Silent);
    let (result, elapsed) = finish_within_guard(move || {
        let fs = test_fs(&url).with_http_timeouts(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(1),
        );
        crate::domain::file_system::collect_directory(&fs, Path::new("folder")).is_err()
    });
    assert!(result, "Graph: a listing on a silent endpoint should fail");
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "Graph: it should fail by the idle limit, took {elapsed:?}"
    );
}

/// An upload whose answer arrives later than the idle limit must still succeed: the upload
/// client has no `read_timeout`, and the request carries its own deadline from the body length.
/// With the listing client (`read_timeout` 1 s) the reply at 2 s would be cut off.
#[test]
fn graph_simple_put_upload_survives_a_reply_slower_than_the_idle_timeout() {
    let (_rt, url) = serve_blocking(slow_reply(200, r#"{}"#));
    let (result, _) = finish_within_guard(move || {
        let fs = test_fs(&url).with_http_timeouts(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(1),
        );
        let mut writer = fs
            .open_write(Path::new("folder/a.txt"), Some(5), None, None)
            .map_err(|e| e.to_string())?;
        writer.write_all(b"hello").map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())
    });
    result.expect("Graph simple PUT: the slow reply should be waited for");
}

// ─── list_directory: cancellation (#3474) ─────────────────────────────────

/// A cancellation while the first page is on its way ends the listing there: the page of
/// `@odata.nextLink` is not requested, and nothing is handed on.
#[test]
fn listing_cancelled_during_the_first_page_requests_no_second() {
    let mut server = Server::new();
    let cancel = Arc::new(AtomicBool::new(false));
    let pressed = cancel.clone();
    let page = format!(
        r#"{{"value": [{{"name": "a.txt", "size": 1, "lastModifiedDateTime": "2026-01-01T00:00:00Z"}}], "@odata.nextLink": "{}/page2"}}"#,
        server.url()
    );
    let first = server
        .mock("GET", "/drives/testdrive/root:/folder:/children")
        .with_status(200)
        .with_body_from_request(move |_| {
            pressed.store(true, Ordering::Relaxed);
            page.clone().into_bytes()
        })
        .expect(1)
        .create();
    let second = server
        .mock("GET", "/page2")
        .with_status(200)
        .with_body(r#"{"value": []}"#)
        .expect(0)
        .create();

    let fs = test_fs(&server.url());
    let mut sink = VecSink::default();
    let result = fs.list_directory(Path::new("folder"), &mut sink, Some(&cancel));

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert!(sink.items.is_empty());
    first.assert();
    second.assert();
}

/// A request that fails after the user has canceled (a server that stopped answering, for example)
/// is a cancellation, not an error to show.
#[test]
fn listing_failing_after_a_cancellation_is_cancelled() {
    let mut server = Server::new();
    let cancel = Arc::new(AtomicBool::new(false));
    let pressed = cancel.clone();
    let _failing = server
        .mock("GET", "/drives/testdrive/root:/folder:/children")
        .with_status(500)
        .with_body_from_request(move |_| {
            pressed.store(true, Ordering::Relaxed);
            Vec::new()
        })
        .create();

    let fs = test_fs(&server.url());
    let result = fs.list_directory(Path::new("folder"), &mut VecSink::default(), Some(&cancel));

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
}

/// A cancellation while the only page is on its way: what it brought is not handed on (#3474).
#[test]
fn listing_cancelled_during_the_last_page_hands_nothing_on() {
    let mut server = Server::new();
    let cancel = Arc::new(AtomicBool::new(false));
    let pressed = cancel.clone();
    let _page = server
        .mock("GET", "/drives/testdrive/root:/folder:/children")
        .with_status(200)
        .with_body_from_request(move |_| {
            pressed.store(true, Ordering::Relaxed);
            br#"{"value": [{"name": "a.txt", "size": 1, "lastModifiedDateTime": "2026-01-01T00:00:00Z"}]}"#.to_vec()
        })
        .create();

    let fs = test_fs(&server.url());
    let mut sink = VecSink::default();
    let result = fs.list_directory(Path::new("folder"), &mut sink, Some(&cancel));

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert!(sink.items.is_empty());
}

/// A listing canceled before it starts does not refresh the access token (#3474).
#[test]
fn listing_cancelled_beforehand_does_not_refresh_the_token() {
    let (auth, refreshes) = crate::tests::mocks::cloud_auth_mock::auth_service_counting_refreshes(
        crate::domain::auth::ServiceType::Box,
    );
    let fs = GraphFileSystem::with_provider(auth, TestProvider).with_base_url("http://localhost:1");
    let list = |cancel: bool| {
        fs.list_directory(
            Path::new("folder"),
            &mut VecSink::default(),
            Some(&AtomicBool::new(cancel)),
        )
    };

    let result = list(true);
    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert_eq!(refreshes.load(Ordering::SeqCst), 0);
    // The token is due: the same listing refreshes it when it is not canceled.
    assert!(list(false).is_err(), "nothing listens there");
    assert_eq!(refreshes.load(Ordering::SeqCst), 1);
}
