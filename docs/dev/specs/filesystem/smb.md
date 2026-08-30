# SMB接続 仕様書

NextFiler における SMB/CIFS ネットワーク共有へのアクセス機能の仕様。
Win32 `WNetAddConnection2W` で接続を確立し、資格情報は Windows DPAPI で暗号化して永続化する。

SMB は資格情報の共通抽象（[`docs/dev/specs/auth/credentials.md`](../auth/credentials.md)）の
最初の利用者であり、接続情報は汎用の `ConnectionProfile` + `Credential` として保存する。

---

## 1. アーキテクチャ概要

```
Presentation 層
  SmbConnectDialog          ユーザー入力 (サーバー・共有・資格情報)
  command_handler/network   接続操作のディスパッチ

Application 層
  SmbConnectionService      接続の追加・削除・再接続

Infrastructure 層
  SmbConnectionManager      Win32 WNetAddConnection2W でのSMB接続
  SmbConnectionRepository   接続の永続化。汎用ストアへ委譲する薄いアダプタ:
    ├─ JsonConnectionProfileStore   接続プロファイル(非秘匿)の JSON 永続化
    └─ DpapiCredentialStore         資格情報(秘匿)の DPAPI 暗号化保存
```

実装ファイル:
- [`src/infrastructure/smb_filesystem.rs`](../../../../src/infrastructure/smb_filesystem.rs) — 接続管理
- [`src/infrastructure/smb_filesystem/connection.rs`](../../../../src/infrastructure/smb_filesystem/connection.rs) — Win32 実装
- [`src/infrastructure/smb_connection_repository.rs`](../../../../src/infrastructure/smb_connection_repository.rs) — 永続化（汎用ストアへのアダプタ + 旧形式移行）
- [`src/application/smb_connection_service.rs`](../../../../src/application/smb_connection_service.rs) — ユースケース
- [`src/domain/credential.rs`](../../../../src/domain/credential.rs) / [`src/domain/connection_profile.rs`](../../../../src/domain/connection_profile.rs) — 共通抽象
- [`src/infrastructure/credential.rs`](../../../../src/infrastructure/credential.rs) — 汎用ストア

---

## 2. 認証フロー

### 2.1 新規接続

ダイアログは **`AppMessage::ShowModalDialog(ModalDialogKind::SmbConnect { .. })` を投函してから**開く（#1940）。メニューの腕もアドレスバー Enter も `&mut WindowState` を握っている最中で、`run_modal_loop` はその借用と重なるため。

```
NetworkHandler::post_modal(ModalDialogKind::SmbConnect { .. })   ← メニュー / アドレスバー Enter / 移動先ダイアログ
    ↓ 配送（ここで借用は 1 つも生きていない）
NetworkHandler::open_smb_connect()
    ↓
SmbConnectDialog::show()
    ↓ SmbConnectResult (server, share, credential: Option<Credential>, save_credentials)
SmbConnectionManager::connect()        ← Win32 WNetAddConnection2W
    ↓ 成功
SmbConnectionService::add()
    ├─ connections/smb.json に ConnectionProfile を保存（ユーザー名・ドメイン等）
    └─ save_credentials=true の場合のみ
        └─ SmbConnectionRepository::save_credential()
               └─ Credential::UsernamePassword を CryptProtectData で暗号化
                  → %APPDATA%/nextfiler/smb_{server}_{share}.dat
```

### 2.2 再接続（起動時・セッション復元）

```
SmbConnectionService::reconnect()
    ↓
SmbConnectionRepository::load_all()    ← connections/smb.json から ConnectionProfile 取得
SmbConnectionRepository::load_credential()
    └─ CryptUnprotectData → Credential::UsernamePassword 復号
        ↓ 資格情報なし → username + 空パスワードで接続（旧実装踏襲）
        ↓ username もなし → None（匿名接続にフォールバック）
SmbConnectionManager::connect()        ← 復元した資格情報で再接続
```

### 2.3 自動再接続（セッション切断検出）

`ERROR_NETNAME_DELETED (64)` が発生した場合、`SmbConnectionManager::try_reconnect()` が **1回だけ** 自動再接続を試みる。
2回目以降の失敗はエラーとして上位層に伝播する。

### 2.4 切断・削除

`SmbConnectionService::remove()` は切断失敗時もログ警告のみで設定を削除する（切断エラーはユーザーに通知しない）。

---

## 3. 資格情報の構造

SMB は資格情報の共通抽象を用いる（詳細は [`docs/dev/specs/auth/credentials.md`](../auth/credentials.md)）。

### 3.1 メモリ上の資格情報（非永続）

SMB では常に `Credential::UsernamePassword`（匿名接続なら `None`）。

```rust
// src/domain/credential.rs
pub enum Credential {
    UsernamePassword { username: String, domain: Option<String>, password: String },
    PrivateKey { .. },   // SFTP 等（SMB では未使用）
    SshAgent { .. },     // SFTP のエージェント認証（SMB では未使用）
    Oauth(AuthToken),    // クラウド（SMB では未使用）
}
```

`SmbConnectionManager::connect()` に `None`、または `UsernamePassword` 以外の種別を渡すと
匿名接続を試みる。

### 3.2 永続化される接続プロファイル（パスワードなし）

```rust
// src/domain/connection_profile.rs
pub struct ConnectionProfile {
    pub scheme: String,               // SMB では "smb"
    pub host: String,                 // 例: "fileserver.local"（旧 server）
    pub port: Option<u16>,            // SMB では None
    pub path: Option<String>,         // 例: "documents"（旧 share）
    pub username: Option<String>,
    pub domain: Option<String>,
    pub display_name: Option<String>, // UI表示用（現在未使用）
    pub credential_kind: Option<CredentialKind>,
}
```

---

## 4. 永続化スキーマ

### 4.1 接続プロファイルファイル

**パス:** `%APPDATA%\nextfiler\connections\smb.json`

```json
[
  {
    "scheme": "smb",
    "host": "fileserver.local",
    "path": "documents",
    "username": "alice",
    "domain": "CORP",
    "credential_kind": "UsernamePassword"
  },
  {
    "scheme": "smb",
    "host": "backup.local",
    "path": "archives"
  }
]
```

- 値が `None` のフィールドは省略される（`skip_serializing_if`）
- ファイル読み込みに失敗した場合（存在しない等）は警告ログを出して空リストにフォールバックする
- JSON のデシリアライズに失敗した場合は空リストにフォールバックする（`unwrap_or_default()`）

**旧形式からの移行:** `connections\smb.json` が未作成で旧 `%APPDATA%\nextfiler\smb_connections.json`
が存在する場合、初回アクセス時に自動で新形式へ移行する（`{server, share, ...}` → `ConnectionProfile`）。
旧ファイルは削除しない。

### 4.2 暗号化資格情報ファイル

**パス:** `%APPDATA%\nextfiler\smb_{server}_{share}.dat`（バイナリ）

ファイル名のキーは `ConnectionProfile::credential_key()` が `scheme` / `host` / `path` を
以下のルールでサニタイズし、`smb_{host}_{path}` として生成する（旧実装と同一）：

| 入力文字 | 変換後 |
|---------|-------|
| 英数字・ハイフン | そのまま |
| それ以外（`.` `/` `\` スペース等） | `_` |

例:
- `"fileserver.local"` + `"docs"` → `smb_fileserver_local_docs.dat`
- `"my-server"` + `"share name"` → `smb_my-server_share_name.dat`

`save_credentials` チェックボックスをオフにした場合、資格情報ファイルは作成されない。

---

## 5. DPAPI 暗号化

Windows Data Protection API (`CryptProtectData` / `CryptUnprotectData`) を使用する。
暗号プリミティブは [`src/infrastructure/dpapi_crypto.rs`](../../../../src/infrastructure/dpapi_crypto.rs)
に集約され、OAuth トークン・BYO シークレット・SMB 資格情報が共有する。

| 特性 | 内容 |
|------|------|
| 暗号化スコープ | 同一ユーザー・同一コンピュータのみ復号可能 |
| UI | `CRYPTPROTECT_UI_FORBIDDEN` — ダイアログ表示なし |
| エントロピー | なし（追加エントロピー未使用） |
| 内部形式 | `Credential::UsernamePassword` を隣接タグ付き JSON 化し DPAPI で暗号化したバイナリ |
| 復号失敗時 | `AppError` を返す。`load_credential()` はこれを `None` に変換してフォールバック |

**旧パスワード形式からの移行:** 旧実装はパスワードを `AuthToken.access_token` に詰めた JSON で
保存していた。`load_credential()` は新形式（`Credential`）としてパースできない場合に旧 `AuthToken`
形式として読み、接続プロファイルの username/domain を組み合わせて `UsernamePassword` を復元し、
新形式へ書き戻す（ファイル名は不変）。

マシン移行やユーザープロファイル移行を行った場合、暗号化ファイルは復号不能になる。
その場合は `.dat` ファイルを削除し、再度接続ダイアログから資格情報を入力する。

---

## 6. エラー処理

Win32 `WNetAddConnection2W` の戻り値は `map_wnet_error()` で `AppError` に変換される
([`src/infrastructure/smb_filesystem/connection.rs`](../../../../src/infrastructure/smb_filesystem/connection.rs))。

| Win32 エラーコード | 定数名 | AppError バリアント |
|------------------|--------|-------------------|
| 5 | `ERROR_ACCESS_DENIED` | `SmbConnectionError` |
| 53 | `ERROR_BAD_NETPATH` | `SmbConnectionError` (サーバー到達不能) |
| 64 | `ERROR_NETNAME_DELETED` | `SmbConnectionError` (セッション切断) |
| 67 | `ERROR_BAD_NET_NAME` | `SmbConnectionError` (共有名不明) |
| 121 | `ERROR_SEM_TIMEOUT` | `SmbTimeout` |
| 1231 | `ERROR_NETWORK_UNREACHABLE` | `SmbConnectionError` (ネットワーク未到達) |
| 1326 | `ERROR_LOGON_FAILURE` | `SmbAuthError` |
| その他 | — | `SmbConnectionError { win32_code: Some(n) }` |

### UIでのエラー表示

- `SmbAuthError` → エラーダイアログを表示してから接続ダイアログを再表示（再入力を促す）
- その他エラー → エラーダイアログを表示して終了

---

## 7. 既知の制約

| 制約 | 詳細 |
|------|------|
| Windows 専用 | `WNetAddConnection2W` は Win32 API。Linux・macOS では動作しない |
| 自動再接続は1回のみ | `ERROR_NETNAME_DELETED` に対して1回だけ再接続を試みる。それ以降はエラー |
| 同一マシン限定のパスワード復号 | DPAPI の制約。マシン移行時は再入力が必要 |
| `display_name` 未使用 | `ConnectionProfile.display_name` は将来の UI 拡張用。現在は常に未設定 |
| 永続化失敗は静音 | `SmbConnectionService::add()` で JSON 保存が失敗してもエラーを表示せず、接続は維持する |
| 破損 JSON は空リスト扱い | `connections\smb.json` が壊れた場合、全接続設定が失われたように見える（自動修復なし） |
