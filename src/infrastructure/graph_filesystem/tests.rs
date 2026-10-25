//! Graph 双子共通の転送層（`open_write` の振り分け・[`writer`]・[`download`]）のテスト（#891）。
//!
//! [`GraphProvider`] を最小実装した [`TestProvider`] 経由で検証する。OneDrive /
//! SharePoint の実プロバイダーはパス解析（`Documents` を url_prefix 側へ寄せる、
//! `site|drive|path` のパイプ形式など）が挟まるため、期待 URL がプロバイダー固有の
//! 事情に引きずられる。ここで検証したいのは**プロバイダー非依存の転送層**なので、
//! `item_path` をそのまま返すプロバイダーで直結させる。
//!
//! チャンク 1 件の HTTP 仕様（Content-Range の境界計算・5xx リトライ・4xx 即失敗）は
//! `chunk_uploader` 側の [`crate::infrastructure::chunk_uploader::GraphApiChunkStrategy`]
//! のテスト（#700）が持つ。こちらは writer → バックグラウンドタスク → HTTP の**接続**を見る。
//!
//! 注: `open_write` / `open_read` は内部が `block_on_async` のため、`#[tokio::test]` の中で
//! 呼ぶとランタイムの二重駆動でハングする。同期 `#[test]` ＋同期 `Server::new()` で書くこと
//! （#705 で実測）。

use super::*;
use crate::domain::file_system::VecSink;
use crate::infrastructure::upload_config::SESSION_CHUNK_SIZE;
use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
use mockito::{Matcher, Server};
use std::io::{Read, Write};

// ─── 最小プロバイダー ─────────────────────────────────────────────────────

/// `item_path` をパス文字列そのものとして扱う最小の [`GraphProvider`]。
///
/// content_root は `{base_url}/drives/testdrive` なので、転送層が組み立てる URL は
/// `/drives/testdrive/root:/{item_path}:/content` のように一目で追える形になる。
struct TestProvider;

const TEST_TOKEN: &str = "test_token";

impl GraphProvider for TestProvider {
    type Ctx = String;

    const SERVICE_NAME: &'static str = "TestGraph";

    fn make_error(msg: String) -> AppError {
        AppError::InternalError(msg.into())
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
        // コピーの要求ボディに載せるだけ（#1387 のテストが使う）。移動は検証しない。
        Ok(serde_json::json!({ "parentReference": { "path": "dst" } }))
    }

    async fn list_sharing_url(
        _fs: &GraphFileSystem<Self>,
        _url: &str,
    ) -> Result<Vec<FileItem>, AppError> {
        unreachable!("TestProvider は共有リンクを検証しない")
    }
}

fn test_fs(base_url: &str) -> GraphFileSystem<TestProvider> {
    let auth_service = auth_service_with_token(TEST_TOKEN, crate::domain::auth::ServiceType::Box);
    GraphFileSystem::with_provider(auth_service, TestProvider).with_base_url(base_url)
}

/// 転送対象のパス。`item_path` がそのまま URL に載る。
fn target() -> PathBuf {
    PathBuf::from("folder/a.txt")
}

const CONTENT_PATH: &str = "/drives/testdrive/root:/folder/a.txt:/content";
const SESSION_PATH: &str = "/drives/testdrive/root:/folder/a.txt:/createUploadSession";

// ─── open_write: 4 MB 閾値の振り分け ──────────────────────────────────────

/// ちょうど 4 MB（`SIMPLE_UPLOAD_LIMIT`）は一括 PUT 側。判定が `>=` に転ぶと
/// 無駄なアップロードセッションを張るため境界値で押さえる。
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
        .expect("4 MB ちょうどは一括 PUT 経路で開けるべき");
    writer.write_all(b"hello").unwrap();
    writer.flush().expect("flush で PUT が完了するべき");

    put.assert();
    no_session.assert();
}

/// 4 MB 超はアップロードセッション。作成リクエストは `:/content` を
/// `:/createUploadSession` へ書き換えた URL に、`conflictBehavior: replace` を載せて送る。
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
        .expect("4 MB 超はアップロードセッション経路で開けるべき");
    // 中身を書かずに閉じる。セッションは張られるが 1 バイトも送っていないため、
    // アップロードは完了していない＝ flush は失敗として返す（#1553）。
    // 成功を返すと「書けた」と嘘をつくことになる（サーバー上にファイルは無い）。
    writer
        .flush()
        .expect_err("1 バイトも送っていないなら成功を返してはならない");

    session.assert();
    no_put.assert();
}

/// サイズ不明（`size_hint = None`）は「4 MB を超えるかもしれない」側に倒し、
/// アップロードセッションを使う。一括 PUT に倒すと大きなファイルで必ず失敗する。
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
        .expect("サイズ不明でも開けるべき");
    // ここで見たいのは経路の選択（POST が飛ぶこと）。中身が空なので flush 自体は
    // 失敗する（上のテストと同じ理由。#1553）。
    let _ = writer.flush();

    session.assert();
}

/// ドライブルート自身にはコンテンツを書けない。HTTP を投げる前にエラーにする。
///
/// `size_hint` を `None`（＝アップロードセッション分岐）にするのが要点。一括 PUT 分岐は
/// そもそも open 時に HTTP を投げないため、`Some(1)` で書くと 0 回アサートがガード無しでも
/// 通ってしまい、「投げる前に止めた」ことを何も検証しない。
#[test]
fn open_write_rejects_drive_root_before_any_request() {
    let mut server = Server::new();
    let no_request = server.mock("POST", Matcher::Any).expect(0).create();
    let no_put = server.mock("PUT", Matcher::Any).expect(0).create();

    let fs = test_fs(&server.url());
    let result = fs.open_write(Path::new(""), None, None, None);

    assert!(
        result.is_err(),
        "ドライブルートへの open_write は失敗するべき"
    );
    no_request.assert();
    no_put.assert();
}

/// アップロードセッションの作成が失敗したら、その場で `open_write` が失敗する。
/// ライターを返してしまうと、書き込み側は行き先の無いチャンクを送り続けることになる。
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

    // `Box<dyn Write + Send>` は Debug を実装しないため `expect_err` は使えない。
    let Err(err) = result else {
        panic!("セッション作成失敗は open_write の失敗になるべき");
    };
    assert!(
        err.to_string().contains("accessDenied"),
        "サーバーの応答本文がエラーに載るべき: {}",
        err
    );
}

// ─── GraphWriter: 一括 PUT モード ─────────────────────────────────────────

/// 複数回の `write()` はバッファに溜まり、`flush()` で 1 回だけ送られる。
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

/// 2 回目以降の `flush()` は何も送らず即 `Ok`（`BufWriter` の drop 等で二重に呼ばれる）。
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
    writer.flush().expect("2 回目の flush は Ok を返すべき");

    put.assert(); // 送信は 1 回だけ
}

/// `flush()` 後の `write()` は送信経路が無いので `BrokenPipe`。
/// 黙って `Ok` を返すと、書いたはずのバイトが消える。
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
        .expect_err("flush 後の write は失敗するべき");
    assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
}

/// PUT が失敗したら `flush()` がエラーになり、応答本文が伝わる。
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
        .expect_err("PUT 失敗は flush の失敗になるべき");
    assert!(
        err.to_string().contains("quotaExceeded"),
        "サーバーの応答本文がエラーに載るべき: {}",
        err
    );
}

// ─── GraphWriter: アップロードセッションモード ────────────────────────────

/// セッションを張り、`uploadUrl` を `{server}/session` にしたライターを返す。
///
/// `size_hint` が 4 MB 以下だと `open_write` は**一括 PUT 側へ振り分ける**。それに
/// 気付かないまま「セッションのテスト」を書くと、実際には別経路を通ったまま緑になる。
/// ここで前提を表明して取り違えを止める。
fn open_session_writer(
    server: &mut Server,
    fs: &GraphFileSystem<TestProvider>,
    size_hint: Option<u64>,
) -> Box<dyn Write + Send> {
    assert!(
        size_hint.is_none_or(|s| s as usize > SIMPLE_UPLOAD_LIMIT),
        "この size_hint ではアップロードセッションではなく一括 PUT が選ばれる"
    );
    let base = server.url();
    server
        .mock("POST", SESSION_PATH)
        .with_status(200)
        .with_body(format!(r#"{{"uploadUrl": "{}/session"}}"#, base))
        .create();
    fs.open_write(&target(), size_hint, None, None)
        .expect("アップロードセッションを開けるべき")
}

/// `SESSION_CHUNK_SIZE` を跨ぐ書き込みが境界どおりに分割され、端数は `flush()` で送られる。
/// 各チャンクの `Content-Range` を個別のモックで待ち受けるので、境界がずれると
/// 対応するモックが呼ばれず `assert()` が落ちる。
#[test]
fn upload_session_splits_at_chunk_boundary_and_flushes_remainder() {
    // セッション経路に載せるには `SIMPLE_UPLOAD_LIMIT`（4 MB）を超える必要がある。
    // `SESSION_CHUNK_SIZE` は 1.25 MiB なので、フルチャンクは 4 本が最小
    // （3 本 = 3.75 MiB では一括 PUT 側へ振り分けられてしまう）。
    const FULL_CHUNKS: usize = 4;
    const REMAINDER: usize = 100;
    let total = SESSION_CHUNK_SIZE * FULL_CHUNKS + REMAINDER;
    assert!(total > SIMPLE_UPLOAD_LIMIT, "セッション経路の前提");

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
    // 端数は `flush()` で送られる最終チャンク。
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

/// サイズ不明のまま `SESSION_CHUNK_SIZE` 未満を書いた場合、`flush()` で 1 チャンクだけ
/// 送られ、最終チャンクなので総サイズが `offset + len` で確定する（`*` のままにしない）。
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

/// サイズ既知 × 倍数 × 実アプリと同じ 8 KiB 刻みの `write_all` で駆動したとき、
/// 4 チャンクが順序どおり・境界どおりに送られる（実機再現条件のモック化）。
///
/// 実サーバーに寄せて中間チャンクは 202 Accepted、最終チャンクだけ 201 Created を返す。
/// 想定外の `Content-Range` が飛べば一致するモックが無く mockito が 501 を返すため、
/// 「余計なチャンクを送っていない」ことまで込みで検証できる。
#[test]
fn upload_session_sends_exact_chunks_when_driven_in_small_writes() {
    const CHUNKS: usize = 4;
    const WRITE_UNIT: usize = 8192; // job_manager のコピーループと同じ刻み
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

/// サイズ不明 × 書き込み量が `SESSION_CHUNK_SIZE` の倍数でも、最終チャンクで総サイズが
/// 確定する（#1553 の回帰防止）。
///
/// 旧実装は終端をチャネル切断から推測していたため、倍数のときは writer が最終チャンクを
/// 送った時点でまだ Sender を保持しており、ピークが必ず `Empty` を返して `is_last` が
/// **決定的に** false になった（＝総サイズが `*` のまま送られる）。
#[test]
fn upload_session_finalizes_total_size_on_exact_chunk_multiple() {
    const CHUNKS: usize = 2;
    let total = SESSION_CHUNK_SIZE * CHUNKS;

    let mut server = Server::new();
    // 中間チャンクは総サイズ未確定なので `*`。
    let first = server
        .mock("PUT", "/session")
        .match_header(
            "Content-Range",
            format!("bytes 0-{}/*", SESSION_CHUNK_SIZE - 1).as_str(),
        )
        .with_status(202)
        .expect(1)
        .create();
    // 最終チャンクで総サイズが offset + len に確定する。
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

/// チャンク送信が失敗したら書き込み側へ伝わる。バックグラウンドタスクが break して
/// ACK チャンネルが閉じるため、`write()` の ACK 待ちがエラーで戻る。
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

    // 1 チャンク分を書き切った時点で送信され、その ACK 待ちで失敗が返る。
    // 送信タイミングの取り違えで write が Ok になる場合に備え、flush まで含めて判定する。
    let result = writer
        .write_all(&vec![b'x'; SESSION_CHUNK_SIZE])
        .and_then(|()| writer.flush());

    assert!(
        result.is_err(),
        "チャンク送信の失敗は書き込み側へ伝わるべき"
    );
}

// ─── download: open_read ──────────────────────────────────────────────────

/// 通常のファイルは `…/root:/{item_path}:/content` から取得し、本文がそのまま読める。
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

/// ドライブルート（`item_path` が空）は `root:/…:/content` ではなく `root/content`。
/// 空の item_path をそのまま埋めると `root:/:/content` という不正な URL になる。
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

/// item_path はセグメントごとにパーセントエンコードされる（`/` は区切りとして残る）。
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

/// ダウンロードのエラーは **`open_read` の戻り**で表面化する（#1864）。
///
/// 以前はバックグラウンドスレッドを起こすだけで `open_read` が成功し、失敗は最初の
/// `read()` まで遅れていた。その間に `cross_fs_copy_items` は `open_write` を済ませて
/// しまうので、**1 バイトも運べていないのに宛先に 0 バイトの器が残る**——この test の
/// 元の doc が「空ファイルをコピーできたように見えてしまう」と書いていたのは、まさに
/// その状態を指していた。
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
        .expect("エラー応答は open_read の戻りで失敗になるべき");

    let msg = err.to_string();
    assert!(
        msg.contains(TestProvider::SERVICE_NAME) && msg.contains("itemNotFound"),
        "サービス名と応答本文がエラーに載るべき: {}",
        msg
    );
}

// ─── 作成日時（#1748）─────────────────────────────────────────────────────

/// 単一項目取得も `createdDateTime` を載せること。一覧・検索と 3 経路そろえないと、
/// プロパティ表示やナビゲーション直後の 1 件だけ作成日時が欠ける。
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
        .expect("単一項目取得は成功するべき");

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
        "作成日時と更新日時は別々に解決すべき"
    );
}

// ─── サーバーサイド検索（#1301）──────────────────────────────────────────

/// フィクスチャが申告する更新時刻（`2026-01-02T03:04:05Z`）の UNIX 秒。
const HIT_MODIFIED_EPOCH: u64 = 1_767_323_045;

/// 検索結果 1 件分の driveItem。`parent` は `parentReference.path` にそのまま載る。
fn search_hit(name: &str, parent: &str) -> String {
    format!(
        r#"{{"id": "1", "name": "{name}", "size": 7,
             "lastModifiedDateTime": "2026-01-02T03:04:05Z",
             "createdDateTime": "2025-11-05T09:02:03Z",
             "parentReference": {{ "path": "{parent}" }}}}"#
    )
}

/// [`search_hit`] が申告する作成時刻（`2025-11-05T09:02:03Z`）の UNIX 秒（#1748）。
/// [`HIT_MODIFIED_EPOCH`] とは**別の時刻**にしてある。
const HIT_CREATED_EPOCH: u64 = 1_762_333_323;

/// 検索は `…/root:/{item_path}:/search(q='…')` を叩く。
///
/// **`$select` は付けない。** 結果パスの材料（`parentReference.path` / `webUrl`）はサービスに
/// よって返る側が違うので、絞ると返らなかった側で全件が捨てられる。実測では
/// `$select=parentReference` を明示しても SharePoint は `path` を返さなかった。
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
    .expect("検索は成功するべき");

    m.assert();
    assert_eq!(sink.items.len(), 1);
    assert_eq!(sink.items[0].name, "report.txt");
    // 結果のパスは `parentReference.path` から復元した item_path。ここを取り違えると
    // 型は通るのに開けない項目になる。
    assert_eq!(sink.items[0].path, PathBuf::from("folder/Sub/report.txt"));
    assert_eq!(sink.items[0].size, 7);
    assert_eq!(sink.items[0].file_type, FileType::File);
    assert_eq!(
        sink.items[0].last_modified,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(HIT_MODIFIED_EPOCH))
    );
    // 作成日時（#1748）。`$select` を付けていないので既定プロパティとして返る。
    assert_eq!(
        sink.items[0].created,
        Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(HIT_CREATED_EPOCH))
    );
    assert_ne!(
        sink.items[0].created, sink.items[0].last_modified,
        "作成日時と更新日時は別々に解決すべき"
    );
}

/// ドライブルート起点では `…/root/search(q='…')`（`root:` 形式ではない）。
/// ルート直下の項目は `parentReference.path` が `root:` で終わり、item_path は名前だけになる。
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
        .expect("ルート起点の検索も成功するべき");

    m.assert();
    assert_eq!(sink.items[0].path, PathBuf::from("memo.txt"));
}

/// `@odata.nextLink` があれば続きを取りに行き、**ページごとに** sink へ流す。
/// 全ページ揃うまで溜めると逐次表示にならない。
#[test]
fn search_follows_next_link_and_pushes_each_page() {
    /// バッチの区切りを保持する sink。1 回で全部来たのか、ページごとに来たのかを見る。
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
    // nextLink には `$select` が補われる（`next_link_keeps_the_parent_reference_select`）ため、
    // パス完全一致ではなく前方一致で受ける。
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
        "ページごとに push するべき"
    );
}

/// 親が分からない項目は捨てる。`parentReference` を欠く応答（他ドライブの `remoteItem` 等）で
/// パスを推測すると、開けも消せもしない項目が結果に並ぶ。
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

/// `parentReference.path` はパーセントエンコードされて返る。デコードせずに繋ぐと
/// `My%20Docs/a.txt` という実在しないパスになり、開くことも消すこともできない。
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

/// **`webUrl` は結果パスに使わない**（#1301）。
///
/// SharePoint はそのまま使える実 URL を返すこともあるが、拡張子を持たない項目などでは
/// `…/Forms/AllItems.aspx?ID=137` というフォーム URL を返す。これを結果パスにすると、開けない
/// うえに種類列が `ASPX?ID=137` になる（実機で確認）。親を辿れない項目は捨てる。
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

/// 検索語のシングルクォートは OData のリテラル境界。素通しにするとクエリが壊れるので
/// 2 個続けてエスケープしてから URL エンコードする。
#[test]
fn search_escapes_single_quotes_in_the_needle() {
    assert_eq!(
        search_url("https://x/drives/d", "", "it's"),
        "https://x/drives/d/root/search(q='it%27%27s')"
    );
}

/// `content:` はそのまま検索語としてサーバーへ渡る（`q` は本文も対象にする）。
/// 名前条件と併記されたときは**内容語を優先**する——名前は結果に対して正確に効かせられるが、
/// 内容はサーバーに聞くしか確かめる術が無い。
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

/// 表示名は出せないと表明する（#1791）。
///
/// Graph 双子の境界パスは `https://{site}/{library}/{item_path}` という URL で、セグメントは
/// パーセントエンコードされている。トレイト既定の `Path::file_name()` はそれをそのまま返すため、
/// 呼び出し元が個別に復号して回る形になっていた。実名を持つドメイン側
/// （`VirtualPath::file_name()`）へ落とすため、ここは `None`。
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

/// 能力宣言の境界。検索語が 1 語も無い条件と空フォルダー条件は引き受けない
/// （前者は `q=''` の扱いがサービス仕様であいまい、後者は検索 API で表現できない）。
#[test]
fn search_capability_declines_queries_it_cannot_express() {
    let fs = test_fs("http://localhost");
    let base = Path::new("folder");
    assert!(fs.supports_search(base, &SearchQuery::new("report")));
    assert!(fs.supports_search(base, &SearchQuery::parse_omnibar_text("content:needle")));
    // 種類・更新日時だけでは送る語が無い。
    assert!(!fs.supports_search(base, &SearchQuery::parse_omnibar_text("type:image")));
    assert!(!fs.supports_search(base, &SearchQuery::parse_omnibar_text("after:2026-01-01")));
    // 空フォルダーは配下の再帰的な構成を見ないと決まらない。
    assert!(!fs.supports_search(
        base,
        &SearchQuery::parse_omnibar_text("report empty:folders")
    ));
}
// ─── #1794 / PR #1816 レビュー P1: `/` を含む名前は境界で拒否する ────────────────

/// `Ctx` を得る入口が、名前の中に `/` を持つセグメントを拒否すること。
///
/// ドメイン側でセグメント境界を保っても、Graph の API パスは `/` 区切りなので、境界より
/// 内側では `["a/b"]` と `["a", "b"]` が同じ `a/b` に均される。`a/b` という階層が**実在
/// する**と `…/a%2Fb` はその別階層を指し、一覧だけでなく rename / delete / copy / move が
/// 利用者の意図と違う実体を触る。「サーバーは名前に `/` を置けない」は衝突を排除しない
/// ——衝突するのは入力側の綴りのほうだから。
#[test]
fn a_name_containing_a_separator_is_rejected_at_the_boundary() {
    // 拒否される: アイテム位置・ライブラリ位置のどちらでも。
    for path in [
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a%2Fb",
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Dir/a%2Fb",
        "https://contoso.sharepoint.com/sites/Team/a%2Fb",
        "https://contoso-my.sharepoint.com/personal/u/Documents/a%2Fb",
        "https://onedrive.live.com/Documents/a%2Fb",
    ] {
        let err = reject_name_containing_a_separator::<TestProvider>(Path::new(path))
            .expect_err(&format!("`/` を含む名前は拒否されること: {path}"));
        assert!(
            err.to_string().contains("a/b"),
            "どの名前が問題かをメッセージに出すこと: {err}"
        );
    }

    // 通る: 普通の名前・エスケープが要る他の文字・空白・非 ASCII。
    for path in [
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Dir/Q1.xlsx",
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/What%3Fnext",
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a%23b",
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/My%20Work",
        "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/%E6%97%A5%E6%9C%AC%E8%AA%9E",
        // 境界パスは子を素のまま連結することがある（#1079 の形）。`/` を含まなければ通る。
        "https://contoso.sharepoint.com/Shared%20Documents/Folder1/New File",
        // 共有リンク（`:f:` は `/` を含まないので素通し。解決は別経路 #772）。
        "https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd",
        // SharePoint の旧パイプ区切り形式は URL ではないので素通し。
        "testsite|testdrive|folder/file.txt",
    ] {
        assert!(
            reject_name_containing_a_separator::<TestProvider>(Path::new(path)).is_ok(),
            "通常のパスは通ること: {path}"
        );
    }
}

/// 関門が `resolve_context` に載っていること——**フックを直に呼ばない限り迂回できない**。
///
/// 関門を各動詞へ書き写すと 1 か所直した時点で残りが取り残される（#1753）ので、`Ctx` を
/// 得る唯一の入口に置いてある。この対比（`resolve_context` は落ち、`resolve_context_impl`
/// は素通し）が、関門が「入口」に載っていることの証明になる。
#[test]
fn the_gate_sits_on_the_only_entry_that_yields_a_ctx() {
    let server = Server::new();
    let fs = test_fs(&server.url());
    let path = Path::new("https://contoso.sharepoint.com/sites/Team/Shared%20Documents/a%2Fb");

    let gated =
        crate::infrastructure::async_utils::block_on_async(fs.provider.resolve_context(&fs, path));
    assert!(
        matches!(gated, Ok(Err(_))),
        "resolve_context は関門を通すので失敗すること: {gated:?}"
    );

    let ungated = crate::infrastructure::async_utils::block_on_async(
        fs.provider.resolve_context_impl(&fs, path),
    );
    assert!(
        matches!(ungated, Ok(Ok(_))),
        "フックそのものは関門を持たない（＝関門は resolve_context 側にある）: {ungated:?}"
    );
}

// ─── コピー後の検証の材料（#1387）────────────────────────────────────────

/// コピー後の検証（#1387）の「未検証」の材料は、**実際に送った項目だけ**。衝突でスキップした
/// 項目まで入れると、運んでいないものが問題の行になる。
///
/// 全件を入れる変異で落ちる（`a.txt` がスキップされても `server_copied` に載る）。
#[test]
fn copied_items_exclude_skipped_conflicts() {
    use crate::domain::file_system::WritableFileSystem;
    use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};

    let mut server = Server::new();
    // a.txt は宛先に居る＝スキップ。b.txt は居ない＝送る。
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

// ─── create_file: 排他的作成（#2627）────────────────────────────────────────

const CREATE_PATH: &str = "/drives/testdrive/root:/folder/a.txt:/content";

/// 空 PUT に `@microsoft.graph.conflictBehavior=fail` が載ること。無いと同名の既存を空で
/// 上書きしてしまうため、クエリが無ければモックに一致せず（501）落ちる。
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
        .expect("新規名は作れる");
    put.assert();
    assert_eq!(created, PathBuf::from("folder/a.txt"));
}

/// 409 + `nameAlreadyExists` は `AlreadyExists`。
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

/// 409 でも別のコードは `AlreadyExists` にしない（例: `resourceLocked`）。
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

// ─── recycleBin の鍵と照合の純関数（#2750）──────────────────────────────────

/// 3 欄（個人用・永続履歴に残る旧形式）と 5 欄の鍵を読み分ける。落ちる条件: 5 欄目を読まない、
/// または 3 欄の鍵に bin を捏造する実装。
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

/// drive の webUrl と item_path から `deletedFromLocation` と同じ形（復号済み・先頭 `/` なし）の
/// 元の親を組む。落ちる条件: `%20` を復号しない、先頭に `/` を残す、項目名を含める、ルート直下で
/// ライブラリ名の後ろに `/` を足す実装。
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

/// 削除前に無く、かつ元の親の場所の行だけを返す。落ちる条件: 場所を見ずに新しい行を返す、
/// 前からある行を場所が一致するだけで返す実装。
#[test]
fn new_bin_items_at_requires_matching_location() {
    let probe = SiteBinProbe {
        site: "s".to_string(),
        name: "a.txt".to_string(),
        location: "p".to_string(),
        before: ["X".to_string()].into_iter().collect(),
    };
    let row = |id: &str, loc: &str| (id.to_string(), Some(loc.to_string()));
    // 前からある行は場所が一致しても除く。
    assert!(new_bin_items_at(&probe, &[row("X", "p")]).is_empty());
    // 新しい行でも場所が違う（または無い）なら除く。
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
