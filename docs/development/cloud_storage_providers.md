# クラウドストレージプロバイダー — アーキテクチャと追加ガイド

## アーキテクチャ概要

Nextfiler は SharePoint・OneDrive・Google Drive・Dropbox・Box などのクラウドストレージを、ローカルファイルシステムと同じ操作体系でナビゲートできる。
各サービスは `FileSystem` トレイトを実装した独立したモジュールとして実装されており、`FileSystemRouter` がパスの種別に応じて適切な実装を選択する。
（同じ仕組みで `shell_filesystem.rs` がシェルネームスペース（PC / ごみ箱等）も扱う。）

### レイヤー構成

```text
Domain
  FileSystem (trait)                  src/domain/file_system.rs
  WritableFileSystem (trait)
  VirtualPath (enum)                  src/domain/virtual_path.rs
  AppConfig (struct)                  src/domain/config.rs
  AuthConfig / ServiceType            src/domain/auth.rs

Infrastructure
  SharePointFileSystem                src/infrastructure/sharepoint_filesystem.rs
  OneDriveFileSystem                  src/infrastructure/onedrive_filesystem.rs
  GoogleDriveFileSystem               src/infrastructure/google_drive_filesystem.rs
  DropboxFileSystem                   src/infrastructure/dropbox_filesystem.rs
  BoxFileSystem                       src/infrastructure/box_filesystem.rs
    └── 各サービスに api / models / reader / writer サブモジュール
  ShellFileSystem                     src/infrastructure/shell_filesystem.rs
    └── シェルネームスペース（PC / ごみ箱等）

Application
  FileSystemRouter                    src/application/navigator/filesystem_router.rs
    └── VirtualPath バリアントでサービスを選択。FS は遅延初期化する。
  AuthService                         src/application/auth_service.rs
    └── サービスごとにインスタンスを作成。トークン取得・更新を担当。

Presentation
  main_window_initializer.rs          src/presentation/windows/main_window_initializer.rs
    └── 起動時にツリービュー親ノードを追加
  tree_controller.rs                  src/presentation/windows/window_state/tree_controller.rs
    └── ノード展開時にサブフォルダーを動的取得して追加
  treeview_notify_handler.rs          src/presentation/windows/treeview_notify_handler.rs
    └── ノード選択でカレントパスを更新（変更不要）
  cloud_status_icons.rs               src/presentation/components/cloud_status_icons.rs
    └── ステータスバーの接続状態アイコン
  network.rs                          src/presentation/command_handler/network.rs
    └── ログイン / ログアウトコマンド
```

### データフロー

ツリービューでクラウドサービスのフォルダーを開いたとき:

1. ノード選択 → `treeview_notify_handler.rs` の `TVN_SELCHANGEDW` ハンドラーが `item_map` から `VirtualPath` を取得する。
2. `PaneController::set_path()` → `Navigator::set_path()` を呼ぶ。
3. `FileSystemRouter::resolve()` が `VirtualPath` バリアントで対応する `FileSystem` 実装を返す（未初期化なら遅延生成）。
4. `FileSystem::list_directory()` でファイル一覧を取得してペインに表示する。
5. アドレスバーは `VirtualPath::address_bar_path()` で人間が読める形式に変換して表示する。

---

## 変更箇所チェックリスト

| Step | ファイル | 変更内容 |
|------|---------|---------|
| 1 | `src/domain/config.rs` | `*Config` 構造体と `AppConfig` フィールドを追加 |
| 2 | `src/domain/auth.rs` | `ServiceType` バリアントと `AuthConfig::from_*_config()` を追加 |
| 2 | `src/infrastructure/auth/dpapi_token_storage.rs` | `STORAGE_KEY_*` 定数を追加 |
| 2 | `src/main.rs` | `AuthService` インスタンス化とセッション復元を追加 |
| 3 | `src/domain/virtual_path.rs` | `VirtualPath` バリアントと `is_*()` メソッドを追加 |
| 3 | `src/domain/virtual_path/display.rs` | `to_canonical_url()` と `address_bar_path()` に case を追加 |
| 4 | `src/infrastructure/<name>_filesystem.rs` | `FileSystem` / `WritableFileSystem` 実装を作成 |
| 4 | `src/infrastructure.rs` | `pub mod <name>_filesystem;` を追加 |
| 5 | `src/application/navigator/filesystem_router.rs` | フィールドと `resolve()` 分岐を追加 |
| 6 | `src/presentation/windows/main_window_initializer.rs` | ツリービュー親ノードを追加 |
| 7 | `src/presentation/windows/window_state/tree_controller.rs` | サブノード展開処理を追加 |
| 8 | `src/presentation/components/cloud_status_icons.rs` | ステータスバーのアイコン更新を追加 |
| 9 | `src/presentation/command_handler/network.rs` | ログイン / ログアウトハンドラーを追加 |
| 10 | `assets/i18n/ja/nextfiler.ftl`, `en/nextfiler.ftl` | i18n 文字列を追加 |
| 11 | `assets/icons/`, `src/resource.rc` | SVG アイコンを追加してリソース ID を登録 |

---

## 各 Step の詳細

### Step 1: AppConfig への設定構造体追加

`src/domain/config.rs` に設定構造体と `AppConfig` フィールドを追加する。

```rust
// 新サービスの設定構造体
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct MyServiceConfig {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,  // OAuth 2.0 で secret が必要なサービスのみ
}

// AppConfig に追加
pub struct AppConfig {
    // ... 既存フィールド ...
    pub my_service: Option<MyServiceConfig>,
}
```

**参考**: `SharePointConfig`（client_id + tenant_id）と `GoogleDriveConfig`（client_id + client_secret）が既存の実装例。
Microsoft 系は tenant_id が必要で、Google 系は client_secret が必要。

---

### Step 2: AuthService 設定の追加

**`src/domain/auth.rs`** — `ServiceType` に新バリアントを追加し、ファクトリーメソッドを実装する。

```rust
pub enum ServiceType {
    SharePoint,
    OneDriveBusiness,
    OneDrivePersonal,
    GoogleDrive,
    MyService,  // 追加
}

// API スコープを定数として定義
pub const MY_SERVICE_SCOPES: &[&str] = &["scope1", "scope2", "offline_access"];

impl AuthConfig {
    pub fn from_my_service_config(cfg: &Option<super::config::MyServiceConfig>) -> Self {
        Self {
            client_id: cfg
                .as_ref()
                .and_then(|c| c.client_id.clone())
                .unwrap_or_else(|| DEFAULT_CLIENT_ID.to_string()),
            client_secret: cfg.as_ref().and_then(|c| c.client_secret.clone()),
            tenant_id: String::new(),  // OAuth 2.0 の場合、不要なら空文字
            scopes: MY_SERVICE_SCOPES.iter().map(|s| s.to_string()).collect(),
            service_type: ServiceType::MyService,
        }
    }
}
```

**`src/infrastructure/auth/dpapi_token_storage.rs`** — トークン永続化キーを定義する。

```rust
pub const STORAGE_KEY_MY_SERVICE: &str = "nextfiler_my_service_token";
```

> [!NOTE]
> **OAuth クライアント種別の分岐**。`OAuthTokenProvider` は PKCE の有無・`client_secret` の有無を
> サービスごとに切り替える。実装済みの代表的なケース:
>
> | サービス | PKCE | client_secret | リダイレクト | 備考 |
> | --- | --- | --- | --- | --- |
> | SharePoint / OneDrive | あり | 不要 | `127.0.0.1:0`（任意ポート） | `DEFAULT_CLIENT_ID` ＋ PKCE のパブリッククライアント |
> | Dropbox | あり | 不要 | `127.0.0.1:48484`（固定） | PKCE のパブリッククライアント。redirect は完全一致のため固定ポート |
> | Google Drive | あり | **必須** | `127.0.0.1:0`（任意ポート） | デスクトップアプリ型で PKCE 併用でも secret 必須。BYO credentials |
> | **Box** | **なし** | **必須** | `127.0.0.1:48485`（固定） | **confidential client**。PKCE 非対応で信頼を secret で担保。redirect は完全一致のため固定ポート。BYO credentials |
>
> `is_ready()` は Google Drive / Box のみ `client_id` ＋ `client_secret` の両方を要求する。
> Box の `uses_pkce()` は `false`（authorize に `code_challenge` を送らない）。BYO credentials 方式では
> 公式 `client_secret` を同梱せず、各ユーザーが設定ダイアログから登録し DPAPI で保護する。
> 詳細は [`docs/specs/filesystem/box.md`](../specs/filesystem/box.md) を参照。

**`src/main.rs`** — `AuthService` をインスタンス化し、セッション復元を行う。

```rust
// AuthConfig を生成
let my_service_auth_config = AuthConfig::from_my_service_config(&config.my_service);

// AuthService をインスタンス化
let my_service_auth_service = Arc::new(AuthService::new(
    Arc::new(OAuthTokenProvider::new()),
    Arc::new(DpapiTokenStorage::with_key(STORAGE_KEY_MY_SERVICE)),
    my_service_auth_config,
));

// 前回セッションのトークンを復元する
if let Err(e) = my_service_auth_service.try_restore_session() {
    log::warn!("MyService session restore failed: {e}");
}
```

---

### Step 3: VirtualPath バリアントの追加

**`src/domain/virtual_path.rs`** — 新しいパス表現を定義する。

```rust
pub enum VirtualPath {
    // ... 既存バリアント ...
    /// MyService のパス
    /// ルート例: MyService { segments: vec![("root".into(), "My Service".into())] }
    MyService { segments: Vec<(String, String)> },  // (item_id, display_name)
}

impl VirtualPath {
    pub fn is_my_service(&self) -> bool {
        matches!(self, Self::MyService { .. })
    }
}
```

**パス構造の設計方針**:
- URL ベース（SharePoint / OneDrive 方式）: `https://` から始まる URL をそのまま保持する。サービス側のパスと一致するため直感的だが、パーセントエンコードの扱いに注意が必要。
- ID チェーン方式（Google Drive 方式）: `(item_id, display_name)` のペアをルートから順に保持する。ID ベースなのでリネームに強く、表示名は別途保持できる。

**`src/domain/virtual_path/display.rs`** — パス表示メソッドを実装する。

```rust
impl VirtualPathDisplay for VirtualPath {
    fn to_canonical_url(&self) -> String {
        match self {
            // ... 既存 case ...
            // 永続化用の正規 URL: 履歴・登録フォルダーの保存形式（scheme://path）
            Self::MyService { segments } => {
                let parts: Vec<String> = segments
                    .iter()
                    .map(|(id, name)| format!("{}:{}", id, urlencoding::encode(name)))
                    .collect();
                format!("myservice://{}", parts.join("/"))
            }
        }
    }

    fn address_bar_path(&self) -> String {
        match self {
            // ... 既存 case ...
            // ユーザー表示用: 人間が読める形式（表示名のみ）
            Self::MyService { segments } => {
                segments.iter().map(|(_, name)| name.as_str()).collect::<Vec<_>>().join(" / ")
            }
        }
    }
}
```

**重要**: `address_bar_path()` は必ず人間が読める形式にすること。
`to_canonical_url()` の形式（`myservice://id:Name/...`）をアドレスバーに表示するとユーザーが混乱する。

---

### Step 4: FileSystem 実装の作成

`src/infrastructure/my_service_filesystem.rs` をメインファイルとして作成し、サブモジュールに処理を分割する。

**ディレクトリ構成**:
```
src/infrastructure/
  my_service_filesystem.rs       # メインファイル (FileSystem trait 実装)
  my_service_filesystem/
    api.rs                       # REST API 呼び出し (async fn)
    models.rs                    # レスポンスの JSON デシリアライズ構造体
    reader.rs                    # ダウンロード (std::io::Read 実装)
    writer.rs                    # アップロード (std::io::Write 実装)
```

**`src/infrastructure/my_service_filesystem.rs`** の骨格:

```rust
pub struct MyServiceFileSystem {
    auth_service: Arc<AuthService>,
    client: reqwest::Client,
    base_url: String,
}

impl MyServiceFileSystem {
    pub fn new(auth_service: Arc<AuthService>) -> Self {
        Self {
            auth_service,
            client: reqwest::Client::new(),
            base_url: "https://api.myservice.com/v1".to_string(),
        }
    }

    fn get_token(&self) -> Result<String, AppError> {
        self.auth_service
            .get_token()
            .map_err(|e| AppError::MyServiceError(e.to_string()))
    }
}

impl FileSystem for MyServiceFileSystem {
    fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        block_on_async(self.list_directory_async(path))
    }
    // ... 他のメソッド
}
```

**非同期-同期ラッパーパターン**: `FileSystem` トレイトは同期 API だが、HTTP 呼び出しは非同期で実装する。
`block_on_async()` ユーティリティ（既存のコードで使用済み）で async ブロックを同期的に実行する。

**`src/infrastructure.rs`** に追加（本プロジェクトは `mod.rs` を使わない方針）:

```rust
pub mod my_service_filesystem;
```

---

### Step 5: FileSystemRouter への登録

**`src/application/navigator/filesystem_router.rs`** — struct にフィールドを追加し、`resolve()` に case を追加する。

```rust
pub struct FileSystemRouter {
    // ... 既存フィールド ...
    my_service_fs: Option<Arc<dyn FileSystem>>,
    my_service_auth_service: Option<Arc<AuthService>>,
}

impl FileSystemRouter {
    pub fn new(
        // ... 既存引数 ...
        my_service_auth_service: Option<Arc<AuthService>>,
        // ...
    ) -> Self {
        Self {
            // ...
            my_service_fs: None,  // 遅延初期化
            my_service_auth_service,
        }
    }

    pub fn resolve(&mut self, path: &VirtualPath, ...) -> Result<Arc<dyn FileSystem>, AppError> {
        match path {
            // ... 既存 case ...
            VirtualPath::MyService { .. } => {
                // 遅延初期化パターン: 認証済みかつ未生成の場合のみ FS を作成する
                if self.my_service_fs.is_none()
                    && let Some(auth) = self.my_service_auth_service.as_ref()
                    && auth.is_authenticated()?
                {
                    let fs = crate::infrastructure::my_service_filesystem::MyServiceFileSystem::new(
                        auth.clone(),
                    );
                    self.my_service_fs = Some(Arc::new(fs));
                }

                let fs = self.my_service_fs.as_ref().ok_or_else(|| {
                    AppError::MyServiceError(
                        "MyService is not configured or not logged in".to_string(),
                    )
                })?;
                Ok(fs.clone())
            }
        }
    }
}
```

---

### Step 6: ツリービュー親ノードの追加

**`src/presentation/windows/main_window_initializer.rs`** — 起動時に親ノードを追加する。
ノードは認証状態に関わらず常に表示し、クリック時に認証状態を確認する。

```rust
// MyService 親ノードを追加する（認証状態を問わず常に表示）
let ms_label = crate::fl!("tree-my-service");
let ms_icon = match crate::presentation::image_loader::ImageLoader::load_svg_as_hicon(
    111,  // resource.rc で定義するリソース ID
    16, 16,
) {
    Ok(h_icon) => {
        let idx = tv.add_icon_to_list(h_icon);
        unsafe { let _ = DestroyIcon(h_icon); }
        idx
    }
    Err(_) => -1,
};
let h_ms = tv.insert_item(&ms_label, None, 0, ms_icon);
state.ui.tree_view_state.item_map.insert(
    h_ms,
    // ID チェーン方式: 一意なルート ID と表示名のペア
    VirtualPath::MyService { segments: vec![("root".into(), "My Service".into())] },
);
tv.insert_item("", Some(h_ms), 0, -1);  // ダミー子ノード（展開ボタン表示用）
```

**ダミー子ノードの役割**: ツリービューは子ノードがない項目には展開ボタン（▶）を表示しない。
起動時点では子フォルダーを取得しないため、ダミーを挿入して展開ボタンを表示しておく。
実際の展開時（Step 7）にダミーを削除して実データに置き換える。

---

### Step 7: ツリービュー展開時のサブノード取得

**`src/presentation/windows/window_state/tree_controller.rs`** — 展開処理を追加する。

`populate_tree_children()` に新バリアントの case を追加する:

```rust
fn populate_tree_children(state: &mut WindowState, window: HWND, h_item: isize, path: &PathBuf) {
    // パスからサービス種別を判断して対応するメソッドに委譲
    if path.to_str() == Some("my-service-root://") {
        Self::populate_my_service_root_children(state, window, h_item);
        return;
    }
    // ... 既存の case ...
}
```

ルートノードの子を取得する実装:

```rust
fn populate_my_service_root_children(state: &mut WindowState, window: HWND, h_item: isize) {
    // 未認証の場合は何もしない（ログインダイアログは表示しない）
    let auth = match &state.services.my_service_auth_service {
        Some(a) if a.is_authenticated().unwrap_or(false) => a.clone(),
        _ => return,
    };

    // バックグラウンドスレッドでサブフォルダーを取得する
    // 取得完了後、WM_APP_TREE_EXPAND_COMPLETE メッセージで UI スレッドに通知する
    // ... 非同期取得パターン（既存の populate_onedrive_root_children 等を参照）

    // 子ノードを item_map に登録して追加する
    if let Some(tv) = &mut state.ui.tree_view_state.view {
        // ダミー子を削除してから実ノードを追加する
        tv.delete_children(h_item);
        for folder in folders {
            let h_child = tv.insert_item(&folder.name, Some(h_item as *mut _), 0, icon_idx);
            state.ui.tree_view_state.item_map.insert(
                h_child,
                VirtualPath::MyService { segments: vec![
                    ("root".into(), "My Service".into()),
                    (folder.id.clone(), folder.name.clone()),
                ]},
            );
            tv.insert_item("", Some(h_child), 0, -1);  // 子ノードのダミー
        }
    }
}
```

**展開処理のフロー**:
```
TVN_ITEMEXPANDINGW
  └── treeview_notify_handler.rs が受信
      └── item_map から VirtualPath を取得
          └── tree_controller.populate_tree_children() を呼ぶ
              └── populate_my_service_root_children()
                  └── 子フォルダーを取得して item_map と TV に追加
```

**ノード選択時のパス反映（変更不要）**: `TVN_SELCHANGEDW` ハンドラーは変更不要。
`item_map` から取得した `VirtualPath` を `PaneController::set_path()` に渡すだけであり、
`FileSystemRouter::resolve()` が正しく新ファイルシステムを返せば自動的に動作する。

---

### Step 8: ステータスバーのアイコン更新

**`src/presentation/components/cloud_status_icons.rs`** — 新サービスのアイコンと接続状態チェックを追加する。

```rust
// アイコンリソース ID（resource.rc と合わせること）
const RES_M365: u16 = 110;
const RES_ODP: u16 = 108;
const RES_GD: u16 = 109;
const RES_MS: u16 = 111;  // 追加

// アイコン配列のサイズを拡張する
pub struct CloudStatusIcons {
    icons: [Option<HICON>; 4],   // 3 → 4
    icon_rects: [RECT; 4],
    connected: [bool; 4],
    tooltip_texts: [Vec<u16>; 4],
    // ...
}

pub fn update_state(&mut self, services: &WindowServices) {
    let connected = [
        is_connected(services.auth_service.as_deref()),            // [0] M365
        is_connected(services.onedrive_personal_auth_service.as_deref()),  // [1] ODP
        is_connected(services.google_drive_auth_service.as_deref()),       // [2] GD
        is_connected(services.my_service_auth_service.as_deref()),         // [3] MS（追加）
    ];
    // ... 残りのロジックはサイズ変更で自動的に適用される
}
```

**`WindowServices`** にも新サービスの `auth_service` フィールドを追加する（`src/presentation/windows/window_state/` 配下の状態定義）。

ログイン/ログアウト後に `update_state()` を呼ぶ既存フロー（`pane_controller.rs`）は変更不要。

---

### Step 9: メニューとコマンドハンドラーの追加

**リソースファイル / `src/presentation/components/menu.rs`** — メニュー ID を定義する:

```rust
pub const IDM_NET_MS_LOGIN: u32 = 3070;   // 既存 ID と衝突しない値を選ぶ
pub const IDM_NET_MS_LOGOUT: u32 = 3071;
```

**`src/presentation/command_handler/network.rs`** — ハンドラーを追加する:

```rust
IDM_NET_MS_LOGIN => {
    if let Some(auth) = &state.services.my_service_auth_service {
        match auth.login(window) {
            Ok(_) => {
                if let Some(icons) = &mut state.ui.ui_components.cloud_status_icons {
                    icons.update_state(&state.services);
                }
            }
            Err(e) => {
                show_error_dialog(window, &crate::fl!("error-my-service", message = e.to_string()));
            }
        }
    }
}
IDM_NET_MS_LOGOUT => {
    if let Some(auth) = &state.services.my_service_auth_service {
        let _ = auth.logout();
        if let Some(icons) = &mut state.ui.ui_components.cloud_status_icons {
            icons.update_state(&state.services);
        }
    }
}
```

---

### Step 10: i18n 文字列の追加

**`assets/i18n/ja/nextfiler.ftl`**:

```ftl
menu-my-service-login = MyService ログイン(&M)
menu-my-service-logout = MyService ログアウト(&M)
error-my-service = MyService エラーが発生しました: { $message }
tree-my-service = MyService
status-my-service-connected = MyService: 接続中
status-my-service-disconnected = MyService: 未接続
```

**`assets/i18n/en/nextfiler.ftl`**:

```ftl
menu-my-service-login = &MyService Login
menu-my-service-logout = MyService Lo&gout
error-my-service = MyService error occurred: { $message }
tree-my-service = MyService
status-my-service-connected = MyService: Connected
status-my-service-disconnected = MyService: Not connected
```

---

### Step 11: SVG アイコンリソースの追加

1. `assets/icons/my_service.svg` にサービスのアイコン SVG を配置する（推奨サイズ: 16×16 または viewBox="0 0 16 16"）。

2. `src/resource.rc` にリソース ID とファイルパスを登録する:

```rc
111 SVGFILE "assets/icons/my_service.svg"
```

既存の ID との衝突を確認すること（107=SharePoint, 108=OneDrive, 109=Google Drive, 110=M365）。

---

## パス形式の設計指針

### `to_canonical_url()` と `address_bar_path()` の役割

| メソッド | 用途 | 形式 |
|---------|------|------|
| `to_canonical_url()` | 履歴保存、登録フォルダー、内部比較 | `scheme://path` 形式の一意な正規 URL |
| `address_bar_path()` | アドレスバー、ユーザー向け表示 | 人間が読める形式 |

`to_canonical_url()` の形式はパース可能で一意でなければならないが、ユーザーが直接目にする必要はない。
`address_bar_path()` は必ず人間が読める形式にする。

### URL ベース vs. ID チェーン方式

| 方式 | 採用サービス | 特徴 |
|------|------------|------|
| URL ベース | SharePoint, OneDrive | API の URL がそのままパスになるため直感的。パーセントエンコードの扱いに注意。 |
| ID チェーン | Google Drive | ファイル ID でパスを表現し、表示名を別途保持する。リネーム時に ID が変わらないため安定。 |

Google Drive は `id:encodedName` の形式でルートからのチェーンを `gdrive://` スキームで表現する:

```
内部 (to_canonical_url):   gdrive://root:Google%20Drive/abc123:%E3%83%95%E3%82%A9%E3%83%AB%E3%83%801
表示 (address_bar_path): Google Drive/フォルダ1
```

SharePoint は API の URL をそのまま使用する:

```
内部 (to_canonical_url):   https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports
表示 (address_bar_path): https://contoso.sharepoint.com/sites/Team/Shared Documents/Reports
```

ローカル（`file://`）/ アーカイブ（`archive://`）/ シェル（`shell://`）も同様に、正規 URL は `scheme://` 形式、`address_bar_path()` はネイティブ表記（`C:\...` 等）を返す。

### 登録フォルダーと履歴の保存形式

登録フォルダー（`src/domain/config.rs`）と履歴（`src/application/history_manager.rs`）は `to_canonical_url()` の形式で文字列として保存される。
起動時に `VirtualPath` に復元するためのパーサーが `src/domain/virtual_path/parser.rs` にある。
新しい `VirtualPath` バリアントを追加した場合は、このパーサーにも対応する case を追加すること。

---

## 検証手順

1. `cargo check` — コンパイルエラーがないことを確認する。
2. `cargo clippy -- -D warnings` — 警告がないことを確認する。
3. アプリを起動してツリービューに新サービスの親ノードが表示されることを確認する。
4. ログイン → ノード展開でサブフォルダーが表示されることを確認する。
5. サブフォルダーを選択して、アドレスバーに人間が読める形式でパスが表示されることを確認する（ID や URL エンコード文字列が表示されないこと）。
6. ログアウト → ステータスバーのアイコンが消えることを確認する。
7. ログイン → ステータスバーのアイコンが表示されることを確認する。
