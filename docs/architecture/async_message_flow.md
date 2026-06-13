# 非同期メッセージフロー

UIスレッド（Win32ウィンドウプロシージャ）とバックグラウンドスレッド間の通信は、  
Win32カスタムウィンドウメッセージ（`WM_APP_*`）を介して行われる。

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

## WM_APP_* メッセージ一覧

メッセージ値は `WM_APP (0x8000)` + オフセット。  
定数定義: [`src/presentation/constants.rs`](../../src/presentation/constants.rs)

| オフセット定数 | 値 | 用途 |
|---|---|---|
| `WM_APP_OFFSET_KEY_EVENT` | 1 | グローバルキーハンドラーからのキーイベント中継 |
| `WM_APP_OFFSET_SYNC_TREE` | 2 | ツリービュー同期・リフレッシュ要求 |
| `WM_APP_OFFSET_FILE_OP_COMPLETE` | 3 | ファイル操作完了通知 |
| `WM_APP_OFFSET_CLOSE_TAB` | 4 | タブクローズ要求 |
| `WM_APP_OFFSET_FILE_OP_PROGRESS` | 5 | ファイル操作進捗通知 |
| `WM_APP_OFFSET_FILE_OP_CANCEL` | 6 | ファイル操作キャンセル要求 |
| `WM_APP_OFFSET_SP_LOGIN_SUCCESS` | 7 | SharePoint ログイン成功 |
| `WM_APP_OFFSET_SP_LOGIN_ERROR` | 8 | SharePoint ログイン失敗 |
| `WM_APP_OFFSET_TOKEN_REFRESHED` | 9 | SharePoint トークンリフレッシュ成功 |
| `WM_APP_OFFSET_TOKEN_REFRESH_FAILED` | 10 | SharePoint トークンリフレッシュ失敗 |
| `WM_APP_OFFSET_ODB_LOGIN_SUCCESS` | 11 | OneDrive for Business ログイン成功 |
| `WM_APP_OFFSET_ODB_LOGIN_ERROR` | 12 | OneDrive for Business ログイン失敗 |
| `WM_APP_OFFSET_ODP_LOGIN_SUCCESS` | 13 | OneDrive Personal ログイン成功 |
| `WM_APP_OFFSET_ODP_LOGIN_ERROR` | 14 | OneDrive Personal ログイン失敗 |
| `WM_APP_OFFSET_ODB_TOKEN_REFRESHED` | 15 | OneDrive Business トークンリフレッシュ成功 |
| `WM_APP_OFFSET_ODB_TOKEN_REFRESH_FAILED` | 16 | OneDrive Business トークンリフレッシュ失敗 |
| `WM_APP_OFFSET_ODP_TOKEN_REFRESHED` | 17 | OneDrive Personal トークンリフレッシュ成功 |
| `WM_APP_OFFSET_ODP_TOKEN_REFRESH_FAILED` | 18 | OneDrive Personal トークンリフレッシュ失敗 |
| `WM_APP_OFFSET_TAB_SELECTED` | 19 | タブ選択イベント |
| `WM_APP_OFFSET_APPLY_THEME` | 20 | テーマ適用処理 |
| `WM_APP_OFFSET_AUTH_DIALOG_CLOSED` | 21 | 認証ダイアログクローズ通知 |
| `WM_APP_OFFSET_SETTINGS_CHANGED` | 23 | 設定変更の反映通知 |
| `WM_APP_OFFSET_GD_LOGIN_SUCCESS` | 24 | Google Drive ログイン成功 |
| `WM_APP_OFFSET_GD_LOGIN_ERROR` | 25 | Google Drive ログイン失敗 |
| `WM_APP_OFFSET_GD_TOKEN_REFRESHED` | 26 | Google Drive トークンリフレッシュ成功 |
| `WM_APP_OFFSET_GD_TOKEN_REFRESH_FAILED` | 27 | Google Drive トークンリフレッシュ失敗 |
| `WM_APP_OFFSET_DROPBOX_LOGIN_SUCCESS` | 28 | Dropbox ログイン成功 |
| `WM_APP_OFFSET_DROPBOX_LOGIN_ERROR` | 29 | Dropbox ログイン失敗 |
| `WM_APP_OFFSET_DROPBOX_TOKEN_REFRESHED` | 30 | Dropbox トークンリフレッシュ成功 |
| `WM_APP_OFFSET_DROPBOX_TOKEN_REFRESH_FAILED` | 31 | Dropbox トークンリフレッシュ失敗 |
| `WM_APP_OFFSET_LIST_DIR_COMPLETE` | 32 | ディレクトリ列挙ジョブ完了 |
| `WM_APP_OFFSET_TREE_EXPAND_COMPLETE` | 33 | ツリー子要素の非同期読み込み完了 |
| `WM_APP_OFFSET_ROLE_RESOLVED` | 34 | 可視範囲ロール（アイコン等）解決ジョブ完了 |
| `WM_APP_OFFSET_TV_VIEWPORT_CHANGED` | 35 | TreeView 可視範囲変化（ロール再解決トリガ） |
| `WM_APP_OFFSET_FS_CHANGED` | 36 | ローカルフォルダーの外部変更検知（リストビュー、#536） |
| `WM_APP_OFFSET_TREE_FS_CHANGED` | 37 | ツリー再帰監視の外部変更検知（#537） |
| `WM_APP_OFFSET_LIST_DIR_PARTIAL` | 38 | ディレクトリ列挙の部分バッチ（逐次表示、#533） |

> オフセット 22 は欠番（過去に使用していた `TREE_CHILDREN_LOADED` を廃止済み）。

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
        Notifier-->>UI: PostMessageW(WM_APP_FILE_OP_PROGRESS)<br/>LPARAM = Box::into_raw(ProgressPayload{JobId, info})
        UI->>UI: FileOperationController::handle_file_op_progress()<br/>→ JobId でダイアログを振り分け → set_progress()
    end
    FS->>Notifier: notify_complete(JobId, op_type, result)
    Notifier-->>UI: PostMessageW(WM_APP_FILE_OP_COMPLETE)<br/>LPARAM = Box::into_raw(CompletePayload{JobId, op_type, result})
    UI->>UI: FileOperationController::handle_file_op_complete()<br/>→ 当該ジョブのダイアログを閉じる<br/>→ 全ペーンをリフレッシュ
```

- **関連ファイル:**
  - ディスパッチ: [`src/presentation/command_handler/file_ops.rs`](../../src/presentation/command_handler/file_ops.rs)
  - ワーカー: [`src/application/job_manager.rs`](../../src/application/job_manager.rs) / ジョブ定義 [`src/application/job_manager/jobs.rs`](../../src/application/job_manager/jobs.rs)
  - 通知: [`src/presentation/windows/file_operation_notifier.rs`](../../src/presentation/windows/file_operation_notifier.rs)
  - 受信: [`src/presentation/windows/window_state/file_operation_controller.rs`](../../src/presentation/windows/window_state/file_operation_controller.rs)

- **キャンセル:** 進捗ダイアログのキャンセルボタンが `WM_APP_FILE_OP_CANCEL`（`WPARAM = JobId`）を
  `PostMessage` すると、`FileOperationController::handle_file_op_cancel()` → `JobManager::request_cancel(JobId)`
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
    T-->>UI: PostMessageW(WM_APP_TREE_EXPAND_COMPLETE)<br/>LPARAM = Box::into_raw(展開結果ペイロード)
    UI->>UI: TreeController が子要素を挿入<br/>→ sync_tree_with_current_path() でリトライ（必要時）
```

- **関連ファイル:**
  - ディスパッチ・受信: [`src/presentation/windows/window_state/tree_controller.rs`](../../src/presentation/windows/window_state/tree_controller.rs)

- **注意:** `LPARAM` で渡したポインタは受信側で `Box::from_raw()` して所有権を回収する。

---

### 3. 認証ログイン（SharePoint / OneDrive）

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
    IA-->>DLG: PostMessageW(WM_APP_AUTHORIZATION_COMPLETE)
    DLG->>DLG: ダイアログを閉じる
    OA->>OA: thread::join() で結果を受け取る
    alt 成功
        OA-->>UI: PostMessageW(SP_LOGIN_SUCCESS / ODB_LOGIN_SUCCESS / ODP_LOGIN_SUCCESS)
        UI->>UI: FS初期化・タイマー開始（SetTimer）
    else 失敗
        OA-->>UI: PostMessageW(SP_LOGIN_ERROR / ODB_LOGIN_ERROR / ODP_LOGIN_ERROR)
        UI->>UI: DialogHelper::show_error_message()
    end
    OA-->>UI: PostMessageW(WM_APP_AUTH_DIALOG_CLOSED)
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
        T-->>UI: PostMessageW(TOKEN_REFRESHED)
        UI->>UI: PaneController::update_status_bar()
    else 失敗
        T-->>UI: PostMessageW(TOKEN_REFRESH_FAILED)<br/>LPARAM = Box::into_raw(AppError)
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
  └── app_messages::handle() WM_APP_* すべて
```

**参照:** [`src/presentation/windows/main_window/app_messages.rs`](../../src/presentation/windows/main_window/app_messages.rs)

---

## ポインタ転送によるデータ受け渡し

`LPARAM`（`isize`）経由でヒープデータを転送する際は以下のパターンを使う。

```rust
// 送信側（バックグラウンドスレッド）
let data = Box::new(payload);
let ptr = Box::into_raw(data);  // 所有権を手放す
PostMessageW(Some(hwnd), WM_APP_*, WPARAM(0), LPARAM(ptr as isize));

// 受信側（UIスレッド）
let data = unsafe { Box::from_raw(lparam.0 as *mut PayloadType) };
// ここから data の所有権が UIスレッドに戻る
```

`Box::into_raw()` と `Box::from_raw()` が必ずペアになることで、メモリリークとダブルフリーを防ぐ。

---

## キーボードイベントの中継

グローバルキーフックからメインウィンドウへのイベント中継には `SendMessageW`（同期）を使う。  
`PostMessageW` と異なり、ハンドラーの処理が完了してから呼び出し元に戻る。

```
KeyEventFilter（低レベルキーボードフック）
  └── GlobalKeyHandler::handle()
        └── SendMessageW(hwnd, WM_APP_KEY_EVENT, key, modifier)
              └── app_messages::handle() → KeyboardHandler::handle_app_key_event()
```

**参照:** [`src/presentation/keyboard/handlers/global.rs`](../../src/presentation/keyboard/handlers/global.rs)
