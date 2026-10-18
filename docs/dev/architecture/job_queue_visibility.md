# ジョブキューの可視化と実行モデルの分割

検討 Issue #1354（ジョブ一覧 UI）と #1475（コピーキューの自動並列化）の結論を記録する。
両者は独立した機能に見えるが、**片方の前提がもう片方**であることが調査で判明したため 1 つの文書にまとめる
（詳細は「#1475 の結論」の節）。

現在の実装そのものは [file_operation_jobs.md](file_operation_jobs.md) を参照。この文書は
**検討と決定の記録**で、#2018〜#2022 と #1475 は実装済み（各節に「完了」「解消」を付けてある）。
「起票時」「当時」と書いた箇所はその時点の実測で、今のコードの説明ではない。
この先に何かを足すときは、ここに残した判断（見送った理由・守る不変条件）に従う。

## 現状の実測

Issue 本文の「Exclusive レーンのキューで順番待ちしているジョブは UI から見えない」は正しいが、
何が足りないかの内訳は本文よりも細かい。着手前に数えた結果を残す。

| 論点 | 実測 |
| --- | --- |
| 待機ジョブの列挙 | **起票時は状態は取れるが API が無かった。** `submit()` は投入時点で registry へ `Queued` を入れ、`run_job` が走り始めて初めて `Running` に変えるので、「いま待っている `JobId` の集合」は当時の registry にも**あった**。無かったのは列挙 API と記述メタデータで、**どちらも #2018 で入れた**（`JobEntry` / `JobManager::list_jobs()`） |
| 待機ジョブの**順序** | **起票時は取れなかった。** Exclusive レーンは `crossbeam_channel::unbounded()` で、待機中のジョブ本体は channel の中にあり、channel は覗くことも要素を抜くこともできなかった（件数だけは `Sender::len()` で取れる）。**並べ替えを見送る理由はここ**であって、列挙ができない理由ではない。**#1475 で待機列は `Dispatcher` が持つ `queue: VecDeque<Pending>` に移り、channel は投入口（`Sender<Submission>`）だけになった**（`job_manager.rs`）。キューは Dispatcher スレッドの私物なので、外から並べ替えるには Dispatcher へ制御メッセージを足す必要がある |
| 待機ジョブのキャンセル | **既にできる。** `submit()` は投入時点でトークンを登録し、`run_job` は `execute()` の前にトークンを見て、立っていれば実行せず `Cancelled` として完了通知を出す。**欠けているのは JobId を名指しする UI だけ**である |
| registry の中身 | 起票時は `HashMap<JobId, JobStatus>` で、状態の 2 値しか持たなかった（**何のジョブで何を対象にしているかを持たない**）。**#2018 で `JobEntry`（状態 / レーン / `op_type` / 投入時刻）へ広げ、`list_jobs()` を生やした。** `job_status()` の本番利用者が存在しない（読者はテストのみ）のは #450 のまま |
| UI 側が持っている材料 | 起票時は `WindowState.ui.pending_op_labels: HashMap<JobId, String>` が**汎用文言だけ**を持ち、2 本のコピーが並んでも見分けられなかった。**#2018 で `OpLabel { operation, target }` へ分けた**（`presentation/windows/window_state/op_label.rs`）。`target` は「`report.txt` ほか 3 件 → `D:\backup`」の形で、動詞ごとの合流点（転送 / 削除 / 単体リネーム / 一括リネーム / 複製）が投入時に組む |
| ラベルの網羅 | 起票時は `current_op_label` を立てる箇所が本番 18 か所で、`CreateDir` / `CreateFile` / 単体 `Rename` / `CreateFromTemplate` / `Compress` / **書庫まるごとの `Extract`** / `Split` / `Join` / `RestoreAllItems`（#1326 のごみ箱を空にする側）には無く、`build_operation_label` の `unwrap_or_default()` で**空文字**になっていた。**#2018 でこの 9 経路へ動詞を足して 27 か所にし、`tests/job_bookkeeping_convergence_test.rs` が集合として固定している**（新しい投入経路をラベル無しで足すと赤くなる）。なお選択項目の復元（`handle_restore_items`）はジョブを起こさず UI スレッドで同期実行するので、そもそも一覧に載らない |
| ラベルが**進捗ダイアログには出ない**操作 | `RestoreAllItemsJob::execute` は `ctx.progress` を 1 度も呼ばない（実体は項目ごとの `IContextMenu` の `undelete` verb で、進捗はシェルが自前の窓 `OperationStatusWindow` に出す）。進捗通知が来ないと `handle_file_op_progress` は `create_progress_dialog` へ入らないので、**「すべて元に戻す」には進捗ダイアログ自体が存在しない**（2026-09-09 実測。1000 件・320MB のごみ箱で 56.6 秒かかる間、`NextFilerMultiFileProgressDialog` は可視・非可視のどちらでも 1 度も現れない）。`progress-operation-restore-all` は `pending_op_labels` には積まれるので、**この文言を実際に見せられるのは #2019 の一覧が入ってから**。同じ理屈で、新規フォルダー / 新規ファイル / テンプレート / 単体リネームは進捗が来る前に終わるため、実機でラベルを目視できない |
| 完了ジョブの履歴 | 起票時は**無かった。** registry は完了通知の直前にエントリを消す（#450。実行中追跡専用という設計判断）。通知履歴（#1411）は `ToastManager::show()` を通ったものだけを控える。**成功した完了はトーストを出さないので載らない。失敗は深刻度が `Notice` / `Recoverable` のときだけトーストとして載る**（`ErrorPresenter::routes_to_toast`。分割・結合の失敗や `AlreadyExists` / `Unsupported` が該当）が、`JobId` を持たず何を対象にした操作かも分からない。**#2020 で `UIState::job_history`（`presentation/components/job_history.rs`）へ入れた**——下の「完了ジョブの履歴」の節 |

### 記帳の合流点は 1 つではなく 3 つだった（#2018 で畳んだ）

`with_job_manager_history` の doc コメントは「**すべてのファイル操作ジョブはここを通す**」と書いていたが、
これは実測で偽だった。`processing_tasks_count += 1`（＝投入を数える行）を数えると 3 か所あった。

| 場所 | 通る操作 | `pending_parent_reloads` |
| --- | --- | --- |
| `FileOperationController::with_job_manager_history` | 通常のファイル操作全般 | 積む |
| `FileOperationController::start_apply_view_props` | ビュー設定のサブツリー適用（#485） | **積まない** |
| `UndoController::finish_submit` | Undo / Redo の実行（#541） | **積まない** |

後ろ 2 つは同じ後始末（カウント・ラベル・ステータスバー更新・ダイアログのラベル再構成）を自前で書き写していた。
**ジョブ一覧はこの 3 か所すべてから材料を受け取れないと、Undo 中とビュー設定適用中だけ一覧から消える**ので、
記述子を足す前にここを 1 本へ畳んだ。これは #1306 が一度踏んだ形（独自に書いた投入経路が
静かに取りこぼす）の再来で、doc コメントだけが「合流点は 1 つ」を守っていた。

**現在の合流点は `FileOperationController::record_job_submission` の 1 つ**で、3 経路はどれもここを呼ぶ。
経路に固有の登録（親リロード / 履歴文脈 / サブツリー適用の収集先 / Undo の pending）は呼び出し元に残して
ある——後ろ 2 つが積まないのが正しい挙動なので、共通部へ寄せてはいけない。

**唯一であることは doc ではなく検査が守る。** `tests/job_bookkeeping_convergence_test.rs` が `syn` の AST で
`processing_tasks_count` への加算と `pending_op_labels.insert` を数え、`record_job_submission` 以外に
現れたら赤くする。走査が全件「対象外」に倒れても緑にならないよう、書き方を並べた見本（陽性対照）と
実ツリーからの収集件数の下限を対で置いてある。

### 「残り N 件」はレーンを跨いで数えていた（#2022 で修正済み）

進捗ダイアログの操作ラベルに付く `progress-remaining-jobs`（「（残り N 件）」）は当初
`processing_tasks_count - 1` で、doc は「Exclusive キューに溜まっている残りジョブ数」と説明していた。
だが `processing_tasks_count` が数えているのは `CompletionRoute` が `Generic` / `GenericNoRefresh` の
ジョブすべてで、**Concurrent レーンの `APPLY_VIEW_PROPS` / `SYNC_SCAN` / `HASH_FILES` / `FIND_DUPLICATES`
が混ざる**。これらは待っておらず既に走っているので、「残り」という言葉が指すものと一致しない。
既存の小さな欠陥として派生 Issue へ分け、#2022 で `list_jobs()` の記述子から
**`lane == Exclusive` かつ `status == Queued`** を数える形へ直した
（`FileOperationController::queued_exclusive_count`）。`processing_tasks_count` はステータスバー用として
そのまま残る。

`status` だけで絞ると別の形で再発する。`submit()` は Concurrent ジョブも `Queued` で registry に入れ、
spawn したスレッドが `run_job` に入ってから `Running` にするが、ラベルの更新
（`record_job_submission` → `refresh_progress_dialog_labels`）はその `submit()` と同期で走る。投入の瞬間の
Concurrent ジョブはまず `Queued` に見え、ラベルは次の投入か完了まで更新されないので、
「（残り 1 件）」が検証の終わりまで出続ける。

同じ隙間は Exclusive の先頭にもある（PR #2048 のレビューで指摘）。レーンが空いているときに投入した
Exclusive ジョブも、ラベルを組む瞬間はまだ `Queued` で、ワーカーが取り出して `Running` を書くのは
その後。そのまま数えると検証（Concurrent）のダイアログへ「（残り 1 件）」が付く。`Running` 遷移で
ラベルを更新する通知経路は足さず、**Exclusive に `Running` が無ければ先頭の 1 件を差し引く**ことで
純関数のまま解いた——何も走っていなければディスパッチャは必ず先頭を起こすので、先頭は待っていない
（#2022 当時はワーカーが単一スレッドで同じことが言えた）。並列実行（`parallel_transfers` 有効、#1475）では
Exclusive にも同時に走るジョブがあるので、走っているジョブがあるときに投入した非競合のジョブも「これから
走る」のに `Queued` で数えてしまう。キーはディスパッチャしか知らず、この純関数では見分けられない——
その分は窓が開いた瞬間に全窓のラベルを引き直す（`handle_file_op_progress`）ことで消える
（`file_operation_controller.rs` の `queued_exclusive_count` の doc）。

## #1354 の結論: 一覧 UI を足す（検討クローズにはしない）

Issue の選択肢 3（「現状の進捗ダイアログで足りる」ならクローズ）は採らない。理由は 2 つある。

1. **キャンセル機構は既に待機ジョブへ届いているのに、その入口だけが無い。** 実装の大半が済んでいて
   UI が欠けているだけ、という状態は「足りている」とは言えない。
2. **Exclusive レーンが直列である以上、待ち行列は必ずできる。** クラウド / リモート FS では
   `CreateDir` や `Rename` すら遅くなり得るという理由で全ファイル操作を直列にしてある（#445）。
   直列化を選んだ設計そのものが、待ち行列の可視化を要求している。

要件は調査 Issue 群（PPx `*job` #1331 / TC BTM #1333 / だいな #1334 / OC Taskmaster #1335 /
DOpus Jobs Bar #1338 / Files #1341）で広く集まっているので、採否を明示する。

### 採るもの

- **実行中ジョブと待機中ジョブの一覧表示**（種別・対象・投入時刻・状態）
- **一覧からの個別キャンセル**（実行中・待機中の双方。機構は既にある）
- **完了ジョブのセッション内履歴**（結果とエラーの見返し。だいなのメッセージ画面が要件の出どころ）。
  registry へ完了状態を戻すのではなく、通知履歴（#1411）と同じ**別のリングバッファ**として持つ——
  #450 の「registry は実行中追跡専用」を崩さずに済み、上限件数の管理も既に前例がある

### 見送るもの

| 要件 | 出どころ | 見送る理由 |
| --- | --- | --- |
| キューの並べ替え | TC BTM | 起票時の理由は「待機列が `crossbeam_channel` である限り実現できない」だった。#1475 で待機列が `Dispatcher` の `VecDeque<Pending>` に移ったため**この理由は成り立たなくなった**。並べ替えは今も実装しておらず、新しい前提での再検討もまだしていない。再検討するときは、順序の入れ替えが下記「キーの予約で解く」の追い越し禁止の規則と整合するかを見る |
| 一時停止 / 再開 | TC BTM / DOpus Jobs Bar | `IFileOperation` に中断の仕組みが無い。止められるのはストリーミング経路（`cross_fs_copy_items`）だけで、**同じ「一時停止」ボタンがローカル同士では効かずクラウド跨ぎでは効く**という割れ方をする。経路によって意味が変わる操作は UI に出さない |
| 手動エントリの追加（`sleep:` 等） | TC BTM | NextFiler にはジョブを外から組み立てる語彙が無く、用途に対して土台が大きすぎる |
| ジョブ開始前の衝突解決の事前指定 | OC Taskmaster | 独立した機能で、既に受け皿がある（#1352 の検討から分離した #2017「転送ごとの衝突方針指定」）。ここでは扱わない |

常駐バー（DOpus Jobs Bar）・ステータスセンター（Files）といった**常設導線**は、要件としては妥当だが
レイアウト改修（[layout.md](../specs/ui/layout.md)）を伴うので、まず一覧そのものを作ってから別途判断する。
最初の導線は「ツール」メニューとコマンドパレットで、通知履歴（#1411）の隣に置く。

## 器はモードレスにする

**ジョブ一覧はモードレスウィンドウとして作る。** モーダル（`DialogHelper::run_modal_loop`）にしてはならない。

理由は借用である。一覧は開いている間じゅうジョブの進捗・完了を反映し続ける必要があり、それは
`AppMessage` を処理し続けるということで、モーダルループの中で `wnd_proc` へ再入することを意味する。
これは #1940 / #1942 / #1957 が閉じたばかりの
「モーダルループを跨ぐ `&mut WindowState`」の族そのもので、`dispatch_commands!` が渡す `&mut WindowState`
が生きたまま再入した `wnd_proc` が `GWLP_USERDATA` から別の `&mut` を作る。行を所有値へ写しても
外側の可変参照は生きたままなので写しでは閉じない。

前例は既にある。

- **進捗ダイアログはモードレス**（`WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER`、`run_modal_loop`
  を通らない）。UI スレッドが `set_progress` / `set_operation_label` を直接叩いて更新している。
  ジョブ一覧はこの器をそのまま踏襲できる
- **通知履歴はモーダル**（`run_modal_loop`）。あちらは開いた時点のスナップショットを見せるだけで
  ライブ更新が要らないから成立している。**一覧のほうを同じ形で作ると成立しない**

実装で決まったこと（#2019）:

- **更新の駆動はタイマー 1 本にした。** `Queued → Running` の遷移はワーカースレッド
  （`JobManager::run_job` の `set_status`）で起き、**UI へ通知されない**。投入と完了にフックを足しても
  この遷移だけは拾えずタイマーが要るので、駆動を 2 本に増やさず 400ms のタイマーだけにしてある。
  中身が前回と同じなら ListView を一切触らないので、何も起きていない間に選択が飛ばない
- **内部の読み取りジョブは一覧に出さない。** `list_jobs()` は未完了ジョブを全部返すので
  `LIST_DIR` / `TREE_EXPAND` / `ROLE_RESOLVE` / `SORT` / `PREVIEW` まで含まれる。絞り込みは
  `completion_route(op_type) != Dedicated` だけで決め、**op 種別を列挙しない**——列挙すると
  次に足される op がどちらの分類にも入らないまま黙って落ちる
- **状態の列は 3 値。** 「待機中 / 実行中」に加えて「中止しています」を出す。`request_cancel`
  はトークンを立てるだけで registry を変えず、**待機中のジョブはワーカーが取り出すまで
  `Queued` のまま**なので、`JobStatus` だけで描くと中止を押しても行が何も変わらない
  ——先頭で 1 時間の転送が走っていれば 1 時間そのままで、**押しても何も起きないボタン**に
  見える（#1183 と同じ壊れ方。2026-09-09 の実機検証で実際にそう見えた）。旗は
  `JobDescriptor::cancel_requested`（`list_jobs()` がトークンから読む）
- **モードレスの窓はダイアログのキー操作を自分では受け取れない。** `Tab` の巡回も `Esc` の
  取り消しも `IsDialogMessageW` が作る動きで、主窓のメッセージループはそれを呼んでいない
  （進捗ダイアログで両方効かないのはこのため）。メッセージループは `ui_thread.rs` の
  `run_message_loop`（#798。`MainWindow::run` ではない）で、そこから「宛先が一覧とその子の
  ときだけ `IsDialogMessageW` へ通す」前処理（`job_list_dialog::pretranslate`。完了時アクションの
  カウントダウン窓 #1460 の `finish_action_countdown_dialog::pretranslate` も同じ形）を呼んでいる。
  `IsDialogMessageW` を実際に呼ぶのは各ダイアログモジュールのその関数と、モーダルの
  `DialogHelper::run_modal_loop` で、ループ本体は呼ばない

## 記述子はどこに置くか

一覧に出す 1 行は 2 種類の材料でできている。置き場所を分ける。

**この節は #2018 で実装済み。** 置き場所の判断は次のとおりで、そのまま入っている。

| 材料 | 持ち主 | 理由 |
| --- | --- | --- |
| `JobId` / `JobStatus` / `JobLane` / `op_type` / 投入時刻 | **`JobManager`**（registry の値を `JobEntry` へ広げ `list_jobs()` を生やした） | **待機中か実行中かを知っているのは JobManager だけ。** UI 側の `processing_tasks_count` はレーンも状態も区別しない |
| 表示文言（「コピー中: `report.txt` ほか 3 件 → `D:\backup`」） | **UI 側**（`OpLabel { operation, target }`。`op_label.rs`） | application 層に i18n（`fl!`）を持ち込まない。対象の要約は投入時にしか分からない材料で、`current_op_label` と同じ性質を持つ |

`JobManager` 側へ表示文字列を持たせる案は採らなかった。`op_type` は既に `define_file_ops!` が単一ソースとして
宣言しており（`CompletionRoute` と同じ入力）、UI は `op_type` から文言を引ける。
逆に UI 側だけで完結させる案も採らない——待機中と実行中を区別できないので、一覧の主目的が満たせない。

**対象の要約は動詞ごとの合流点で組む。** `submit_confirmed_transfer` / `submit_delete` /
`submit_single_rename` / `submit_batch_rename` / `submit_duplicate` の 5 か所で、既に立っているラベルへ
後から `target` を足す形にしてある（タグ追従 #1319 が使っているのと同じ合流点）。動詞を立てる 27 か所
それぞれに配らないのは、`(sources, dest)` を持っているのが合流点の側だから。名前は必ず
`display_safe` を通す（#1987。`fl!` は `set_use_isolating(false)` なので、名前に残った `U+202E` が
続く宛先パスの並びまで反転させる）。

**進捗ダイアログには `target` を出さない。** 操作ラベルは高さ 20px の単一行 STATIC
（`file_progress_dialog.rs` の `OPERATION_LABEL_H`）で、長い要約を流すと切れる。`build_operation_label` は
`operation` ＋ 残り件数だけを組む。`target` を読むのは #2019 の一覧。

## 完了ジョブの履歴（#2020）

一覧の下段に「完了」の区画がある。材料は `UIState::job_history`
（`presentation/components/job_history.rs` の `JobHistory`）で、**registry へ完了状態を戻していない**
——#450 の「registry は実行中追跡専用」はそのまま。決めたことは 4 つ。

| 論点 | 決めたこと | 理由 |
| --- | --- | --- |
| 記録点 | `FileOperationController::handle_file_op_complete` の 1 か所。`Dedicated` の早期 return の**後**で、`pending_op_labels.remove(&job_id)` が返す `OpLabel` をそのまま使う | 完了通知の本番配送先はここ 1 つ（`app_messages.rs` の `FileOpComplete` の腕）。`notify_complete` を呼ぶのも `run_job` の 2 行だけ。絞り込みが一覧（`job_list::is_user_visible`）と同じ集合になるので、一覧に出たものだけが履歴へ載る |
| 上限と永続化 | 直近 **100 件**・セッション内のみ | 通知履歴の 50 件に対し、新規フォルダー / 単体リネームも 1 件ずつ載るので倍。1 件は数百バイトで上限を上げる費用は無い。永続ログは #1449 で別に持った（下の「永続操作ログ（#1449）」の節）。この履歴は画面の見返し用のまま |
| 結末の値 | **成功 / 一部未転送 / 失敗 / 中止**の 4 値（`JobOutcome`）。`Ok` かつ `transfer_report` が `Some` なら「一部未転送」 | `Ok` の中に「方針どおりスキップした項目がある転送」が混ざる（#1904）。成功と同じ顔で並べると、スキップされたことを後から知る手段がまた無くなる |
| `TransferReport` の扱い | 詳細に**要約して残す**（`名前 [出所]: 理由 (詳細)` を 1 行ずつ、200 件で打ち切って「ほか N 件」）。再試行は既存の転送レポートダイアログの仕事のまま | レポートダイアログはモーダルで閉じたら消える。見返したいのはまさにこの一覧なので本文は残すが、再試行に要る `TransferSource` まで抱えると履歴が転送の器になる。**出所は落とさない**——同名の葉が複数並びうるので、名前だけでは `report.txt: 失敗` が 2 行並んでどちらか分からない（レポートダイアログが「出所」の列を持つのと同じ理由。セルフレビューの指摘）。フラット id 系は `location_of` の規約どおり空 |

**通知履歴との関係は「両方に載せたまま」。** 失敗したジョブは深刻度次第で通知履歴にも載るが、あちらは
「消えたトーストの控え」で `JobId` も対象も持たず、こちらは「何を対象にした操作がどう終わったか」の
記録で成功と中止も載る。目的が違うので片方へ寄せない。

**`submitted_at` は載せない。** registry は `notify_complete` の前にエントリを消すので、完了通知の
時点では投入時刻を引けない。履歴に要るのは「いつ終わったか」なので完了時刻（`Local::now()`）を持つ。

**種別は `op_type` の名詞、対象はラベルから。** 実行中の一覧は投入時のラベル（`progress-operation-copy`
＝「コピー中...」）をそのまま種別に出すが、終わった行に進行形を付けると「コピー中... | 成功」と
読める（実機検証で実際にそう見えた）。履歴の種別は `FileOperationLogic::get_operation_name(op_type)`
（「コピー」「複製」「削除」）で引き、ラベルからは対象の要約だけを引き継ぐ。`get_operation_name` が
検証・同期・重複検索・ビュー設定適用で返していた `progress-operation-*`（進行形）も名詞キー
（`file-verify-title` / `sync-preview-title` / `op-find-duplicates-title` / `op-apply-viewprops-title`）へ
替えた——あの関数はエラーの題名にも使われる名詞の置き場で、進行形は `OpLabel` が別に持つ。Undo / Redo は
op 種別が元の操作と同じなので「取り消し」とは出ない——ラベルの進行形を残す案はこれを守れるが、
毎行に付く進行形のほうが目に付くので採らなかった。

**UI 側で確定した失敗はジョブの結果より優先する。** ビュー設定のサブツリー適用（#485）は走査ジョブが
`Ok` でも UI スレッドの保存が失敗しうる。`result` だけを見ると 1 件も保存されず失敗ダイアログが出た
操作が履歴で「成功」になるので、保存失敗を実効結果として渡す（`outcome_of` が `Result<(), &AppError>`
を受けるのはこのため）。

**運ばれなかった項目の名前と出所は `display_safe` を通す**（#1987）。`UnfinishedItem::name` は未加工の
表示名で、`U+202E` を含むと EDIT の中で後続の理由まで逆順に見え、エラーを確かめる画面で偽装が成立する。

**使用中で失敗した項目の理由は、保持者つきの訳せる文言になる**（#1348）。ローカル転送の失敗は
OS の文言をそのまま出す（`FailureDetail::Raw`）が、Restart Manager が保持者を引けた行だけは
`FailureDetail::Localized`（`transfer-report-detail-in-use`。OS の文言＋「アプリ名 (PID n)」）で運ぶ。

**文言は記録時のロケールで凍る。** 種別・対象・エラー本文はすべて解決済みの文字列（エラー本文は
モーダルが出す `ErrorPresenter::localize` と同じもの）。結末の 4 値だけは `JobOutcome` のまま持ち、
一覧を組むたびに `fl!` で解決する（通知履歴の `ToastKind` と同じ扱い）。

**詳細は読み取り専用の EDIT。** STATIC だとエラー本文を選んでコピーできず、運ばれなかった項目が
数十行あってもスクロールできない。`WM_NOTIFY` は選択変更以外でも届くので、出している本文と同じなら
`WM_SETTEXT` しない——書き直すたびに EDIT の中で選んでいた範囲が消える。

## 永続操作ログ（#1449）

「いつ・何を・どこへ・どう終わったか」をアプリを閉じても残す。材料は完了ジョブ履歴（#2020）と同じ
`CompletedJob` に、ジョブが宣言した対象と出どころ（通常 / 取り消し / やり直し）を足したもの。
画面は「ツール > 操作ログ」とコマンド `operation-log`（別名 `file-log` / `operation-history`）。

| 論点 | 決めたこと | 理由 |
| --- | --- | --- |
| 記録点 | `FileOperationController::handle_file_op_complete` の 1 か所（`record_configured`）。セッション内履歴の `job_history.push` と同じ箇所で、出どころ（`components::operation_log::origin_of`）は `UndoController::handle_completion` が Undo 文脈を消費する**前に**読む。`tests/operation_log_record_point_test.rs` が呼び出しの数を縛る | 完了通知の本番配送先がここ 1 つで、`notify_complete` を呼ぶのも `run_job` の 2 か所（待機中キャンセルの経路と通常の完了）だけ。Undo 文脈を消費した後では「やり直し由来か」が分からなくなる |
| 対象の取り方 | ラベルでなく**ジョブ自身**から取る。`FileJob::log_subjects()` は既定実装の無い必須メソッドで、実体を変えうるジョブは `Some(OperationSubjects)`、読むだけのジョブは `None`。`run_job` がキャンセル判定より前に 1 回だけ取り、`notify_complete(…, subjects)` から `CompletePayload.subjects` に載せる（待機中キャンセルでも載る）。`None` なら記録しない。型は `application/operation_log.rs`（1 件に載せる項目は `MAX_SUBJECT_ITEMS = 1000` まで、超えた分は件数だけ） | ラベル（`OpLabel`）の合流点が持つのは要約だけで項目ごとのパスを持たず、Undo / Redo の投入はラベルの合流点を通らない。必須メソッドにしたのは、新しいジョブを足すときに「記録するか」の判断を省けないようにするため（既定実装を置くと、書き忘れが黙って「記録しない」になる） |
| 保存形式と上限 | exe の隣の `operation_log.jsonl` に **1 行 1 件**で追記（`infrastructure/operation_log_repository.rs`）。解釈できない行は読み飛ばす。件数が `max + max(max/10, 10)` を超えたら新しい `max` 件に書き直す。保持件数は `[file_operations] operation_log_max_entries`（既定 1000、`0` で無効、最大 100000）。書き込み口へは起動時（`main_window_initializer`）と設定の反映時（`app_messages.rs`）に `set_max_entries` で流す。流し込まれるまでの初期値は 0 | 1 行 1 件の追記なら、解釈できない行を読み飛ばすだけで残りを読める。余白（`max/10`、最低 10）を持たせるのは、超えるたびに全体を書き直さないため。初期値を 0 にしたのは、主窓を作らずに完了処理を通すテストが本物のログへ書かないため。設定のエクスポート（`settings_archive::ARCHIVED_FILES`）には含めない——履歴であって設定ではない |
| 書き込みスレッド | 専用スレッド（`OperationLogWriter::global()`）へ投函するだけで、UI スレッドは I/O しない。画面は `snapshot()` で、待ち行列を先に処理してから読む | 完了通知は UI スレッドで処理されるので、そこでファイル I/O をして止めない。`snapshot()` が待ち行列を先に流すので、直前の操作が画面に出ない食い違いが起きない |
| 載らないもの | `JobManager` を通らない操作（シェルの右クリックメニューの動詞、他アプリの操作）、読むだけのジョブ（`log_subjects` が `None`）、`Dedicated` 経路のジョブ（完了通知自体を専用メッセージで運ぶもの） | 記録点は完了通知の合流点なので、そこを通らないものは構造上載らない。足すなら入口ごとに別の記録点が要り、「1 か所」の保証が崩れる |
| 既知の限界 | フラット id 系 FS（Google Drive / Box）ではパス列が id になる（名前はジョブが持つ表示名）。`SyncApplyJob` は同期先のルートを持たないので宛先が空（各項目はフルパスを持つ）。`RenameJob` は改名前の表示名を持たないので名前は新しい名前。複数プロセスが同時に書き直す競合は防いでいない | ジョブが持っていない情報は記録点で作れない（作るために I/O を足すと完了通知が遅れる）。競合は複数プロセスが同時に件数超過を踏む場合に限られるので、この Issue では排他を入れていない |

画面（`presentation/dialogs/operation_log_dialog.rs`、モーダル）は `ModalDialogKind::OperationLog` を投函し、
`app_messages.rs` の `open_operation_log` が開く。検索は列と詳細の全文に当たる（大文字小文字を区別せず、
空白区切りは AND）。詳細は宛先とフルパス（改名は「前 → 後」）とエラー本文で、表示する名前は
`display_safe` を通す。エクスポートは表示中の行を UTF-8（BOM 付き）のテキストへ書き、保存ダイアログは
`export_list_dialog::choose_save_path` を一覧エクスポートと共有する。

## #1475 の結論: 実行モデルは今は触らず、順序とキーを決める

**#1475 は実装済み**（PR は Issue を参照）。以下は検討時の記録で、実装は
[file_operation_jobs.md](file_operation_jobs.md) の「資源キーと並列化」を参照。前提 3 は
`Win32JobUiDelegate` の門へ排他を移して解消した。

#1475 は「宛先/送信元の物理デバイス・共有単位でキューを分割し、無関係な操作を並列化する」提案である。
調査の結果、**提案そのものは妥当だが、前提が 3 つ未達**であることが分かった（検討時）。3 つは互いに独立で、
どれか 1 つを直しても他は残る。いまは**3 つとも解消済み**——前提 1 は #2021、前提 3 は #1475
（排他を `modal_gate` へ移した、`tests/job_ui_modal_premise_test.rs` で固定）、前提 2（パスから引く新しいキー）は
#1475 の資源キー（`ResourceKey`）で解いた。

### 前提 1: 進捗ダイアログは 1 枚しか出ない（**#2021 で解消**）

起票時、`handle_file_op_progress` は `state.ui.progress_dialog_job` と違う `JobId` の進捗を**捨てて**いた。
コメントは「Exclusive レーンは直列実行のため通常は発生しない、ルーティングの安全策」と書いており、
直列であることを前提にした早期 return だった。

つまり**そのまま並列化すると、2 本目以降の転送は進捗が一切表示されない。** 進み具合も残り時間も出ず、
キャンセルボタンも出ないので止める手段が無い。これが #1475 本文の「進捗 UI（#1354 のジョブ一覧）と
セットで検討する」の実体であり、**#1354 が #1475 の前提**という順序が確定した。

なお、この前提は並列化を待たずに**既に破れていた**。Concurrent レーンで進捗ダイアログを出すジョブ
（`HASH_FILES` / `FIND_DUPLICATES` / `SYNC_SCAN` / `APPLY_VIEW_PROPS`）がコピーと同時に走ると、
後から来た側の進捗は早期 return で捨てられ、窓が一度も出なかった。

#2021 で採ったのは**進捗ダイアログを複数出す**ほう（一覧の行に進捗バーを持たせる案は、ジョブ一覧が
開いていないと 2 本目が見えず、キャンセルの導線まで一覧依存になるので採らなかった）。器は
`UIState.progress_dialogs: HashMap<JobId, ProgressDialogEntry>` で、表示済みフラグ・速度推定器
（#904）・カスケードの段をジョブごとに持つ。重なりは右下へ 24px × 段ずらすカスケードで解く
（段は空いている最小値。詳細は [progress.md](../specs/ui/dialogs/progress.md)）。
「（残り N 件）」は Exclusive の順番待ち数なので **Exclusive のジョブの窓にだけ**付ける
（`remaining_for`）——Concurrent の検証の窓に付けると #2022 が消した誤読の再来になる。

### 前提 2: FS の同一性では物理デバイスを区別できない

`is_same_filesystem` はインスタンス同一性（`Arc::ptr_eq`）で判定する。そして
**`LocalFileSystem` はアプリ全体で 1 つしか作られない**（`main.rs` で 1 度だけ生成し、
`FileSystemRouter` の `local_fs` として全ペイン・全タブが共有する）。

結果、`C:` と `D:`、さらにネットワークドライブに割り当てた `L:` まで、**すべて「同じ FS」**である。
DOpus の条件（「宛先が同一物理ドライブ」「送信元/宛先が同一のネットワーク共有」）を
FS の同一性で表すことはできない。

したがって並列化の可否を決めるには**パスから引く新しいキー**が要る。設計は次のとおり
（キーをどう使うかは「同じキューへ入れる」では表せない。次節で扱う）。

**キーを求める順序は決まっている。** ネットワークかどうかを先に見る——後述のとおり、割り当て済み
ネットワークドライブはローカルの手順に載せると失敗するためである。

1. **ネットワークか**（`infrastructure::network_path::is_network_path`。ドライブレターは
   `GetDriveTypeW` が `DRIVE_REMOTE` を返すか、UNC は綴りの形。どちらも実 I/O を伴わない）
2. ネットワークなら **UNC へ正規化してから** `\\server\share` を取る
3. ネットワークでなければローカルボリュームとして解く

| 対象 | キー |
| --- | --- |
| UNC（`\\server\share\...`） | `\\server\share`（サーバー名だけでは share ごとの帯域を区別できず、フルパスでは同じ共有が割れる） |
| **割り当て済みネットワークドライブ**（`L:` → `\\server\share`） | **`WNetGetUniversalNameW`（無ければ `WNetGetConnectionW`）で UNC 化してから** `\\server\share` を取る。**ローカルの手順に載せてはいけない**——`GetVolumeNameForVolumeMountPointW` は SMB のボリューム管理に対応せず、`L:\dir` ではボリューム GUID が取れない。ここを実装側のフォールバック任せにすると、`L:\dir` と `\\server\share\dir` が**同じ共有なのに別キー**になって同時実行されるか、ネットワークドライブだけ常にグローバル直列のままになる |
| ローカルの実パス | ボリューム（`GetVolumePathNameW` でマウントポイントへ寄せてから `GetVolumeNameForVolumeMountPointW` のボリューム GUID）。**ドライブレターで代用しない**——`subst`・マウントポイント・ジャンクションで同じ実体が別のレターに見える |
| クラウド / 接続型 FS | FS インスタンス（＝アカウント）。ここは既存の `is_same_filesystem` がそのまま使える |
| アーカイブ内 | 書庫ファイル自身のキー（＝その書庫が載っているボリューム）。同一書庫への同時書き込みは直列でなければならない |

**文字列で表すキーは大文字小文字を区別せずに比べる。** `\\SERVER\Share` と `\\server\share` は
同じ共有である。`WNetGetUniversalNameW` は UNC 形式を返すが、**綴りの大小まで正規化する契約は
無い**ので、直接入力された UNC と突き合わせると綴りだけが違うキーができる。素の `String` 等値で
比べると `\\SERVER\Share\a` と `\\server\share\b` が別キーになり、**同じ共有への操作が同時に走る**
——キーを設ける目的そのものが失われる。比較は `infrastructure::path_identity` の
`same_wide`（`CompareStringOrdinal(.., TRUE)`）に委ねる。ボリューム GUID も同じ規則で比べる
（API が返す綴りに依存しないため）。

**そのうえで `HashMap` の鍵にしない。** `CompareStringOrdinal` は等値を答えるだけでハッシュを
与えないので、ハッシュ表の鍵にするには「大小を畳んだ正規形」を別に定義することになり、
*その正規形が `CompareStringOrdinal` と一致するか*という新しい検証対象が増える（畳み方は
ASCII の大文字化と一般には一致しない）。**保持中のキーは同時実行ジョブの数だけしか無い**ので、
`Vec` に持って `same_wide` で線形に比べれば足りる。等値の判定を 1 つに保てる。

検査には**大小だけが違う別名**（`\\SERVER\Share` と `\\server\share`、`C:\X` と `c:\x`）を
必ず入れる。この規則は入れ忘れても通常のケースでは一切症状が出ず、綴りが混ざったときにだけ
静かに同時実行になる。

**解決に失敗したら安全側へ倒す。** キーを決められなかったパスには「他のあらゆるキーと競合する」
特別なキーを与える（＝そのジョブが走っている間は他のどのジョブも走らない）。空のキーや
パス文字列そのものを代用してはならない——**同じ実体を別キーと誤認する側**へ倒れると、同一デバイス
への同時書き込みが起きる。並列化は最適化であって、失敗したときに諦めるべきは速度のほうである。

なお検討時は `WNetGetUniversalNameW` / `WNetGetConnectionW` をコードベースのどこでも使っていなかった
（`is_network_path` は `GetDriveTypeW` だけで判定している）が、**#1475 で導入済み**——
`WNetGetUniversalNameW` は `local_filesystem/resource_key.rs` の UNC 化、`WNetGetConnectionW` は
`network_drive.rs`（`local_filesystem::resource_key` の UNC 化もここを使う）。

### 「同じキューへ入れる」では表せない——キーの予約で解く

キーは**送信元と宛先の両方**について求める。ここで「どちらかが一致するジョブ同士を同じキューへ
入れる」と書きたくなるが、**その定義は成立しない。競合関係が推移的でないためである。**

A（`C:`→`D:`）、B（`D:`→`E:`）、C（`E:`→`F:`）を考える。A と B は競合し、B と C も競合するが、
**A と C は同時に走れる**。B を A 側のキューへ置けば B と C の直列性が壊れ、連結成分をまとめて
1 つのキューにすれば A と C まで不要に直列化されて、並列化という目的そのものを失う。
**ジョブを 1 つのキューへ割り当てるという形では表せない。**

正しい形は**キーの予約**である。

- 各ジョブは自分が触るキーの集合（送信元・宛先。同一なら 1 つ）を宣言する
- ジョブが走り出せるのは、**その集合の全キーが空いているとき**だけ。走り出したら完了まで保持する
- 投入順の待ち行列は 1 本だけ持ち、先頭から見て「全キーが空いている最初のジョブ」を起こす

飢餓は**先頭のキー予約**で防ぐ。先頭のジョブが走り出せないとき、そのジョブのキーを予約済みとして
押さえ、**後ろのジョブがそれらのキーを追い越して取ることを禁じる**。こうしないと、混雑したキーを
待つ大きな転送の脇を、無関係な小さなジョブが延々と追い越し続けられる。予約しても**キーの重ならない
ジョブは通れる**ので、目的の並列化は失われない。

この形なら上の例は素直に動く——A と C は共有キーが無いので同時に走り、B は `D:` と `E:` の両方が
空くまで待つ。

### 前提 3: ジョブ由来モーダルの排他が「レーンが 1 本であること」に依存している（**#1475 で解消**）

`Win32JobUiDelegate`（`presentation/windows/job_ui_delegate.rs`）は、**ワーカースレッドで
モーダルループを回すという意図的な例外**（#1958）であり、その module doc が安全である根拠を
4 点挙げている。そのうちの 1 点がこれである。

> **ジョブ由来のモーダルが 2 枚同時に出ることは無い。** `JobContext::ui` を叩くのは
> `CopyJob` / `MoveJob` / `ExtractJob` / `SyncApplyJob` の 4 つだけで、どれも `lane()` を
> 実装しない＝既定の `JobLane::Exclusive`（単一ワーカーの直列実行）だから

つまり **Exclusive レーンが 1 本であることが、上書き確認ダイアログと書庫パスワードダイアログの
排他そのものになっている。** レーンを分割すると、この根拠が消える。

検討時（#1475 着手前）の実測（`grep -rn "ctx\.ui" src/` は 4 件、いずれも `jobs.rs`。**行番号は当時のもの**で、
いまのコードとは一致しない。現在の利用者は下の表の 4 型と「その後の追加」の 2 型の計 6 型＝`tests/job_ui_modal_premise_test.rs` の `DOCUMENTED_USERS`）:

| 行 | 囲っている `impl` | `lane()` |
| --- | --- | --- |
| `jobs.rs:1002` | `impl FileJob for CopyJob` | 未実装（既定＝Exclusive） |
| `jobs.rs:1152` | `impl FileJob for MoveJob` | 未実装 |
| `jobs.rs:1588` | `impl FileJob for ExtractJob` | 未実装 |
| `jobs.rs:2612` | **`impl SyncApplyJob`（inherent impl）** | 未実装 |

当時の `jobs.rs` の `fn lane` は 13 か所で、内訳は `JobLane::Concurrent` を返す 12 型と trait の既定
（当時の `jobs.rs:483`）1 つ。上の 4 型はどれも書いていない。

**並列化したとき何が起きるかは未計測である。** 同じ親（メインウィンドウ）に対して別々の
ワーカースレッドから 2 枚のモーダルが同時に出うる状態になるが、#1973 の
`presentation/dialogs/modal_parent.rs` が持つ「親ごとに押さえているダイアログの集合」は
**入れ子**（内側が閉じたときに親を再有効化してしまう欠陥）を数えるためのもので、
**別スレッド 2 本が同時に同じ親を押さえる場合は測っていない**。`Win32JobUiDelegate` の doc が #1958 で
実機計測しているのも「別スレッドが所有する親を持つダイアログ **1 枚**」までである。

したがってレーン分割は、**ジョブ由来モーダルの排他をレーンから切り離す**こととセットでなければ
ならない。そして**レーン分割を入れる PR は `Win32JobUiDelegate` の module doc を必ず書き換える**
——書き換え忘れると、ワーカースレッドでモーダルループを回す例外の正当化だけが古いまま残る。

**この前提は検査で固定する**（`ctx.ui` を参照する型の集合と、その各型が `lane()` を実装して
いないことを `syn` で固定する。`tests/transfer_convergence_test.rs` と同じ型）。仕様は #1475 の
本文へ要件として書いた——**レーン分割より前に入っていないと意味がない**ためである（分割が前提を
壊した瞬間に赤くするのが目的なので、分割と同じ PR で足しても手遅れになる）。

**書くときは（当時の）`jobs.rs:2612` に注意する**——ここは `impl FileJob for SyncApplyJob` の**外**にある
inherent な `impl SyncApplyJob` なので、`impl FileJob` のブロックだけを見る走査器では 4 件のうち
これだけ取り逃がす（#1940 の「検査で縛った範囲は走査器が見えている範囲でしかない」と同じ形）。

**解消のしかた**: 排他を `modal_gate`（`Mutex<()>`）へ移し、`tests/job_ui_modal_premise_test.rs` は
`ctx.ui` を叩く型の集合だけを固定する形にした（`lane()` 未実装の主張は退役）。

**その後の追加**: #1342 の `CreateLinksJob`（リンク作成。宛先の同名衝突をコピーと同じ
`ConflictResolver` で捌く）が 5 つ目の `ctx.ui` 利用者になった。門は 1 インスタンスに 1 つで
全経路を覆うので、型が増えても排他の根拠は変わらない——変わるのは固定している集合だけで、
`Win32JobUiDelegate` の module doc とこの節、検査の `DOCUMENTED_USERS` を同時に揃える。
#1382 の `DiffFetchJob`（差分ツールへ渡すファイルの取得。暗号化書庫の鍵を尋ねる）が 6 つ目。
Concurrent レーンのジョブだが、上のとおり `lane()` は排他の根拠と無関係で、同じ門を通る。

### 自動判定はしない

DOpus が直列化する理由はヘッドシーク競合、つまり **HDD を前提にしている**。SSD / NVMe では
並列のほうが速く、直列化は損になる。

seek penalty 自体は `DeviceIoControl` の `IOCTL_STORAGE_QUERY_PROPERTY` に
`StorageDeviceSeekPenaltyProperty` を渡せば取れる。しかし NAS・仮想ドライブ・USB 経由の外付けでは
値が当てにならず、**「取れなかった」と「penalty 無し」を区別できない**。取れない側へ倒すと
ネットワーク越しの転送が無条件で並列化される。

よって**媒体の自動判別は行わない**。既定は現状どおり直列で、設定で「無関係な宛先どうしを並列にする」
を選べる形にする。速いことが分かっている環境の利用者だけが取れる選択肢にする。

### Undo の制約

`UndoController` は単一の履歴スタックを持ち、**完了通知を受けた順**にレコードを積む（#541）。
並列化すると完了順が投入順と一致しなくなり、`Z` が「直前にやったこと」を取り消すという意味が
崩れる。並列化を入れる際は、履歴が何を「直前」と呼ぶかを先に決める必要がある。
これは #1475 本体の実装 Issue で扱う（キーごとに履歴を分けるのか、投入順で積み直すのか）。

決定: 完了順のまま（理由は [undo_redo.md](undo_redo.md) の「並列実行と『直前』の定義」）。

### 圧縮 / 展開の別レーン化は特殊ケースとして同じ枠に載る

#1354 のコメントで挙がった「大きなアーカイブ処理がキューを長時間占有して他の全ファイル操作が止まる」
（One Commander が内蔵 7zip より外部 7-Zip を推奨する理由と同じ問題）は、独立した論点ではなく
上のキー分割の特殊ケースである。`CompressJob` / `ExtractJob` のキーは「書庫ファイルが載っている
ボリューム」なので、無関係なボリュームへのコピーとは自然に別キューへ分かれる。
**別レーンという概念を新設する必要は無い。**

## 派生 Issue

この検討から次を起票した。並び順は依存関係の順である。

| Issue | 内容 | 前提 |
| --- | --- | --- |
| #2018 | ジョブ記述子と `list_jobs()`（`JobManager` 側の土台）＋ 記帳 3 か所を 1 本へ畳む（**完了**） | — |
| #2019 | ジョブ一覧 UI（モードレス・実行中/待機中の表示・個別キャンセル）（**完了**） | #2018 |
| #2020 | 完了ジョブのセッション内履歴（結果とエラーの見返し）（**完了**） | #2019 |
| #2021 | 複数同時進捗の器（進捗ダイアログ 1 枚固定の解消）（**完了**） | #2019 |
| #2022 | 「残り N 件」がレーンを跨いで数えている件（既存の小さな欠陥）（**完了**） | #2018 |

**宛先キーによるレーン分割（圧縮 / 展開の分離を含む）は新規に起票していない。** #1475 自身を
検討 Issue から実装 Issue へ再スコープしてそのまま使う——この文書がキーの設計と見送る判断
（媒体の自動判別をしない）を確定させたので、#1475 に残るのは実装だけである。

前提は #2021（完了）と、**前提 3（ジョブ由来モーダルの排他をレーンから切り離すこと）**の 2 つ。
どちらも解消済み。
