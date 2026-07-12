# 非同期メッセージフロー

UIスレッド（Win32ウィンドウプロシージャ）とバックグラウンドスレッド間の通信は、  
Win32カスタムウィンドウメッセージを介して行われる。全メッセージは **#685** で単一の
`WM_APP_DISPATCH` + 型付き [`AppMessage`] enum へ一元化された（旧 `WM_APP + offset` 個別ID方式は全廃）。

## 概要

```
UIスレッド
  └── MainWindow::wnd_proc()
        ├── ファイル操作要求 ──→ JobManager ワーカースレッド
        │                              │
        │        PostMessageW ←────────┘ (完了/進捗)
        │
        ├── ツリー読み込み要求 ──→ 専用スレッド（per-expand）
        │                              │
        │        PostMessageW ←────────┘ (子要素データ)
        │
        ├── 認証ログイン要求 ──→ 認証スレッド（二重ネスト）
        │                              │
        │        PostMessageW ←────────┘ (成功/失敗)
        │
        └── WM_TIMER ──────────→ トークンリフレッシュスレッド
                                       │
                    PostMessageW ←─────┘ (成功/失敗)
```

バックグラウンドスレッドから UIスレッドへの通知はすべて `PostMessageW()` で行われる。  
UIスレッドから操作を開始する際も即座に戻り、結果はメッセージで受け取る（非ブロッキング）。

---

## AppMessage による集約（#685）

### 搬送規約

- **メッセージ ID は `WM_APP_DISPATCH`（= `WM_APP`, `0x8000`）の 1 本のみ。**
  通知の種別はメッセージ ID ではなく `AppMessage` の**バリアント**で表す。
- `LPARAM` は常に `Box::into_raw(Box<AppMessage>)` の生ポインタ、`WPARAM` は未使用（`0`）。
- 送信は用途で 3 経路：
  - [`post_app_message`] … `PostMessageW`（非同期）。背景スレッド → UI の通知全般。
  - [`send_app_message`] … `SendMessageW`（同期）。UIスレッド起点で宛先が常に有効な
    `KeyEvent` / `CloseTab` / `TabSelected` 専用。
  - [`send_key_event_via`] … `KeyboardStateProvider` 抽象経由でキーイベントを同期送信（テスト可能化）。
- 受信は `app_messages::handle` が [`from_lparam`] で所有権をちょうど 1 回だけ回収し、
  単一 `match` で分岐する。`match` の網羅性チェックが処理漏れをコンパイルエラー化する。

搬送物が単一型 `Box<AppMessage>` に揃うため、投函失敗時の自己回収（リーク防止）が monomorphic な
1 本で済み、旧方式にあったキャスト型消去の危険が消える。

定数・enum・送受信ヘルパーはすべて
[`src/presentation/windows/main_window/app_message.rs`](../../src/presentation/windows/main_window/app_message.rs)
に集約されている。通知種別の追加は「enum へのバリアント追加」と「受信側 `app_messages::handle` の `match` への対応処理追加」の 2 箇所で完結し、後者を忘れると `match` の網羅性チェックがコンパイルエラーとして検出するため、処理漏れが構造的に起きない。

> **旧構造との差分:** #685 以前はオフセット定数を `constants.rs`、実値組み立てを 4 ファイルに分散して
> いたが、現在は上記 1 ファイルへ集約された。`constants.rs` の旧オフセット定数群は全廃済み。

### AppMessage バリアント一覧

| バリアント | 内包ペイロード | 送信 | 用途 |
|---|---|---|---|
| `FileOpComplete` | `CompletePayload` | Post | ファイル操作完了通知 |
| `FileOpProgress` | `ProgressPayload` | Post | ファイル操作進捗通知 |
| `FileOpCancel` | `{ job_id }` | Post | ファイル操作キャンセル要求 |
| `ListDirComplete` | `ListDirCompletion` | Post | ディレクトリ列挙ジョブ完了 |
| `ListDirPartial` | `ListDirPartial` | Post | ディレクトリ列挙の部分バッチ（逐次表示、#533） |
| `RoleResolved` | `RoleResolvedPayload` | Post | 可視範囲ロール（アイコン等）解決ジョブ完了 |
| `SortDone` | `SortDoneCompletion` | Post | 非同期ソート完了（#540） |
| `TreeExpandComplete` | `TreeExpansionCompletion` | Post | ツリー子要素の非同期読み込み完了 |
| `VirtualMoveDelete` | `VirtualMoveDeletePayload` | Post | 仮想データオブジェクトの move 後削除（外部D&D） |
| `FsChanged` | `{ pane_index }` | Post | ローカルフォルダーの外部変更検知（リストビュー、#536） |
| `TreeFsChanged` | — | Post | ツリー再帰監視の外部変更検知（#537） |
| `SpLoginSuccess` / `SpLoginError` | — | Post | SharePoint ログイン成功 / 失敗 |
| `OdpLoginSuccess` / `OdpLoginError` | — | Post | OneDrive Personal ログイン成功 / 失敗 |
| `GdLoginSuccess` / `GdLoginError` | — | Post | Google Drive ログイン成功 / 失敗 |
| `DropboxLoginSuccess` / `DropboxLoginError` | — | Post | Dropbox ログイン成功 / 失敗 |
| `BoxLoginSuccess` / `BoxLoginError` | — | Post | Box ログイン成功 / 失敗 |
| `TokenRefreshed` / `TokenRefreshFailed` | 失敗時 `String` | Post | SharePoint トークンリフレッシュ成功 / 失敗 |
| `OdbTokenRefreshed` / `OdbTokenRefreshFailed` | 失敗時 `String` | Post | OneDrive for Business トークンリフレッシュ成功 / 失敗 |
| `OdpTokenRefreshed` / `OdpTokenRefreshFailed` | 失敗時 `String` | Post | OneDrive Personal トークンリフレッシュ成功 / 失敗 |
| `GdTokenRefreshed` / `GdTokenRefreshFailed` | 失敗時 `String` | Post | Google Drive トークンリフレッシュ成功 / 失敗 |
| `DropboxTokenRefreshed` / `DropboxTokenRefreshFailed` | 失敗時 `String` | Post | Dropbox トークンリフレッシュ成功 / 失敗 |
| `BoxTokenRefreshed` / `BoxTokenRefreshFailed` | 失敗時 `String` | Post | Box トークンリフレッシュ成功 / 失敗 |
| `KeyEvent` | `{ vkey }` | Send | グローバルキーハンドラーからのキーイベント中継 |
| `CloseTab` | `{ pane_index, tab_index }` | Send | タブクローズ要求 |
| `TabSelected` | `{ pane_index, tab_index }` | Send | タブ選択イベント |
| `SyncTree` | — | Post | ツリービュー同期・リフレッシュ要求 |
| `ApplyTheme` | — | Post | テーマ適用処理 |
| `SettingsChanged` | — | Post | 設定変更の反映通知 |
| `AuthDialogClosed` | — | Post | 認証ダイアログクローズ通知 |

> ODB（OneDrive for Business）のログインは SharePoint と同一テナントの共有 `AuthService` を用いるため、
> 専用のログインバリアントを持たない（トークンリフレッシュのみ `Odb*` が独立、#612）。

### 独立メッセージ（集約対象外）

`AuthWaitDialog` は自前のモーダルウィンドウを持ち、`WM_APP_DISPATCH` とは別系統の
`WM_APP_AUTHORIZATION_COMPLETE`（= `WM_APP + 99`）で認証完了を受け取る。宛先ウィンドウが
メインウィンドウではないため集約対象外。定義:
[`src/presentation/dialogs/auth_dialog.rs`](../../src/presentation/dialogs/auth_dialog.rs)

---

## フロー詳細

### 1. ファイル操作（コピー・移動・削除など）

```mermaid
sequenceDiagram
    participant UI as UIスレッド
    participant FS as JobManager<br/>ワーカースレッド
    participant Notifier as FileOperationWindowsNotifier

    UI->>FS: request_copy_items() / request_delete_items() など<br/>（Exclusive=channel / Concurrent=spawn）
    loop ファイルごと
        FS->>Notifier: notify_progress(JobId, ProgressInfo)
        Notifier-->>UI: post_app_message(AppMessage::FileOpProgress(ProgressPayload{JobId, info}))
        UI->>UI: FileOperationController::handle_file_op_progress()<br/>→ JobId でダイアログを振り分け → set_progress()
    end
    FS->>Notifier: notify_complete(JobId, op_type, result)
    Notifier-->>UI: post_app_message(AppMessage::FileOpComplete(CompletePayload{JobId, op_type, result}))
    UI->>UI: FileOperationController::handle_file_op_complete()<br/>→ 当該ジョブのダイアログを閉じる<br/>→ 全ペーンをリフレッシュ
```

- **関連ファイル:**
  - ディスパッチ: [`src/presentation/command_handler/file_ops.rs`](../../src/presentation/command_handler/file_ops.rs)
  - ワーカー: [`src/application/job_manager.rs`](../../src/application/job_manager.rs) / ジョブ定義 [`src/application/job_manager/jobs.rs`](../../src/application/job_manager/jobs.rs)
  - 通知: [`src/presentation/windows/file_operation_notifier.rs`](../../src/presentation/windows/file_operation_notifier.rs)
  - 受信: [`src/presentation/windows/window_state/file_operation_controller.rs`](../../src/presentation/windows/window_state/file_operation_controller.rs)

- **キャンセル:** 進捗ダイアログのキャンセルボタンが `AppMessage::FileOpCancel { job_id }` を
  `post_app_message` すると、`FileOperationController::handle_file_op_cancel()` → `JobManager::request_cancel(JobId)`
  が当該ジョブのキャンセルトークンをセットし、実行中／キュー待機中のジョブが中断する。

---

### 2. ツリービュー展開（子要素の非同期読み込み）

```mermaid
sequenceDiagram
    participant UI as UIスレッド
    participant T as 読み込みスレッド<br/>（展開ごとに生成）

    UI->>UI: TVN_ITEMEXPANDING 通知受信
    UI->>T: std::thread::spawn()<br/>fs.list_directory() を実行
    T->>T: ディレクトリスキャン
    T-->>UI: post_app_message(AppMessage::TreeExpandComplete(TreeExpansionCompletion))
    UI->>UI: TreeController が子要素を挿入<br/>→ sync_tree_with_current_path() でリトライ（必要時）
```

- **関連ファイル:**
  - ディスパッチ・受信: [`src/presentation/windows/window_state/tree_controller.rs`](../../src/presentation/windows/window_state/tree_controller.rs)

- **注意:** ペイロードは `AppMessage` バリアントへ内包され、受信側 `from_lparam` が所有権を回収する。

---

### 3. 認証ログイン（SharePoint / OneDrive / Google Drive / Dropbox / Box）

```mermaid
sequenceDiagram
    participant UI as UIスレッド
    participant OA as 外側スレッド<br/>（AuthenticationOrchestrator）
    participant IA as 内側スレッド<br/>（AuthService::start_login）
    participant DLG as AuthWaitDialog<br/>（独自ウィンドウ）

    UI->>OA: std::thread::spawn()<br/>AuthenticationOrchestrator::run_login()
    OA->>DLG: AuthWaitDialog::show()（ブロッキング）
    OA->>IA: std::thread::spawn()<br/>AuthService::start_login()
    IA->>IA: OAuthフロー（ブラウザ起動・コールバック待機）
    IA-->>DLG: PostMessageW(WM_APP_AUTHORIZATION_COMPLETE)  %% 集約対象外の独立メッセージ
    DLG->>DLG: ダイアログを閉じる
    OA->>OA: thread::join() で結果を受け取る
    alt 成功
        OA-->>UI: post_app_message(AppMessage::SpLoginSuccess / GdLoginSuccess / …)
        UI->>UI: FS初期化・タイマー開始（SetTimer）
    else 失敗
        OA-->>UI: post_app_message(AppMessage::SpLoginError / GdLoginError / …)
        UI->>UI: DialogHelper::show_error_message()
    end
    OA-->>UI: post_app_message(AppMessage::AuthDialogClosed)
    UI->>UI: LayoutController::restore_active_pane_focus()
```

- **関連ファイル:**
  - オーケストレーター: [`src/presentation/command_handler/auth_orchestrator.rs`](../../src/presentation/command_handler/auth_orchestrator.rs)
  - 認証サービス: [`src/application/auth_service.rs`](../../src/application/auth_service.rs)
  - 受信: [`src/presentation/windows/main_window/app_messages.rs`](../../src/presentation/windows/main_window/app_messages.rs)

---

### 4. トークンリフレッシュ（バックグラウンド定期更新）

```mermaid
sequenceDiagram
    participant Timer as WM_TIMER
    participant UI as UIスレッド
    participant T as リフレッシュスレッド

    Timer->>UI: WM_TIMER（定期発火）
    UI->>T: std::thread::spawn()<br/>AuthService::try_background_refresh()
    T->>T: トークン有効期限チェック・リフレッシュ
    alt 成功
        T-->>UI: post_app_message(AppMessage::TokenRefreshed / GdTokenRefreshed / …)
        UI->>UI: PaneController::update_status_bar()
    else 失敗
        T-->>UI: post_app_message(AppMessage::TokenRefreshFailed(String) / …)
        UI->>UI: handle_token_refresh_failed()<br/>→ KillTimer()<br/>→ エラー表示<br/>→ FS を無効化（fs = None）
    else リフレッシュ不要
        T->>T: （何もしない）
    end
```

- **関連ファイル:**
  - タイマーハンドラー: [`src/presentation/windows/main_window.rs`](../../src/presentation/windows/main_window.rs)
  - 受信: [`src/presentation/windows/main_window/app_messages.rs`](../../src/presentation/windows/main_window/app_messages.rs)

---

## ウィンドウプロシージャのメッセージ処理構造

`MainWindow::wnd_proc()` は4つのハンドラーモジュールを順番に呼び出す。  
各モジュールは `Option<LRESULT>` を返し、`Some` の場合は以降のモジュールをスキップする。

```
wnd_proc()
  ├── lifecycle::handle()    WM_CREATE, WM_DESTROY, WM_CLOSE など
  ├── input::handle()        WM_COMMAND, WM_NOTIFY など
  ├── layout::handle()       WM_SIZE, WM_PAINT など
  └── app_messages::handle() WM_APP_DISPATCH（from_lparam で回収 → 単一 match で全 AppMessage を分岐）
```

**参照:** [`src/presentation/windows/main_window/app_messages.rs`](../../src/presentation/windows/main_window/app_messages.rs)

---

## ポインタ転送によるデータ受け渡し

`LPARAM`（`isize`）経由でヒープデータを転送する低レベルパターンは、#685 で
[`app_message.rs`](../../src/presentation/windows/main_window/app_message.rs) の送受信ヘルパーへ集約された。
呼び出し側は生ポインタを直接扱わず、`AppMessage` 値を渡すだけでよい。

```rust
// 送信側（バックグラウンドスレッド）: Box 化とポインタ転送はヘルパー内部で行われる
post_app_message(hwnd, AppMessage::FileOpProgress(payload));  // PostMessageW（非同期）
// send_app_message(hwnd, AppMessage::KeyEvent { vkey });     // SendMessageW（同期）

// ヘルパー内部（送信）
let ptr = Box::into_raw(Box::new(msg));  // 所有権を手放す
PostMessageW(Some(hwnd), WM_APP_DISPATCH, WPARAM(0), LPARAM(ptr as isize));
// 投函失敗時のみ Box::from_raw で自己回収しリークを防ぐ

// 受信側（UIスレッド, app_messages::handle 冒頭で 1 回だけ）
let app_msg = unsafe { from_lparam(lparam) };  // *Box::from_raw で所有権を回収
match app_msg { /* バリアントごとに分岐 */ }
```

`Box::into_raw()`（送信ヘルパー）と `Box::from_raw()`（`from_lparam`）が搬送 1 件につき必ずペアに
なることで、メモリリークとダブルフリーを防ぐ。搬送物が単一型 `Box<AppMessage>` に揃うため、
この回収は monomorphic な 1 経路で完結する。

---

## キーボードイベントの中継

グローバルキーフックからメインウィンドウへのイベント中継には `SendMessageW`（同期）を使う。  
`PostMessageW` と異なり、ハンドラーの処理が完了してから呼び出し元に戻る。

```
KeyEventFilter（低レベルキーボードフック）
  └── GlobalKeyHandler::handle()
        └── send_key_event_via(provider, hwnd, vkey)
              └── SendMessageW(hwnd, WM_APP_DISPATCH, …, Box<AppMessage::KeyEvent { vkey }>)
                    └── app_messages::handle() → KeyboardHandler::handle_app_key_event()
```

`send_key_event_via` は `KeyboardStateProvider` 抽象経由で送るため、テスト時はモックの
`send_message` が送信を記録できる。UIスレッド起点の同期メッセージ（`CloseTab` / `TabSelected`）は
[`send_app_message`] を直接使う。

**参照:** [`src/presentation/keyboard/handlers/global.rs`](../../src/presentation/keyboard/handlers/global.rs)

[`AppMessage`]: ../../src/presentation/windows/main_window/app_message.rs
[`post_app_message`]: ../../src/presentation/windows/main_window/app_message.rs
[`send_app_message`]: ../../src/presentation/windows/main_window/app_message.rs
[`send_key_event_via`]: ../../src/presentation/windows/main_window/app_message.rs
[`from_lparam`]: ../../src/presentation/windows/main_window/app_message.rs
