//! [`transfer`](super) の単体テスト（mockito）。
//!
//! 見るのは**送った暗号文・オフセット・`p` の鍵**と、**照合（MAC・長さ）**、そして
//! **`flush` されなかった書き込みが何も作らないこと**（モジュール doc の「Drop では確定しない」）。
//! 暗号文の期待値は M1 の `crypto`（CTR は SDK の公式ベクトルで検証済み）で組む。

use std::sync::Mutex;

use mockito::{Matcher, Mock, Server, ServerGuard};

use super::*;
use crate::infrastructure::mega_filesystem::crypto::unpack_file_key;

const CS_PATH: &str = r"^/cs\?id=[a-z]{10}$";
const KEY: [u8; 16] = [0x11; 16];
const NONCE: [u8; 8] = [0x22; 8];
const MASTER: [u8; 16] = [0x33; 16];
const TOKEN: &str = "TOKEN_TOKEN_TOKEN_TOKEN_TOKEN_TOKEN1";

fn client_for(server: &ServerGuard) -> Arc<MegaClient> {
    Arc::new(MegaClient::new(server.url()).unwrap())
}

fn content(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 + 7) as u8).collect()
}

/// `KEY` / `NONCE` で `data` を送ったときの、チャンクごとの暗号文とメタ MAC。
fn expected_chunks(data: &[u8]) -> (Vec<(u64, Vec<u8>)>, [u8; 8]) {
    let mut chunks = Vec::new();
    let mut macs = Vec::new();
    for (start, len) in chunk_boundaries(data.len() as u64) {
        let plain = &data[start as usize..(start + len) as usize];
        macs.push(chunk_mac(&KEY, &NONCE, plain));
        let mut body = plain.to_vec();
        aes_ctr_apply(&KEY, &NONCE, start, &mut body);
        chunks.push((start, body));
    }
    (chunks, condense_macs(&macs, &KEY))
}

/// `p` に載るはずの `k`（マスター鍵で包んだノード鍵）。
fn expected_wrapped_key(meta_mac: &[u8; 8]) -> String {
    let mut wrapped = pack_file_key(&KEY, &NONCE, meta_mac);
    aes_ecb_encrypt(&MASTER, &mut wrapped).unwrap();
    b64_encode(&wrapped)
}

fn mock_upload_url(server: &mut ServerGuard, size: u64) -> Mock {
    let url = format!("{}/ul", server.url());
    server
        .mock("POST", Matcher::Regex(CS_PATH.into()))
        .match_body(Matcher::Regex(format!(r#""a":"u".*"s":{size}\b"#)))
        .with_body(format!(r#"[{{"p":"{url}"}}]"#))
        .create()
}

fn mock_chunk(server: &mut ServerGuard, offset: u64, body: Vec<u8>, last: bool) -> Mock {
    server
        .mock("POST", format!("/ul/{offset}").as_str())
        .match_body(Matcher::from(body))
        .with_body(if last { TOKEN } else { "" })
        .create()
}

fn mock_put(server: &mut ServerGuard, body_regex: String, expect: usize) -> Mock {
    server
        .mock("POST", Matcher::Regex(CS_PATH.into()))
        .match_body(Matcher::Regex(body_regex))
        .with_body(r#"[{"f":[{"h":"NEWHANDL","p":"PARENT01","u":"U","t":0,"a":"x","k":"y","s":1,"ts":1}]}]"#)
        .expect(expect)
        .create()
}

fn target(overwrite: Option<&str>) -> UploadTarget {
    UploadTarget {
        parent: "PARENT01".into(),
        name: "a.bin".into(),
        overwrite: overwrite.map(str::to_string),
        master_key: MASTER,
    }
}

type Created = Arc<Mutex<Vec<String>>>;

fn recorder() -> (Created, OnCreated) {
    let seen: Created = Arc::default();
    let sink = seen.clone();
    (
        seen,
        Box::new(move |nodes: &[RawNode]| {
            sink.lock()
                .unwrap()
                .extend(nodes.iter().map(|n| n.h.clone()));
        }),
    )
}

fn writer(
    server: &ServerGuard,
    size_hint: Option<u64>,
    overwrite: Option<&str>,
    cancel: Option<Arc<AtomicBool>>,
    on_created: OnCreated,
) -> MegaWriter {
    MegaWriter::start_with_key(
        client_for(server),
        target(overwrite),
        size_hint,
        None,
        cancel,
        on_created,
        KEY,
        NONCE,
    )
    .unwrap()
}

// ─── アップロード ────────────────────────────────────────────────────

/// 2 チャンク（128 KiB + 端数）を正しいオフセットと暗号文で送り、`flush` で `p` を 1 回だけ送る。
/// `p` の `k` は SDK の詰め方（鍵 ^ (ノンス || メタ MAC) || ノンス || メタ MAC）をマスター鍵で包んだ値。
#[test]
fn writer_streams_chunks_and_creates_node_on_flush() {
    let data = content(200_000);
    let (chunks, meta) = expected_chunks(&data);
    assert_eq!(chunks.len(), 2);
    let mut server = Server::new();
    let u = mock_upload_url(&mut server, data.len() as u64);
    let c0 = mock_chunk(&mut server, chunks[0].0, chunks[0].1.clone(), false);
    let c1 = mock_chunk(&mut server, chunks[1].0, chunks[1].1.clone(), true);
    let k = regex::escape(&expected_wrapped_key(&meta));
    let p = mock_put(
        &mut server,
        format!(r#""a":"p".*"h":"{TOKEN}".*"k":"{k}".*"t":"PARENT01""#),
        1,
    );
    let (created, on_created) = recorder();
    let mut w = writer(&server, Some(data.len() as u64), None, None, on_created);
    for piece in data.chunks(7_777) {
        w.write_all(piece).unwrap();
    }
    w.flush().unwrap();
    u.assert();
    c0.assert();
    c1.assert();
    p.assert();
    assert_eq!(*created.lock().unwrap(), vec!["NEWHANDL".to_string()]);
}

/// `flush` されずに drop されたら `p` を送らない（何も作らない・既存も変えない）。
#[test]
fn writer_drop_without_flush_creates_nothing() {
    let data = content(1000);
    let (chunks, _) = expected_chunks(&data);
    let mut server = Server::new();
    let _u = mock_upload_url(&mut server, 1000);
    let _c = mock_chunk(&mut server, 0, chunks[0].1.clone(), true);
    let p = mock_put(&mut server, r#""a":"p""#.into(), 0);
    let (created, on_created) = recorder();
    {
        let mut w = writer(&server, Some(1000), None, None, on_created);
        w.write_all(&data).unwrap();
    }
    p.assert();
    assert!(created.lock().unwrap().is_empty());
}

/// 名乗ったサイズに届かないまま `flush` されたらエラーで、`p` を送らない。
#[test]
fn writer_short_content_errors_and_creates_nothing() {
    let mut server = Server::new();
    let _u = mock_upload_url(&mut server, 1000);
    let p = mock_put(&mut server, r#""a":"p""#.into(), 0);
    let (_, on_created) = recorder();
    let mut w = writer(&server, Some(1000), None, None, on_created);
    w.write_all(&content(999)).unwrap();
    assert!(w.flush().is_err());
    p.assert();
}

/// 名乗ったサイズを越えて書かれたらその場でエラー。
#[test]
fn writer_rejects_more_than_declared() {
    let data = content(10);
    let (chunks, _) = expected_chunks(&data);
    let mut server = Server::new();
    let _u = mock_upload_url(&mut server, 10);
    let _c = mock_chunk(&mut server, 0, chunks[0].1.clone(), true);
    let p = mock_put(&mut server, r#""a":"p""#.into(), 0);
    let (_, on_created) = recorder();
    let mut w = writer(&server, Some(10), None, None, on_created);
    assert!(w.write_all(&content(11)).is_err());
    assert!(w.flush().is_ok(), "中断後の flush は何もしない");
    p.assert();
}

/// サイズが分からなければ溜めてから、`flush` で同じ暗号文を送る。
#[test]
fn writer_without_size_hint_spools_then_uploads() {
    let data = content(150_000);
    let (chunks, meta) = expected_chunks(&data);
    let mut server = Server::new();
    let u = mock_upload_url(&mut server, data.len() as u64);
    let c0 = mock_chunk(&mut server, chunks[0].0, chunks[0].1.clone(), false);
    let c1 = mock_chunk(&mut server, chunks[1].0, chunks[1].1.clone(), true);
    let k = regex::escape(&expected_wrapped_key(&meta));
    let p = mock_put(&mut server, format!(r#""a":"p".*"k":"{k}""#), 1);
    let (created, on_created) = recorder();
    let mut w = writer(&server, None, None, None, on_created);
    w.write_all(&data).unwrap();
    // サイズが決まるまで `u` は送らない。
    u.expect(1);
    w.flush().unwrap();
    c0.assert();
    c1.assert();
    p.assert();
    assert_eq!(created.lock().unwrap().len(), 1);
}

/// 0 バイトは空の POST を 1 回送り、返った完了トークンをノード化する（実測した手順）。
#[test]
fn writer_zero_bytes_posts_one_empty_chunk() {
    let mut server = Server::new();
    let _u = mock_upload_url(&mut server, 0);
    let c = mock_chunk(&mut server, 0, Vec::new(), true);
    let p = mock_put(&mut server, format!(r#""a":"p".*"h":"{TOKEN}""#), 1);
    let (_, on_created) = recorder();
    let mut w = writer(&server, Some(0), None, None, on_created);
    w.flush().unwrap();
    c.assert();
    p.assert();
}

/// チャンクの応答が解釈できない（`InvalidData`）なら再送しない（送り直しても変わらない）。
#[test]
fn writer_does_not_resend_a_chunk_after_an_unrecognized_response() {
    let data = content(10);
    let (chunks, _) = expected_chunks(&data);
    let mut server = Server::new();
    let _u = mock_upload_url(&mut server, 10);
    let chunk = server
        .mock("POST", "/ul/0")
        .match_body(Matcher::from(chunks[0].1.clone()))
        .with_body("<html>not a token</html>")
        .expect(1)
        .create();
    let p = mock_put(&mut server, r#""a":"p""#.into(), 0);
    let (_, on_created) = recorder();
    let mut w = writer(&server, Some(10), None, None, on_created);
    let _ = w.write_all(&data);
    assert!(w.flush().is_err());
    chunk.assert();
    p.assert();
}

/// 上書きは `p` の `ov` に既存ノードを載せる。
#[test]
fn writer_overwrite_sends_ov() {
    let data = content(5);
    let (chunks, _) = expected_chunks(&data);
    let mut server = Server::new();
    let _u = mock_upload_url(&mut server, 5);
    let _c = mock_chunk(&mut server, 0, chunks[0].1.clone(), true);
    let p = mock_put(&mut server, r#""ov":"OLDHANDL""#.into(), 1);
    let (_, on_created) = recorder();
    let mut w = writer(&server, Some(5), Some("OLDHANDL"), None, on_created);
    w.write_all(&data).unwrap();
    w.flush().unwrap();
    p.assert();
}

/// キャンセルされたら書き込みがエラーになり、`p` を送らない。
#[test]
fn writer_cancel_aborts_without_creating() {
    let mut server = Server::new();
    let _u = mock_upload_url(&mut server, 1000);
    let p = mock_put(&mut server, r#""a":"p""#.into(), 0);
    let cancel = Arc::new(AtomicBool::new(false));
    let (_, on_created) = recorder();
    let mut w = writer(&server, Some(1000), None, Some(cancel.clone()), on_created);
    w.write_all(&content(100)).unwrap();
    cancel.store(true, Ordering::Relaxed);
    assert!(w.write_all(&content(100)).is_err());
    assert!(w.flush().is_ok(), "中断後の flush は何もしない");
    p.assert();
}

// ─── ダウンロード ────────────────────────────────────────────────────

fn file_key(meta: [u8; 8]) -> FileKey {
    unpack_file_key(&pack_file_key(&KEY, &NONCE, &meta))
}

fn mock_download_url(server: &mut ServerGuard, size: u64) {
    let url = format!("{}/dl", server.url());
    server
        .mock("POST", Matcher::Regex(CS_PATH.into()))
        .match_body(Matcher::Regex(r#""a":"g""#.into()))
        .with_body(format!(r#"[{{"g":"{url}","s":{size}}}]"#))
        .create();
}

fn encrypted(data: &[u8]) -> Vec<u8> {
    let mut body = data.to_vec();
    aes_ctr_apply(&KEY, &NONCE, 0, &mut body);
    body
}

fn read_all(reader: &mut dyn Read) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    // 小さな読み出し幅で、チャンク境界をまたぐ MAC の振り分けも通す。
    let mut buf = [0u8; 4093];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&buf[..n]);
    }
}

/// 全体を読むと平文が戻り、メタ MAC が合えば正常終了する（複数チャンク）。
#[test]
fn reader_decrypts_and_verifies_mac() {
    let data = content(600_000);
    let (_, meta) = expected_chunks(&data);
    let mut server = Server::new();
    mock_download_url(&mut server, data.len() as u64);
    let dl = server
        .mock("GET", format!("/dl/0-{}", data.len() - 1).as_str())
        .with_body(encrypted(&data))
        .create();
    let client = MegaClient::new(server.url()).unwrap();
    let mut reader =
        open_reader(&client, "HANDLE01", file_key(meta), data.len() as u64, None).unwrap();
    assert_eq!(read_all(&mut reader).unwrap(), data);
    dl.assert();
}

/// 内容が 1 バイトでも違えば、最後の読み出しが `InvalidData`（MAC 不一致）。
#[test]
fn reader_reports_mac_mismatch() {
    let data = content(300_000);
    let (_, meta) = expected_chunks(&data);
    let mut body = encrypted(&data);
    body[200_000] ^= 1;
    let mut server = Server::new();
    mock_download_url(&mut server, data.len() as u64);
    server
        .mock("GET", format!("/dl/0-{}", data.len() - 1).as_str())
        .with_body(body)
        .create();
    let client = MegaClient::new(server.url()).unwrap();
    let mut reader =
        open_reader(&client, "HANDLE01", file_key(meta), data.len() as u64, None).unwrap();
    let err = read_all(&mut reader).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}

/// 本文が名乗った長さより短く終われば `UnexpectedEof`（途中で切れた内容を完結扱いしない）。
#[test]
fn reader_reports_truncated_body() {
    let data = content(1000);
    let (_, meta) = expected_chunks(&data);
    let mut server = Server::new();
    mock_download_url(&mut server, 1000);
    server
        .mock("GET", "/dl/0-999")
        .with_body(encrypted(&data[..600]))
        .create();
    let client = MegaClient::new(server.url()).unwrap();
    let mut reader = open_reader(&client, "HANDLE01", file_key(meta), 1000, None).unwrap();
    let err = read_all(&mut reader).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
}

/// 先頭だけの読み出しは範囲だけを取り、MAC は照合しない。
#[test]
fn reader_with_limit_fetches_only_the_range() {
    let data = content(5000);
    let mut server = Server::new();
    mock_download_url(&mut server, 5000);
    let dl = server
        .mock("GET", "/dl/0-99")
        .with_body(encrypted(&data[..100]))
        .create();
    let client = MegaClient::new(server.url()).unwrap();
    // メタ MAC はわざと違う値（照合すれば失敗する）。
    let mut reader = open_reader(&client, "HANDLE01", file_key([9; 8]), 5000, Some(100)).unwrap();
    assert_eq!(read_all(&mut reader).unwrap(), data[..100]);
    dl.assert();
}

/// 0 バイトのファイルは通信せず空を返す。
#[test]
fn reader_of_empty_file_does_not_touch_the_network() {
    let server = Server::new();
    let client = MegaClient::new(server.url()).unwrap();
    let mut reader = open_reader(&client, "HANDLE01", file_key([0; 8]), 0, None).unwrap();
    assert!(read_all(&mut reader).unwrap().is_empty());
}

/// ストレージサーバーの 429 は 0.5 秒待って同じ範囲を取り直す（本番の読み出し経路で）。
#[test]
fn reader_retries_429_after_half_a_second() {
    let data = content(4);
    let (_, meta) = expected_chunks(&data);
    let mut server = Server::new();
    mock_download_url(&mut server, 4);
    let first = server
        .mock("GET", "/dl/0-3")
        .with_status(429)
        .expect(1)
        .create();
    let second = server
        .mock("GET", "/dl/0-3")
        .with_body(encrypted(&data))
        .expect(1)
        .create();
    let client = MegaClient::new(server.url()).unwrap();
    let started = std::time::Instant::now();
    let mut reader = open_reader(&client, "HANDLE01", file_key(meta), 4, None).unwrap();
    assert!(started.elapsed() >= std::time::Duration::from_millis(500));
    assert_eq!(read_all(&mut reader).unwrap(), data);
    first.assert();
    second.assert();
}

/// 429 が続けば上限で諦め、エラーを返す（無限に待たない）。
#[test]
fn reader_gives_up_on_persistent_429() {
    let mut server = Server::new();
    mock_download_url(&mut server, 4);
    let throttled = server
        .mock("GET", "/dl/0-3")
        .with_status(429)
        .expect(THROTTLE_ATTEMPTS as usize)
        .create();
    let client = MegaClient::new(server.url()).unwrap();
    assert!(open_reader(&client, "HANDLE01", file_key([0; 8]), 4, None).is_err());
    throttled.assert();
}

/// 転送クォータ超過（509）は `open_reader` の時点で残り時間付きのエラーになる。
#[test]
fn reader_reports_transfer_quota() {
    let mut server = Server::new();
    mock_download_url(&mut server, 10);
    server
        .mock("GET", "/dl/0-9")
        .with_status(509)
        .with_header("X-MEGA-Time-Left", "120")
        .create();
    let client = MegaClient::new(server.url()).unwrap();
    let Err(err) = open_reader(&client, "HANDLE01", file_key([0; 8]), 10, None) else {
        panic!("509 must fail");
    };
    assert!(err.to_string().contains("120"), "{err}");
}
