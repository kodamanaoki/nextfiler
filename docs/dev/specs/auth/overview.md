# 認証アーキテクチャ概要

## 設計方針

認証方式（OAuth、APIキーなど）とストレージ方式（DPAPI、キーチェーンなど）を trait で抽象化し、`AuthService` はどちらの具体実装にも依存しない。

```
AuthServices（ServiceType → Arc<AuthService> のレジストリ）
    └─ AuthService（サービスごとに 1 インスタンス）
            ├─ AuthConfig        (struct) ─── サービス別ファクトリで生成（実行中に差し替え可）
            ├─ AuthTokenProvider (trait)  ─── OAuthTokenProvider（現在の実装）
            └─ TokenStorage      (trait)  ─── DpapiTokenStorage（現在の実装）
```

`OAuthTokenProvider` / `DpapiTokenStorage` はいずれも全サービス共通の単一実装で、サービス差は
`AuthConfig`（`service_type` / `scopes` / `client_id` / `client_secret` / `tenant_id`）と、
`AuthService` へ与えるストレージキーだけで表現する。対応サービスは `ServiceType` の 7 値
（SharePoint / OneDrive for Business / OneDrive Personal / Google Drive / Dropbox / Box / pCloud）。
pCloud だけは認可コードフローでなくトークン（implicit）フローで、リフレッシュトークンを持たない（[oauth.md](oauth.md)）。

### 関連ファイル

| ファイル | 役割 |
|---|---|
| [src/domain/auth.rs](../../../../src/domain/auth.rs) | `AuthToken`, `AuthConfig`, `ServiceType`, `AuthTokenProvider` / `TokenStorage` trait |
| [src/application/auth_service.rs](../../../../src/application/auth_service.rs) | トークンのライフサイクル管理・リフレッシュ制御 |
| [src/application/auth_services.rs](../../../../src/application/auth_services.rs) | `ServiceType` をキーに各サービスの `AuthService` を引く読み取り専用レジストリ |
| [src/infrastructure/auth/oauth_token_provider.rs](../../../../src/infrastructure/auth/oauth_token_provider.rs) | OAuth フロー実装（全サービス共通） |
| [src/infrastructure/auth/oauth_callback_page.rs](../../../../src/infrastructure/auth/oauth_callback_page.rs) | コールバックでブラウザーへ返すページの組み立て（文言はカタログ、マークアップはここだけ） |
| [src/infrastructure/auth/dpapi_token_storage.rs](../../../../src/infrastructure/auth/dpapi_token_storage.rs) | 汎用資格情報ストア上の型付きファサード。OAuth トークンを `Credential::Oauth` として保存 |
| [src/infrastructure/auth/dpapi_secret_store.rs](../../../../src/infrastructure/auth/dpapi_secret_store.rs) | Bring-your-own credentials の `client_secret` を DPAPI 暗号化して保存 |
| [src/infrastructure/dpapi_crypto.rs](../../../../src/infrastructure/dpapi_crypto.rs) | `CryptProtectData` / `CryptUnprotectData` プリミティブ（上記 2 ストアが共有） |

認証方式固有の仕様は [oauth.md](oauth.md) を参照。
OAuth に限らないプロトコル横断の資格情報抽象（パスワード・秘密鍵・接続プロファイル）は
[credentials.md](credentials.md) を参照。

---

## 1. AuthToken の構造

```rust
pub struct AuthToken {
    pub access_token: String,
    pub refresh_token: Option<String>,  // オフラインアクセスを要求していない場合は None
    pub expires_at: Option<SystemTime>,
    pub user_display_name: Option<String>,
    pub user_email: Option<String>,
    #[serde(default)]
    pub organization_name: Option<String>,
}
```

`user_display_name` / `user_email` / `organization_name` は、トークン取得（ログイン・リフレッシュ）の
直後にサービス別のユーザー情報エンドポイントから取得して埋める。取得に失敗してもトークン自体は
有効なため、エラーは無視して `None` のままにする（サービス別のエンドポイントは
[oauth.md](oauth.md) を参照）。`organization_name` を設定するのは Microsoft Graph の `companyName`
のみで、Google Drive / Dropbox / Box では常に `None`。

`organization_name` の `#[serde(default)]` により、このフィールドを持たない旧トークンファイルも
そのまま読み込める。

`refresh_token` を発行させるための要求方法はサービスごとに異なる（Microsoft は `offline_access`
スコープ、Google / Dropbox は認可リクエストのクエリパラメーター）。

### 有効期限の判定

| メソッド | 条件 | 用途 |
|---|---|---|
| `is_expired()` | `now >= expires_at` | セッション復元時に既存トークンが使えるか判断 |
| `needs_refresh()` | `now + 10分 >= expires_at` | リフレッシュを事前に実行すべきか判断 |

有効期限マージンを 10 分に設定しているのは、アクセストークンの標準有効期限が 60 分であり、API 呼び出し中に期限切れになるリスクを回避するため。

---

## 2. 対話的ログイン (`start_login`)

```
start_login() 呼び出し
    │
    ├─ config.is_ready() == false ──→ Err(CredentialsNotConfigured(サービス名))
    │                                  ← 資格情報の登録を促す（ブラウザーは開かない）
    │
    └─ config.is_ready() == true
            │
            └─ provider.login() → storage.save() → メモリへ格納 → Ok(token)
```

ログイン時の `storage.save()` 失敗はエラーとして呼び出し元へ伝播する（リフレッシュ時の保存失敗が
無視されるのとは対照的）。

`AuthConfig::is_ready()` は Bring-your-own credentials 方式のサービス（Google Drive / Box）に対して
のみ `client_id` と `client_secret` の両方を要求する。その他のサービスは `DEFAULT_CLIENT_ID` ＋ PKCE
で動作するため常に `true`。UI 側は `AuthService::credentials_ready()` で同じ判定を先取りできる。

`AuthConfig` は `RwLock` で内部可変に保持しており、設定ダイアログでの資格情報登録を
`AuthService::update_config()` で再起動なしに反映できる。保存済みトークンは旧 OAuth クライアントに
紐づくため、`current_credentials()` で変更を検知した場合は旧セッションを破棄する。

サービスごとの `client_id` / `client_secret` の要否は [oauth.md](oauth.md) を参照。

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

各 `AuthService` は `DpapiTokenStorage::with_key(<STORAGE_KEY>)` を与えられ、
`%APPDATA%\nextfiler\<STORAGE_KEY>.dat` へ保存する。キー定数は
[dpapi_token_storage.rs](../../../../src/infrastructure/auth/dpapi_token_storage.rs)、
サービスへの割り当ては [src/main.rs](../../../../src/main.rs) にある。

| サービス | `STORAGE_KEY` 定数 | ファイル |
|---|---|---|
| SharePoint ＋ OneDrive for Business | `STORAGE_KEY_MICROSOFT_BUSINESS` | `microsoft_business_token.dat` |
| OneDrive Personal (MSA) | `STORAGE_KEY_ONEDRIVE_PERSONAL` | `onedrive_personal_token.dat` |
| Google Drive | `STORAGE_KEY_GOOGLE_DRIVE` | `google_drive_token.dat` |
| Dropbox | `STORAGE_KEY_DROPBOX` | `dropbox_token.dat` |
| Box | `STORAGE_KEY_BOX` | `box_token.dat` |
| pCloud | `STORAGE_KEY_PCLOUD` | `pcloud_token.dat` |

SharePoint と OneDrive for Business は同一 Azure AD テナントで認証できるため、単一の `AuthService`
（＝単一のトークンファイル）を `AuthServices` レジストリの 2 キーへ共有登録する。したがって両者の
ログイン状態は常に一致する（[oauth.md](oauth.md) の「インスタンスの独立性」を参照）。

> `STORAGE_KEY_SHAREPOINT`（`tokens.dat`）と `STORAGE_KEY_ONEDRIVE_BUSINESS`
> （`onedrive_business_token.dat`）は、両サービスを別々の `AuthService` で扱っていた頃の名残として
> 定数のみ残っている。`main.rs` からは参照されず（前者は `DpapiTokenStorage::new()` の既定キーとして
> テストでのみ使う）、現行ビルドがこれらのファイルを読み書きすることはない。

### Bring-your-own credentials の `client_secret`

Google Drive / Box は `client_secret` が必須（[oauth.md](oauth.md) 参照）だが、`config.toml` へ平文で
書かないため、トークンとは別ファイルへ DPAPI 暗号化して保存する（`DpapiSecretStore`）。

| 用途 | ファイル |
|---|---|
| Google Drive の `client_secret` | `%APPDATA%\nextfiler\google_drive_client_secret.dat` |
| Box の `client_secret` | `%APPDATA%\nextfiler\box_client_secret.dat` |

起動時に `resolve_or_migrate_google_drive_secret` / `resolve_or_migrate_box_secret` が DPAPI ストアの値を
優先して読み、未保存かつ旧 `config.toml` に平文 `client_secret` が残っている場合は DPAPI ストアへ移行して
`config.toml` から除去する。`client_id` は公開識別子のため `config.toml` に平文で保持する。

### 暗号化の仕組み

```
AuthToken
    ↓ Credential::Oauth でラップ
Credential
    ↓ serde_json::to_vec()
JSON バイト列  {"type":"Oauth","data":{...}}
    ↓ dpapi_crypto::encrypt = CryptProtectData (CRYPTPROTECT_UI_FORBIDDEN)
DPAPI 暗号化バイト列
    ↓ std::fs::write()
<STORAGE_KEY>.dat
```

復号は逆順（`CryptUnprotectData`）。DPAPI はログインユーザーのセッションキーを用いるため、同一 Windows ユーザーのみが復号可能。

`DpapiTokenStorage` は汎用資格情報ストア `DpapiCredentialStore` 上の型付きファサードで、`TokenStorage`
trait（`AuthToken` を直接扱う）と物理フォーマット（`Credential`）の差を吸収する。読み込み時に旧形式
（素の `AuthToken` JSON）を検出したら新形式へ書き戻す**遅延移行**を行い、ファイル名は不変のため既存の
ログインは維持される。詳細は [credentials.md](credentials.md) を参照。

`expires_at` は UNIX エポック秒（`u64`）でシリアライズされる（`system_time_serde` モジュール）。

---

## 7. 表示名・組織名の解決

| メソッド | 解決順 |
|---|---|
| `get_user_display()` | `user_display_name` → `user_email` → `None` |
| `get_organization_display()` | `organization_name` → `user_email` のドメイン部（`.onmicrosoft.com` は除去）→ `"Business"` |

`get_organization_display()` はツリーの Business ノード見出しに使う。`organization_name` を返すのは
Microsoft Graph（`companyName`）のみのため、他サービスでは実質メールドメインへのフォールバックになる。
