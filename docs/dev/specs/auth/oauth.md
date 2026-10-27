# OAuth 2.0 認証仕様

NextFiler が対応する全クラウドサービス（SharePoint / OneDrive for Business / OneDrive Personal /
Google Drive / Dropbox / Box）に共通の OAuth 2.0 認可コードフローの実装仕様。
pCloud だけは認可コードフローを使えないため、トークン（implicit）フローという別経路を持つ（[§1 の pCloud](#pcloud-のトークンフロー)）。
共通アーキテクチャは [overview.md](overview.md) を参照。

実装: [src/infrastructure/auth/oauth_token_provider.rs](../../../../src/infrastructure/auth/oauth_token_provider.rs)

`OAuthTokenProvider` はサービスごとに実装を分けず、単一のフローを `AuthConfig::service_type` で
分岐させる。分岐点は「エンドポイント」「PKCE の有無」「`client_secret` の有無」「redirect ポート」
「認可リクエストの追加パラメーター」「ユーザー情報エンドポイント」の 6 つだけで、それ以外の手順は
全サービスで共通。

---

## 1. 認可コードフロー

```
ユーザー操作
    │
    ▼
[1] code_verifier 生成 (32バイトランダム → Base64URL)          ※PKCE 使用時のみ利用
[2] code_challenge 生成 (SHA-256(verifier) → Base64URL)        ※PKCE 使用時のみ利用
[3] TCP リスナー起動（ランダムポート or サービス固定ポート）
[4] 認証URL構築 → ShellExecuteW でブラウザーを開く
        {authorize エンドポイント}
        ?client_id=...&response_type=code&redirect_uri=http://localhost:{port}
        &scope=...[&code_challenge={challenge}&code_challenge_method=S256][&追加パラメーター]
[5] コールバック待機（タイムアウト: 120 秒）
        GET /?code=AUTH_CODE          → 成功ページを返し、1.5 秒後に自動でタブを閉じる
        GET /?error=access_denied     → キャンセルのページを返す（タブは閉じない）
        GET /（コードも error も無い） → 失敗のページを返す（タブは閉じない）
[6] トークンエンドポイントへ POST
        grant_type=authorization_code, client_id, scope, code, redirect_uri
        [, code_verifier][, client_secret]
[7] ユーザー情報取得（失敗しても無視し、トークンはそのまま返す）
[8] AuthToken を返す
```

redirect_uri は `http://localhost:{port}` の固定形式で、`[3]` で確保したポート番号をそのまま埋める。
`[6]` の応答に `error` が含まれる場合は `error: error_description` を `AppError::AuthenticationError`
として返す。

### コールバックのページ

`[5]` でブラウザーへ返す HTML は
[oauth_callback_page.rs](../../../../src/infrastructure/auth/oauth_callback_page.rs) が組み立てる。

**結果ごとに 1 枚ある**（#1659）。`interpret_callback` はリクエストを `CallbackOutcome`
（`Success` / `Denied` / `Failed`）へ**全域で**写し、`response_for` の網羅 `match` がそれぞれに
ページを返す。起票時は成功ページしか無く、認可コードを取り出せないと `?` で早期 `return` して
`write_all` に到達しないまま接続が切れていたため、**利用者が同意を拒否するとブラウザーの
エラー画面が出ていた**。「答えを返さない経路」を型で消してあるので、結果を増やしたらページを
書くまでコンパイルが通らない。

| 結果 | 判定 | ページ | アプリ側 |
|---|---|---|---|
| `Success` | `code` がある | ✓ 緑・1.5 秒後に自動で閉じる | 認可コードでトークン交換へ |
| `Denied` | `error=access_denied`（RFC 6749 §4.1.2.1） | ✕ 灰・閉じない | `AuthenticationCancelled`（`Notice` ＝情報トースト） |
| `Failed` | それ以外（`error` あり／コードが無い／解析不能） | ! 赤・閉じない | `AuthenticationError`（`Blocking` ＝モーダル） |

- **拒否を失敗と分ける**のは、利用者自身の意思による正常な操作にブロッキングのモーダルを出す
  のが筋が悪いから。`AppError` 側は元から型で分かれていたのに生成箇所が無く、`Notice` の分岐が
  死んでいた。
- **失敗側でタブを自動で閉じない。** 何が起きたのかを伝えるのがこのページの目的なので、読む前に
  消えたら意味が無い。成功は伝えることが無いので閉じてよい。
- **結果は色だけでなく字形でも分ける**（✓ / ✕ / !）。色が落ちる環境でも読み分けられるように。
- **どの結果でもステータス行は `200 OK`。** 失敗したのは認可であって HTTP ではなく、`4xx` に
  しても利用者に見えるのは同じ本文で、分岐が増えるだけ。`Content-Length`（**バイト長**。文字数で
  数えると日本語のページが途中で切れる）と `Connection: close` を明示し、本文の終端を接続の
  クローズ任せにしない。
- **`Failed` の詳細（サービスが返した `error_description`）はページに出さない。** 訳せない外部
  由来の文字列で、出しても利用者の次の一手は変わらない。原因はアプリ側の通知が
  `AppError::AuthenticationError` として持つので、同じ文字列を 2 か所に出さずに済む。
- **文言はカタログ**（`auth-callback-*`）から `fl!` で引く。ロケールはアプリの設定言語で、
  リクエストの `Accept-Language` は見ない——利用者がアプリで「ログイン」を押した続きに出る画面
  なので、アプリと同じ言語で揃える。`<html lang>` も同じ源（`i18n::with_loader` の中で引く
  `i18n::language_code`）から出す。
- **マークアップはこのファイルにしか無い。** カタログの値はプレーンテキストで、`<br>` すら持たず
  2 文を別のキーに分ける。値は HTML エスケープしてから差し込むので、翻訳に `<` や `&` が入っても
  ページは壊れない（「値にマークアップを書かない」という規約は機械で守れない）。
- `<title>` と本文の見出しは**同じキー**を引く。別のキーにすると、片方だけ訳し忘れたときに 1 枚の
  中でロケールが割れる——#1658 の起票時がまさにその状態で、本文は日本語直書き・`<title>` だけが
  英語だった。

縛りは 3 本ある。文言については
[`tests/browser_page_i18n_test.rs`](../../../../tests/browser_page_i18n_test.rs) が
「ブラウザーへ渡る文字列リテラルに日本語が無いこと」をリポジトリ全体で静的に見て、
[`tests/auth_callback_page_locale_test.rs`](../../../../tests/auth_callback_page_locale_test.rs) が
3 枚とも実際に描いてロケールごとに見る。前者だけだと、マークアップと文言を別々のリテラルへ割った
形が素通りする。

3 本目は**ページがソケットへ書かれること**を見る
（`oauth_token_provider` の `every_outcome_reaches_the_browser_over_the_socket`）。ページが在ることと、
それが実際にブラウザーへ届くことは別の話で、#1659 の退行はまさに後者だった——読み側を実際に置いて
確かめないと捕まらない。`serve_callback` に**書き込みより前の早期 `return` を足すとここが赤くなる**
（変異で確認済み。応答が空文字列になる）。

### サービス別の分岐

| サービス | authorize エンドポイント | token エンドポイント |
|---|---|---|
| SharePoint / OneDrive for Business | `https://login.microsoftonline.com/{tenant}/oauth2/v2.0/authorize` | `https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token` |
| OneDrive Personal (MSA) | 同上（`{tenant}` は `consumers` 固定） | 同上 |
| Google Drive | `https://accounts.google.com/o/oauth2/v2/auth` | `https://oauth2.googleapis.com/token` |
| Dropbox | `https://www.dropbox.com/oauth2/authorize` | `https://api.dropboxapi.com/oauth2/token` |
| Box | `https://account.box.com/api/oauth2/authorize` | `https://api.box.com/oauth2/token` |
| pCloud | `https://my.pcloud.com/oauth2/authorize`（`response_type=token`） | **なし**（トークンフロー。認可応答でトークンが直接返る） |

`{tenant}` は `AuthConfig::tenant_segment()` が返す値（後述）。Microsoft 以外は URL にテナントを
含まないため `tenant_segment()` は空文字を返す。

| サービス | PKCE | `client_secret` | redirect ポート | 認可リクエストの追加パラメーター |
|---|---|---|---|---|
| SharePoint / OneDrive（Business・Personal） | あり | 送らない | ランダム（`127.0.0.1:0`）| なし |
| Google Drive | あり | **必須**（BYO）| ランダム（`127.0.0.1:0`）| `access_type=offline` / `prompt=consent` |
| Dropbox | あり | 送らない | **固定 48484** | `token_access_type=offline` |
| Box | **なし** | **必須**（BYO）| **固定 48485** | なし |
| pCloud | **なし**（トークンフロー） | 送らない（持たない） | **固定 48486** | `response_type=token`・`state` |

- **PKCE**: `code_challenge` / `code_verifier` の送信可否。Box のみ非対応（authorize に
  `code_challenge` パラメーターが定義されておらず、confidential client として `client_secret` で
  信頼を担保する）。判定は `OAuthTokenProvider::uses_pkce()`。
- **`client_secret`**: `AuthConfig::client_secret` が `Some` のときだけトークンリクエストへ付加する。
  Google Drive / Box は Bring-your-own credentials 方式で必須、それ以外は常に `None`。
  未登録のままログインを開始しようとした場合の扱いは [overview.md](overview.md) の
  「対話的ログイン」を参照。
- **redirect ポート**: Dropbox / Box は redirect_uri をポートを含む完全一致で照合し、localhost の
  「ポート任意」特例が無いため固定ポートを使う。利用者は各 Developer Console に同じ URI
  （`http://localhost:48484` / `http://localhost:48485`）を登録する必要がある。
- **pCloud**: 認可コードの交換（`oauth2_token`）が `client_secret` 必須で PKCE も無いため認可コードフローは使わない。
  埋め込みの公開 `client_id` でトークンフローを走らせる（次節）。リダイレクトは Dropbox / Box と同じく完全一致なので
  固定ポート 48486（アプリ登録の Redirect URI `http://localhost:48486`）。
- **追加パラメーター**: `refresh_token` を発行させるための指定。Microsoft は `offline_access`
  スコープ、Google / Dropbox はクエリパラメーターで要求する（後述のスコープ表を参照）。

### ユーザー情報の取得

`[7]` はサービス別のエンドポイントを叩き、`AuthToken` の `user_display_name` / `user_email` /
`organization_name` を埋める。応答が非 200 の場合は 3 つとも `None` のまま継続する。

| サービス | エンドポイント | 表示名 | メール | 組織名 |
|---|---|---|---|---|
| Microsoft 全般 | `GET https://graph.microsoft.com/v1.0/me?$select=displayName,mail,userPrincipalName,companyName` | `displayName` | `mail` →（無ければ）`userPrincipalName` | `companyName` |
| Google Drive | `GET https://www.googleapis.com/oauth2/v2/userinfo` | `name` | `email` | — |
| Dropbox | `POST https://api.dropboxapi.com/2/users/get_current_account` | `name.display_name` | `email` | — |
| Box | `GET https://api.box.com/2.0/users/me?fields=name,login` | `name` | `login` | — |
| pCloud | `GET https://{api,eapi}.pcloud.com/userinfo`（両ホストへ順に試し、`result: 0` のほうを採る） | — | `email` | — |

`organization_name` を返すのは Microsoft Graph のみ。Box は `login` がプライマリメールアドレス。

### pCloud のトークンフロー

`login_pcloud`（`oauth_token_provider.rs`）。認可コードフローの `serve_callback` とは別の受け口を持つ。

1. `https://my.pcloud.com/oauth2/authorize?client_id=…&response_type=token&redirect_uri=http://localhost:48486&state=…` をブラウザーで開く。
2. トークンは **URL フラグメント**（`#access_token=…`）で返りサーバーへは届かない。クエリの無い `GET /`（リダイレクト直後）には
   **中継ページ**を返し、ページのスクリプトがフラグメントを `/cb?…` のクエリへ移して読み直させる。
3. `/cb`（またはクエリ付きの `/`）で認可応答が決まる。`/favicon.ico` など認可応答でない接続は受け付けを続ける
   （接続 1 本で終わる認可コードフローと違い、2 本以上を受けるため、`accept` を認可応答が来るまで繰り返す。締切は 120 秒）。
4. **`state` が一致しないトークンは失敗にする**（待ち受け中のポートへ別の誰かがトークンを送り込む CSRF。RFC 6749 §10.12）。
   拒否（`access_denied`）・エラー応答は何も保存しないので `state` を問わない。
5. 応答の `hostname`（`api` / `eapi`）は保存しない。リージョンは FS 側が要求で決める（[pCloud 仕様 §4](../filesystem/pcloud.md#4-リージョンの解決)）。

### 同期呼び出しからの駆動

`login` / `refresh` は同期の `AuthTokenProvider` trait メソッドだが、内部は非同期 HTTP を使う。
これらは同期 FS 呼び出しの深部（ambient なランタイムが current-thread とは限らない文脈）からも
呼ばれるため、`tokio::task::block_in_place`（multi-thread ランタイム前提）は使えない。
専用 OS スレッド上に独立した current-thread ランタイムを立てて `block_on` する
`block_on_dedicated` で駆動する（`async_utils::block_on_async` と同型のパターン）。

---

## 2. リフレッシュフロー

```
refresh(config, refresh_token)
    │
    ▼
token エンドポイントへ POST
    grant_type=refresh_token, client_id, scope, refresh_token [, client_secret]
    │
    ├─ 応答に error あり ──────────→ Err(AuthenticationError)
    │
    └─ 応答に access_token あり
            │
            ├─ 応答に refresh_token あり ──→ その値を採用
            │
            └─ 応答に refresh_token なし ──→ 呼び出し時の refresh_token を引き継ぐ
```

いずれの場合もこの後にユーザー情報を再取得し（失敗しても無視）、新しい `AuthToken` を返す。

PKCE は認可コードフローのみで使うため、リフレッシュでは `code_verifier` を送らない。
`client_secret` は認可コードフローと同じく `Some` のときだけ付加する。

> **`refresh_token` の引き継ぎ**。Dropbox の refresh token grant は応答に `refresh_token` を
> 再返却しない。ここで `None` にしてしまうと次回のリフレッシュと次回起動時のセッション復元が
> 不可能になるため、応答に無い場合は既存の値をそのまま持ち越す。

`expires_in` が応答に無い場合は 3600 秒を仮定する（認可コードフローも同じ）。

> **pCloud はリフレッシュしない。** トークンフローにリフレッシュトークンは無く（`AuthToken.refresh_token = None`）、
> 応答に有効期限も無いため、保存時の有効期限は **1 年の仮置き**（`PCLOUD_TOKEN_LIFETIME`）にしてある。実際の失効はサーバーが決め、
> 失効したトークンは 2094 → `AppError::Unauthorized` になって再ログインを促す。

---

## 3. Microsoft 固有の仕様

### ServiceType と tenant_segment

```
ServiceType::SharePoint        → tenant_segment() = tenant_id (例: "contoso")
ServiceType::OneDriveBusiness  → tenant_segment() = tenant_id
ServiceType::OneDrivePersonal  → tenant_segment() = "consumers" (固定)
ServiceType::GoogleDrive       → tenant_segment() = ""  (エンドポイントに現れない)
ServiceType::Dropbox           → tenant_segment() = ""  (同上)
ServiceType::Box               → tenant_segment() = ""  (同上)
ServiceType::PCloud            → tenant_segment() = ""  (同上)
```

Personal (MSA) は設定ファイルの `tenant_id` を無視し、常に `consumers` エンドポイントを使用する。

### tenant_id の解決と配布既定

`tenant_id` は**環境依存値**（特定テナントの GUID）であり、ソース既定や配布する設定に
埋め込まない。`config.toml` に `tenant_id` が無い・空文字・空白のみの場合は
`DEFAULT_TENANT_ID = "common"`（[src/domain/auth.rs](../../../../src/domain/auth.rs) の
`resolve_tenant_id`）へフォールバックし、マルチテナントの `common` エンドポイントで動作する。
過去のテナント GUID を消した跡で `tenant_id = ""` が残っても壊れたエンドポイントにならない。

特定テナントへ固定したい場合のみ `config.toml` の `[sharepoint]` に `tenant_id` を明示する。
SharePoint と OneDrive for Business は同一 Azure AD テナントで認証するため、`main.rs` は
`config.sharepoint` から作った単一の AuthService を両サービスで共有する
（[from_microsoft_business_config](../../../../src/domain/auth.rs)）。したがって OneDrive for
Business の tenant も `[sharepoint].tenant_id` で決まり、`[onedrive].tenant_id` は実経路では
使われない。OneDrive Personal (MSA) は前述のとおり tenant を `consumers` に固定する。

一方 `client_id` は公開識別子のため埋め込み可で、Microsoft 系は未設定・空文字・空白のみの
ときに `DEFAULT_CLIENT_ID` へフォールバックする（`resolve_client_id`）。
Google Drive / Box / Dropbox は BYO 方式のため `DEFAULT_CLIENT_ID`（Microsoft のアプリ登録 GUID）へは
フォールバックせず、未設定・空文字・空白のみなら「未構成」として扱う（`is_ready()` が `false`）。
Dropbox は secret を持たない（PKCE）ので、`is_ready()` が見るのは `client_id` だけ。NextFiler は
Dropbox 用の app key を同梱しない。以前は Dropbox も `DEFAULT_CLIENT_ID` へ倒していたが、Dropbox は
これを `unknown_client_id` で拒否する（#2821、2026-10-27 実測）。

---

## 4. スコープ

| サービス | スコープ定数 | 内容 |
|---|---|---|
| Microsoft Business（統合）| `MICROSOFT_BUSINESS_SCOPES` | `Files.ReadWrite` / `Files.ReadWrite.All` / `Sites.ReadWrite.All` / `User.Read` / `offline_access` |
| OneDrive Personal | `ONEDRIVE_PERSONAL_SCOPES` | `Files.ReadWrite` / `User.Read` / `offline_access` |
| Google Drive | `GOOGLE_DRIVE_SCOPES` | `https://www.googleapis.com/auth/` 配下の `drive` / `userinfo.email` / `userinfo.profile` |
| Dropbox | `DROPBOX_SCOPES` | `files.content.read` / `files.content.write` / `files.metadata.read` / `sharing.read`（共有リンクの解決、#1806） |
| Box | `BOX_SCOPES` | `root_readwrite` |

Microsoft 系は `User.Read`（ユーザー情報取得）と `offline_access`（`refresh_token` 発行）を要求する。
`offline_access` に相当する要求は、Google が `access_type=offline`、Dropbox が
`token_access_type=offline` というクエリパラメーターで行う。Box はスコープ・パラメーターの
どちらでも `refresh_token` を明示要求しない。ユーザー情報取得も Google は `userinfo.*` スコープが
必要な一方、Dropbox / Box は上記スコープに含まれる（Box の `root_readwrite` は認証ユーザーに対する
読み書きアクセス全般）。

> `SHAREPOINT_SCOPES`（`Files.ReadWrite` / `Sites.ReadWrite.All` / `User.Read` / `offline_access`）と
> `ONEDRIVE_BUSINESS_SCOPES`（`Files.ReadWrite` / `Files.ReadWrite.All` / `User.Read` /
> `offline_access`）は、SharePoint と OneDrive for Business を別々の `AuthService` で扱っていた頃の
> 定義。生成元の `from_sharepoint_config` / `from_onedrive_business_config` は `main.rs` から呼ばれず、
> 現行の実経路は常に統合スコープ（`MICROSOFT_BUSINESS_SCOPES`）を要求する。

Microsoft 系で `offline_access` を落とすと `refresh_token` が発行されず、`AuthToken.refresh_token` が
`None` になってセッション復元が不可能になる。

---

## 5. インスタンスの独立性

`AuthService` はサービスごとにインスタンスを持ち、トークンは独立したファイルで管理される。
Google Drive へのログインは Dropbox のセッションに影響しない。

例外は SharePoint と OneDrive for Business で、同一 Azure AD テナントで認証できるため**単一の
`AuthService` インスタンス**を `AuthServices` レジストリの 2 キーへ共有登録する。両者は単一の
ログイン・単一のトークンファイルを共有し、ログイン状態は常に一致する。

保存先ファイルの一覧は [overview.md](overview.md) の「DPAPI によるトークン永続化」を参照。
サービスを追加する際の手順は
[cloud_storage_providers.md](../../development/cloud_storage_providers.md) を参照。
