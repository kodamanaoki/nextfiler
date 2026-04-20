# OAuth / MSAL トークン管理仕様

## 概要

Nextfiler は Microsoft Identity Platform (MSAL 相当) を用いた OAuth 2.0 認可コードフロー (PKCE) でアクセストークンを取得し、Windows DPAPI で暗号化してローカルに永続化する。

### 関連ファイル

| ファイル | 役割 |
|---|---|
| [src/domain/auth.rs](../../src/domain/auth.rs) | `AuthToken`, `AuthConfig`, `ServiceType`, `AuthTokenProvider` / `TokenStorage` trait |
| [src/application/auth_service.rs](../../src/application/auth_service.rs) | トークンのライフサイクル管理・リフレッシュ制御 |
| [src/infrastructure/auth/oauth_token_provider.rs](../../src/infrastructure/auth/oauth_token_provider.rs) | OAuth フロー実装 (ブラウザ起動・コールバック受信・トークン交換) |
| [src/infrastructure/auth/dpapi_token_storage.rs](../../src/infrastructure/auth/dpapi_token_storage.rs) | DPAPI によるトークン暗号化・ファイル永続化 |

---

## 1. OAuth フロー（認可コード + PKCE）

```
ユーザー操作
    │
    ▼
[1] code_verifier 生成 (32バイトランダム → Base64URL)
[2] code_challenge 生成 (SHA-256(verifier) → Base64URL)
[3] ランダムポートで TCP リスナー起動
[4] 認証URL構築 → ShellExecuteW でブラウザを開く
        https://login.microsoftonline.com/{tenant}/oauth2/v2.0/authorize
        ?client_id=...&response_type=code&redirect_uri=http://localhost:{port}
        &scope=...&code_challenge={challenge}&code_challenge_method=S256
[5] コールバック待機（タイムアウト: 120 秒）
        GET /?code=AUTH_CODE
[6] トークンエンドポイントへ POST
        https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token
        grant_type=authorization_code, code, code_verifier, redirect_uri
[7] Graph API /me からユーザー情報取得（失敗しても無視）
[8] AuthToken を返す
```

redirect_uri はランダムポートの `http://localhost:{port}` であり、コールバック受信後にブラウザへ完了ページを返す。

---

## 2. トークンのライフサイクル

### AuthToken の構造

```rust
pub struct AuthToken {
    pub access_token: String,
    pub refresh_token: Option<String>,  // offline_access スコープがない場合は None
    pub expires_at: Option<SystemTime>,
    pub user_display_name: Option<String>,
    pub user_email: Option<String>,
}
```

### 有効期限の判定

| メソッド | 条件 | 用途 |
|---|---|---|
| `is_expired()` | `now >= expires_at` | セッション復元時に既存トークンが使えるか判断 |
| `needs_refresh()` | `now + 10分 >= expires_at` | リフレッシュを事前に実行すべきか判断 |

有効期限マージンを 10 分に設定しているのは、アクセストークンの標準有効期限が 60 分であり、API 呼び出し中に期限切れになるリスクを回避するため。

---

## 3. AuthService のトークン取得フロー

```
get_access_token() 呼び出し
    │
    ├─ トークンなし ──────────────────────────→ Err(AuthenticationError)
    │
    ├─ needs_refresh() == false ──────────────→ Ok(access_token)
    │
    └─ needs_refresh() == true
            │
            ├─ refresh_token なし ────────────→ Err(AuthenticationError)
            │
            └─ refresh_token あり
                    │
                    ├─ リフレッシュ成功 → storage.save() (失敗しても継続)
                    │                  → メモリ更新 → Ok(new_access_token)
                    │
                    └─ リフレッシュ失敗 → current_token = None
                                       → Err(AuthenticationError) ← 再ログイン必須
```

`get_access_token()` は `Mutex<Option<AuthToken>>` をリフレッシュ完了まで保持するため、並行呼び出し時にリフレッシュが二重実行されることはない。

---

## 4. バックグラウンドリフレッシュ (`try_background_refresh`)

UI スレッドとは別スレッドから定期的に呼び出し、トークンの失効を事前に防ぐ。ロック保持時間を最小化するため、処理を 3 フェーズに分割している。

```
[フェーズ1] ロック取得 → needs_refresh() 確認 → refresh_token をコピー → ロック解放
[フェーズ2] HTTP リフレッシュ実行（ロック非保持）
[フェーズ3] ロック取得 → 新トークンを書き込む → ロック解放
```

| 戻り値 | 意味 |
|---|---|
| `Ok(false)` | リフレッシュ不要（トークンは有効）|
| `Ok(true)` | リフレッシュ成功 |
| `Err(...)` | 未認証 / refresh_token なし / HTTP 失敗（セッション破棄） |

`force_refresh()` はサーバー側の 401 応答など、トークンが無効と判明した場合に `needs_refresh()` によらず即座にリフレッシュを試みる。

---

## 5. 起動時セッション復元 (`try_restore_session`)

```
アプリ起動
    │
    ▼
storage.load()
    │
    ├─ None ───────────────────────────────→ Ok(false)（未ログイン状態）
    │
    └─ Some(token)
            │
            ├─ is_expired() == false ──────→ メモリに読み込み → Ok(true)
            │
            └─ is_expired() == true
                    │
                    ├─ refresh_token あり → リフレッシュ試行
                    │       ├─ 成功 → storage.save() → メモリ更新 → Ok(true)
                    │       └─ 失敗 → storage.clear() → Ok(false)
                    │
                    └─ refresh_token なし → storage.clear() → Ok(false)
```

---

## 6. DPAPI によるトークン永続化

### 保存先ファイル

| サービス | ファイル |
|---|---|
| SharePoint | `%APPDATA%\nextfiler\tokens.dat` |
| OneDrive for Business | `%APPDATA%\nextfiler\onedrive_business_token.dat` |
| OneDrive Personal (MSA) | `%APPDATA%\nextfiler\onedrive_personal_token.dat` |

### 暗号化の仕組み

```
AuthToken
    ↓ serde_json::to_string()
JSON 文字列
    ↓ CryptProtectData (CRYPTPROTECT_UI_FORBIDDEN)
DPAPI 暗号化バイト列
    ↓ std::fs::write()
*.dat ファイル
```

復号は逆順（`CryptUnprotectData`）。DPAPI はログインユーザーのセッションキーを用いるため、同一 Windows ユーザーのみが復号可能。

`expires_at` は UNIX エポック秒（`u64`）でシリアライズされる（`system_time_serde` モジュール）。

---

## 7. Consumer / Business アカウント判別

### ServiceType と tenant_segment

```
ServiceType::SharePoint        → tenant_segment() = tenant_id (例: "contoso")
ServiceType::OneDriveBusiness  → tenant_segment() = tenant_id
ServiceType::OneDrivePersonal  → tenant_segment() = "consumers" (固定)
```

Personal (MSA) は設定ファイルの `tenant_id` を無視し、常に `consumers` エンドポイントを使用する。

### スコープの違い

| サービス | 固有スコープ |
|---|---|
| SharePoint | `Sites.ReadWrite.All` |
| OneDrive for Business | `Files.ReadWrite.All` |
| Microsoft Business (統合) | `Sites.ReadWrite.All` + `Files.ReadWrite.All` |
| OneDrive Personal | `Files.ReadWrite`（`All` 権限なし） |

全サービス共通で `User.Read` と `offline_access` を要求する。`offline_access` がない場合は `refresh_token` が発行されず、セッション復元が不可能になる。

### インスタンスの独立性

`AuthService` はサービスごとにインスタンスを持ち、トークンは独立して管理される。SharePoint へのログインは OneDrive のセッションに影響しない。
