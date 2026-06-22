use super::*;
use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, ServiceType, TokenStorage};
use mockito::{Matcher, Server};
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

fn create_test_fs(url: &str) -> GoogleDriveFileSystem {
    let auth_service = Arc::new(AuthService::new(
        Arc::new(DummyProvider),
        Arc::new(DummyStorage),
        AuthConfig {
            client_id: "dummy".to_string(),
            // BYO 方式では Google Drive のログインに client_secret が必須（is_ready() の前提）
            client_secret: Some("dummy_secret".to_string()),
            tenant_id: "dummy".to_string(),
            scopes: vec![],
            service_type: ServiceType::GoogleDrive,
        },
    ));
    auth_service.start_login(None).unwrap();
    GoogleDriveFileSystem::new(auth_service).with_base_url(url)
}

/// `resolve_existing_async` は実 Google Drive の最小応答 `{"files":[{"id":...}]}`
/// （fields=files(id) に対し name/mimeType を含まない）を正しく parse し、実 ID を返す。
/// DriveFile で受けると JSON parse error になるため #455 のレビュー指摘 P1 の回帰防止。
#[tokio::test]
async fn test_resolve_existing_async_minimal_id_response() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files".to_string()))
        .with_status(200)
        .with_body(r#"{"files":[{"id":"REAL_FILE_ID"}]}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let result = fs
        .resolve_existing_async(Path::new("PARENT_ID"), "foo.txt")
        .await
        .expect("resolve_existing_async should succeed on minimal id response");

    assert_eq!(result, Some(PathBuf::from("REAL_FILE_ID")));
}

/// 同名が存在しない場合は `None` を返す。
#[tokio::test]
async fn test_resolve_existing_async_not_found() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", Matcher::Regex(r"^/files".to_string()))
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let result = fs
        .resolve_existing_async(Path::new("PARENT_ID"), "missing.txt")
        .await
        .expect("resolve_existing_async should succeed on empty result");

    assert_eq!(result, None);
}

/// `create_dir_async` は作成したフォルダーの **実 ID** を返す（入れ子コピーの親伝播に必須）。
#[tokio::test]
async fn test_create_dir_async_returns_real_id() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/files")
        .with_status(200)
        .with_body(
            r#"{"id":"NEW_DIR_ID","name":"sub","mimeType":"application/vnd.google-apps.folder"}"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    // 親 ID 直下に "sub" を作成する想定（合成パス = PARENT_ID/sub）
    let created = fs
        .create_dir_async(Path::new("PARENT_ID").join("sub").as_path())
        .await
        .expect("create_dir_async should succeed");

    assert_eq!(created, PathBuf::from("NEW_DIR_ID"));
}

/// `extract_file_id` は仮想パス `gdrive://{id}` からスキームを剥がし、裸 id はそのまま返す（#462）。
#[test]
fn test_extract_file_id_strips_scheme() {
    use super::api::extract_file_id;
    assert_eq!(extract_file_id(Path::new("gdrive://ABC123")), "ABC123");
    // ナビゲーション経由の裸 id は no-op
    assert_eq!(extract_file_id(Path::new("ABC123")), "ABC123");
}

/// `get_file_async` はコピー元として渡る `gdrive://{id}` を裸 id に正規化して API を叩く（#462）。
/// 正規化が無いと `GET /files/gdrive://{id}` となり実機で 404 になっていた。
#[tokio::test]
async fn test_get_file_async_strips_gdrive_scheme() {
    let mut server = Server::new_async().await;
    // 裸 id `/files/ABC` のみにマッチ。剥がし損ねると `/files/gdrive://ABC` でマッチせず失敗する。
    let m = server
        .mock("GET", Matcher::Regex(r"^/files/ABC".to_string()))
        .with_status(200)
        .with_body(r#"{"id":"ABC","name":"foo.txt","mimeType":"text/plain"}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let item = fs
        .get_file_async(Path::new("gdrive://ABC"))
        .await
        .expect("get_file_async should normalize gdrive:// to bare id");

    assert_eq!(item.name, "foo.txt");
    m.assert_async().await;
}

/// `open_read` も `gdrive://{id}` を裸 id に正規化してダウンロードする（#462, GD→ローカルコピー）。
#[test]
fn test_open_read_strips_gdrive_scheme() {
    use std::io::Read;

    let mut server = Server::new();
    let m = server
        .mock("GET", Matcher::Regex(r"^/files/ABC".to_string()))
        .with_status(200)
        .with_body("hello drive")
        .create();

    let fs = create_test_fs(&server.url());
    let mut reader = fs
        .open_read(Path::new("gdrive://ABC"))
        .expect("open_read should normalize gdrive:// to bare id");
    let mut buf = String::new();
    reader
        .read_to_string(&mut buf)
        .expect("read should succeed");

    assert_eq!(buf, "hello drive");
    m.assert();
}

/// 削除の進捗コールバックには file_id ではなく呼び出し元が渡した実名を載せる（#467）。
/// GD はフラットな `gdrive://{id}` パスから実名を導けないため、引き回した名前を使う。
#[tokio::test]
async fn test_delete_items_async_uses_provided_display_name() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("DELETE", Matcher::Regex(r"^/files/ABC".to_string()))
        .with_status(204)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());

    let captured = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let captured_cb = captured.clone();
    let cb = move |info: crate::domain::file_system::ProgressInfo| {
        captured_cb.lock().unwrap().push(info.current_item_name);
    };

    let paths = vec![PathBuf::from("gdrive://ABC")];
    let names = vec!["写真.png".to_string()];
    fs.delete_items_async(&paths, Some(&names), Some(&cb), None)
        .await
        .expect("delete_items_async should succeed");

    assert_eq!(
        captured.lock().unwrap().as_slice(),
        &["写真.png".to_string()]
    );
}

/// names が無い場合は従来どおり file_id をフォールバック表示する（#467 の後方互換）。
#[tokio::test]
async fn test_delete_items_async_falls_back_to_file_id_without_names() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("DELETE", Matcher::Regex(r"^/files/ABC".to_string()))
        .with_status(204)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());

    let captured = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let captured_cb = captured.clone();
    let cb = move |info: crate::domain::file_system::ProgressInfo| {
        captured_cb.lock().unwrap().push(info.current_item_name);
    };

    let paths = vec![PathBuf::from("gdrive://ABC")];
    fs.delete_items_async(&paths, None, Some(&cb), None)
        .await
        .expect("delete_items_async should succeed");

    assert_eq!(captured.lock().unwrap().as_slice(), &["ABC".to_string()]);
}

/// `update_modified_time_async` も `gdrive://{id}` を裸 id に正規化して PATCH する（#462）。
/// 正規化が無いと `PATCH /files/gdrive://{id}` となり 404 になる。
#[tokio::test]
async fn test_update_modified_time_async_strips_gdrive_scheme() {
    let mut server = Server::new_async().await;
    // 裸 id `/files/ABC` のみにマッチ。剥がし損ねると `/files/gdrive://ABC` でマッチせず失敗する。
    let mock = server
        .mock("PATCH", Matcher::Regex(r"^/files/ABC".to_string()))
        .with_status(200)
        .with_body(r#"{"id":"ABC","name":"foo.txt","mimeType":"text/plain"}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    fs.update_modified_time_async(Path::new("gdrive://ABC"), std::time::SystemTime::UNIX_EPOCH)
        .await
        .expect("update_modified_time_async should normalize gdrive:// to bare id");

    mock.assert_async().await;
}
