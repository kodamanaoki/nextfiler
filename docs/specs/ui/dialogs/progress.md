# 進捗ダイアログ仕様

ファイル操作（コピー・移動・削除・圧縮・展開）実行中に表示されるモードレスダイアログの仕様です。

---

## 1. ダイアログの種別

ファイル数に応じて 2 種類のダイアログを使い分けます。

| 条件 | ダイアログ種別 | クラス名 |
| ---- | -------------- | -------- |
| 対象ファイル数 == 1 | 1ファイル用ダイアログ | `SingleFileProgressDialog` |
| 対象ファイル数 >= 2 | 複数ファイル用ダイアログ | `MultiFileProgressDialog` |

切り替えは `DialogService::create_progress_dialog(parent, total_items, job_id)` が担います。
`job_id` はキャンセルボタン押下時に対象ジョブを特定するために保持されます。

ファイル操作ジョブは JobManager の Exclusive レーンで直列実行されるため、進捗ダイアログは
常に 1 つだけ表示されます。Exclusive キューに後続ジョブが溜まっている場合は、操作ラベルに
残り件数（`progress-remaining-jobs`）が付記されます。

---

## 2. レイアウト仕様

共通定数（すべて 96 DPI 基準。実値は [`file_progress_dialog.rs`](../../../../src/presentation/dialogs/file_progress_dialog.rs) と [`dialog_helper.rs`](../../../../src/presentation/dialogs/dialog_helper.rs)）:

| 定数 | 値 |
| ---- | -- |
| ダイアログ幅 (`DIALOG_WIDTH`) | 400 px |
| 左右マージン (`DIALOG_MARGIN_X` / `MARGIN_RIGHT`) | 各 12 px |
| コントロール幅 | 376 px（= 400 − 12 − 12） |
| 操作ラベル Y / 高さ (`OPERATION_LABEL_Y` / `_H`) | 15 px / 20 px |
| アイテム名テキスト Y / 高さ (`ITEM_TEXT_Y` / `_H`) | 43 px / 20 px |
| プログレスバー高さ (`PROGRESS_BAR_H`) | 20 px |
| キャンセルボタン幅 / 高さ (`BUTTON_WIDTH` / `BUTTON_HEIGHT`) | 96 px / 30 px |

> 上段は操作内容を示す **操作ラベル**（例:「コピー中」、`OPERATION_LABEL_Y=15`）、その下に
> **アイテム名テキスト**（省略表示、`ITEM_TEXT_Y=43`）が並ぶ 2 段構成です。

### 2-1. 1ファイル用ダイアログ

ファイル数バーを持たず、バイト進捗バーのみ表示します。

```
┌──────────────────────── 400 px ────────────────────────┐
│  [操作ラベル                                       ]    │  Y=15
│  [アイテム名（省略表示）                           ]    │  Y=43
│  [████████████████████████████ バイト進捗バー    ]    │  Y=71
│                               [キャンセル]              │  Y=115
└─────────────────────────────────────────────────────────┘
 高さ: 157 px
```

| 定数 | 値 |
| ---- | -- |
| ダイアログ高さ (`SINGLE_FILE_DIALOG_HEIGHT`) | 157 px |
| バイト進捗バー Y (`SINGLE_FILE_BYTES_BAR_Y`) | 71 px |
| キャンセルボタン Y (`SINGLE_FILE_CANCEL_Y`) | 115 px |

### 2-2. 複数ファイル用ダイアログ

ファイル数バーとバイト進捗バーの 2 本を表示します。

```
┌──────────────────────── 400 px ────────────────────────┐
│  [操作ラベル                                       ]    │  Y=15
│  [アイテム名（省略表示）                           ]    │  Y=43
│  [████████████████████████████ ファイル数バー    ]    │  Y=71
│  [████████████████████████████ バイト進捗バー    ]    │  Y=99
│                               [キャンセル]              │  Y=143
└─────────────────────────────────────────────────────────┘
 高さ: 185 px
```

| 定数 | 値 |
| ---- | -- |
| ダイアログ高さ (`MULTI_FILE_DIALOG_HEIGHT`) | 185 px |
| ファイル数バー Y (`MULTI_FILE_COUNT_BAR_Y`) | 71 px |
| バイト進捗バー Y (`MULTI_FILE_BYTES_BAR_Y`) | 99 px |
| キャンセルボタン Y (`MULTI_FILE_CANCEL_Y`) | 143 px |

---

## 3. コントロール仕様

| コントロール | Win32 クラス | スタイル |
| ------------ | ------------ | -------- |
| ファイル名テキスト | `STATIC` | `SS_PATHELLIPSIS`（長いパスを省略表示） |
| プログレスバー | `msctls_progress32` | `PBS_SMOOTH` |
| キャンセルボタン | `BUTTON` | `BS_PUSHBUTTON`、ID = `IDCANCEL` (2) |

プログレスバーの範囲は `PBM_SETRANGE32` で設定します。

- **バイト進捗バー**: 範囲を 0–1000 に正規化し、`processed_bytes / total_bytes * 1000` を位置として設定します。`total_bytes == 0` のときは範囲・位置ともに 0 にします。
- **ファイル数バー**: 範囲を `0–total_items`、位置を `processed_items` として設定します。

---

## 4. 表示タイミング

フラッシュ防止のため、ダイアログはウィンドウ生成直後には非表示で作成し、**500 ms 後に `WM_TIMER` で自動表示**します。

```
show() 呼び出し
  └─ CreateWindowExW (非表示で作成)
  └─ SetTimer(500 ms)
        └─ WM_TIMER → KillTimer → ShowWindow + UpdateWindow
```

操作が 500 ms 未満で完了した場合、ダイアログは一度も表示されないまま破棄されます。

---

## 5. ダイアログの種別選択フロー

```
FileOperationController::handle_file_op_progress()
  └─ ProgressPayload{JobId, info} を回収し、JobId でダイアログを振り分け
  └─ 最初の進捗通知受信時のみダイアログを生成
       └─ DialogService::create_progress_dialog(window, info.total_items, job_id)
            ├─ total_items == 1 → SingleFileProgressDialog
            └─ total_items >= 2 → MultiFileProgressDialog
       └─ dialog.show(title, operation, h_font)
       └─ dialog.set_progress(&info)
```

---

## 6. 進捗更新

進捗情報は `ProgressInfo` 構造体で渡されます。

```rust
pub struct ProgressInfo {
    pub total_items: usize,
    pub processed_items: usize,
    pub total_bytes: u64,
    pub processed_bytes: u64,
    pub current_item_name: String,
}
```

`set_progress(&info)` が呼ばれるたびに以下が更新されます。

- ファイル名テキスト（`current_item_name`）
- バイト進捗バー（`processed_bytes / total_bytes`）
- ファイル数バー（複数ファイル用のみ、`processed_items / total_items`）

---

## 7. キャンセル

キャンセルボタンを押すと以下の処理が行われます。

1. `AppMessage::FileOpCancel { job_id }` を親ウィンドウへ `post_app_message`（`PostMessageW`）で送信
2. ファイル名テキストを i18n 文字列 `progress-dialog-cancelling` に変更
3. `FileOperationController::handle_file_op_cancel(JobId)` が `JobManager::request_cancel(JobId)` を呼び出し、当該ジョブのキャンセルトークンに `true` をセット
4. バックグラウンドスレッドがトークンを確認して処理を中断

---

## 8. クローズ

操作完了（成功・失敗いずれも）時、`FileOperationController::handle_file_op_complete()` が呼び出され、`dialog.close()` によって `WM_CLOSE` を送信してダイアログを破棄します。

---

## 9. メッセージフロー

```
UI スレッド                       バックグラウンドスレッド (JobManager)
     │                                         │
     │ ←── AppMessage::FileOpProgress ──────── │ (進捗通知)
     │        handle_file_op_progress()        │
     │        ダイアログ生成 / set_progress()  │
     │                                         │
     │ ←── AppMessage::FileOpProgress ──────── │ (進捗更新)
     │        set_progress()                   │
     │                                         │
     │ ──── AppMessage::FileOpCancel ────────→ │ (キャンセル要求)
     │        handle_file_op_cancel()          │
     │                                         │
     │ ←── AppMessage::FileOpComplete ──────── │ (完了通知)
     │        handle_file_op_complete()        │
     │        dialog.close()                   │
```

---

## 10. i18n 文字列

| キー | 日本語 | 英語 |
| ---- | ------ | ---- |
| `progress-dialog-title-default` | ファイル操作 | File Operation |
| `progress-dialog-cancelling` | キャンセル処理中... | Cancelling... |
| `progress-remaining-jobs` | （残り {$count} 件） | ({$count} queued) |

---

## 11. 実装ファイル

| ファイル | 内容 |
| -------- | ---- |
| [src/presentation/dialogs/file_progress_dialog.rs](../../../../src/presentation/dialogs/file_progress_dialog.rs) | `SingleFileProgressDialog` / `MultiFileProgressDialog` の実装 |
| [src/presentation/dialogs/service.rs](../../../../src/presentation/dialogs/service.rs) | `ProgressDialog` トレイト / `DialogService::create_progress_dialog()` |
| [src/presentation/windows/window_state/file_operation_controller.rs](../../../../src/presentation/windows/window_state/file_operation_controller.rs) | 進捗・完了・キャンセルハンドラ |
| [src/domain/file_system.rs](../../../../src/domain/file_system.rs) | `ProgressInfo` 構造体 |
| [src/application/job_manager.rs](../../../../src/application/job_manager.rs) | 進捗コールバック（`FileOperationNotifier` トレイト）/ `request_cancel()` |
| [src/presentation/windows/main_window/app_message.rs](../../../../src/presentation/windows/main_window/app_message.rs) | `AppMessage::FileOpProgress` / `FileOpComplete` / `FileOpCancel` の定義と搬送 |
