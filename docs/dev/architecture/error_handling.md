# エラーハンドリング方針

Nextfiler のエラー処理は、`AppError` を中心とした型安全な設計で統一されている。
`thiserror` でドメイン型エラーを定義し、`?` 演算子と `map_err` による伝播で各層の責任を明確に分離する。

実装: [`src/domain/error.rs`](../../../src/domain/error.rs)

---

## `anyhow` と `thiserror` の使い分け

| クレート | 用途 | 適用層 |
|---------|------|-------|
| `thiserror` | `AppError` の定義（型安全・パターンマッチ可能） | ドメイン層のみ |
| `anyhow` | **使用禁止**。外部クレートの一時的な変換にのみ許容 | 原則なし |

**ルール:** 関数シグネチャに `anyhow::Error` や `Box<dyn Error>` は使わない。
すべての `Result` は `Result<T, AppError>` とし、パターンマッチで全バリアントを処理できる状態を保つ。

---

## `AppError` バリアント一覧

| バリアント | フィールド | 使用場面 |
|-----------|----------|---------|
| `Io(io::Error)` | `#[from]` 自動変換 | `std::fs`・Win32 API の I/O 操作 |
| `PermissionDenied(String)` | パス情報 | 読み取り/書き込み権限なし |
| `PathNotFound(String)` | パス情報 | ファイル・ディレクトリが存在しない |
| `AlreadyExists(String)` | パス情報 | 同名ファイル・ディレクトリが存在 |
| `AuthenticationError(String)` | エラーメッセージ | OAuth フロー失敗・トークン取得失敗 |
| `AuthenticationCancelled` | — | ユーザーが認証ダイアログをキャンセル |
| `CredentialsNotConfigured(String)` | サービス名 | client_id / client_secret 等が未登録 |
| `Unauthorized` | — | トークン無効・期限切れ（要再認証）。専用キー `error-unauthorized` を持つ（#1652 以前は `error-authentication` へ固定文言 `"Unauthorized"` を差し込んでいた） |
| `AuthorizationScopeInsufficient(String)` | サービス名 | アクセストークンのスコープ不足（要強制再同意。例: Google Drive 403 `ACCESS_TOKEN_SCOPE_INSUFFICIENT`） |
| `InvalidPath(String)` | パス情報 | パース不能・形式不正なパス |
| `InvalidFileName(String)` | ファイル名 | OS が受け付けないファイル名 |
| `OperationCancelled` | — | ユーザーが進捗ダイアログをキャンセル |
| `ArchiveError(String)` | エラーメッセージ | ZIP 読み書き失敗 |
| `ConfigError(String)` | エラーメッセージ | 設定ファイルの読み込み・パース失敗 |
| `Unknown(String)` | エラーメッセージ | 原因不明（使用は最小限に） |
| `InternalError(String)` | エラーメッセージ | Mutex 毒性など想定外の内部状態 |
| `SharePointError(String)` | エラーメッセージ | SharePoint Graph API エラー |
| `OneDriveError(String)` | エラーメッセージ | OneDrive Graph API エラー |
| `GoogleDriveError(String)` | エラーメッセージ | Google Drive REST API エラー |
| `DropboxError(String)` | エラーメッセージ | Dropbox REST API エラー |
| `BoxError(String)` | エラーメッセージ | Box REST API エラー |
| `Unsupported` | — | このファイルシステムで未実装の操作 |
| `ShellEnumUnsupported(String)` | 表示名 | シェル名前空間の項目が列挙に対応していない（解析名は解決できるのに列挙ハンドラーへバインドできない。#1572） |
| `ExternalOpenFailed(String)` | URI スキーム | 外部アプリ／ブラウザーの起動失敗（Office 未インストール等、#857） |
| `ExternalOpenUnavailable` | — | 外部オープン先の URL をそもそも用意できない（Web URL を持たない FS、URL 解決失敗、#858） |
| `SmbConnectionError` | `message: String, win32_code: Option<u32>` | SMB 接続失敗（Win32 エラーコード付き） |
| `SmbAuthError` | `server: String` | SMB 認証失敗 |
| `SmbTimeout` | `server: String` | SMB 接続タイムアウト |

各バリアントは `error.rs` の 3 メソッドを**唯一の写像源**として振る舞いが決まる。通知側
（`ErrorPresenter`）はこれらを再列挙しない。

- `message_key()` — Fluent i18n キーへの写像
- `message_args()` — メッセージへ差し込む名前付き引数（`{$message}` / `{$name}` / `{$service}` / `{$server}` / `{$scheme}`）
- `severity()` — 深刻度（`Notice` / `Recoverable` / `Blocking`）。通知経路（トースト / ダイアログ）の選択基準

---

## payload に文言を書かない（#1652）

**バリアントが運ぶ payload は、カタログの `{$message}` などへ素のまま差し込まれてそのまま
画面に出る。** `error-search-unsupported = {$message}` に至っては本文まるごとが payload。
したがって payload に日本語（や英語）の文言を直書きすると、**どのロケールでもその言語のまま
出る**——`AppError::AuthenticationError("ブラウザーの起動に失敗しました")` は en ロケールで
`Authentication error: ブラウザーの起動に失敗しました` になる。

開発者が書く文言は必ずカタログを通す。詳細文は `error-detail-*` キーへ置き、`crate::fl!` の
戻り値を payload に渡す。

```rust
// 固定の文言
Err(AppError::AuthenticationError(crate::fl!(
    "error-detail-browser-launch-failed"
)))

// OS／外部由来のメッセージを添える場合。可変部は引数として渡す
Err(AppError::ArchiveError(crate::fl!(
    "error-detail-temp-dir-create-failed",
    message = e.to_string()
)))
```

`fl!` はキーをコンパイル時にフォールバック言語（`en`）のカタログと照合するので、綴り間違いは
ビルドで落ちる。payload に残ってよいのは **OS／外部由来の翻訳できない文字列**（`e.to_string()`、
API のエラー JSON）だけ。

縛りは [`tests/error_message_i18n_test.rs`](../../../tests/error_message_i18n_test.rs)。
`AppError::<バリアント>` に続く括弧の中身を切り出し、その中の文字列リテラルに日本語が
含まれないことを検証する。バリアントでは区別しない（一律）。`{$name}` / `{$path}` 系の
payload はデータなので本来は日本語でもよいが、その区別を機械で持つと表が drift したときに
黙って通る側へ倒れるため、うるさく落ちる側を選んでいる。テストに日本語のデータを置きたい
ときは変数へ束縛して渡す。

---

## エラー伝播パターン

### 1. `?` 演算子による自動伝播（基本）

同じ `AppError` を返す関数間では `?` で伝播する。

```rust
// application/auth_service.rs
pub fn start_login(&self, parent: Option<isize>) -> Result<AuthToken, AppError> {
    let token = self.provider.login(&self.config, parent)?;
    self.storage.save(&token)?;
    Ok(token)
}
```

### 2. `map_err` による型変換（infrastructure 層）

外部クレートのエラーを `AppError` に変換する。

```rust
// infrastructure/local_filesystem/crud.rs
std::fs::create_dir_all(parent).map_err(AppError::Io)?;

// infrastructure/auth/oauth_token_provider.rs
client.post(&url).send().await
    .map_err(|e| AppError::AuthenticationError(e.to_string()))?;
```

`io::Error` は `#[from]` 属性があるため `AppError::Io` へ直接渡せる。
それ以外の外部クレート型は `.to_string()` でメッセージを取り出して変換する。

### 3. `ok_or_else` によるカスタムメッセージ付き変換

`Option` を `Result` に変換する際に文脈情報を付加する。

```rust
// infrastructure/local_filesystem/crud.rs
path.parent()
    .ok_or_else(|| AppError::InvalidPath("Invalid path: no parent".to_string()))?;
```

### 4. `match` による条件分岐（リトライ・フォールバック）

エラー種別に応じて処理を分岐する場合に使う。`Unauthorized` の自動リトライが典型例。

```rust
// infrastructure/sharepoint_filesystem.rs
if matches!(result, Err(AppError::Unauthorized)) {
    self.auth_service.force_refresh()?;
    return block_on_async(self.list_directory_async(path))?;
}
```

---

## 層ごとの責務

```
Infrastructure 層
  std::io::Error ──map_err──> AppError::Io
  reqwest::Error ──map_err──> AppError::AuthenticationError
  zip::Error     ──map_err──> AppError::ArchiveError
        ↓ ? 演算子

Application 層
  Result<T, AppError> を ? で呼び出し側へ伝播
  Unauthorized 等、層をまたぐ状態変化が必要な場合は match で処理
        ↓ ? 演算子

Presentation 層
  Err(e) を catch → ErrorPresenter::notify で severity に応じ
                   トースト / ダイアログを自動選択して表示
```

Infrastructure 層はエラーを **生成・変換** する。Application 層は基本的に **伝播** のみ行い、
Presentation 層が唯一エラーを **消費**（ユーザーへの表示）する。

---

## UIでのエラー表示方針

### 標準の入口 `ErrorPresenter::notify`

`AppError` のユーザー通知は原則
[`src/presentation/error_notification.rs`](../../../src/presentation/error_notification.rs) の
`ErrorPresenter::notify` に一本化する。`notify` は `AppError::severity()` を見て、トースト／
モーダルダイアログのどちらで表示するかを**自動的に決定する**。呼び出し側が個別に使い分けを
判断しない（判断基準は `severity()` へ集約）。

```rust
ErrorPresenter::notify(
    state.services.dialog_service.as_ref(),
    state.ui.toast_manager.as_mut(), // None ならダイアログにフォールバック
    Some(window),
    &crate::fl!("error-title-default"),
    &e,
);
```

`title` はダイアログ経路でのみ使われる。`toast_manager` が未設定（起動直後など）の場合は、
トースト対象の severity でも通知を落とさずダイアログにフォールバックする。

> 常にモーダルで出したい特殊ケース向けに、severity を無視してダイアログ表示する
> `ErrorPresenter::show_error` も残している（通常は `notify` を使う）。

### severity と表示経路の対応（`AppError::severity()`）

回復可能性を基準に 3 段階へ分類し、経路と結び付ける。**この表が唯一の使い分け方針**であり、
実体は `error.rs::severity()` が返す値と一致する。

| severity | 対象バリアント | 表示経路 | 理由 |
|----------|--------------|---------|------|
| `Notice` | `OperationCancelled`, `AuthenticationCancelled` | 情報トースト | ユーザー起因のキャンセル。失敗ではなく操作をブロックしない |
| `Recoverable` | `AlreadyExists`, `Unsupported`, `ExternalOpenFailed`, `ExternalOpenUnavailable` | エラートースト | 別名再試行や非対応の通知。操作をブロックしない |
| `Blocking` | 上記以外（`Io` / `PermissionDenied` / `PathNotFound` / 認証系 / クラウド・SMB 等） | モーダルダイアログ | 操作が続行不能でユーザーの確認・対応を要する |

トースト自体の実装は
[`src/presentation/components/toast_notification.rs`](../../../src/presentation/components/toast_notification.rs)
を参照。`notify` を介さないバックグラウンド処理の結果通知（成功トースト等）は従来どおり
`toast_manager.show(ToastOptions::...)` を直接使う。

### `notify` を経由しない意図的な例外

以下は `AppError` を扱うが、`notify` ではなく `DialogHelper::show_error_message` で直接
表示する。いずれも「操作固有メッセージで包む」「独自 wndproc で `WindowState` を持たない」
「modal サブダイアログ内でトーストが不適」といった事情による意図的な例外であり、コード側にも
その旨を明記している。新規に同種の直書きを増やさないこと。

- SMB 接続（[`command_handler/network.rs`](../../../src/presentation/command_handler/network.rs)）
  — AppError を「接続に失敗しました: {…}」で包み、認証失敗時は入力ダイアログを再表示する
- SMB 接続管理ダイアログの接続/再接続/削除
  （[`dialogs/smb_connections_dialog.rs`](../../../src/presentation/dialogs/smb_connections_dialog.rs)）
  — 独自 wndproc で `WindowState` を持たず、操作固有メッセージで包んで modal 内表示する

---

## 新しいエラーバリアントを追加するときのチェックリスト

`error.rs` を唯一の写像源とするため、通知側（`error_notification.rs`）の修正は不要。

1. `src/domain/error.rs` に `#[error("...")]` 付きバリアントを追加する
2. `message_key()` に対応する i18n キーを追加する
3. `message_args()` にメッセージへ差し込む名前付き引数を追加する（引数が無ければ空 `Vec`）
4. `severity()` の分類を確認する（`Notice` / `Recoverable` / `Blocking`。既定は `Blocking`）
5. `assets/i18n/en/nextfiler.ftl` と `ja/nextfiler.ftl` にメッセージを追加する
6. payload へ文言を入れるなら、そのぶんも `error-detail-*` キーとして両カタログへ足し、
   `crate::fl!` の戻り値を渡す（[payload に文言を書かない](#payload-に文言を書かない1652)）
7. `Unknown` や `InternalError` へのフォールバックで済む場合は新バリアント追加不要
