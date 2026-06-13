# SMB接続 仕様書

Nextfiler における SMB/CIFS ネットワーク共有へのアクセス機能の仕様。
Win32 `WNetAddConnection2W` で接続を確立し、資格情報は Windows DPAPI で暗号化して永続化する。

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
  SmbConnectionRepository   接続設定の JSON 永続化 + DPAPI パスワード管理
```

実装ファイル:
- [`src/infrastructure/smb_filesystem.rs`](../../../src/infrastructure/smb_filesystem.rs) — 接続管理
- [`src/infrastructure/smb_filesystem/connection.rs`](../../../src/infrastructure/smb_filesystem/connection.rs) — Win32 実装
- [`src/infrastructure/smb_connection_repository.rs`](../../../src/infrastructure/smb_connection_repository.rs) — 永続化
- [`src/application/smb_connection_service.rs`](../../../src/application/smb_connection_service.rs) — ユースケース

---

## 2. 認証フロー

### 2.1 新規接続

```
SmbConnectDialog::show()
    ↓ SmbConnectResult (server, share, credential, save_credentials)
NetworkHandler::handle_smb_connect()
    ↓
SmbConnectionManager::connect()        ← Win32 WNetAddConnection2W
    ↓ 成功
SmbConnectionService::add()
    ├─ smb_connections.json に接続設定を保存（ユーザー名・ドメイン）
    └─ save_credentials=true の場合のみ
        └─ SmbConnectionRepository::save_password()
               └─ CryptProtectData → %APPDATA%/nextfiler/smb_{server}_{share}.dat
```

### 2.2 再接続（起動時・セッション復元）

```
SmbConnectionService::reconnect()
    ↓
SmbConnectionRepository::load_all()    ← smb_connections.json からメタデータ取得
SmbConnectionRepository::load_password()
    └─ CryptUnprotectData → パスワード復号
        ↓ パスワードなし or 復号失敗 → None（匿名接続にフォールバック）
SmbConnectionManager::connect()        ← 復元した資格情報で再接続
```

### 2.3 自動再接続（セッション切断検出）

`ERROR_NETNAME_DELETED (64)` が発生した場合、`SmbConnectionManager::try_reconnect()` が **1回だけ** 自動再接続を試みる。
2回目以降の失敗はエラーとして上位層に伝播する。

### 2.4 切断・削除

`SmbConnectionService::remove()` は切断失敗時もログ警告のみで設定を削除する（切断エラーはユーザーに通知しない）。

---

## 3. 資格情報の構造

### 3.1 メモリ上の資格情報（非永続）

```rust
// src/infrastructure/smb_filesystem.rs
pub struct SmbCredential {
    pub username: String,
    pub domain: Option<String>,  // "CORP\alice" 形式の場合は domain に入る
    pub password: String,        // メモリ上のみ保持
}
```

`None` を渡すと匿名接続を試みる。

### 3.2 永続化される接続設定（パスワードなし）

```rust
// src/infrastructure/smb_filesystem.rs
pub struct SmbConnectionConfig {
    pub server: String,               // 例: "fileserver.local"
    pub share: String,                // 例: "documents"
    pub display_name: Option<String>, // UI表示用（現在未使用）
    pub username: Option<String>,
    pub domain: Option<String>,
}
```

---

## 4. 永続化スキーマ

### 4.1 接続設定ファイル

**パス:** `%APPDATA%\nextfiler\smb_connections.json`

```json
[
  {
    "server": "fileserver.local",
    "share": "documents",
    "display_name": null,
    "username": "alice",
    "domain": "CORP"
  },
  {
    "server": "backup.local",
    "share": "archives",
    "display_name": null,
    "username": null,
    "domain": null
  }
]
```

- ファイル読み込みに失敗した場合（存在しない等）は警告ログを出して空リストにフォールバックする
- JSON のデシリアライズに失敗した場合は警告ログなしで空リストにフォールバックする（`unwrap_or_default()`）
- `display_name` は将来拡張用。現在は常に `null`

### 4.2 暗号化パスワードファイル

**パス:** `%APPDATA%\nextfiler\smb_{server}_{share}.dat`（バイナリ）

ファイル名のキーはサーバー名と共有名を以下のルールでサニタイズして生成する：

| 入力文字 | 変換後 |
|---------|-------|
| 英数字・ハイフン | そのまま |
| それ以外（`.` `/` `\` スペース等） | `_` |

例:
- `"fileserver.local"` + `"docs"` → `smb_fileserver_local_docs.dat`
- `"my-server"` + `"share name"` → `smb_my-server_share_name.dat`

`save_credentials` チェックボックスをオフにした場合、パスワードファイルは作成されない。

---

## 5. DPAPI 暗号化

Windows Data Protection API (`CryptProtectData` / `CryptUnprotectData`) を使用する。

| 特性 | 内容 |
|------|------|
| 暗号化スコープ | 同一ユーザー・同一コンピュータのみ復号可能 |
| UI | `CRYPTPROTECT_UI_FORBIDDEN` — ダイアログ表示なし |
| エントロピー | なし（追加エントロピー未使用） |
| 内部形式 | パスワードを `AuthToken.access_token` に格納した JSON を DPAPI で暗号化したバイナリ |
| 復号失敗時 | `AppError::AuthenticationError` を返す。`load_password()` はこれを `None` に変換してフォールバック |

マシン移行やユーザープロファイル移行を行った場合、暗号化ファイルは復号不能になる。
その場合は `.dat` ファイルを削除し、再度接続ダイアログから資格情報を入力する。

---

## 6. エラー処理

Win32 `WNetAddConnection2W` の戻り値は `map_wnet_error()` で `AppError` に変換される
([`src/infrastructure/smb_filesystem/connection.rs`](../../../src/infrastructure/smb_filesystem/connection.rs))。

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
| `display_name` 未使用 | `SmbConnectionConfig.display_name` は将来の UI 拡張用。現在は常に `null` |
| 永続化失敗は静音 | `SmbConnectionService::add()` で JSON 保存が失敗してもエラーを表示せず、接続は維持する |
| 破損 JSON は空リスト扱い | `smb_connections.json` が壊れた場合、全接続設定が失われたように見える（自動修復なし） |
