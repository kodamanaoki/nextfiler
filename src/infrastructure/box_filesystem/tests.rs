use super::*;
use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, ServiceType, TokenStorage};
use crate::domain::file_system::FileType;
use mockito::{Matcher, Server};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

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

/// `extract_file_id` は仮想パス `box://{id}` からスキームを剥がし、裸 id はそのまま返す。
#[test]
fn test_extract_file_id_strips_scheme() {
    use super::api::extract_file_id;
    assert_eq!(extract_file_id(Path::new("box://12345")), "12345");
    // ナビゲーション経由の裸 id は no-op
    assert_eq!(extract_file_id(Path::new("12345")), "12345");
}

/// `list_children_async` はフォルダーアイテムを `FileItem` に変換し、folder/file を判別する。
#[tokio::test]
async fn test_list_children_async_maps_entries() {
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

    let fs = create_test_fs(&server.url());
    let items = fs
        .list_children_async(Path::new("0"))
        .await
        .expect("list_children_async should succeed");

    assert_eq!(items.len(), 2);
    assert_eq!(items[0].name, "docs");
    assert_eq!(items[0].file_type, FileType::Directory);
    assert_eq!(items[1].name, "memo.txt");
    assert_eq!(items[1].file_type, FileType::File);
    assert_eq!(items[1].size, 42);
    assert_eq!(items[1].path, std::path::PathBuf::from("box://22"));
}

/// `total_count` がページ件数を超える場合は offset を進めて全ページ収集する。
#[tokio::test]
async fn test_list_children_async_paginates() {
    let mut server = Server::new_async().await;
    let _p0 = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items.*offset=0".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":0,"limit":1,"entries":[{"type":"file","id":"1","name":"a"}]}"#,
        )
        .create_async()
        .await;
    let _p1 = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items.*offset=1".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":1,"limit":1,"entries":[{"type":"file","id":"2","name":"b"}]}"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let items = fs
        .list_children_async(Path::new("0"))
        .await
        .expect("pagination should collect all pages");

    assert_eq!(items.len(), 2);
    assert_eq!(items[0].name, "a");
    assert_eq!(items[1].name, "b");
}

/// `get_entry_async` はまず `/folders/{id}` を引く（フォルダーの場合）。
#[tokio::test]
async fn test_get_entry_async_folder() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/11".to_string()))
        .with_status(200)
        .with_body(r#"{"type":"folder","id":"11","name":"docs"}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let item = fs
        .get_entry_async(Path::new("box://11"))
        .await
        .expect("get_entry_async should succeed for folder");
    assert_eq!(item.name, "docs");
    assert_eq!(item.file_type, FileType::Directory);
}

/// `/folders/{id}` が 404 のときは `/files/{id}` にフォールバックして取得する。
#[tokio::test]
async fn test_get_entry_async_file_fallback() {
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

    let fs = create_test_fs(&server.url());
    let item = fs
        .get_entry_async(Path::new("box://22"))
        .await
        .expect("get_entry_async should fall back to /files");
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

    let fs = create_test_fs(&server.url());
    let mut reader = fs
        .open_read(Path::new("box://ABC"))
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

// ─── 書き込み操作 ─────────────────────────────────────────────────────────────

/// `create_dir_async` は `POST /folders` で作成し、新しい実 id を返す。
#[tokio::test]
async fn test_create_dir_async_returns_id() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/folders")
        .with_status(201)
        .with_body(r#"{"type":"folder","id":"99","name":"newdir"}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let id = fs
        .create_dir_async(Path::new("0/newdir"))
        .await
        .expect("create_dir_async should succeed");
    assert_eq!(id, PathBuf::from("99"));
}

/// `create_file_async` は空ファイルを simple upload し、新しい実 id を返す。
#[tokio::test]
async fn test_create_file_async_returns_id() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/files/content")
        .with_status(201)
        .with_body(r#"{"total_count":1,"entries":[{"type":"file","id":"77","name":"a.txt"}]}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let id = fs
        .create_file_async(Path::new("0"), "a.txt")
        .await
        .expect("create_file_async should succeed");
    assert_eq!(id, PathBuf::from("77"));
}

/// `resolve_existing_async` は親フォルダーを列挙し、名前一致したアイテムの実 id を返す。
#[tokio::test]
async fn test_resolve_existing_async_matches_name() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/folders/0/items".to_string()))
        .with_status(200)
        .with_body(
            r#"{"total_count":2,"offset":0,"limit":1000,"entries":[
                {"type":"file","id":"1","name":"other.txt"},
                {"type":"file","id":"2","name":"target.txt"}
            ]}"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let found = fs
        .resolve_existing_async(Path::new("0"), "target.txt")
        .await
        .expect("resolve_existing_async should succeed");
    assert_eq!(found, Some(PathBuf::from("2")));

    let missing = fs
        .resolve_existing_async(Path::new("0"), "nope.txt")
        .await
        .expect("resolve_existing_async should succeed");
    assert_eq!(missing, None);
}

/// `rename_async` はファイルとして `PUT /files/{id}` を実行する。
#[tokio::test]
async fn test_rename_async_file() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("PUT", "/files/55")
        .with_status(200)
        .with_body(r#"{"type":"file","id":"55","name":"renamed.txt"}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    fs.rename_async(Path::new("box://55"), "renamed.txt")
        .await
        .expect("rename_async should succeed for file");
}

/// ファイルとして 404 のときは `PUT /folders/{id}` にフォールバックしてリネームする。
#[tokio::test]
async fn test_rename_async_folder_fallback() {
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

    let fs = create_test_fs(&server.url());
    fs.rename_async(Path::new("box://66"), "renamed")
        .await
        .expect("rename_async should fall back to /folders");
}

/// `delete_items_async` はファイルを `DELETE /files/{id}` で削除する。
#[tokio::test]
async fn test_delete_items_async_file() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("DELETE", "/files/33")
        .with_status(204)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    fs.delete_items_async(&[PathBuf::from("box://33")], None, None, None)
        .await
        .expect("delete_items_async should succeed for file");
}

/// ファイルとして 404 のときはフォルダーとして `DELETE /folders/{id}?recursive=true` する。
#[tokio::test]
async fn test_delete_items_async_folder_recursive() {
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

    let fs = create_test_fs(&server.url());
    fs.delete_items_async(&[PathBuf::from("box://44")], None, None, None)
        .await
        .expect("delete_items_async should fall back to recursive folder delete");
}

/// `copy_item_async` はファイルを `POST /files/{id}/copy` で複製する。
#[tokio::test]
async fn test_copy_item_async_file() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/files/10/copy")
        .with_status(201)
        .with_body(r#"{"type":"file","id":"100","name":"copy.txt"}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    fs.copy_item_async(Path::new("box://10"), Path::new("0"), Some("copy.txt"))
        .await
        .expect("copy_item_async should succeed for file");
}

/// `move_items_async` は親 id を付け替える（`PUT /files/{id}` に `parent.id`）。
#[tokio::test]
async fn test_move_items_async_file() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("PUT", "/files/20")
        .with_status(200)
        .with_body(r#"{"type":"file","id":"20","name":"m.txt"}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    fs.move_items_async(
        &[PathBuf::from("box://20")],
        None,
        Path::new("0"),
        None,
        None,
    )
    .await
    .expect("move_items_async should succeed");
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
        let fs = create_test_fs(&url);
        let mut writer = fs
            .open_write(Path::new("box://F2"), Some(5), None, None)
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
        let fs = create_test_fs(&url);
        // size_hint を閾値超に設定して chunked 経路を選ばせる（実バイトは少なくてよい）。
        let mut writer = fs
            .open_write(Path::new("box://F1"), Some(21 * 1024 * 1024), None, None)
            .expect("open_write should start a session");
        writer.write_all(&[b'x'; 20]).expect("write should succeed");
        writer.flush().expect("flush should commit the session");
    })
    .await
    .expect("blocking upload task should not panic");

    commit.assert_async().await;
}
