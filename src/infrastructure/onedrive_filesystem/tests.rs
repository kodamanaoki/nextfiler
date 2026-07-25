use super::*;
use crate::application::auth_service::AuthService;
use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, ServiceType, TokenStorage};
use crate::infrastructure::graph_api_utils;
use mockito::Server;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

#[test]
fn test_parse_consumer_onedrive_root() {
    let path = PathBuf::from("https://onedrive.live.com");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(prefix, "https://onedrive.live.com");
    assert_eq!(item_path, "");
}

#[test]
fn test_parse_consumer_onedrive_subfolder() {
    let path = PathBuf::from("https://onedrive.live.com/Documents/folder");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(prefix, "https://onedrive.live.com");
    assert_eq!(item_path, "Documents/folder");
}

#[test]
fn test_parse_consumer_onedrive_with_personal_user_id() {
    // ブラウザの ?id= から展開された personal/{user_id}/{path} 形式
    let path = PathBuf::from("https://onedrive.live.com/personal/351b05e83ae50a44/Documents/Temp");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(prefix, "https://onedrive.live.com");
    // personal/{user_id} はドライブコンテナのため除外し、Documents/Temp のみが item_path になる
    assert_eq!(item_path, "Documents/Temp");
}

#[test]
fn test_parse_consumer_onedrive_personal_root() {
    // personal/{user_id} のみ（アイテムなし）→ ドライブルート
    let path = PathBuf::from("https://onedrive.live.com/personal/351b05e83ae50a44");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(prefix, "https://onedrive.live.com");
    assert_eq!(item_path, "");
}

#[test]
fn test_parse_business_onedrive_root() {
    let path = PathBuf::from("https://contoso-my.sharepoint.com/personal/user_contoso_com");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(
        prefix,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com"
    );
    assert_eq!(item_path, "");
}

#[test]
fn test_parse_business_onedrive_library_root() {
    // ライブラリルート（Documents フォルダ）のみの場合
    let path =
        PathBuf::from("https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    // "Documents" はドライブルートに相当するため url_prefix に含まれ、item_path は空
    assert_eq!(
        prefix,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
    );
    assert_eq!(item_path, "");
}

#[test]
fn test_parse_business_onedrive_subfolder() {
    let path = PathBuf::from(
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder",
    );
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    // "Documents" はドライブルートに相当するため url_prefix に含め、item_path から除外する
    assert_eq!(
        prefix,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
    );
    assert_eq!(item_path, "folder");
}

#[test]
fn test_parse_business_onedrive_nested_subfolder() {
    // ネストしたサブフォルダの場合
    let path = PathBuf::from(
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder/sub",
    );
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(
        prefix,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
    );
    assert_eq!(item_path, "folder/sub");
}

#[test]
fn test_build_onedrive_url_empty_path() {
    let url = graph_api_utils::build_graph_url("https://onedrive.live.com", "");
    assert_eq!(url, "https://onedrive.live.com");
}

#[test]
fn test_build_onedrive_url_with_path() {
    let url = graph_api_utils::build_graph_url("https://onedrive.live.com", "Documents/folder");
    assert_eq!(url, "https://onedrive.live.com/Documents/folder");
}

#[test]
fn test_build_onedrive_url_business() {
    let url = graph_api_utils::build_graph_url(
        "https://contoso-my.sharepoint.com/personal/user_contoso_com",
        "Documents/report.xlsx",
    );
    assert_eq!(
        url,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/report.xlsx"
    );
}

#[test]
fn test_parse_business_portal_url_my() {
    // ブラウザのポータル URL (https://tenant-my.sharepoint.com/my) はルートとして扱う
    let path = PathBuf::from("https://nkodamatest-my.sharepoint.com/my");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(prefix, "https://nkodamatest-my.sharepoint.com");
    assert_eq!(item_path, "");
}

// ─── テスト用スタブ ───────────────────────────────────────────────────────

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
            expires_at: Some(SystemTime::now() + Duration::from_secs(3600)),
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

fn create_test_fs(url: &str, drive_type: OneDriveType) -> OneDriveFileSystem {
    let auth_service = Arc::new(AuthService::new(
        Arc::new(DummyProvider),
        Arc::new(DummyStorage),
        AuthConfig {
            client_id: "dummy".to_string(),
            client_secret: None,
            tenant_id: "dummy".to_string(),
            scopes: vec![],
            service_type: ServiceType::OneDrivePersonal,
        },
    ));
    auth_service.start_login(None).unwrap();
    OneDriveFileSystem::new(auth_service, drive_type).with_base_url(url)
}

// ─── Consumer エンドポイントテスト ────────────────────────────────────────

// Consumer OneDrive のルートを一覧すると /me/drive/root/children を呼び、
// 戻り値アイテムのパスが onedrive.live.com ドメインになること
#[tokio::test]
async fn test_list_directory_consumer_root() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("GET", "/me/drive/root/children")
        .match_header("authorization", "Bearer dummy_token")
        .with_status(200)
        .with_body(
            r#"{
                "value": [
                    {
                        "name": "Documents",
                        "size": 0,
                        "folder": {},
                        "lastModifiedDateTime": "2026-01-01T00:00:00Z",
                        "webUrl": "https://onedrive.live.com/Documents"
                    },
                    {
                        "name": "photo.jpg",
                        "size": 2048,
                        "lastModifiedDateTime": "2026-02-01T00:00:00Z",
                        "webUrl": "https://onedrive.live.com/photo.jpg"
                    }
                ]
            }"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let path = PathBuf::from("https://onedrive.live.com");
    let items = fs.list_directory_async(&path).await.unwrap();

    // ルートなので ".." なし
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].name, "Documents");
    assert!(items[0].is_dir(), "folder フィールドあり → Directory");
    assert!(
        items[0]
            .path
            .to_string_lossy()
            .contains("onedrive.live.com"),
        "Consumer アイテムのパスは onedrive.live.com ドメイン: {:?}",
        items[0].path
    );
    assert_eq!(items[1].name, "photo.jpg");
    assert!(!items[1].is_dir(), "folder フィールドなし → File");
    _mock.assert_async().await;
}

// ─── Business エンドポイントテスト ───────────────────────────────────────

// Business OneDrive のサブフォルダを一覧すると /me/drive/root:/path:/children を呼び、
// 戻り値アイテムのパスが sharepoint.com ドメインになること
#[tokio::test]
async fn test_list_directory_business_subfolder() {
    let mut server = Server::new_async().await;

    // parse_onedrive_path の結果: url_prefix = ".../Documents", item_path = "work"
    // → API URL: /me/drive/root:/work:/children
    let _mock = server
        .mock("GET", "/me/drive/root:/work:/children")
        .match_header("authorization", "Bearer dummy_token")
        .with_status(200)
        .with_body(
            r#"{
                "value": [
                    {
                        "name": "report.xlsx",
                        "size": 4096,
                        "lastModifiedDateTime": "2026-03-01T00:00:00Z",
                        "webUrl": "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/work/report.xlsx"
                    }
                ]
            }"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    let path =
        PathBuf::from("https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/work");
    let items = fs.list_directory_async(&path).await.unwrap();

    // ".." + report.xlsx
    assert_eq!(items.len(), 2, "親ディレクトリエントリ + 1ファイル");
    assert_eq!(items[0].name, "..");
    assert_eq!(items[1].name, "report.xlsx");
    assert!(
        items[1]
            .path
            .to_string_lossy()
            .contains("contoso-my.sharepoint.com"),
        "Business アイテムのパスは sharepoint.com ドメイン: {:?}",
        items[1].path
    );
    _mock.assert_async().await;
}

// ─── トークン自動リフレッシュテスト ─────────────────────────────────────

struct RefreshableProvider;
impl AuthTokenProvider for RefreshableProvider {
    fn login(
        &self,
        _config: &AuthConfig,
        _parent_window: Option<isize>,
    ) -> Result<AuthToken, AppError> {
        Ok(AuthToken {
            access_token: "initial_token".to_string(),
            refresh_token: Some("refresh_token_value".to_string()),
            // needs_refresh() = true になるよう有効期限を5分後に設定
            expires_at: Some(SystemTime::now() + Duration::from_secs(300)),
            user_email: None,
            organization_name: None,
            user_display_name: None,
        })
    }
    fn refresh(&self, _config: &AuthConfig, _refresh_token: &str) -> Result<AuthToken, AppError> {
        Ok(AuthToken {
            access_token: "refreshed_token".to_string(),
            refresh_token: Some("new_refresh_token".to_string()),
            expires_at: Some(SystemTime::now() + Duration::from_secs(3600)),
            user_email: None,
            organization_name: None,
            user_display_name: None,
        })
    }
}

fn create_test_fs_refreshable(url: &str) -> OneDriveFileSystem {
    let auth_service = Arc::new(AuthService::new(
        Arc::new(RefreshableProvider),
        Arc::new(DummyStorage),
        AuthConfig {
            client_id: "dummy".to_string(),
            client_secret: None,
            tenant_id: "dummy".to_string(),
            scopes: vec![],
            service_type: ServiceType::OneDrivePersonal,
        },
    ));
    auth_service.start_login(None).unwrap();
    OneDriveFileSystem::new(auth_service, OneDriveType::Personal).with_base_url(url)
}

// アクセストークンが有効期限切れ近い（needs_refresh=true）場合、
// AuthService が自動リフレッシュし、新しいトークンで HTTP リクエストすること
#[tokio::test]
async fn test_list_directory_auto_token_refresh() {
    let mut server = Server::new_async().await;

    // 期限切れ近いトークン（initial_token）では呼ばれず、リフレッシュ後のトークンで呼ばれる
    let _mock = server
        .mock("GET", "/me/drive/root/children")
        .match_header("authorization", "Bearer refreshed_token")
        .with_status(200)
        .with_body(r#"{"value": []}"#)
        .create_async()
        .await;

    let fs = create_test_fs_refreshable(&server.url());
    let path = PathBuf::from("https://onedrive.live.com");
    let result = fs.list_directory_async(&path).await;

    assert!(result.is_ok(), "リフレッシュ後のトークンで成功するべき");
    _mock.assert_async().await;
}

// ─── リフレッシュトークンなし → 認証エラーテスト ──────────────────────

struct NoRefreshTokenProvider;
impl AuthTokenProvider for NoRefreshTokenProvider {
    fn login(
        &self,
        _config: &AuthConfig,
        _parent_window: Option<isize>,
    ) -> Result<AuthToken, AppError> {
        Ok(AuthToken {
            access_token: "expiring_token".to_string(),
            refresh_token: None, // リフレッシュトークンなし
            expires_at: Some(SystemTime::now() + Duration::from_secs(300)),
            user_email: None,
            organization_name: None,
            user_display_name: None,
        })
    }
    fn refresh(&self, _config: &AuthConfig, _refresh_token: &str) -> Result<AuthToken, AppError> {
        unreachable!("refresh_token が None のため呼ばれるべきでない")
    }
}

// リフレッシュトークンが存在しない状態でトークン期限切れ近い場合、
// AuthenticationError が返ること
#[tokio::test]
async fn test_list_directory_no_refresh_token_returns_auth_error() {
    let auth_service = Arc::new(AuthService::new(
        Arc::new(NoRefreshTokenProvider),
        Arc::new(DummyStorage),
        AuthConfig {
            client_id: "dummy".to_string(),
            client_secret: None,
            tenant_id: "dummy".to_string(),
            scopes: vec![],
            service_type: ServiceType::OneDrivePersonal,
        },
    ));
    auth_service.start_login(None).unwrap();
    let fs = OneDriveFileSystem::new(auth_service, OneDriveType::Personal)
        .with_base_url("http://localhost:1");

    let path = PathBuf::from("https://onedrive.live.com");
    let result = fs.list_directory_async(&path).await;

    assert!(result.is_err());
    match result {
        Err(AppError::AuthenticationError(msg)) => {
            assert!(!msg.is_empty(), "エラーメッセージが存在するべき");
        }
        other => panic!("AuthenticationError を期待したが: {:?}", other),
    }
}

// ─── アイテム型変換テスト ─────────────────────────────────────────────────

// folder フィールドあり → Directory、なし → File、
// package フィールドのみ（OneNote 等）→ folder なしのため File として扱われること
#[tokio::test]
async fn test_list_directory_item_type_conversion() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("GET", "/me/drive/root/children")
        .with_status(200)
        .with_body(
            r#"{
                "value": [
                    {
                        "name": "MyFolder",
                        "size": 0,
                        "folder": {"childCount": 3},
                        "lastModifiedDateTime": "2026-01-01T00:00:00Z"
                    },
                    {
                        "name": "document.docx",
                        "size": 1024,
                        "lastModifiedDateTime": "2026-01-02T00:00:00Z"
                    },
                    {
                        "name": "Notebook.one",
                        "size": 0,
                        "package": {"type": "oneNote"},
                        "lastModifiedDateTime": "2026-01-03T00:00:00Z"
                    }
                ]
            }"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let path = PathBuf::from("https://onedrive.live.com");
    let items = fs.list_directory_async(&path).await.unwrap();

    assert_eq!(items.len(), 3);

    assert_eq!(items[0].name, "MyFolder");
    assert!(items[0].is_dir(), "folder フィールドあり → Directory");

    assert_eq!(items[1].name, "document.docx");
    assert!(!items[1].is_dir(), "folder フィールドなし → File");

    // package のみで folder フィールドなし → 現在の実装では File として扱われる
    assert_eq!(items[2].name, "Notebook.one");
    assert!(
        !items[2].is_dir(),
        "package のみ → folder フィールドなしのため File として扱われる（現在の実装の動作）"
    );

    _mock.assert_async().await;
}

// ─── 429 レート制限テスト ─────────────────────────────────────────────────

// 429 Too Many Requests レスポンス時はエラーを返すこと
// （現在の実装には Retry-After を尊重した自動リトライは未実装）
#[tokio::test]
async fn test_list_directory_429_returns_error() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("GET", "/me/drive/root/children")
        .with_status(429)
        .with_header("Retry-After", "60")
        .with_body("Too Many Requests")
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let path = PathBuf::from("https://onedrive.live.com");
    let result = fs.list_directory_async(&path).await;

    assert!(result.is_err(), "429 はエラーを返すべき");
    match result {
        Err(AppError::OneDriveError(msg)) => {
            assert!(
                msg.contains("Graph API error"),
                "エラーメッセージに 'Graph API error' を含むべき: {}",
                msg
            );
        }
        other => panic!("OneDriveError を期待したが: {:?}", other),
    }
    _mock.assert_async().await;
}

// ─── web_url（外部オープン用 URL、#857）───────────────────────────────────

// 実行時の外部オープンでは、一覧結果の合成パスではなく Graph の webUrl を使う。
// `GET {content_root}/root:/{item_path}` の `webUrl` がそのまま返ること。
#[tokio::test]
async fn test_web_url_returns_graph_web_url() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("GET", "/me/drive/root:/work/report.xlsx")
        .match_header("authorization", "Bearer dummy_token")
        .with_status(200)
        .with_body(
            r#"{
                "name": "report.xlsx",
                "size": 1024,
                "lastModifiedDateTime": "2026-03-01T00:00:00Z",
                "webUrl": "https://contoso-my.sharepoint.com/personal/user/Documents/work/report.xlsx"
            }"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    let path =
        PathBuf::from("https://contoso-my.sharepoint.com/personal/user/Documents/work/report.xlsx");
    let url = fs.web_url_async(&path).await.unwrap();

    assert_eq!(
        url,
        "https://contoso-my.sharepoint.com/personal/user/Documents/work/report.xlsx"
    );
    _mock.assert_async().await;
}

// webUrl を持たない項目は Ok("") ではなくエラーにする
// （空 URL を Office URI へ埋め込むと不可解な起動失敗になるため）。
#[tokio::test]
async fn test_web_url_missing_field_returns_error() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("GET", "/me/drive/root:/work/report.xlsx")
        .with_status(200)
        .with_body(
            r#"{
                "name": "report.xlsx",
                "size": 1024,
                "lastModifiedDateTime": "2026-03-01T00:00:00Z"
            }"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    let path =
        PathBuf::from("https://contoso-my.sharepoint.com/personal/user/Documents/work/report.xlsx");
    let result = fs.web_url_async(&path).await;

    assert!(
        matches!(result, Err(AppError::OneDriveError(ref m)) if m.contains("webUrl")),
        "webUrl 欠落はエラーにするべき: {result:?}"
    );
    _mock.assert_async().await;
}

// 存在しない項目（404）は PathNotFound になること。
#[tokio::test]
async fn test_web_url_not_found() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("GET", "/me/drive/root:/work/report.xlsx")
        .with_status(404)
        .with_body(r#"{"error": {"code": "itemNotFound"}}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    let path =
        PathBuf::from("https://contoso-my.sharepoint.com/personal/user/Documents/work/report.xlsx");
    let result = fs.web_url_async(&path).await;

    assert!(
        matches!(result, Err(AppError::PathNotFound(_))),
        "404 は PathNotFound になるべき: {result:?}"
    );
    _mock.assert_async().await;
}

// クラウド FS は外部オープン能力（#857）を宣言すること。
// これが None だと実行（Enter / ダブルクリック）が無反応になる。
#[test]
fn test_declares_web_openable_capability() {
    use crate::domain::FileSystem;
    let fs = create_test_fs("https://graph.microsoft.com/v1.0", OneDriveType::Personal);
    assert!(fs.as_web_openable().is_some());
    assert!(
        fs.as_shell_actionable().is_none(),
        "OS シェルでは直接実行できないため None のままであるべき"
    );
}
