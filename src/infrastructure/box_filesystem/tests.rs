use super::*;
use crate::application::auth_service::AuthService;
use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, ServiceType, TokenStorage};
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileSystem, FileType, WebOpenableFileSystem, WritableFileSystem, collect_directory,
};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use crate::infrastructure::rest_cloud_filesystem::CloudProvider;
use mockito::{Matcher, Server};
use provider::{BoxProvider, extract_file_id};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

// ─── 共通ヘルパー ─────────────────────────────────────────────────────────────

/// provider レベルテスト用の HTTP クライアント。
fn client() -> reqwest::Client {
    crate::infrastructure::http_client::new_client()
}

/// provider レベルテスト用の `CloudHttp` を借用で組み立てるためのマクロ。
/// `token` はダミー（`AuthService` を要さず、モックサーバーはトークンを検証しない）。
macro_rules! http {
    ($client:expr, $url:expr) => {
        CloudHttp {
            client: &$client,
            base_url: &$url,
            token: "dummy_token",
        }
    };
}

struct DummyProvider;
impl AuthTokenProvider for DummyProvider {
    fn login(
        &self,
        _config: &AuthConfig,
        _parent_window: Option<isize>,
    ) -> Result<AuthToken, AppError> {
        Ok(AuthToken {
            access_token: "dummy_token".to_string(),
            refresh_token: None,
            expires_at: Some(std::time::SystemTime::now() + std::time::Duration::from_secs(3600)),
            user_email: None,
            organization_name: None,
            user_display_name: None,
        })
    }
    fn refresh(&self, _config: &AuthConfig, _refresh_token: &str) -> Result<AuthToken, AppError> {
        Err(AppError::AuthenticationError("Not supported".to_string()))
    }
}

struct DummyStorage;
impl TokenStorage for DummyStorage {
    fn save(&self, _token: &AuthToken) -> Result<(), AppError> {
        Ok(())
    }
    fn load(&self) -> Result<Option<AuthToken>, AppError> {
        Ok(None)
    }
    fn clear(&self) -> Result<(), AppError> {
        Ok(())
    }
}

/// FS レベルテスト（`resolve_existing` / `resolve_virtual_path` / ページング）用に、
/// モックサーバー URL を注入した [`BoxFileSystem`] を作る。
fn create_test_fs(url: &str) -> BoxFileSystem {
    let auth_service = Arc::new(AuthService::new(
        Arc::new(DummyProvider),
        Arc::new(DummyStorage),
        AuthConfig {
            client_id: "dummy".to_string(),
            // BYO 方式では Box のログインに client_secret が必須（is_ready() の前提）
            client_secret: Some("dummy_secret".to_string()),
            tenant_id: String::new(),
            scopes: vec![],
            service_type: ServiceType::Box,
        },
    ));
    auth_service.start_login(None).unwrap();
    BoxFileSystem::new(auth_service).with_base_url(url)
}

// ─── 純粋ユーティリティ ────────────────────────────────────────────────────────

/// `extract_file_id` は仮想パス `box://{id}` からスキームを剥がし、裸 id はそのまま返す。
#[test]
fn test_extract_file_id_strips_scheme() {
    assert_eq!(extract_file_id(Path::new("box://12345")), "12345");
    // ナビゲーション経由の裸 id は no-op
    assert_eq!(extract_file_id(Path::new("12345")), "12345");
}

// ─── 読み取り（provider レベル）─────────────────────────────────────────────────

/// `list_page` はフォルダーアイテムを `FileItem` に変換し、folder/file を判別する。
/// 全件が 1 ページに収まるとき、継続カーソルは `None`。
#[tokio::test]
async fn test_list_page_maps_entries() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{
                "total_count": 2,
                "offset": 0,
                "limit": 1000,
                "entries": [
                    {"type":"folder","id":"11","name":"docs","size":0,"modified_at":"2024-01-02T03:04:05-08:00"},
                    {"type":"file","id":"22","name":"memo.txt","size":42,"modified_at":"2024-01-02T03:04:05-08:00"}
                ]
            }"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let (items, next) = provider
        .list_page(&http!(client, url), Path::new("0"), None)
        .await
        .expect("list_page should succeed");

    assert_eq!(items.len(), 2);
    assert_eq!(items[0].name, "docs");
    assert_eq!(items[0].file_type, FileType::Directory);
    assert_eq!(items[1].name, "memo.txt");
    assert_eq!(items[1].file_type, FileType::File);
    assert_eq!(items[1].size, 42);
    assert_eq!(items[1].path, PathBuf::from("box://22"));
    // 全件取得済みなので継続カーソルは無い
    assert_eq!(next, None);
}

/// まだ全件取得していない場合、`list_page` は次の offset を継続カーソルとして返す。
#[tokio::test]
async fn test_list_page_returns_next_offset() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items.*offset=0".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":0,"limit":1,"entries":[{"type":"file","id":"1","name":"a"}]}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let (items, next) = provider
        .list_page(&http!(client, url), Path::new("0"), None)
        .await
        .expect("list_page should succeed");

    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "a");
    // まだ 1/2 件のため、次ページの offset=1 を返す
    assert_eq!(next, Some("1".to_string()));
}

/// FS 経由の全ページ収集: `total_count` がページ件数を超える場合は offset を進めて
/// 全ページを集約する（汎用ループ + Box の offset カーソル）。
#[test]
fn test_list_directory_paginates() {
    let mut server = Server::new();
    let _p0 = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items.*offset=0".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":0,"limit":1,"entries":[{"type":"file","id":"1","name":"a"}]}"#,
        )
        .create();
    let _p1 = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items.*offset=1".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":1,"limit":1,"entries":[{"type":"file","id":"2","name":"b"}]}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let items =
        collect_directory(&fs, Path::new("0")).expect("pagination should collect all pages");

    assert_eq!(items.len(), 2);
    assert_eq!(items[0].name, "a");
    assert_eq!(items[1].name, "b");
}

/// `get_metadata` はまず `/folders/{id}` を引く（フォルダーの場合）。
#[tokio::test]
async fn test_get_metadata_folder() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/11".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"folder","id":"11","name":"docs"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let item = provider
        .get_metadata(&http!(client, url), Path::new("box://11"))
        .await
        .expect("get_metadata should succeed for folder");
    assert_eq!(item.name, "docs");
    assert_eq!(item.file_type, FileType::Directory);
}

/// `/folders/{id}` が 404 のときは `/files/{id}` にフォールバックして取得する。
#[tokio::test]
async fn test_get_metadata_file_fallback() {
    let mut server = Server::new_async().await;
    let _folder = server
        .mock("GET", Matcher::Regex(r"^/folders/22".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .create_async()
        .await;
    let _file = server
        .mock("GET", Matcher::Regex(r"^/files/22".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"22","name":"memo.txt","size":7}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let item = provider
        .get_metadata(&http!(client, url), Path::new("box://22"))
        .await
        .expect("get_metadata should fall back to /files");
    assert_eq!(item.name, "memo.txt");
    assert_eq!(item.file_type, FileType::File);
}

/// `open_read` は `box://{id}` を裸 id に正規化して `/files/{id}/content` をダウンロードする。
#[test]
fn test_open_read_strips_box_scheme() {
    use std::io::Read;

    let mut server = Server::new();
    let m = server
        .mock("GET", Matcher::Regex(r"^/files/ABC/content".to_string()))
        .with_status(200)
        .with_body("hello box")
        .create();

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let mut reader = provider
        .open_read(&http!(client, url), Path::new("box://ABC"))
        .expect("open_read should normalize box:// to bare id");
    let mut buf = String::new();
    reader
        .read_to_string(&mut buf)
        .expect("read should succeed");

    assert_eq!(buf, "hello box");
    m.assert();
}

/// 単一セグメントの Box パスに対し、親フォルダー情報を補完して 2 セグメントのチェーンにする。
#[test]
fn test_resolve_virtual_path_fills_parent_chain() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/11".to_string()))
        .with_status(200)
        .with_body(
            r#"{"type":"folder","id":"11","name":"docs","parent":{"id":"0","name":"All Files"}}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let resolved = fs.resolve_virtual_path(VirtualPath::Box {
        segments: vec![("11".to_string(), String::new())],
    });

    match resolved {
        VirtualPath::Box { segments } => {
            assert_eq!(segments.len(), 2);
            // 親はルート(0) なので表示名は "Box" に正規化される
            assert_eq!(segments[0], ("0".to_string(), "Box".to_string()));
            assert_eq!(segments[1], ("11".to_string(), "docs".to_string()));
        }
        other => panic!("expected Box variant, got {other:?}"),
    }
}

// ─── 書き込み（provider レベル）─────────────────────────────────────────────────

/// `create_dir` は `POST /folders` で作成し、新しい実 id を返す。
#[tokio::test]
async fn test_create_dir_returns_id() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/folders")
        .with_status(201)
        .with_body(r#"{"type":"folder","id":"99","name":"newdir"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let id = provider
        .create_dir(&http!(client, url), Path::new("0/newdir"))
        .await
        .expect("create_dir should succeed");
    assert_eq!(id, PathBuf::from("99"));
}

/// `create_file` は空ファイルを simple upload し、新しい実 id を返す。
#[tokio::test]
async fn test_create_file_returns_id() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/files/content")
        .with_status(201)
        .with_body(r#"{"total_count":1,"entries":[{"type":"file","id":"77","name":"a.txt"}]}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    let id = provider
        .create_file(&http!(client, url), Path::new("0"), "a.txt")
        .await
        .expect("create_file should succeed");
    assert_eq!(id, PathBuf::from("77"));
}

/// `resolve_existing`（WritableFileSystem 経由）は親フォルダーを列挙し、名前一致した
/// アイテムの実 id を返す。
#[test]
fn test_resolve_existing_matches_name() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"1","name":"other.txt"},
                {"type":"file","id":"2","name":"target.txt"}
            ]}"#,
        )
        .expect_at_least(1)
        .create();

    let fs = create_test_fs(&server.url());
    let found = fs
        .resolve_existing(Path::new("0"), "target.txt")
        .expect("resolve_existing should succeed");
    assert_eq!(found, Some(PathBuf::from("2")));

    let missing = fs
        .resolve_existing(Path::new("0"), "nope.txt")
        .expect("resolve_existing should succeed");
    assert_eq!(missing, None);
}

/// `rename` はファイルとして `PUT /files/{id}` を実行する。
#[tokio::test]
async fn test_rename_file() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("PUT", "/files/55")
        .with_status(200)
        .with_body(r#"{"type":"file","id":"55","name":"renamed.txt"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .rename(&http!(client, url), Path::new("box://55"), "renamed.txt")
        .await
        .expect("rename should succeed for file");
}

/// ファイルとして 404 のときは `PUT /folders/{id}` にフォールバックしてリネームする。
#[tokio::test]
async fn test_rename_folder_fallback() {
    let mut server = Server::new_async().await;
    let _file = server
        .mock("PUT", "/files/66")
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .create_async()
        .await;
    let _folder = server
        .mock("PUT", "/folders/66")
        .with_status(200)
        .with_body(r#"{"type":"folder","id":"66","name":"renamed"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .rename(&http!(client, url), Path::new("box://66"), "renamed")
        .await
        .expect("rename should fall back to /folders");
}

/// `delete_one` はファイルを `DELETE /files/{id}` で削除する。
#[tokio::test]
async fn test_delete_one_file() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("DELETE", "/files/33")
        .with_status(204)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .delete_one(&http!(client, url), Path::new("box://33"))
        .await
        .expect("delete_one should succeed for file");
}

/// ファイルとして 404 のときはフォルダーとして `DELETE /folders/{id}?recursive=true` する。
#[tokio::test]
async fn test_delete_one_folder_recursive() {
    let mut server = Server::new_async().await;
    let _file = server
        .mock("DELETE", "/files/44")
        .with_status(404)
        .create_async()
        .await;
    let _folder = server
        .mock(
            "DELETE",
            Matcher::Regex(r"^/folders/44\?recursive=true$".to_string()),
        )
        .with_status(204)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .delete_one(&http!(client, url), Path::new("box://44"))
        .await
        .expect("delete_one should fall back to recursive folder delete");
}

/// `copy_one` はファイルを `POST /files/{id}/copy` で複製する。
#[tokio::test]
async fn test_copy_one_file() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/files/10/copy")
        .with_status(201)
        .with_body(r#"{"type":"file","id":"100","name":"copy.txt"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .copy_one(
            &http!(client, url),
            Path::new("box://10"),
            Path::new("0"),
            Some("copy.txt"),
        )
        .await
        .expect("copy_one should succeed for file");
}

/// `move_one` は親 id を付け替える（`PUT /files/{id}` に `parent.id`）。
#[tokio::test]
async fn test_move_one_file() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("PUT", "/files/20")
        .with_status(200)
        .with_body(r#"{"type":"file","id":"20","name":"m.txt"}"#)
        .create_async()
        .await;

    let url = server.url();
    let client = client();
    let provider = BoxProvider::create();
    provider
        .move_one(
            &http!(client, url),
            Path::new("box://20"),
            Path::new("0"),
            None,
        )
        .await
        .expect("move_one should succeed");
}

/// `open_write`（simple モード）は flush 時に新バージョンを `POST /files/{id}/content` する。
///
/// flush は `block_on_async` でブロッキング実行するため、current-thread ランタイム上で
/// 直接呼ぶとドライバを塞いでデッドロックする。本番同様に `spawn_blocking`（＝ランタイム
/// スレッド外）から実行する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_open_write_simple_new_version() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", "/files/F2/content")
        // Box は upload version でも `attributes` パートを必須とする。欠落の回帰を捕捉する。
        .match_body(Matcher::Regex(r#"name="attributes""#.to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"entries":[{"type":"file","id":"F2","name":"a.txt","size":5}]}"#,
        )
        .create_async()
        .await;

    let url = server.url();
    tokio::task::spawn_blocking(move || {
        let client = client();
        let provider = BoxProvider::create();
        let mut writer = provider
            .open_write(
                &http!(client, url),
                Path::new("box://F2"),
                Some(5),
                None,
                None,
            )
            .expect("open_write should succeed");
        writer.write_all(b"hello").expect("write should succeed");
        writer.flush().expect("flush should upload new version");
    })
    .await
    .expect("blocking upload task should not panic");

    m.assert_async().await;
}

/// `open_write`（chunked モード）はセッション開始 → パート PUT → commit の順に送る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_open_write_chunked_session_commit() {
    let mut server = Server::new_async().await;
    let base = server.url();
    // セッション作成（part_size を小さくしてパート分割を発生させる）。
    // パート PUT / commit の URL はレスポンスの session_endpoints を使うため、
    // モックサーバーの実 URL を返す（自前 URL 構築には依存しない）。
    let _sess = server
        .mock(
            "POST",
            Matcher::Regex(r"^/files/F1/upload_sessions$".to_string()),
        )
        .with_status(201)
        .with_body(format!(
            r#"{{"id":"S1","part_size":8,"session_endpoints":{{"upload_part":"{base}/files/upload_sessions/S1","commit":"{base}/files/upload_sessions/S1/commit"}}}}"#
        ))
        .create_async()
        .await;
    // 各パート PUT（複数回呼ばれる）
    let _part = server
        .mock(
            "PUT",
            Matcher::Regex(r"^/files/upload_sessions/S1$".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"part":{"part_id":"P","offset":0,"size":8,"sha1":"x"}}"#)
        .expect_at_least(2)
        .create_async()
        .await;
    // commit
    let commit = server
        .mock(
            "POST",
            Matcher::Regex(r"^/files/upload_sessions/S1/commit$".to_string()),
        )
        .with_status(201)
        .with_body(r#"{"entries":[{"type":"file","id":"F1","name":"big.bin"}]}"#)
        .create_async()
        .await;

    let url = server.url();
    tokio::task::spawn_blocking(move || {
        let client = client();
        let provider = BoxProvider::create();
        // size_hint を閾値超に設定して chunked 経路を選ばせる（実バイトは少なくてよい）。
        let mut writer = provider
            .open_write(
                &http!(client, url),
                Path::new("box://F1"),
                Some(21 * 1024 * 1024),
                None,
                None,
            )
            .expect("open_write should start a session");
        writer.write_all(&[b'x'; 20]).expect("write should succeed");
        writer.flush().expect("flush should commit the session");
    })
    .await
    .expect("blocking upload task should not panic");

    commit.assert_async().await;
}

/// Box の `DELETE /files|folders/{id}` は trash 行きのため、恒久削除は宣言しない（#862）。
#[test]
fn test_does_not_declare_permanent_delete() {
    assert!(!BoxProvider::create().deletes_permanently());
}

// ─── 同一アカウント内 copy/move の衝突解決（#1153）──────────────────────────
//
// `supports_native_transfer()` が既定 `true` のため、この経路は共通層の
// `cross_fs_copy_items`（＝競合を尋ねる場所）を通らない。フラット id 系なので宛先の同名は
// 合成パスの `exists` では引けず、子の列挙（`find_existing`）で検出する。

/// 宛先フォルダー `0` の一覧。`a.txt` が id `9` で既に居る。
///
/// `hits` は「このモックが応答する回数」。**`expect` は `create` より前に呼ばないと効かない**
/// （後から呼んでも登録済みのモックには伝わらない）ので、回数を引数で受け取る。応答を途中で
/// 差し替えるテストは、この回数を使い切らせて次のモックへ渡す。
fn dest_listing_with_conflict(server: &mut Server, hits: usize) -> mockito::Mock {
    server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"9","name":"a.txt","size":2}
            ]}"#,
        )
        .expect(hits)
        .create()
}

/// 比較材料（#801）のためのコピー元取得。Box は folder → file の順に引く。
fn source_metadata_mocks(server: &mut Server) -> (mockito::Mock, mockito::Mock) {
    let folder = server
        .mock("GET", Matcher::Regex(r"^/folders/10".to_string()))
        .with_status(404)
        .with_body(r#"{"type":"error","status":404}"#)
        .create();
    let file = server
        .mock("GET", Matcher::Regex(r"^/files/10\?".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"10","name":"a.txt","size":9}"#)
        .create();
    (folder, file)
}

/// 上書きを選んだら、Box の copy に replace 相当が無いので**既存 id を削除してから**コピーする。
#[test]
fn copy_items_overwrite_replaces_only_after_transfer_succeeds() {
    let mut server = Server::new();
    // 1・2 回目の列挙（衝突検出＋一時名の空き判定）にはまだ一時名が居ない。
    // 衝突検出＋一時名の空き判定で 2 回引かれる。
    let listing = dest_listing_with_conflict(&mut server, 2);
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    // 3 回目は転送後なので一時名の実体が居る（mockito は生成順に、expect を使い切った
    // モックから次のモックへ移る）。
    let listing_after = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"9","name":"a.txt","size":2},
                {"type":"file","id":"100","name":"a.txt.nextfiler-replacing","size":9}
            ]}"#,
        )
        .expect(1)
        .create();
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "name": "a.txt.nextfiler-replacing",
        })))
        .with_status(201)
        .with_body(r#"{"type":"file","id":"100","name":"a.txt.nextfiler-replacing"}"#)
        .expect(1)
        .create();
    let delete = server
        .mock("DELETE", "/files/9")
        .with_status(204)
        .expect(1)
        .create();
    let rename = server
        .mock("PUT", "/files/100")
        .match_body(Matcher::Json(serde_json::json!({ "name": "a.txt" })))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"100","name":"a.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    // フラット id なので実名は呼び出し元が引き回す `names` から取る（#467）。
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    listing.assert();
    copy.assert();
    listing_after.assert();
    delete.assert();
    rename.assert();
    assert!(conflict.overwrote());
}

/// 大小違いの同名も衝突として検出する（レビュー指摘 P2）。
///
/// Box は同一フォルダー内の名前を大小非区別で一意にするので、既存 `Report.txt` へ
/// `report.txt` を送るのは**普通の衝突**。完全一致で照合していると「衝突なし」と読んで確認を
/// 出さないまま Box 側の 409（`item_name_in_use`）で失敗する。
#[test]
fn copy_items_detects_conflict_ignoring_case() {
    let mut server = Server::new();
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"9","name":"Report.txt","size":2}
            ]}"#,
        )
        .expect_at_least(1)
        .create();
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    let copy = server.mock("POST", "/files/10/copy").expect(0).create();

    let fs = create_test_fs(&server.url());
    // スキップを選ぶ delegate。衝突として検出できていれば 1 リクエストも投げない。
    let ui = crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Skip);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["report.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("skip should not fail the operation");

    copy.assert();
}

/// 分音記号だけ違う同名も衝突として検出する（#1162）。
///
/// Box は名前を大小非区別に**加えてアクセント非区別**で一意にする（Box スタッフ談:
/// 「File/folder names are case-insensitive ... and accent-insensitive」）。既存 `Test.txt` へ
/// `tèst.txt` を送るのは Box にとって普通の衝突で、大小しか畳まない照合では「衝突なし」と読み、
/// 確認を出さないまま 409（`item_name_in_use`）で失敗していた。
#[test]
fn copy_items_detects_conflict_ignoring_accents() {
    let mut server = Server::new();
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"9","name":"Test.txt","size":2}
            ]}"#,
        )
        .expect_at_least(1)
        .create();
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    let copy = server.mock("POST", "/files/10/copy").expect(0).create();

    let fs = create_test_fs(&server.url());
    // スキップを選ぶ delegate。衝突として検出できていれば 1 リクエストも投げない。
    let ui = crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Skip);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["tèst.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("skip should not fail the operation");

    copy.assert();
}

/// 「両方残す」の空き名判定も同じ同値規則を共有する（#1162）。
///
/// 宛先に `Test.txt` と `Test~1.txt` があるところへ `tèst.txt` を「両方残す」で送ると、
/// `tèst~1.txt` は Box から見て `Test~1.txt` と同じ名前なので空いていない。規則が共有されて
/// いれば `tèst~2.txt` まで進む。検出だけ直して空き名判定が取り残されると、確認は出るのに
/// 選んだ結果が 409 で失敗する。
#[test]
fn copy_items_keep_both_skips_names_taken_ignoring_accents() {
    let mut server = Server::new();
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"9","name":"Test.txt","size":2},
                {"type":"file","id":"11","name":"Test~1.txt","size":2}
            ]}"#,
        )
        .expect_at_least(1)
        .create();
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "name": "tèst~2.txt",
        })))
        .with_status(201)
        .with_body(r#"{"type":"file","id":"100","name":"tèst~2.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::KeepBoth);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["tèst.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("keep both should succeed");

    copy.assert();
}

/// 「両方残す」は `resolve_duplicate_name` で決めた別名を copy の `name` に載せる。
#[test]
fn copy_items_keep_both_sends_the_resolved_name() {
    let mut server = Server::new();
    let _listing = dest_listing_with_conflict(&mut server, 2);
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    let delete = server.mock("DELETE", "/files/9").expect(0).create();
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::PartialJson(serde_json::json!({
            "name": "a~1.txt",
        })))
        .with_status(201)
        .with_body(r#"{"type":"file","id":"100","name":"a~1.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::KeepBoth);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("keep both should succeed");

    delete.assert();
    copy.assert();
    assert!(!conflict.overwrote());
}

/// 移動の「両方残す」は親付け替えと同じ `PUT /files/{id}` に `name` を載せて 1 往復で済ませる。
#[test]
fn move_items_keep_both_sends_the_resolved_name() {
    let mut server = Server::new();
    let _listing = dest_listing_with_conflict(&mut server, 2);
    let (_src_folder, _src_file) = source_metadata_mocks(&mut server);
    let mv = server
        .mock("PUT", "/files/10")
        .match_body(Matcher::Json(serde_json::json!({
            "parent": { "id": "0" },
            "name": "a~1.txt",
        })))
        .with_status(200)
        .with_body(r#"{"type":"file","id":"10","name":"a~1.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::KeepBoth);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["a.txt".to_string()];
    fs.move_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("keep both move should succeed");

    mv.assert();
}

/// **同じフォルダーへの転送でコピー元を消さない**（#1153）。
///
/// フラット id 系は `src.parent()` を導けないため UI 側の no-op ガード
/// （`domain::drop_target::is_redundant_transfer`）が素通りする。宛先に見つかる同名項目は
/// コピー元自身なので、上書きを選ばれても既存削除に進んではいけない（進むとコピー元が消え、
/// 続く copy も消えた id を相手に失敗する）。
#[test]
fn copy_items_into_same_folder_never_deletes_the_source() {
    let mut server = Server::new();
    // 宛先フォルダー `0` の一覧に、コピー元自身（id 10）が居る＝同じフォルダーへの転送。
    let _listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":1,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"10","name":"a.txt","size":9}
            ]}"#,
        )
        .create();
    let delete = server.mock("DELETE", "/files/10").expect(0).create();
    let copy = server.mock("POST", "/files/10/copy").expect(0).create();

    let fs = create_test_fs(&server.url());
    // 「上書き」を選ぶ delegate でも消してはいけない。
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&ui, false);
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("same-folder copy should be a silent no-op");

    delete.assert();
    copy.assert();
    assert!(!conflict.overwrote());
}

/// 衝突が無ければ従来どおり 1 リクエストで、削除も別名も挟まない。
#[test]
fn copy_items_without_conflict_sends_plain_copy() {
    let mut server = Server::new();
    let listing = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(r#"{"total_count":0,"offset":0,"limit":1000,"entries":[]}"#)
        .expect(1)
        .create();
    let delete = server.mock("DELETE", "/files/9").expect(0).create();
    let copy = server
        .mock("POST", "/files/10/copy")
        .match_body(Matcher::Json(serde_json::json!({
            "parent": { "id": "0" },
        })))
        .with_status(201)
        .with_body(r#"{"type":"file","id":"100","name":"a.txt"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = crate::domain::job_ui::NoopJobUiDelegate;
    let mut conflict = crate::domain::job_ui::ConflictResolver::new(&noop, false);
    let names = vec!["a.txt".to_string()];
    fs.copy_items(
        &[PathBuf::from("box://10")],
        Some(&names),
        Path::new("0"),
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("copy should succeed");

    listing.assert();
    delete.assert();
    copy.assert();
    assert!(!conflict.overwrote());
}

// ─── 外部オープン（#858）─────────────────────────────────────────────────────

/// Box の Web URL は id だけで決まるため API 往復なしで合成する。実行経路から渡るのは
/// 非ディレクトリ項目なのでファイル URL（`/file/{id}`）になる。
#[test]
fn browser_url_is_synthesized_from_the_item_id() {
    let fs = create_test_fs("https://api.box.com/2.0");
    assert_eq!(
        fs.browser_url(&PathBuf::from("box://123456")).unwrap(),
        "https://app.box.com/file/123456"
    );
}

/// Box は Office 直リンクを持たないため、実行は必ずブラウザ経路へ落ちる（#858）。
#[test]
fn document_url_is_unavailable() {
    let fs = create_test_fs("https://api.box.com/2.0");
    assert!(fs.document_url(&PathBuf::from("box://123456")).is_err());
}
