# ファイル操作ジョブと JobManager

ファイル操作（作成・リネーム・削除・コピー・移動・複製・圧縮・展開・タイムスタンプ更新など）は、
操作ごとに独立した **ジョブオブジェクト** として実体化され、バックエンドの **`JobManager`** が
`JobId` を払い出して実行・状態追跡を行う。Dolphin の KIO（`KIO::copy(...)` が `CopyJob` を生成して
バックエンドへ手渡す構造）を参考にしている。

関連 Issue: #444（親 Epic #443）

## レイヤー構成

```text
Application  JobManager (job_manager.rs)
               ├── JobId 採番 / submit()
               ├── 単一ワーカースレッド（直列実行）
               └── registry: HashMap<JobId, JobStatus>
                        │ holds / executes
             FileJob (trait, job_manager/jobs.rs)
               ├── CreateDirJob / CreateFileJob / RenameJob
               ├── ChangeAttributesJob / DeleteJob
               ├── CopyJob / MoveJob / DuplicateJob
               ├── CompressJob / ExtractJob
               └── UpdateTimestampsJob
```

## FileJob トレイト

各操作は `FileJob` を実装した struct として表現される。

```rust
pub trait FileJob: Send {
    fn op_type(&self) -> usize;                              // file_op::* （完了通知に載せる種別）
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError>;
}

pub struct JobContext<'a> {
    pub progress: &'a (dyn Fn(ProgressInfo) + Send + Sync),  // 進捗コールバック
    pub cancellation_token: &'a AtomicBool,                  // キャンセルトークン
}
```

`execute()` が対応する `FileSystem` 能力トレイト（`WritableFileSystem` / `CompressibleFileSystem`）を
呼び出す。`CopyJob` / `MoveJob` は **同一 FS / 異 FS の分岐を内部に持ち**、透過的に扱う。

- 同一 FS: ネイティブの `copy_items` / `move_items` を使用。
- 異 FS: `cross_fs_copy_items`（ストリームコピー＋競合解決）を使用。`MoveJob` は「コピー→削除」で実現。

## JobManager

```rust
let id: Option<JobId> = job_manager.request_copy_items(srcs, src_fs, dst, dest_fs, hwnd);
let status: Option<JobStatus> = job_manager.job_status(id);
```

- `request_*` メソッドは対応するジョブを生成して `submit()` し、`Option<JobId>` を返す
  （空リスト等で未投入の場合は `None`）。
- `submit()` は `JobId` を採番し、`registry` に `Queued` で登録してワーカーへ送る。
- ワーカーは受信したジョブを `Running` → `Succeeded` / `Failed` / `Cancelled` と状態遷移させながら
  `execute()` し、完了時に `FileOperationNotifier` で UI スレッドへ通知する。

## UI スレッドとの連携（Win32 互換）

実行モデル・メッセージ機構は従来の単一ワーカー方式と同一で、互換を維持している。

- 完了/進捗/キャンセルは `WM_APP_FILE_OP_COMPLETE` / `_PROGRESS` / `_CANCEL` で UI スレッドへ伝達。
  完了メッセージは `WPARAM = op_type`, `LPARAM = エラーポインタ or 0`。
- 詳細なメッセージフローは [`async_message_flow.md`](async_message_flow.md) を参照。

## 本 Issue (#444) のスコープ外

以下は親 Epic #443 の後続子 Issue で扱う。本基盤はその土台となる。

- **ジョブ単位のキャンセル・進捗集約**（#445）— 現状は単一ワーカー・直列実行・単一キャンセル
  トークンを維持しており、`request_cancel()` は実行中のジョブを対象とする。
- **UI 委譲インターフェース**（`AskUserActionInterface` 相当, #446）— 競合解決は現状
  `make_conflict_callback` が HWND を直結する方式を踏襲。
