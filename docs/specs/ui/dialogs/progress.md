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

共通定数:

| 定数 | 値 |
| ---- | -- |
| ダイアログ幅 | 400 px |
| 左右マージン | 30 px |
| コントロール幅 | 340 px（= 幅 − 2 × マージン） |
| ファイル名テキスト Y | 15 px |
| ファイル名テキスト高さ | 30 px |
| プログレスバー高さ | 20 px |
| キャンセルボタン幅 | 100 px |
| キャンセルボタン高さ | 30 px |

### 2-1. 1ファイル用ダイアログ

ファイル数バーを持たず、バイト進捗バーのみ表示します。

```
┌──────────────────────── 400 px ────────────────────────┐
│                                                         │
│  [ファイル名（省略表示）                           ]    │  Y=15
│  [████████████████████████████ バイト進捗バー    ]    │  Y=55
│                               [キャンセル]              │  Y=90
└─────────────────────────────────────────────────────────┘
 高さ: 145 px
```

| 定数 | 値 |
| ---- | -- |
| ダイアログ高さ | 145 px |
| バイト進捗バー Y | 55 px |
| キャンセルボタン Y | 90 px |

### 2-2. 複数ファイル用ダイアログ

ファイル数バーとバイト進捗バーの 2 本を表示します。

```
┌──────────────────────── 400 px ────────────────────────┐
│                                                         │
│  [ファイル名（省略表示）                           ]    │  Y=15
│  [████████████████████████████ ファイル数バー    ]    │  Y=55
│  [████████████████████████████ バイト進捗バー    ]    │  Y=85
│                               [キャンセル]              │  Y=120
└─────────────────────────────────────────────────────────┘
 高さ: 175 px
```

| 定数 | 値 |
| ---- | -- |
| ダイアログ高さ | 175 px |
| ファイル数バー Y | 55 px |
| バイト進捗バー Y | 85 px |
| キャンセルボタン Y | 120 px |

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

1. `WM_APP_FILE_OP_CANCEL`（`WPARAM = JobId`）を親ウィンドウへ `PostMessageW` で送信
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
     │ ←── WM_APP_FILE_OP_PROGRESS ───────── │ (進捗通知)
     │        handle_file_op_progress()        │
     │        ダイアログ生成 / set_progress()  │
     │                                         │
     │ ←── WM_APP_FILE_OP_PROGRESS ───────── │ (進捗更新)
     │        set_progress()                   │
     │                                         │
     │ ──── WM_APP_FILE_OP_CANCEL ──────────→ │ (キャンセル要求)
     │        handle_file_op_cancel()          │
     │                                         │
     │ ←── WM_APP_FILE_OP_COMPLETE ──────── │ (完了通知)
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
| [src/application/job_manager.rs](../../../../src/application/job_manager.rs) | 進捗コールバック / `WM_APP_FILE_OP_*` 定数 |
