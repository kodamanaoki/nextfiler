//! クラウド FS 共通プリミティブ層（[`super`]）の直接テスト（#892）。
//!
//! Dropbox / Box / Google Drive / Graph 双子 / WebDAV が共有する土台なので、各 FS の
//! テスト経由の間接カバレッジではなく、ここで層の契約そのものを固定する。
//!
//! [`check_rest_response`] について: 起票時の想定と違い、この層に**ステータス別の
//! `AppError` マッピングは無い**。分岐は「2xx は素通し」「401 だけ
//! [`AppError::Unauthorized`] へ落とす」「残り全部を `on_error` へ丸投げ」の 3 本だけで、
//! 403/404/409/429/5xx の文言整形は各プロバイダーの `on_error`（例:
//! `dropbox_filesystem::provider::check_dropbox_response`）の領分。したがってここで守るのは
//! **「401 だけを横取りし、他は status とボディ未消費のレスポンスをそのまま渡す」**という
//! 契約であって、個々のメッセージではない。
//!
//! 注: [`spawn_streaming_download`] は自前スレッド＋自前の単一スレッドランタイムで動くので、
//! `#[tokio::test]` の中から呼ぶとランタイムが二重になる（#705 と同型）。同期 `#[test]` ＋
//! 同期 `Server::new()` で書く。`async fn` である [`check_rest_response`] 側だけ
//! `#[tokio::test]` ＋ `Server::new_async()`。

use super::*;
use crate::infrastructure::http_client::new_client;
use mockito::{Mock, Server, ServerGuard};
use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// ─── 共通ヘルパー ─────────────────────────────────────────────────────────────

/// `status` と `body` を返すモックを立て、そこへ GET した実レスポンスを返す。
///
/// `ServerGuard` と `Mock` も一緒に返すのは、**ボディを読むのは呼び出し側**（`on_error` の
/// `r.text().await`）だから。サーバーを先に落とすとボディの読み出しが壊れる。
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
        .expect("モックサーバーが応答するはず");
    (server, mock, response)
}

/// 早期 drop 観測用の生 TCP サーバー。1 接続だけ受け、200 のヘッダを返した後は
/// **終わらないチャンク列**を書き続ける。
///
/// 戻り値のチャンネルには終了理由が 1 度だけ流れる:
/// - `Err(_)`: 書き込みが失敗した ＝ クライアント側が接続を切った（＝ダウンロードが打ち切られた）
/// - `Ok(bytes)`: 上限まで書き切れてしまった ＝ 誰も切らずに受信し続けた
///
/// 書き込みタイムアウトを張ってあるので、相手が切りも受けもしない場合でも吊らない。
fn serve_endless_body() -> (u16, mpsc::Receiver<io::Result<usize>>) {
    /// 32KiB × 2048 = 64MiB。ローカルループバックなら受信し続ける実装でも数秒で到達する。
    const MAX_CHUNKS: usize = 2048;
    const CHUNK_SIZE: usize = 32 * 1024;

    let listener = TcpListener::bind("127.0.0.1:0").expect("ループバックへの bind は成功するはず");
    let port = listener
        .local_addr()
        .expect("bind 済みなら local_addr は取れる")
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
        // リクエストヘッダを読み飛ばす（ボディは無い）。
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
        // 相手が受けも切りもしない異常時に吊らないための保険。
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

/// 与えたチャンク列を流し切って閉じたチャンネルから [`CloudStreamingReader`] を作る。
///
/// ダウンロードスレッドを起こさずに `read()` の状態機械（`pending` / `pending_offset`）だけを
/// 駆動するため、送信側は同期的に全件詰めてから drop する（＝送信で詰まらないよう容量を確保）。
fn reader_over(chunks: Vec<io::Result<Vec<u8>>>) -> CloudStreamingReader {
    let (tx, rx) = mpsc::sync_channel::<io::Result<Vec<u8>>>(chunks.len().max(1));
    for chunk in chunks {
        tx.send(chunk).expect("容量を確保しているので詰まらない");
    }
    drop(tx);
    CloudStreamingReader::new(rx)
}

// ─── check_rest_response ──────────────────────────────────────────────────────

/// 2xx は元のレスポンスをそのまま返す。ボディは未消費で、呼び出し元が後段で読める
/// （各 FS が `.json()` / `.text()` を続ける前提）。`on_error` は呼ばれない。
#[tokio::test]
async fn check_rest_response_returns_success_response_unconsumed() {
    let (_server, _mock, response) = respond_with(200, r#"{"ok":true}"#).await;
    let called = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&called);

    let ok = check_rest_response(response, |_r, _status| async move {
        flag.store(true, Ordering::SeqCst);
        // `AppError::*` の引数に日本語リテラルを置かない（#1652）。呼ばれないことは
        // `called` フラグで確かめるので、この文言は画面にも assert にも出ない。
        AppError::InternalError("on_error must not be called".to_string().into())
    })
    .await
    .expect("2xx は Ok で返るはず");

    assert_eq!(ok.status().as_u16(), 200);
    assert_eq!(
        ok.text().await.expect("ボディは未消費のはず"),
        r#"{"ok":true}"#
    );
    assert!(!called.load(Ordering::SeqCst), "2xx で on_error を呼ばない");
}

/// 200 以外の 2xx（201 Created / 202 Accepted / 204 No Content）も同じく素通し。
/// 判定は `is_success()` であって `== 200` ではない。
#[tokio::test]
async fn check_rest_response_passes_through_all_2xx() {
    for status in [201u16, 202, 204] {
        let (_server, _mock, response) = respond_with(status as usize, "").await;

        let ok = check_rest_response(response, |_r, s| async move {
            AppError::InternalError(format!("on_error must not be called: {}", s).into())
        })
        .await
        .unwrap_or_else(|e| panic!("HTTP {} は Ok で返るはず: {:?}", status, e));

        assert_eq!(ok.status().as_u16(), status);
    }
}

/// 401 はこの層が横取りして [`AppError::Unauthorized`] にする。プロバイダー固有の
/// `on_error` は**呼ばれない**（呼ばれるとトークン再取得の分岐がメッセージに化ける）。
#[tokio::test]
async fn check_rest_response_maps_401_to_unauthorized() {
    let (_server, _mock, response) = respond_with(401, "invalid_access_token").await;
    let called = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&called);

    let err = check_rest_response(response, |_r, _status| async move {
        flag.store(true, Ordering::SeqCst);
        // `AppError::*` の引数に日本語リテラルを置かない（#1652）。呼ばれないことは
        // `called` フラグで確かめるので、この文言は画面にも assert にも出ない。
        AppError::InternalError("on_error must not be called".to_string().into())
    })
    .await
    .expect_err("401 は Err で返るはず");

    assert!(
        matches!(err, AppError::Unauthorized),
        "401 は Unauthorized のはずが {:?}",
        err
    );
    assert!(!called.load(Ordering::SeqCst), "401 で on_error を呼ばない");
}

/// 401 以外のエラーは `on_error` へ丸投げする。渡される `status` は元のステータスと一致し、
/// レスポンスの**ボディは未消費**（各プロバイダーが `r.text()` で本文をメッセージに載せる）。
#[tokio::test]
async fn check_rest_response_delegates_other_statuses_to_on_error() {
    for status in [403u16, 404, 409, 429, 500, 503] {
        let body = format!("server said {}", status);
        let (_server, _mock, response) = respond_with(status as usize, &body).await;
        let seen: Arc<Mutex<Option<(u16, String)>>> = Arc::new(Mutex::new(None));
        let sink = Arc::clone(&seen);

        let err = check_rest_response(response, |r, s| async move {
            let text = r.text().await.unwrap_or_default();
            *sink.lock().expect("毒されていない") = Some((s.as_u16(), text.clone()));
            AppError::InternalError(format!("HTTP {} — {}", s, text).into())
        })
        .await
        .unwrap_err();

        let (seen_status, seen_body) = seen
            .lock()
            .expect("毒されていない")
            .clone()
            .unwrap_or_else(|| panic!("HTTP {} で on_error が呼ばれるはず", status));
        assert_eq!(seen_status, status, "on_error へ渡る status");
        assert_eq!(seen_body, body, "on_error からボディが読めるはず");
        assert!(
            matches!(&err, AppError::InternalError(m) if m.to_string().contains(&body)),
            "on_error の戻り値がそのまま返るはずが {:?}",
            err
        );
    }
}

/// ボディが空のエラー応答でも `on_error` は呼ばれ、本文は空文字として読める
/// （各プロバイダーの `unwrap_or_default()` が前提にしている形）。
#[tokio::test]
async fn check_rest_response_delegates_with_empty_body() {
    let (_server, _mock, response) = respond_with(500, "").await;
    let seen: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&seen);

    let err = check_rest_response(response, |r, s| async move {
        let text = r.text().await.unwrap_or_default();
        *sink.lock().expect("毒されていない") = Some(text.clone());
        AppError::InternalError(format!("HTTP {} — {}", s, text).into())
    })
    .await
    .unwrap_err();

    assert_eq!(
        seen.lock().expect("毒されていない").clone(),
        Some(String::new())
    );
    assert!(
        matches!(&err, AppError::InternalError(m) if m.to_string() == "HTTP 500 Internal Server Error — ")
    );
}

/// 3xx も `is_success()` は false ＝ エラー扱いで `on_error` へ行く。
/// （`Location` を付けなければ reqwest は追従しないので、そのまま 302 が観測できる）
#[tokio::test]
async fn check_rest_response_treats_redirect_as_error() {
    let (_server, _mock, response) = respond_with(302, "moved").await;
    let seen = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&seen);

    let _ = check_rest_response(response, |_r, s| async move {
        *sink.lock().expect("毒されていない") = Some(s.as_u16());
        AppError::InternalError(format!("HTTP {}", s).into())
    })
    .await
    .expect_err("3xx は成功扱いにしない");

    assert_eq!(seen.lock().expect("毒されていない").clone(), Some(302));
}

// ─── display_name_at ──────────────────────────────────────────────────────────

/// 範囲内なら `names[i]` を使う（fallback の item_id ではなく実名を出す — #467）。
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

/// 範囲外（末尾の 1 つ先・空スライス）は fallback。names の長さと item 数がずれても
/// パニックせず item_id 表示に落ちる。
#[test]
fn display_name_at_falls_back_out_of_range() {
    let names = vec!["alpha.txt".to_string()];
    assert_eq!(display_name_at(Some(&names), 1, "id-1"), "id-1");
    assert_eq!(display_name_at(Some(&names), 99, "id-99"), "id-99");

    let empty: Vec<String> = Vec::new();
    assert_eq!(display_name_at(Some(&empty), 0, "id-0"), "id-0");
}

/// `names` 自体が無い（呼び出し元が実名を引き回していない経路）なら fallback。
#[test]
fn display_name_at_falls_back_when_names_absent() {
    assert_eq!(display_name_at(None, 0, "gdrive-id"), "gdrive-id");
    assert_eq!(display_name_at(None, 3, "box-id"), "box-id");
}

// ─── CloudStreamingReader ─────────────────────────────────────────────────────

/// バッファがチャンクより小さいときは、同じチャンクを複数回に分けて吐く
/// （`pending_offset` の加算と残量計算）。
#[test]
fn reader_splits_chunk_across_small_buffers() {
    let mut reader = reader_over(vec![Ok(b"hello world".to_vec())]);
    let mut buf = [0u8; 4];

    assert_eq!(reader.read(&mut buf).expect("読めるはず"), 4);
    assert_eq!(&buf, b"hell");
    assert_eq!(reader.read(&mut buf).expect("読めるはず"), 4);
    assert_eq!(&buf, b"o wo");
    assert_eq!(reader.read(&mut buf).expect("読めるはず"), 3);
    assert_eq!(&buf[..3], b"rld");
    assert_eq!(reader.read(&mut buf).expect("読めるはず"), 0, "EOF");
}

/// バッファが十分大きくても 1 回の `read` は 1 チャンク分で返り、チャンク境界ちょうどで
/// `pending` がクリアされる。全チャンクを繋ぐと元のバイト列になる。
#[test]
fn reader_returns_one_chunk_per_read_and_concatenates() {
    let mut reader = reader_over(vec![
        Ok(b"abc".to_vec()),
        Ok(b"de".to_vec()),
        Ok(b"f".to_vec()),
    ]);
    let mut buf = [0u8; 16];

    assert_eq!(reader.read(&mut buf).expect("読めるはず"), 3);
    assert_eq!(&buf[..3], b"abc");
    assert_eq!(reader.read(&mut buf).expect("読めるはず"), 2);
    assert_eq!(&buf[..2], b"de");
    assert_eq!(reader.read(&mut buf).expect("読めるはず"), 1);
    assert_eq!(&buf[..1], b"f");
    assert_eq!(reader.read(&mut buf).expect("読めるはず"), 0, "EOF");

    let mut all = Vec::new();
    reader_over(vec![
        Ok(b"abc".to_vec()),
        Ok(b"de".to_vec()),
        Ok(b"f".to_vec()),
    ])
    .read_to_end(&mut all)
    .expect("読み切れるはず");
    assert_eq!(all, b"abcdef");
}

/// 空チャンクが来ても `Ok(0)` を返してはいけない。`read` が 0 を返すと呼び出し元は EOF と
/// 解釈してダウンロードを打ち切るため、**後続のチャンクを待ち続ける**のが正。
#[test]
fn reader_treats_empty_chunk_as_skip_not_eof() {
    let mut reader = reader_over(vec![Ok(Vec::new()), Ok(b"tail".to_vec())]);
    let mut buf = [0u8; 8];

    assert_eq!(
        reader.read(&mut buf).expect("読めるはず"),
        4,
        "空チャンクで偽 EOF を返さない"
    );
    assert_eq!(&buf[..4], b"tail");
}

/// ストリーム途中のエラーはそのまま `read` の `Err` として伝わる。既に受け取り済みの
/// バイト列は先に吐き切ってから、次の `read` でエラーになる。
#[test]
fn reader_propagates_stream_error_after_flushing_pending() {
    let mut reader = reader_over(vec![
        Ok(b"partial".to_vec()),
        Err(io::Error::other("boom: connection reset")),
    ]);
    let mut buf = [0u8; 16];

    assert_eq!(reader.read(&mut buf).expect("先に受信済みの分は読める"), 7);
    assert_eq!(&buf[..7], b"partial");

    let err = reader.read(&mut buf).expect_err("エラーが伝わるはず");
    assert!(
        err.to_string().contains("boom"),
        "元のメッセージが残るはずが {}",
        err
    );

    // エラー送出でチャンネルは閉じているので、以降は EOF。
    assert_eq!(reader.read(&mut buf).expect("EOF になるはず"), 0);
}

/// 送信側が drop されたら EOF。EOF は何度読んでも `Ok(0)`（`read_to_end` が回り続けない）。
#[test]
fn reader_reports_eof_when_sender_dropped() {
    let mut reader = reader_over(Vec::new());
    let mut buf = [0u8; 8];

    assert_eq!(reader.read(&mut buf).expect("EOF"), 0);
    assert_eq!(reader.read(&mut buf).expect("EOF は繰り返し安全"), 0);
}

// ─── spawn_streaming_download ─────────────────────────────────────────────────

/// 正常系: レスポンスボディが（複数チャンクに割れても）欠けも重複もなく読み切れる。
#[test]
fn spawn_streaming_download_streams_whole_body() {
    // バウンデッドチャンネル（容量 4）を確実に何周もさせるサイズにする。
    let payload: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();

    let mut server = Server::new();
    let mock = server
        .mock("GET", "/file")
        .with_status(200)
        .with_body(payload.clone())
        .expect(1)
        .create();

    let request = new_client().get(format!("{}/file", server.url()));
    let mut reader = spawn_streaming_download(request, |r| async move {
        Ok::<_, AppError>(r)
    })
    .expect("検査を通れば開けるはず");

    let mut got = Vec::new();
    reader.read_to_end(&mut got).expect("読み切れるはず");

    assert_eq!(got.len(), payload.len());
    assert_eq!(got, payload);
    mock.assert();
}

/// `check` が返したエラー（各クラウド固有のエラー整形）は、**リーダーを返す前**に
/// 表面化する（#1864）。
///
/// **`read` まで待たないことが要点。** 遅延のままだと `cross_fs_copy_items` が
/// `open_write` を済ませてしまい、1 バイトも運べていないのに宛先に 0 バイトの器が残る。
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
    .expect("check のエラーはリーダーを返す前に伝わるはず");
    assert!(
        err.to_string()
            .contains("Dropbox download failed: HTTP 404"),
        "固有メッセージが残るはずが {}",
        err
    );
}

/// `check` が `AppError` を返す側（簡易REST三種）は、**種別が保たれる**（#1864）。
///
/// `io::Error::other(e.to_string())` を挟んでいた頃は、どんな `AppError` も
/// `AppError::Io` に化けて表示が `error-io`（「入出力エラーが発生しました: …」）になり、
/// Box の web_link のように「非対応」と言うべき失敗を言えなかった。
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
    .expect("エラーになるはず");
    assert!(
        matches!(err, AppError::Unsupported),
        "`AppError` の種別が保たれるはずが {:?}",
        err
    );
}

/// リクエスト送信そのものの失敗（接続不能）もリーダーを返す前のエラーになる。`check` は
/// 呼ばれない。
///
/// 宛先はポート 0 ＝ 接続先として常に不正な番号。空きポートを bind して即 drop する手も
/// あるが、それだと drop から connect までの隙間で他プロセスに奪われうる（偶発的に接続が
/// 成功してテストが赤くなる）ので、そもそも誰も listen できない番号を使う。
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
    .expect("接続拒否はエラーになるはず");
    assert!(!err.to_string().is_empty());
    assert!(
        !called.load(Ordering::SeqCst),
        "送信に失敗したら check は呼ばれない"
    );
}

/// リーダーを途中で drop したら、ダウンロード側も止まる（`tx.send` の失敗で打ち切る）。
///
/// **観測点はサーバー側**。モックサーバーで「もう 1 本流せる」ことを見るだけでは、
/// 送信失敗を無視して本文を最後まで読み切る実装へ退行しても緑のままになる（PR#1221 のレビュー指摘）。
/// ここでは終わらないボディを書き続ける生 TCP サーバーを立て、**クライアント側が接続を切ったせいで
/// サーバーの書き込みが失敗する**ことを assert する。打ち切られなければ上限まで書けてしまい、
/// テストは赤になる。
#[test]
fn spawn_streaming_download_stops_downloading_when_reader_dropped() {
    let (port, outcome) = serve_endless_body();

    let mut reader = spawn_streaming_download(
        new_client().get(format!("http://127.0.0.1:{}/endless", port)),
        |r| async move { Ok::<_, AppError>(r) },
    )
    .expect("検査を通れば開けるはず");
    let mut head = [0u8; 16];
    assert!(
        reader.read(&mut head).expect("先頭は読めるはず") > 0,
        "まずストリームが始まっていること"
    );

    drop(reader);

    match outcome
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("サーバースレッドが結果を返すはず")
    {
        // 期待: リーダーの drop → `tx.send` 失敗 → ダウンロード打ち切り → 接続断 → 書き込み失敗。
        Err(_) => {}
        Ok(wrote) => panic!(
            "リーダーを drop した後も {} バイト受け取られ続けた＝ダウンロードが止まっていない",
            wrote
        ),
    }
}
