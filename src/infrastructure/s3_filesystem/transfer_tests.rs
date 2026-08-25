//! [`transfer`](super) の単体テスト。
//!
//! アップロードは自前スレッド＋自前ランタイムで走るため、テストは同期
//! （非 `#[tokio::test]`）で書く（WebDAV の `transfer` テストと同じ）。

use super::*;
use crate::infrastructure::s3_filesystem::client::S3Endpoint;
use crate::infrastructure::s3_filesystem::sigv4::SigningCredentials;

/// モックサーバーに向く path-style クライアント。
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

// ─── パートサイズの決め方 ────────────────────────────────────────────

#[test]
fn test_part_size_defaults_when_size_is_unknown() {
    assert_eq!(part_size_for(None), DEFAULT_PART_SIZE);
}

#[test]
fn test_part_size_is_at_least_the_s3_minimum() {
    // 小さいファイルでも最小パートサイズを下回らない（下回ると S3 が EntityTooSmall）。
    assert!(part_size_for(Some(1)) >= MIN_PART_SIZE);
    assert!(part_size_for(Some(1024)) >= MIN_PART_SIZE);
}

/// **パート数の上限（10,000）に当たらないこと。** 8 MiB 固定だと 80 GiB で頭打ちになり、
/// 大きなファイルのアップロードが `TooManyParts` で失敗する。
#[test]
fn test_part_size_scales_so_that_parts_fit_the_limit() {
    for size in [
        1_u64,
        100 * 1024 * 1024,
        80 * 1024 * 1024 * 1024,       // 80 GiB
        1024 * 1024 * 1024 * 1024,     // 1 TiB
        5 * 1024 * 1024 * 1024 * 1024, // 5 TiB（S3 の最大オブジェクトサイズ）
    ] {
        let part = part_size_for(Some(size)) as u64;
        let parts = size.div_ceil(part);
        assert!(
            parts <= MAX_PARTS,
            "size {size} needs {parts} parts of {part} bytes (limit {MAX_PARTS})"
        );
    }
}

// ─── シンプル PUT ────────────────────────────────────────────────────

/// パートサイズに収まる書き込みは `PutObject` 1 本になる（マルチパートを起こさない）。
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
    // マルチパートが起きていないことを「呼ばれない」で固定する。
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

/// **0 バイトのファイルでも実体が作られること。** 何も送らずに成功を返すと、
/// 空ファイルのコピーが無音で失敗する（Dropbox で踏んだ #1080 と同型）。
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

/// サーバー側のエラーは `flush`（確定）で初めて分かる。握り潰さないこと。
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
    let err = w.flush().expect_err("403 は確定時に伝播する");
    assert!(err.to_string().contains("AccessDenied"), "got {err}");
}

// ─── マルチパート ────────────────────────────────────────────────────

/// パートサイズを超えたらマルチパートへ切り替わり、完了まで通ること。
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
    // 完了リクエストのボディでパート番号と ETag が昇順に並ぶこと（順序が違うと InvalidPartOrder）。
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

    // パートサイズ 8 バイト、本文 20 バイト → 8 + 8 + 最終 4 の 3 パート。
    let mut w = writer(mock_client(&server), 8);
    w.write_all(&[b'x'; 20]).unwrap();
    w.flush().unwrap();

    create.assert();
    part1.assert();
    part2.assert();
    part3.assert();
    complete.assert();
}

/// 最終パートが空（本文がパートサイズの倍数）なら、0 バイトのパートを送らないこと
/// （S3 は 0 バイトのパートを受け付けない）。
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
    // 3 件目は **送られてはならない**（残りが 0 バイトのため）。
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

    // 16 バイトをパートサイズ 8 で書く → 8 + 8 のちょうど 2 パートで、残りは 0 バイト。
    let mut w = writer(mock_client(&server), 8);
    w.write_all(&[b'x'; 16]).unwrap();
    w.flush().unwrap();

    part2.assert();
    part3.assert();
}

/// パートのアップロードが失敗したら**中断要求を出して破片を残さない**。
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
    // 失敗は write か flush のどちらかで表面化する（送信のタイミング次第）。
    let result = w.write_all(&[b'x'; 20]).and_then(|_| w.flush());
    let err = result.expect_err("パートの失敗はアップロードの失敗");
    assert!(err.to_string().contains("InternalError"), "got {err}");

    abort.assert();
}

// ─── キャンセル・状態遷移 ────────────────────────────────────────────

#[test]
fn test_cancel_aborts_without_interrupted_kind() {
    let server = mockito::Server::new();
    let mut w = writer(mock_client(&server), 1024);
    w.cancel = Some(Arc::new(AtomicBool::new(true)));

    let err = w.write(b"x").expect_err("キャンセル時は中断エラー");
    // `write_all` が再試行してしまう Interrupted は使わない。
    assert_ne!(err.kind(), io::ErrorKind::Interrupted);
    assert!(err.to_string().contains("cancelled"), "got {err}");
}

// ─── flush されずに drop された writer ───────────────────────────────

/// **一度も書かれずに drop された writer は何も作らない。**
///
/// 共通層は writer を作った後、キャンセルや読み込み失敗で `flush()` を呼ばずに return する。
/// ここで確定してしまうと、S3 の無条件上書きにより**既存の宛先が 0 バイトになる**（#1080 と同型）。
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
    } // ここで drop

    // アップロードスレッドが送るとしたらここまでに送られる。
    std::thread::sleep(std::time::Duration::from_millis(300));
    put.assert();
}

/// **途中まで書かれて drop された writer も確定しない。** 部分データで既存を上書きしない。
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
    } // flush せずに drop

    std::thread::sleep(std::time::Duration::from_millis(300));
    put.assert();
}

/// マルチパートを開始した後に drop されたら、**中断要求を出して破片を残さない**。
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
    // 完了は投げてはならない。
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
        // パートサイズ 8 バイトに 20 バイト → マルチパートが始まる。
        let mut w = writer(mock_client(&server), 8);
        w.write_all(&[b'x'; 20]).unwrap();
    } // flush せずに drop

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
    let err = w.write(b"x").expect_err("確定後の書き込みは失敗する");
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
    // 2 回目は確定済みなので送らない（drop からの再確定も同じ）。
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

// ─── ダウンロード ────────────────────────────────────────────────────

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
    .expect("200 なら開けるはず");
    let mut body = String::new();
    reader.read_to_string(&mut body).unwrap();
    assert_eq!(body, "payload");
}

/// エラー応答は**本文を中身として読ませない**。読ませると S3 のエラー XML が
/// そのままファイルの内容になってしまう。失敗は**リーダーを返す前**に出る（#1864）。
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
    .expect("404 は失敗として出す");
    // `io::Error` を組み立てている側なので `AppError::Io` に落ちる（種別と `ErrorKind` が
    // ここまで保たれる）。
    let AppError::Io(io_err) = &err else {
        panic!("AppError::Io のはずが {err:?}");
    };
    assert_eq!(io_err.kind(), io::ErrorKind::NotFound);
}
