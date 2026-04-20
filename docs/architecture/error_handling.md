# エラーハンドリング方針

Nextfiler のエラー処理は、`AppError` を中心とした型安全な設計で統一されている。
`thiserror` でドメイン型エラーを定義し、`?` 演算子と `map_err` による伝播で各層の責任を明確に分離する。

実装: [`src/domain/error.rs`](../../src/domain/error.rs)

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
| `Unauthorized` | — | トークン無効・期限切れ（要再認証） |
| `InvalidPath(String)` | パス情報 | パース不能・形式不正なパス |
| `InvalidFileName(String)` | ファイル名 | OS が受け付けないファイル名 |
| `OperationCancelled` | — | ユーザーが進捗ダイアログをキャンセル |
| `ArchiveError(String)` | エラーメッセージ | ZIP 読み書き失敗 |
| `ConfigError(String)` | エラーメッセージ | 設定ファイルの読み込み・パース失敗 |
| `Unknown(String)` | エラーメッセージ | 原因不明（使用は最小限に） |
| `InternalError(String)` | エラーメッセージ | Mutex 毒性など想定外の内部状態 |
| `SharePointError(String)` | エラーメッセージ | SharePoint Graph API エラー |
| `OneDriveError(String)` | エラーメッセージ | OneDrive Graph API エラー |
| `Unsupported` | — | このファイルシステムで未実装の操作 |
| `SmbConnectionError` | `message: String, win32_code: Option<u32>` | SMB 接続失敗（Win32 エラーコード付き） |
| `SmbAuthError` | `server: String` | SMB 認証失敗 |
| `SmbTimeout` | `server: String` | SMB 接続タイムアウト |

各バリアントは `message_key()` メソッドで Fluent i18n キーにマッピングされる。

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
  Err(e) を catch → ErrorPresenter::show_error でダイアログ表示
                   → toast_manager.show でトースト表示
```

Infrastructure 層はエラーを **生成・変換** する。Application 層は基本的に **伝播** のみ行い、
Presentation 層が唯一エラーを **消費**（ユーザーへの表示）する。

---

## UIでのエラー表示方針

### エラーダイアログ（優先）

[`src/presentation/error_notification.rs`](../../src/presentation/error_notification.rs) の
`ErrorPresenter::show_error` が全バリアントを i18n メッセージに変換してダイアログ表示する。
ユーザーアクション（ナビゲーション・ファイル操作）の失敗はダイアログで通知する。

```rust
ErrorPresenter::show_error(
    state.services.dialog_service.as_ref(),
    Some(window),
    &crate::fl!("error-path-not-found-title"),
    &e,
);
```

### トースト通知（補助）

[`src/presentation/components/toast_notification.rs`](../../src/presentation/components/toast_notification.rs)
の `ToastOptions` で軽量な通知を表示する。
バックグラウンド処理の結果通知など、ユーザー操作を中断させたくない場合に使う。

```rust
state.ui.toast_manager.show(ToastOptions::error("コピーに失敗しました").with_duration(5000));
```

### エラー種別と表示方式の目安

| エラー種別 | 表示方式 | 理由 |
|-----------|---------|------|
| `PathNotFound`, `PermissionDenied` | ダイアログ | ユーザーアクションへの直接的なフィードバック |
| `AuthenticationError`, `Unauthorized` | ダイアログ | 再認証を促す必要がある |
| `AuthenticationCancelled`, `OperationCancelled` | 表示なし | ユーザーが意図してキャンセル |
| `Unsupported` | ダイアログ | 操作不能であることを明示 |
| バックグラウンドコピー失敗 | トースト | ユーザー操作を中断させない |

---

## 新しいエラーバリアントを追加するときのチェックリスト

1. `src/domain/error.rs` に `#[error("...")]` 付きバリアントを追加する
2. `message_key()` に対応する i18n キーを追加する
3. `assets/i18n/en/nextfiler.ftl` と `ja/nextfiler.ftl` にメッセージを追加する
4. `src/presentation/error_notification.rs` の `ErrorPresenter::show_error` に `match` アームを追加する
5. `Unknown` や `InternalError` へのフォールバックで済む場合は追加不要
