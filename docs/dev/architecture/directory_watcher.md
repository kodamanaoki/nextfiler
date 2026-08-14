# ディレクトリ監視（自動更新）

表示中のフォルダーに対する外部からのファイルシステム変更を検知し、リストビュー / ツリービューを自動更新する
仕組みの設計。

> [!IMPORTANT]
> 監視できるかどうかは `FileSystem::as_watchable()`（ケイパビリティ, #693）が決める。現在これに応じるのは
> ローカル FS だけで、実体のあるローカルディレクトリ（`VirtualPath::Physical` かつ絶対パス）のみ監視できる。
> クラウド / アーカイブ / シェルネームスペースなどの仮想ファイルシステムは既定の `None` を返すため監視対象外で、
> 表示が非ローカルパスへ切り替わると監視は解除される。

---

## 1. 監視のケイパビリティ抽象（#693）

`src/domain/watcher.rs`。「フォルダーの外部変更を監視できる」能力を FS ごとの任意実装として切り出した受け皿。
presentation は Win32 の監視実装へ直接依存せず、この抽象越しに監視を張る。

```rust
// src/domain/file_system.rs — 既定は None（監視不可）。ローカル FS のみ Some を返す。
fn as_watchable(&self) -> Option<&dyn WatchableFileSystem> { None }

// src/domain/watcher.rs
pub trait WatchableFileSystem: Send + Sync {
    fn watch(
        &self,
        path: &Path,
        on_change: Box<dyn Fn() + Send + 'static>,
        events: Option<Arc<Mutex<Vec<FsEvent>>>>,
        debounce: Duration,
    ) -> Result<Box<dyn DirectoryWatch>, AppError>;
}

/// 稼働中の監視ハンドル。`Drop` で停止を要求し、後始末は背景で完遂する（非ブロッキング, #1214）。
pub trait DirectoryWatch: Send {
    /// 監視が実際に張られる（arming 完了）まで待つ観測点 (#1155)。
    fn wait_until_armed(&self, timeout: Duration) -> bool;
}
```

- `on_change`: 変更検知時（デバウンス満了時）に呼ばれるコールバック。**UI メッセージを組み立てるのは
  presentation 側**で、infra 層は `WM_APP` を知らない（#685）。
- `debounce`: 変更検知後に追加の変更をまとめる窓（#1375）。**監視ごとに渡し切り**で、後から
  変えるには張り直す（設定変更で張り直すのは呼び出し側の責務）。既定とクランプは
  [5. チューニング](#5-チューニング一時停止デバウンス閾値除外)。
- `events`: `Some` のとき、変更内容を正規化済みの [`FsEvent`](#22-監視フィルターとイベント) 列として蓄積する。
  `None` なら解析せず `on_change` を呼ぶだけで、その通知をどう扱うかは呼び出し側次第（現在の唯一の利用先は
  表示フォルダー自身の消失を検知する親ディレクトリ監視 #552 で、受信側は存在確認のきっかけに使う）。
- `Err` を返すのは、監視を開始できないことが**その場で判る**場合（未対応 FS・資源枯渇等）のみ。
  呼び出し側は監視なしへフォールバックする。
- **`watch()` はブロックしない（#1214）。** 唯一の呼び出し元は UI スレッドで、ネットワークドライブでは
  ハンドルのオープンが数十秒返らないことがあるため、時間のかかる手続きは実装側が背景スレッドへ逃がす。
  対象を開けない（実体のないパス・アクセス不可）失敗は `Err` ではなく `wait_until_armed()` の `false`
  （とイベントが届かないこと）として現れる。この失敗は呼び出し側から観測されず、「同一パスなら
  張り替えない」ガードにより再装着もされないので、一時的な失敗からの回復（リトライ等）は実装側の責務
  （ローカル実装は [2.3 ハンドルのオープンとリトライ](#23-ハンドルのオープンとリトライ)）。
- `wait_until_armed`: `watch()` の復帰は「監視を開始する手続きに入った」ことしか保証しない。ローカル実装の
  ように別スレッドが OS へ監視要求を出す構造では、復帰直後に起こした変更が要求発行前に落ちて取りこぼされる。
  この窓を閉じたい呼び出し側（現在の利用先はテスト）は arming 完了まで待ってから変更を起こす。詳細は
  [2.5 arming の観測点](#25-arming-の観測点)。

実装は現在 `LocalFileSystem` のみ（`src/infrastructure/local_filesystem.rs`）で、`watch()` は
[`DirectoryWatcher`](#2-directorywatcher) を生成して `Box<dyn DirectoryWatch>` として返す。クラウドは将来
Microsoft Graph delta query / Dropbox longpoll+cursor / Google Drive changes API をこの trait の実装として
差し込める。

---

## 2. DirectoryWatcher

`src/infrastructure/directory_watcher.rs`。上記ケイパビリティのローカル実装で、単一ディレクトリを
**非再帰**で監視するコンポーネント。

```rust
pub struct DirectoryWatcher {
    stop_event: isize,            // ワーカースレッドへ停止を伝える手動リセットイベント
    thread: Option<JoinHandle<()>>,
    armed: ArmState,              // arming 完了の待ち合わせ（Mutex<Option<bool>> + Condvar, #1155）
}

pub fn new(
    path: &Path,
    on_change: Box<dyn Fn() + Send + 'static>,
    events: Option<Arc<Mutex<Vec<FsEvent>>>>,
    debounce: Duration,
) -> windows::core::Result<Self>
```

`impl DirectoryWatch for DirectoryWatcher` により稼働ハンドルとして抽象へ接続する。どのペインの更新かと
いった UI 側の識別子は `on_change` クロージャが捕捉するため、監視側は保持しない。

### 2.1 使用する Win32 API

| API | 用途 |
| --- | --- |
| `CreateFileW`（`FILE_FLAG_BACKUP_SEMANTICS \| FILE_FLAG_OVERLAPPED`） | 監視対象ディレクトリのハンドルを開く（**ワーカースレッド側**, #1214） |
| `ReadDirectoryChangesW` | オーバーラップド非同期 I/O で変更を継続監視（`bWatchSubtree = FALSE`） |
| `CreateEventW` | 停止用の手動リセットイベント / overlapped 完了用の自動リセットイベント |
| `WaitForSingleObject` | オープンのリトライ間隔を停止イベントを待ちながらあける（#1214） |
| `WaitForMultipleObjects` | 変更通知イベントと停止イベントを待機 |
| `GetOverlappedResult` | 完了した監視 I/O の結果とバイト数を取得 |
| `CancelIoEx` | 停止時に保留中 I/O を中断 |

### 2.2 監視フィルターとイベント

`FILE_NOTIFY_CHANGE_FILE_NAME` / `DIR_NAME` / `SIZE` / `LAST_WRITE` / `ATTRIBUTES` を監視する。
`events` を渡した場合、監視スレッドは `FILE_NOTIFY_INFORMATION` を解析し、監視ルート直下の**基底名**を運ぶ
正規化済みの `FsEvent`（`src/domain/watcher.rs`）列へ変換する:

```rust
pub enum FsEvent {
    Added(String),
    Removed(String),
    Modified(String),                                  // サイズ/日時/属性の変更
    Renamed { old_name: String, new_name: String },    // OLD/NEW をペアリング
    Overflow,                                          // バッファ溢れ → フル再列挙へ
}
```

リネームの OLD/NEW は監視スレッド側でペアリングしてから通知する。デバウンス窓内に NEW が来なかった OLD は
削除として確定する。

### 2.3 ハンドルのオープンとリトライ

監視対象ディレクトリのハンドル（`CreateFileW`）は **`new()` を呼んだスレッドではなくワーカースレッドが
開く**。ネットワークドライブではオープンが十数〜数十秒返らないことがあり（#1198 の実測と同根）、
呼び出しスレッド = UI スレッドで開くとナビゲーション・タブ切替・ツリー展開の直後に UI が固まるため。
`new()` は wide 文字列変換・停止イベント作成・スレッド起動だけで復帰し、ファイルシステムには触らない。

開けない（実体のないパス・アクセス不可）場合もエラーは返らず、ワーカーは**停止イベントを待ちながら
一定間隔（`REOPEN_RETRY_MS` = 2 秒）でオープンをリトライし続ける**。同期オープン時代は `Err` →
呼び出し側が監視なしへフォールバック → refresh のたび再試行、という回復経路があったが、非同期化で
失敗は呼び出し側から観測できず、「同一パスなら張り替えない」ガードにより再装着もされない。一時的な
ネットワーク断などからの回復はこのリトライが担う。恒久的に開けないパスでもリトライは続くが、監視の
寿命は呼び出し側が管理しており、ナビゲーション離脱・折りたたみ・ペイン削除の `Drop` で止まる。

### 2.4 停止

`Drop` は停止イベントを `SetEvent` した後、**呼び出しスレッドでは `join` を待たず即復帰する**（#1214）。
スレッドの回収とハンドル解放は回収専用スレッド（`nf-dir-watch-reaper`）が `join` → 停止イベントの
`CloseHandle` まで見届ける。同期 join のままだと、ワーカーがオープンでブロック中
（ネットワークドライブで数十秒）に張り替えで `Drop` されたとき、UI 停止が「装着」から「旧監視の停止」へ
移るだけになる。停止イベントをワーカー自身に閉じさせないのは、自然終了（監視対象の削除等）で閉じた後の
`Drop` が再利用済みハンドル値へ `SetEvent` する競合があるため。ディレクトリ/IO イベントのハンドルは
従来どおりワーカーが自分で解放する。

この停止は「要求」であって、進行中の処理との同期ではない。ワーカーは**停止要求を観測したら**新規の
監視 I/O を止め、保留中の I/O を `CancelIoEx` で中断して畳む：

- **要求と観測の間に競合した開始処理はあり得る。** 停止要求時にワーカーが `CreateFileW` 内でブロック中
  だったり、リトライ待ちのタイムアウトと競合したりすると、オープンの完了や監視要求の発行が停止観測より
  先に走る。オープン完了直後にも停止を確認して不要な発行を避けているが、これは削減であって保証ではなく、
  発行済みの I/O はループの停止観測 → `CancelIoEx` が畳む。
- **`Drop` は進行中の `on_change` コールバックとも同期しない。** 既に走り出したコールバックが `Drop`
  復帰後に完了し、通知（`AppMessage::FsChanged` 等）が届くことはある（同期 join 時代も post 済み・
  未処理の通知は同様に届いた）。受信側は現在の状態と照合して扱う — presentation は watcher 差し替えで
  旧 `events` バッファごと破棄するため、遅延通知は無害に空振りする。
- **回収スレッドを作れない（資源枯渇）場合は停止イベント 1 個のリークを許容する。** ワーカーは停止
  イベント発火済みなので自力でディレクトリ/IO ハンドルを解放して終わる。ここで同期 join に倒すと
  上記の UI 停止が戻るため、リークのほうを選んでいる。

> [!NOTE]
> 監視対象ディレクトリ自身が削除/リネームされて `GetOverlappedResult` がエラーを返した場合、監視スレッドは
> I/O を再発行せずループを抜ける。再発行すると即時エラー完了で `stop_event` が飢餓状態になり、`Overflow` を
> 蓄積し続けるタイトループ（回収スレッドの `join()` も永久ブロック）に陥るため（#572）。自身の削除/リネームは
> [親ディレクトリ監視と存在確認タイマー](#3-ライフサイクルと張り替え)が検知する。

### 2.5 arming の観測点

`new()` はワーカースレッドを起こした時点で復帰するため、復帰直後に起こした変更は
`ReadDirectoryChangesW` の発行前に落ちて取りこぼされる。この「監視が張られるまでの窓」を待ちで
閉じるのが `wait_until_armed(timeout)` で、ワーカーは初回発行の成否を `Mutex<Option<bool>>` +
`Condvar` へ一度だけ publish し、待ち側を起こす（#1155）。

- 発行成功で `true`。以後に起こした変更は検知対象になる。
- ハンドルのオープンの**初回試行**の失敗・`io_event` 生成失敗・発行失敗でも必ず `false` を publish する。
  監視が立ち上がらなかったとき待ち側がタイムアウト満了まで固まらないため。
- 再発行（2 回目以降のループ）では既に確定済みなので何もしない。
- 確定した結果は覆らない。`false` 確定後に[オープンのリトライ](#23-ハンドルのオープンとリトライ)で
  監視が立ち上がることはあり、その回復は外からはイベントが届き始めることとして現れる。

> [!NOTE]
> 現在の利用先はファイル監視のテストのみ（`directory_watcher.rs` の #572 スモークテスト・#1214 の
> 非同期性/リトライ回復テストと、`local_filesystem/tests.rs` の `as_watchable()` 経路 end-to-end）。
> 以前は固定 200ms sleep で発行完了を仮定しており、高負荷時に #572 スモークは「検証条件が成立しない
> まま緑」、end-to-end は「作成イベントを取りこぼして赤」になっていた（#1155）。

---

## 3. ライフサイクルと張り替え

ナビゲーション時の張り替えは `window_state/dir_watcher_controller.rs` の
`DirWatcherController::reattach_watcher()` が担う（#889 のコントローラー分割前は `PaneController` にあった）:

- `fs.as_watchable()` 経由で新しいパスへ監視を付け替える（旧監視は `None` 代入で自動 `Drop`）
- **監視したいパスを [5. チューニング](#5-チューニング一時停止デバウンス閾値除外) で先に
  潰す。** 一時停止中・除外パターン該当・項目数が閾値以上なら `None` に倒れ、非ローカル表示と
  同じ経路で監視が外れる。潰すのは次の同一パスガードの**手前**で、既に張ってある監視も方針が
  変わった時点で落ちる
- 同一パスへの遷移では張り替えをスキップして無駄を避ける
- 非ローカルパス（クラウド等）、および疑似 Physical パス（`onedrive-root://` 等、`is_absolute()==false`）では
  監視を解除する。これらの自己削除は
  [監視を持たない FS の自己削除](#411-監視を持たない-fs-の自己削除1310)が別経路で拾う
- 表示フォルダー**自身**の削除/リネームは自分の監視では報告できないため、親ディレクトリにも監視を張る
  （#552、`events = None` で「変化あり」通知のみ）。この通知は `handle_self_deletion()` による存在確認の
  きっかけとして働く（差分適用がドレインするのは self-watcher 側の `events` 列だけで、親の通知そのものが
  フル再列挙を起こすわけではない）。親が無いドライブルート等では親監視なしへフォールバックする
- ペイン追加/削除時は `reattach_all_watchers()` が全ペインの監視先を index に対応させ直す

> [!NOTE]
> リストビューの単一フォルダー監視に加え、ツリービューは展開中の各ノードごとに非再帰監視を張る
> （`tree_controller.rs` の `reconcile_tree_watchers()`）。対象は「可視ツリー上にあり、かつ展開中」の
> 実ローカルディレクトリで、折りたたみ・別ルート移動で不要になった監視は `Drop` で停止する。

---

## 4. 変更検知から UI 更新まで

### 4.1 通知経路

全 `WM_APP` 通知は型付き `AppMessage` + 単一ディスパッチ `WM_APP_DISPATCH` へ集約されている（#685）。
監視もこの経路に乗る。

```text
監視ワーカースレッド（infrastructure）
  ReadDirectoryChangesW で変更検知
  → FsEvent に正規化（rename ペアリング込み）
  → events バッファ（Arc<Mutex<Vec<FsEvent>>>）に push
  → 150ms のデバウンス窓が満了したら on_change() を 1 回呼ぶ

on_change クロージャ（presentation: dir_watcher_controller.rs で生成）
  → post_app_message(hwnd, AppMessage::FsChanged { pane_index })
     ※ HWND は Send でないため isize でキャプチャして復元する

UI スレッド（main_window/app_messages.rs の handle）
  AppMessage::FsChanged { pane_index } を受信
  → DirWatcherController::handle_self_deletion(...)  # 表示フォルダー自身の消失を確認
  → 消えていなければ DirWatcherController::apply_fs_events(state, hwnd, pane_index)
     # イベントをドレインし、stat が要る名前を背景スレッドへ渡すところまで

背景スレッド（nf-fs-event-stat）
  → fs_event_stat::collect() でバッチまとめて get_item
  → post_app_message(hwnd, AppMessage::FsEventsStatted { ... })

UI スレッド
  AppMessage::FsEventsStatted を受信
  → DirWatcherController::handle_fs_events_statted(...)  # 差分適用（判定ロジックはここ）
```

大量の変更（一括コピー/削除など）はデバウンス（既定 150ms・設定で変更可、#1375）で 1 回の通知に
まとめる。デバウンスは監視スレッド側のみに集約されている。

ツリービューの監視は同じ仕組みで `AppMessage::TreeFsChanged` を post し、`TreeController::handle_tree_fs_change()`
が受ける。

なお、親より上の階層が丸ごと削除された場合は監視自体が届かないため、存在確認タイマー（`WM_TIMER`）からも
`DirWatcherController::check_panes_self_deletion()` を定期実行し、表示中フォルダーが消えていれば最寄りの
存在する祖先へフォールバックナビする（#552）。

### 4.1.1 監視を持たない FS の自己削除（#1310）

クラウド（SharePoint / OneDrive / Google Drive / Dropbox / Box）と接続型 FS（SFTP / FTP / WebDAV）、
アーカイブには監視が無く、上の 2 経路——親ディレクトリ監視も存在確認タイマーも——が働かない。
**判定と祖先探索は同じ経路（`AppMessage::FolderExistenceProbed`）を通し、起こし方だけを変えている。**

| | ローカル | 監視を持たない FS |
| --- | --- | --- |
| 判定手段 | `path_presence()`（`GetFileAttributesW`） | `FileSystem::get_item()` の失敗を `presence_from_app_error()` で振り分け |
| 起こす場所 | 1 秒周期の `WM_TIMER` | 列挙完了（`handle_list_dir_complete`）— 再列挙 (`Replace`) の成功時と、表示中パスの列挙が「確かに無い」で失敗したとき |
| 「確かに無い」 | `ERROR_FILE_NOT_FOUND` / `ERROR_PATH_NOT_FOUND` / `ERROR_INVALID_NAME` / `ERROR_INVALID_DRIVE` | `AppError::PathNotFound`（各 FS が HTTP 404 や `NoSuchFile` から落とす） |

起こし方は FS の種類で分けているが、**右列の引き金（列挙の失敗が「確かに無い」だったとき）自体は FS で
ゲートしていない**。ローカル FS も `AppError::PathNotFound` を返すようになったので（#1673。それ以前は
HRESULT の比較を誤っていて `AppError::Io` ＝ `Unknown` にしか落ちず、この引き金は事実上ローカルでは
引かれなかった）、上の `handle_self_deletion` が畳まなかった場合はローカルでもここへ来る。祖先探索が
ドライブルート（`C:\`）に達すると `FindFirstFileW` はルートを検索できず `Unknown` になるので、そこで
打ち切られる——ルートを `Missing` と読んで通り過ぎないよう、ローカル FS の `get_item` は
`path.exists()` が真なら `PathNotFound` を名乗らない。

周期タイマーに載せないのは、判定 1 回がサービスへの往復になるため。ペインの数だけ毎秒 API を叩くことに
なり、クォータとレート制限を焼く。逆に列挙完了で起こせば、ファイル操作の完了（`refresh_ui_after_op` →
全ペイン再列挙）と F5 が拾われ、通常のナビゲーション（`Push`/`Back`/`Forward`）では往復が増えない。

- **列挙の成功は「フォルダーが健在」の証明にならない。** Google Drive の列挙は `'{id}' in parents` という
  クエリなので、**消えた親 ID でも 200 + 空リスト**が返る。削除済みフォルダーが「空のフォルダー」として
  居座るのが Issue #1310 の実機症状で、判定には項目自身のメタデータ取得が要る。
- **判定不能では動かさない。** 認証切れ・通信断は `PathPresence::Unknown` ＝在る側。祖先を遡る途中で
  `Unknown` に当たった場合も、そこで打ち切って何もしない（一時的な障害で階層を駆け上がらない）。
- **祖先探索はサービスのルートで止まる。** ルート（`gdrive://root` 等）とセクション見出し（`cloud://`）は
  config とデバイス列挙から決まるので確かめずに行き先にする。フラット ID 系（Google Drive / Box）でも
  階層は `VirtualPath` の `segments` が持っているため、パスから祖先を導ける。
- 判定・祖先探索とも背景スレッド（`nf-folder-exists`）で走り、結果を受けた UI スレッドが確認中に
  ペインが移動していないか canonical URL で照合してからフォールバックする。
- **起こせなかった要求は落とさない。** 引換券（`folder_existence`）は `pane_index` だけをキーに
  しているため、確認中に同じペインでタブが切り替わると、切替先の `Replace` 列挙（`switch_tab` が
  `refresh_pane` を投入する）が確認を起こせない。周期タイマーを持つローカルは次の 1 秒で拾い直せる
  が、監視を持たない FS には次の機会が無く**その場所は二度と確かめられない**。弾かれた要求は
  `mark_pending` で覚えておき、引換券が空く唯一の UI スレッド地点（`handle_existence_probed`）で
  拾い直す。今の場所を確かめた結果が届いたときは印を落とすだけにして、確認済みの場所へ無駄な
  往復を投げない。

### 4.2 差分適用

`apply_fs_events()`（`dir_watcher_controller.rs`）は溜まった `FsEvent` をドレインし、種別ごとに `ListDiff` へ
変換してリストモデル（一覧の唯一の保持先, #625）と `roles_updater` に適用する:

| FsEvent | 処理 |
| --- | --- |
| `Added(name)` | stat 結果から `ListDiff::Insert` |
| `Removed(name)` | `ListDiff::Remove`（stat 不要） |
| `Modified(name)` | stat 結果から `ListDiff::Update` |
| `Renamed { old, new }` | 新名の stat 結果から `ListDiff::Rename` |
| `Overflow` | 情報欠落のためフォルダーをフル再列挙してフォールバック（stat 不要） |

新規に可視となったアイテムにはロール（アイコン等）解決ジョブを投入する。stat 失敗や監視先とアクティブタブの
不一致もフル再列挙へフォールバックする。フォールバック時、フォーカス中アイテムがそのバッチでリネームされて
いれば新名を渡して選択を追従させる（#546）。

列挙ジョブが進行中（in-flight）の場合は、イベントを**ドレインせず監視バッファに残したまま**適用を見送る
（#533）。ストリーミング中のモデルは未ソートで、ソート済みを前提とする差分適用が不変条件を破るため。列挙完了時
（`handle_list_dir_complete`）に本関数が再度呼ばれ、保留分が取りこぼしなく反映される。

### 4.3 per-item stat は背景スレッドで（#1206）

`FsEvent` は基底名しか運ばないため、差分を組むには 1 件ごとに `get_item` が要る（一覧はソートキーになる
サイズ/更新日時、ツリーは「ディレクトリか」）。この `get_item` はローカル FS では `FindFirstFileW` で、
マップネットワークドライブでは実測 **12〜20 秒**ブロックする（通常 0.1〜0.3ms）。同一ループ内で直後に呼んだ
`std::fs::metadata` は 1.9〜2.5ms なので、API 固有ではなく「キャッシュに乗っていない最初のメタデータ往復が
数十秒かかり、先に走った API がコストを丸ごと被る」現象（#1198 の `Path::exists()` と同じ根っこ）。

そこで **UI スレッドはドレインまでで、stat は背景スレッドへ出す**（`window_state/fs_event_stat.rs`）。
判定ロジックそのものは UI スレッドのまま（結果表を引くだけ）なので、フォールバックの条件は変わらない。

- **stat 中はドレインしない。** 待っている間に届いた後続イベントが先に適用されると順序が入れ替わる
  （`Added(a)` の stat 待ちを `Removed(a)` が追い越すと、消えたはずの行が残る）。イベントは監視バッファに
  残したままにし、結果の適用後に改めて処理する。印は一覧がペインごと 1 本・ツリーが 1 本。
- **その印（引換券）は結果メッセージで運び、UI スレッドが差分適用を終えてから落とす。** ワーカー側で
  落とすと、落としてから投函するまでの隙間に UI スレッドが次のバッチの stat を起こせてしまい、そちらが
  先に完了・投函されると結局順序が入れ替わる。引換券は `Drop` で印が下りるので、スレッドを起こせなかった
  ときも投函が失敗したとき（ウィンドウ消滅）も下ろし損ねない。
- **stat が 1 件も要らないバッチ**（削除のみ・ツリーの `Modified` のみなど）はファイルシステムに触らないので
  その場で適用する。
- **結果は照合してから当てる。** 一覧は「別の列挙が進行中でないか」「同じタブか」「同じフォルダーを表示し、
  同じ監視先が張られているか」に加え、**ドレイン時点のモデル世代（`Tab::sort_generation`）が変わっていないか**
  を確認し、食い違えば結果ごと捨てる。ツリーも同じく、親ノードの在否・展開/ロード済みに加えて
  **子ノードの取り付け世代**を照合する。ツリーの世代は**親ディレクトリごと**に持ち
  （`TreeViewState::population_generations`）、落とすのは差し替わった親のバッチだけにする。
  ツリー全体で 1 個にすると、無関係なノードの展開完了で全バッチが道連れになり、ドレイン済みで
  もう watcher に残っていないイベントが失われる（追加の通知が来なければ二度と反映されない）。
  世代の値は**単調なトークン**を配る（`population_clock`）。監視を外れた親のエントリは
  `reconcile_tree_watchers` が落とすので、親ごとに 1 から数え直すと「stat 中に畳む → エントリ消滅
  → 再展開で 1 から」で元の値へ戻り、**まさに検出したかった畳んで再展開のケース**を取り逃がす。
  場所や `view_id` だけでは足りない: 同じタブで `A → B → A` と往復する、同一フォルダーを refresh する、
  ツリーノードを畳んで再展開する — いずれも場所も識別子も元に戻るのに、間に挟まった列挙の結果は
  権威的（stat 後に消えたファイルも織り込み済み）になっている。そこへ古い `FileItem` を当てると
  **存在しない行やノードが復活し、逆に古い `Removed` は生き残っている項目を消す**（PR#1213 レビュー指摘）。
  捨てた分の外部変更は次の通知・再列挙で拾い直す。取りこぼしより捏造/消失のほうが害が大きい。
- **新規作成物のその場編集**（#884）は stat 待ちの間は始めない。差分適用はインライン編集を畳むため、
  列挙完了の時点で始めても遅れて届く差分に踏み潰される。`handle_fs_events_statted` が差分適用の**後**に
  呼び直す。

---

## 5. チューニング（一時停止・デバウンス・閾値・除外）

「いつ監視を張るか」と「どれくらいまとめるか」は、装着の手前で 1 か所に集めて決める（#1375）。判定を
使うのは一覧（`DirWatcherController::reattach_watcher`）とツリー
（`TreeController::desired_tree_watch_paths`）の 2 つだけで、装着の**入口**（ナビゲーション・
タブ切替・ペイン増減・展開/折りたたみ）がいくつあってもガードはこの 2 か所に閉じる
——入口ごとに書くと入口を足すたびに再発する（#1274）。

| | 保持先 | 効く先 |
| --- | --- | --- |
| 一時停止 | `WatchState`（セッション限り・保存しない） | 一覧・親・ツリーの全監視 ＋ 存在確認タイマー |
| デバウンス窓 | `WatchTuning`（`[watch] debounce_ms`） | 監視スレッド（生成時に渡し切り） |
| 項目数の閾値 | `WatchTuning`（`[watch] max_items`） | 一覧のみ |
| 除外パターン | `WatchTuning`（`[watch] excludes`） | 一覧・親・ツリーの全監視 |

- **設定の解決は `application::watch_tuning::WatchTuning` が単独で持つ**（既定値・クランプ・
  除外パターンの正規表現コンパイル）。設定を配るのではなく**解決器を配る**ので、監視を張るたびに
  設定を読み直す経路が生まれない。設定値の入出力は
  [configuration.md 1.14](../specs/operations/configuration.md#114-自動更新watch)。
- **一時停止は存在確認タイマー（#552 / #1198）も止める。** 監視だけ止めてあの確認を回し続けると、
  止めているつもりのペインが**勝手に祖先へ移動する**（確認は消えていれば遷移まで行う）。
  判定は `panes_to_probe` という純粋関数へ分けてある——確認は背景スレッドへ出て即座に終わりうる
  ので、「ワーカーが起きたか」を後から観測するテストは速いマシンでだけ緑になる。
- **再開では取り込み直す。** 張り直すだけでは、停止中に起きた作成/削除はイベントが二度と来ない
  ため一覧もツリーも古いまま残る。全ペインを再列挙し、監視対象と同じツリーノードの子を
  取り直す（`TreeController::reload_watched_nodes`）。
- **停止の“前”に走り出した完了は捨てる。** 停止した瞬間に監視も確認も止まるが、投函済みの
  `FsChanged` はキューに残り、存在確認はネットワークドライブで数十秒かかりうる（#1198 の実測
  47.6s）。着地した結果をそのまま処理すると、**「停止中」と出したあとでペインが祖先へ勝手に
  移動する**。塞ぐのはペインを動かす 2 経路（`handle_self_deletion` /
  `handle_existence_probed`）で、どちらも「捨てて再開時の resync に委ねる」。
  差分適用（`FsEventsStatted` / `TreeFsEventsStatted`）は**既存の現在性チェックで落ちる**——
  一覧は `statted_batch_is_current` が「同じ監視先が張られているか」を見ており停止で外れ、
  ツリーは子取り付け世代が監視と一緒に落ちるため世代照合で外れる（この性質に依存している
  ことはテストで固定してある）。
- **項目数の閾値が効くのは一覧だけ。** ツリーのノードはそのフォルダーの項目数を知らず
  （子として読んだサブフォルダーの数は別物）、数え直すには閾値が避けようとしているディレクトリ
  走査が要る。`WatchTuning::allows` へは「分からない」（`None`）を渡し、**分からないときは張る**
  側へ倒す。
- **判定は同一パスガードの手前で行う。** 後ろに置くと、開いたときは少なかったフォルダーが増え
  続けても監視されたままになる（閾値が効くのは「超えた状態で開き直したとき」だけ、という穴）。
- **設定変更では全監視を落として張り直す。** デバウンス窓は生成時に渡し切り、除外・閾値も装着時に
  しか見ないため、同一パスガードに阻まれて反映されない。

---

## 6. 関連ドキュメント

- [非同期メッセージフロー](async_message_flow.md) — `AppMessage` の集約と単一ディスパッチ（#685）
- [ファイル操作ジョブ](file_operation_jobs.md)
