# ディレクトリ監視（自動更新）

表示中のフォルダーに対する外部からのファイルシステム変更を検知し、リストビュー / ツリービューを自動更新する
仕組みの設計。

> [!IMPORTANT]
> 監視対象は実体のあるローカルディレクトリ（`VirtualPath::Physical`）のみ。クラウド / アーカイブ /
> シェルネームスペースなどの仮想ファイルシステムは監視対象外で、表示が非ローカルパスへ切り替わると監視は
> 解除される。

---

## 1. DirectoryWatcher

`src/infrastructure/directory_watcher.rs`。単一ディレクトリを**非再帰**で監視するコンポーネント。

```rust
pub struct DirectoryWatcher {
    stop_event: isize,            // ワーカースレッドへ停止を伝える手動リセットイベント
    thread: Option<JoinHandle<()>>,
}
```

### 1.1 使用する Win32 API

| API | 用途 |
| --- | --- |
| `CreateFileW`（`FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED`） | 監視対象ディレクトリのハンドルを開く |
| `ReadDirectoryChangesW` | オーバーラップド非同期 I/O で変更を継続監視（`bWatchSubtree = FALSE`） |
| `CreateEventW` | 停止用の手動リセットイベント |
| `WaitForMultipleObjects` | 変更通知イベントと停止イベントを待機 |
| `CancelIoEx` | 停止時に保留中 I/O を中断 |

### 1.2 監視フィルタとイベント

`FILE_NOTIFY_CHANGE_FILE_NAME` / `DIR_NAME` / `SIZE` / `LAST_WRITE` / `ATTRIBUTES` を監視する。
監視スレッドは `FILE_NOTIFY_INFORMATION` を解析し、正規化済みの `FsEvent` 列に変換する:

```rust
pub enum FsEvent {
    Added(String),
    Removed(String),
    Modified(String),                                  // サイズ/日時/属性の変更
    Renamed { old_name: String, new_name: String },    // OLD/NEW をペアリング
    Overflow,                                          // バッファ溢れ → フル再列挙へ
}
```

リネームの OLD/NEW は監視スレッド側でペアリングしてから通知する。

---

## 2. ライフサイクルと張り替え

```rust
pub fn new(path, hwnd, msg, token, events) -> windows::core::Result<DirectoryWatcher>
```

- `token` には**ペイン index** を渡し、通知時にどのペインの更新かを識別する
- `Drop` 実装で停止イベントを `SetEvent` → スレッドを `join` → ハンドルを `CloseHandle` し、リークなく停止する

ナビゲーション時の張り替えは `window_state/pane_controller.rs` の `reattach_watcher()` が担う:

- 新しいパスへ監視を付け替える（旧監視は `None` 代入で自動 `Drop`）
- 同一パスへの遷移では張り替えをスキップして無駄を避ける
- 非ローカルパス（クラウド等）では監視を解除する

> [!NOTE]
> リストビューの単一フォルダー監視に加え、ツリービューは展開中の各ノードごとに非再帰監視を張り
> （`tree_controller.rs`）、また表示フォルダー自体の削除/リネームを検知するため親ディレクトリも監視する。

---

## 3. 変更検知から UI 更新まで

### 3.1 通知経路

```text
監視ワーカースレッド
  ReadDirectoryChangesW で変更検知
  → FsEvent に正規化（150ms のデバウンスで連続変更を集約）
  → events バッファ（Arc<Mutex<Vec<FsEvent>>>）に push
  → PostMessageW(hwnd, WM_APP + WM_APP_OFFSET_FS_CHANGED, WPARAM(pane_index), 0)

UI スレッド（main_window/app_messages.rs）
  WM_APP_OFFSET_FS_CHANGED を受信
  → PaneController::handle_self_deletion(...)  # 表示フォルダー自身の消失を確認
  → PaneController::apply_fs_events(state, pane_index)  # 差分適用
```

大量の変更（一括コピー/削除など）は 150ms（`DEBOUNCE_MS`）のデバウンスで 1 回の通知にまとめる。

### 3.2 差分適用

`apply_fs_events()`（`pane_controller.rs`）は溜まった `FsEvent` をドレインし、種別ごとに `ListDiff` へ変換
してリストモデル（一覧の唯一の保持先, #625）と `roles_updater` に適用する:

| FsEvent | 処理 |
| --- | --- |
| `Added(name)` | `fs.get_item()` で stat → `ListDiff::Insert` |
| `Removed(name)` | `ListDiff::Remove` |
| `Modified(name)` | `fs.get_item()` で stat → `ListDiff::Update` |
| `Renamed { old, new }` | `ListDiff::Rename` |
| `Overflow` | 情報欠落のためフォルダーをフル再列挙してフォールバック |

新規に可視となったアイテムにはアイコン解決ジョブを投入する。列挙ジョブが進行中（in-flight）の場合は
適用を保留し、列挙結果と競合しないようにする。

---

## 4. 関連ドキュメント

- [非同期メッセージフロー](async_message_flow.md) — `WM_APP_*` メッセージとメインウィンドウの連携
- [ファイル操作ジョブ](file_operation_jobs.md)
