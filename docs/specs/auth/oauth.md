# OAuth 2.0 認証仕様（Microsoft Identity Platform）

Microsoft Identity Platform を用いた OAuth 2.0 認可コードフロー (PKCE) の実装仕様。  
共通アーキテクチャは [overview.md](overview.md) を参照。

実装: [src/infrastructure/auth/oauth_token_provider.rs](../../../src/infrastructure/auth/oauth_token_provider.rs)

---

## 1. 認可コードフロー（PKCE）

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

## 2. Consumer / Business アカウント判別

### ServiceType と tenant_segment

```
ServiceType::SharePoint        → tenant_segment() = tenant_id (例: "contoso")
ServiceType::OneDriveBusiness  → tenant_segment() = tenant_id
ServiceType::OneDrivePersonal  → tenant_segment() = "consumers" (固定)
```

Personal (MSA) は設定ファイルの `tenant_id` を無視し、常に `consumers` エンドポイントを使用する。

### tenant_id の解決と配布既定

`tenant_id` は**環境依存値**（特定テナントの GUID）であり、ソース既定や配布する設定に
埋め込まない。`config.toml` に `tenant_id` が無い・空文字・空白のみの場合は
`DEFAULT_TENANT_ID = "common"`（[src/domain/auth.rs](../../../src/domain/auth.rs) の
`resolve_tenant_id`）へフォールバックし、マルチテナントの `common` エンドポイントで動作する。
過去のテナント GUID を消した跡で `tenant_id = ""` が残っても壊れたエンドポイントにならない。

特定テナントへ固定したい場合のみ `config.toml` の `[sharepoint]` に `tenant_id` を明示する。
SharePoint と OneDrive for Business は同一 Azure AD テナントで認証するため、`main.rs` は
`config.sharepoint` から作った単一の AuthService を両サービスで共有する
（[from_microsoft_business_config](../../../src/domain/auth.rs)）。したがって OneDrive for
Business の tenant も `[sharepoint].tenant_id` で決まり、`[onedrive].tenant_id` は実経路では
使われない。OneDrive Personal (MSA) は前述のとおり tenant を `consumers` に固定する。

一方 `client_id` は公開識別子のため埋め込み可で、未設定・空時は `DEFAULT_CLIENT_ID` を使う。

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
