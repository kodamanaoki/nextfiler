//! [`transfer`](super) の単体テスト。
//!
//! 転送は自前スレッド＋自前ランタイムで走るため、テストは同期（非 `#[tokio::test]`）で書く
//! （S3 / WebDAV の `transfer` テストと同じ）。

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

/// `upload-link` の応答に使う、`base` 配下のアップロード URL。
fn link_body(base: &str) -> String {
    format!("\"{base}/seafhttp/upload-api/tok\"")
}

// ─── アップロード ────────────────────────────────────────────────────

/// `flush` で multipart を `?ret-json=1` へ POST する。フォームは `parent_dir`（リンク取得時と
/// 同じ値）・`replace=1`・`file`（filename＝書き込み先の名前、本文）。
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

/// サイズ既知なら長さ付き（chunked でない）で送る。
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

/// 0 バイトのファイルも作れる（何も書かずに `flush`）。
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

/// 失敗（読み取り専用共有の 403 など）は `flush` で表面化する。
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
    // サーバーが先に応答を返しても `write` 側のエラーとして出うるので、どちらでも拾う。
    let result = writer.write_all(b"x").and_then(|()| writer.flush());
    let err = result.expect_err("403 は伝播する");
    assert!(err.to_string().contains("403"), "{err}");
}

/// 200 でも JSON 配列でなければ失敗として扱う（別の何かが答えている）。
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
    let err = writer.flush().expect_err("配列でない 200 は失敗");
    assert!(err.to_string().contains("unexpected response"), "{err}");
}

/// アップロードのリンクが取れない（親が無い 404）は `start` で失敗する。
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
        .expect("リンクが取れなければ開けない");
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
}

/// 実測: リンクにトークンが入っているので Authorization は要らない。API のトークンを
/// リンク先へ送らない（`upload-link` の取得には付き、POST には付かない）。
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

/// **`flush` されずに drop されたら確定しない**（本文を正常に閉じない）。
///
/// 共通層はキャンセルや読み取り失敗で `flush` せずに writer を drop する。ここで本文を閉じると
/// サーバーは途中までの内容を完結したアップロードとして既存ファイルへ置き換える。
/// 生の TCP リスナーで「データは届いたが、chunked の終端（`0\r\n\r\n`）も multipart の
/// 閉じ境界も無いまま接続が閉じられた」ことを観測する。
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
                // 相手が接続を切った（RST 等）。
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
        .expect("データがサーバーへ届くはず");
    drop(writer);

    let (received, ended_by_timeout) = handle.join().unwrap();
    assert!(
        !ended_by_timeout,
        "drop で接続が閉じられるはずが、閉じられずに待ちが尽きた"
    );
    let text = String::from_utf8_lossy(&received);
    assert!(
        !text.ends_with("0\r\n\r\n"),
        "chunked の終端を送ってはならない（確定してしまう）: {text:?}"
    );
    assert!(
        !text.contains("--\r\n"),
        "multipart の閉じ境界を送ってはならない: {text:?}"
    );
}

/// 一度も書かずに drop しても確定しない（空ファイルで上書きしない）。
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
    // アップロードスレッドが中断を処理する時間を与えたうえで「完結した POST は無い」を確かめる。
    std::thread::sleep(Duration::from_millis(500));
    post.assert();
}

/// キャンセルは `Interrupted` でないエラーで中断し、確定しない。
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
    let err = writer.write(b"x").expect_err("キャンセル時は中断エラー");
    assert_ne!(err.kind(), io::ErrorKind::Interrupted);
    assert!(err.to_string().contains("cancelled"), "{err}");
    let err = writer.write(b"x").expect_err("中断後の書き込みは失敗する");
    assert!(err.to_string().contains("cancelled"), "{err}");
}

/// 進捗は累積バイト数で通知される。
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
    let err = writer.write(b"x").expect_err("確定後の書き込みは失敗する");
    assert!(err.to_string().contains("already finalized"), "{err}");
}

// ─── ダウンロード ────────────────────────────────────────────────────

/// リンクから本文をストリームで読める。リンクへの GET には Authorization を付けない
/// （`download_link` の取得には付く）。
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

/// リンク先の失敗（失効済み 403 など）は、リーダーを返す前に表面化する。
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
        .expect("403 はリーダーを返す前に伝わる");
    assert!(matches!(err, AppError::Io(_)), "{err:?}");
    assert!(err.to_string().contains("403"), "{err}");
}

/// ダウンロードリンクが取れない（無い／フォルダー: 404）は `PathNotFound`。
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
