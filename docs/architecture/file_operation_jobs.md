# ファイル操作ジョブと JobManager

ファイル操作（作成・リネーム・削除・コピー・移動・複製・圧縮・展開・タイムスタンプ更新など）は、
操作ごとに独立した **ジョブオブジェクト** として実体化され、バックエンドの **`JobManager`** が
`JobId` を払い出して実行・状態追跡を行う。Dolphin の KIO（`KIO::copy(...)` が `CopyJob` を生成して
バックエンドへ手渡す構造）を参考にしている。

関連 Issue: #444 / #445 / #446 / #455 / #456 / #457（親 Epic #443）

## レイヤー構成

```text
Application  JobManager (job_manager.rs)
               ├── JobId 採番 / submit()（レーンで振り分け）
               ├── Exclusive レーン: 単一ワーカースレッド + キュー（直列実行）
               ├── Concurrent レーン: ジョブごとに spawn（無制限・並列実行）
               ├── cancellation_tokens: HashMap<JobId, Arc<AtomicBool>>
               └── registry: HashMap<JobId, JobStatus>
                        │ holds / executes
             FileJob (trait, job_manager/jobs.rs)
               ├── lane() -> JobLane { Exclusive | Concurrent }
               ├── CreateDirJob / CreateFileJob / RenameJob
               ├── ChangeAttributesJob / DeleteJob
               ├── CopyJob / MoveJob / DuplicateJob
               ├── CompressJob / ExtractJob
               └── UpdateTimestampsJob
```

## 実行レーン（#445）

ジョブは `FileJob::lane()` が返す `JobLane` に応じて 2 つのレーンへ振り分けられる。

| レーン | 実行方式 | 進捗ダイアログ | 用途 |
| --- | --- | --- | --- |
| `Exclusive` | 単一ワーカー + キューで **直列**実行 | 表示する（同時に 1 つ） | ファイル操作全般（コピー/移動/削除/作成/リネーム/属性/圧縮/展開など）。クラウドストレージで時間がかかり得るため全て直列。 |
| `Concurrent` | ジョブごとに `thread::spawn`（**無制限・並列**） | 表示しない | 一覧取得・ツリー展開など読み取り系（将来の #451 / #452 で追加）。 |

現状の `FileJob` 実装はすべて既定の `Exclusive` を返す。`Concurrent` レーンの実行経路と
JobId 単位キャンセルは本 Issue で実装済みで、読み取り系ジョブの追加時にそのまま利用できる。

## FileJob トレイト

各操作は `FileJob` を実装した struct として表現される。

```rust
pub trait FileJob: Send {
    fn op_type(&self) -> usize;                              // file_op::* （完了通知に載せる種別）
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError>;
    fn lane(&self) -> JobLane { JobLane::Exclusive }         // 実行レーン（既定は直列）
}

pub struct JobContext<'a> {
    pub progress: &'a (dyn Fn(ProgressInfo) + Send + Sync),  // 進捗コールバック
    pub cancellation_token: &'a AtomicBool,                  // キャンセルトークン
    pub ui: &'a dyn JobUiDelegate,                           // 上書き競合などの UI 委譲先（#446）
}
```

`execute()` が対応する `FileSystem` 能力トレイト（`WritableFileSystem` / `CompressibleFileSystem`）を
呼び出す。`CopyJob` / `MoveJob` は **ネイティブ転送 / ストリーミングの分岐を内部に持ち**、透過的に扱う。

### per-item FS とグルーピング（#457）

`CopyJob` / `MoveJob` は **項目ごとに出所 FS を持つ** 入力 `items: Vec<(PathBuf, Arc<dyn FileSystem>)>`
を受け取る。1 ユーザー操作＝1 ジョブを保ったまま、単体/複数、さらに **複数 FS 跨ぎの選択** を統一的に
扱える（多 FS 選択を生成する UI は別途。当面は全項目同一 FS を入れる運用でも器は活きる）。

`execute()` は items を出所 FS の **インスタンス同一性**（`is_same_filesystem` = `Arc::ptr_eq`）で
グループ化し、グループ単位で次のいずれかへ振り分ける。

- ネイティブ転送: グループの出所 FS が宛先と **同一インスタンス** かつ
  `WritableFileSystem::supports_native_transfer()`（既定 `true`）のとき、ネイティブの
  `copy_items` / `move_items` を一括使用。`MoveJob` のネイティブグループはアトミック移動（コピー＋削除不要）。
- ストリーミング: 異 FS／別アカウントの同種クラウド／ネイティブ転送非対応の同一 FS は
  `cross_fs_copy_items`（ストリームコピー＋競合解決）へフォールバック。`MoveJob` のストリーミング
  グループは「コピー → コピー成功項目のみ削除」で実現する。
  - インスタンス同一性で判定するため、別アカウントの同種クラウド（例: 個人 OneDrive ＋ 職場 OneDrive）が
    誤って「同一 FS」と判定され、別アカウント間でサーバーサイド copy を試みることはない（#456）。

### 共有 ConflictResolver と項目単位の結果記録（#457）

- ジョブは **1 つの `ConflictResolver` を生成** し、ネイティブ `copy_items` / `move_items` と
  `cross_fs_copy_items` の各経路へ `&mut` で注入する。これにより「すべて上書き/スキップ」状態が
  ジョブ内の全グループ・全 FS を跨いで一貫する。
- `cross_fs_copy_items` は **項目単位の結果**（`ItemOutcome`: `Copied { dest }` /
  `CopiedPartial { dest }` / `Skipped` / `Failed`）を記録して返す。これは履歴登録・Undo の基盤。
  `MoveJob` はこの記録を使って **完全コピー（`Copied`）した項目のみ** を出所 FS から削除するため、
  部分失敗時に未コピー項目を消さない。`CopiedPartial`（配下に競合スキップされた項目が残る
  ディレクトリ）は削除対象から除外し、未コピー項目の消失を防ぐ。
  - 制約: 進捗の件数（`total_items`）はストリーミンググループ単位（全体集計は対象外）。ネイティブ
    `copy_items` は実 ID を返さないため、ネイティブグループの `Copied.dest` は合成パス止まり。

### copy/move の Undo 配線（#560）

Undo/Redo サブシステム全体の設計は [Undo / Redo サブシステム](undo_redo.md) を参照。本節はその
ジョブ側（`TransferUndoInfo` の生成経路）に絞って述べる。

- copy/move の逆操作（Undo）は「実際に作られたトップレベル宛先」を知る必要がある。`CopyJob` /
  `MoveJob` は実行中に `TransferUndoAccumulator` で宛先と上書き有無を集約し、`JobContext.transfer_undo`
  → `notify_complete` → `CompletePayload.transfer_undo`（`TransferUndoInfo { items, clean }`）として
  UI まで運ぶ。UI（`UndoController`）が同一 FS・ごみ箱能力ありなら `OperationRecord::Copy/Move` を、
  そうでなければ `Opaque` を履歴へ積む。
- ストリーミング経路は `cross_fs_copy_items` の `ItemOutcome` から、ネイティブ経路は
  `WritableFileSystem::copy_items` / `move_items` が返す `Vec<TransferDest>` から宛先を得る。ローカル FS は
  `ProgressSink` が `PostCopyItem` / `PostMoveItem` の `psinewlycreated`（実宛先）を捕捉し、事前存在
  スナップショットと突き合わせて上書きを判定して返す。実宛先を捕捉できない FS（クラウド等）は空 `Vec` を
  返し、`add_native` が件数不一致から非可逆と判定する。
- 上書き発生は `ConflictResolver::overwrote()`（ストリーミング）と `TransferDest.overwrote`（ネイティブ）で
  検出し、いずれかが立つと `clean=false`（Undo 対象外）になる。FS 跨ぎ・クラウド・部分コピーも `clean=false`。

> **クラウド FS インスタンスの共有**: `is_same_filesystem` がインスタンス同一性のみで判定できるのは、
> クラウド FS（SharePoint / OneDrive / Google Drive / Dropbox）をアカウント単位で 1 つだけ生成し、
> アプリ全体で共有しているため。`CloudFileSystems`（`application/navigator/cloud_file_systems.rs`）が
> アカウントごとの `Arc<dyn FileSystem>` を保持し、`WindowServices` と全ペイン/タブの `FileSystemRouter`
> が同一の `Arc<CloudFileSystems>` を参照する。これにより同一アカウントはどのペインからでも同じ `Arc` に
> 解決され、別ペインで同じクラウドフォルダーを開いた移動/コピーでも UI の同一フォルダー判定
> （`operations.rs` の no-op 早期終了）が正しく働く（#456 PR レビュー指摘対応）。
> ログイン/ログアウトは `CloudFileSystems` のスロットを投入/破棄し、ルーターは未投入時のみ認証から遅延生成する。

## UI 委譲インターフェース（#446）

コピー/移動先に同名ファイルがあるときの上書き確認だけは UI を伴う。これを `JobUiDelegate`
（ドメイン層 `domain/job_ui.rs`）で委譲し、HWND 等の UI 依存をワーカースレッドのジョブから隔離する。
KIO の `AskUserActionInterface` / `JobUiDelegate` に相当する。

```rust
pub trait JobUiDelegate: Send + Sync {
    fn ask_overwrite(&self, file_name: &str, multiple: bool) -> OverwriteChoice;
}
```

- **状態管理**: `ConflictResolver`（ドメイン層）が「すべて上書き / すべてスキップ」状態を保持し、
  必要なときだけ delegate に尋ねる。ジョブが 1 つ生成し、`cross_fs_copy_items` および cloud FS
  （OneDrive / SharePoint）の `copy_items` / `move_items` の各経路へ `&mut` で注入することで、
  状態をジョブ横断で共有する（#457。以前は各所に `overwrite_all` / `skip_all` を直書き、または経路ごとに
  resolver を個別生成していた重複ロジックを集約）。
- **注入**: `JobManager::new_with_ui_delegate(notifier, ui_delegate)` で委譲先を受け取り、`JobContext.ui`
  として各ジョブへ渡す。本番は presentation の `Win32JobUiDelegate`（`AtomicIsize` で保持した HWND と
  `DialogService` 経由でダイアログ表示）を注入する。`JobManager::new()` は `NoopJobUiDelegate`（常に上書き）
  既定で、HWND 不在のテスト・ヘッドレス向け。
- **`WritableFileSystem`**: `copy_items` / `move_items` は `owner: Option<isize>`（ネイティブ
  `IFileOperation` 用の親ウィンドウ）に加え `conflict: &mut ConflictResolver` を受け取る（#457。以前の
  `ui: Option<&dyn JobUiDelegate>` を置換）。ローカル FS は自前の競合 UI を持つため `conflict` を無視し、
  cloud FS は注入された `conflict` で競合を解決する。
- **対象外**: エラー通知（`FileOperationNotifier` → `WM_APP_FILE_OP_COMPLETE` → `ErrorPresenter`）と
  操作前の確認（削除確認など、UI スレッドで `DialogService` 経由）は既に疎結合のため delegate には含めない。

## JobManager

```rust
let id: Option<JobId> = job_manager.request_copy_items(srcs, src_fs, dst, dest_fs, hwnd);
let status: Option<JobStatus> = job_manager.job_status(id);
```

- `request_*` メソッドは対応するジョブを生成して `submit()` し、`Option<JobId>` を返す
  （空リスト等で未投入の場合は `None`）。
- `submit()` は `JobId` を採番し、`registry` に `Queued`・`cancellation_tokens` にトークンを登録した上で、
  ジョブの `lane()` に応じて Exclusive ワーカーへ送る／Concurrent スレッドを spawn する。
- 各レーンは受信したジョブを `Queued` → `Running` と状態遷移させながら `execute()` し、完了時に
  `FileOperationNotifier` で UI スレッドへ通知する。
- `registry` は**実行中ジョブの追跡専用**で、完了（成功/失敗/キャンセル）したジョブのエントリは
  完了通知の直前に削除する（#450）。これにより長時間セッションでの緩やかなメモリ増加を防ぐ。
  終了状態は registry に残らないため、`job_status()` は完了後 `None` を返す（成否は通知側で伝える）。
  なお Undo/Redo は registry を参照せず、`FileOperationNotifier::notify_complete` の成否と
  `TransferUndoInfo` から独自の履歴スタックを更新する（#541）。
- `request_cancel(JobId)` は対象ジョブのトークンを立てる。キュー待機中のジョブも対象で、
  実行直前にトークンが立っていれば実行せず `Cancelled` として完了する。

## UI スレッドとの連携（Win32 互換）

- 完了/進捗/キャンセルは `WM_APP_FILE_OP_COMPLETE` / `_PROGRESS` / `_CANCEL` で UI スレッドへ伝達。
- 進捗・完了メッセージは `JobId` を含むペイロード（`ProgressPayload` / `CompletePayload`）を
  `LPARAM` で転送し、UI 側がジョブを区別してダイアログへ振り分ける。
- キャンセルメッセージは `WPARAM = JobId` を載せ、UI 側が `request_cancel(JobId)` を呼ぶ。
- 進捗のスロットリングは `JobId` 単位で行う。
- 詳細なメッセージフローは [`async_message_flow.md`](async_message_flow.md) を参照。

## 後続子 Issue のスコープ外

- **読み取り系ジョブの Concurrent レーン移行**（一覧取得 #451 / ツリー展開 #452）— レーンの
  実行経路は #445 で用意済み。実際のジョブ移行は各 Issue で行う。
- **Undo/Redo**（`FileUndoManager` 相当）— Epic #443 の対象外。
