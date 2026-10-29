# Undo / Redo サブシステム

ファイル操作の取り消し（Undo）・やり直し（Redo）は、**すべての操作を 1 本の統一履歴
（`undo_stack`）に時系列で記録し、そのうち逆操作が定義済みのエントリだけを実際に
取り消し可能にする**という方針で実装されている。これにより、今後 reverse 実装を増やすだけで
Undo 可能範囲を広げられ、スタック構造そのものを作り直す必要がない。

> 注記: このファイルを含む開発用 docs（`docs/dev/` 配下）で `Z` / `Y` と書いているのは、取り消し / やり直しのコマンドの略記である（既定キーではない。#2586 で単押しの `Z` / `Y` の割当は外し、#2587 で `Ctrl+Z` / `Ctrl+Y` を既定にした）。

中核は `src/presentation/windows/window_state/undo_controller.rs`。copy/move/delete のように
「実際に作られた宛先」や「ごみ箱内パス」を完了後に知る必要がある操作は、`JobManager` 側の
`TransferUndoInfo` を完了通知で UI まで運んで履歴を確定する。

関連 Issue: #541（基盤）/ #542（FS 跨ぎ move）/ #543→#576（上書きは Explorer 準拠で非可逆へ回帰）/
#544（部分失敗の手動 Undo）/ #560（copy/move）/ #561（複数段化・堅牢化）/ #563（delete のごみ箱復元）

関連ドキュメント: [ファイル操作ジョブと JobManager](file_operation_jobs.md)（「copy/move の Undo 配線」節）

## レイヤー構成

```text
Presentation  UndoController (undo_controller.rs)
                ├── perform_undo / perform_redo … キー Z / Y・Edit メニューから起動
                ├── register_forward / _forward_transfer / _forward_delete … 前向き操作を pending 登録
                ├── handle_completion … 完了通知を受けてスタック間でレコード移動
                ├── submit_reverse / submit_forward … 逆操作・再適用を JobManager へ投入
                └── UndoState（UIState が 1 つ保持）
                      ├── undo_stack: Vec<HistoryEntry>（record + tag_changes / tag_spans + meta（id・記録時刻, #1463））
                      ├── redo_stack: Vec<HistoryEntry>
                      ├── pending: HashMap<JobId, JobHistoryContext>
                      ├── tag_follow: HashMap<JobId, TagFollowPlan>（完了通知で実績と突き合わせるタグ追従の計画, #1319）
                      ├── selective: Option<SelectiveUndo>（実行中の任意選択 Undo, #1463）
                      └── last_id（最後に振った EntryMeta::id）
                              │ 完了通知（CompletePayload.transfer_undo）で解決
Application   JobManager (job_manager.rs)
                ├── TransferUndoInfo { items, clean, overwrote, move_source_retained, retained_sources, … }（主な枠。網羅は定義を正典とする）
                ├── JobContext.transfer_undo: RefCell<Option<TransferUndoInfo>>
                └── CopyJob / MoveJob / DeleteJob（jobs.rs）
                      └── TransferUndoAccumulator … 実宛先・上書き有無を集約して transfer_undo へ書き出す
```

前向き操作は「投入時に文脈を `pending` 登録 → 完了通知で `undo_stack` へ昇格」という 2 段階で
履歴に乗る。投入時点では実宛先やごみ箱内パスが未確定のため、確定は必ず完了通知側で行う。

## OperationRecord の種別と逆操作

統一履歴の 1 要素は `HistoryEntry` で、`OperationRecord` に、タグの追従（`tag_changes` / `tag_spans`）と
履歴の中での同一性・記録時刻（`meta`、#1463）を添えたもの。`OperationRecord` は 14 種（2026-10 時点）で、
種別ごとに Undo（逆操作）と Redo（再適用）が定義される。

| 種別 | 記録内容 | Undo（逆操作） | Redo（再適用） |
| --- | --- | --- | --- |
| `Rename` | `fs` / `old_path` / `old_name` / `new_path` / `new_name` | `new_path` を `old_name` へ戻す | `old_path` を `new_name` へ |
| `Create` | `fs` / `created` / `name` / `kind`（`CreateKind`） | `created` を削除（ごみ箱送り） | `kind` に応じて元の生成操作を再実行 |
| `Duplicate` | `fs` / `items: Vec<DuplicateRecordItem>`（`item` = 複製元・表示名・生成名・複製先フォルダー `dest_dir`、`created` = 生成物）。複製先は項目ごとに持つ（#2261）ので記録全体の `dest_dir` は無い | 生成物を全件ごみ箱送り | `items` を同じ名前で作り直す |
| `CreateDirs` | `fs` / `parent` / `entries`（親からのセグメント列）/ `created_roots`（新規に作った根）/ `entry_roots`（`entries` と同順の所属する根。#2492）（#1365） | `created_roots`（各項目で最初に新規になった段）だけをごみ箱送り。既存だった中間・葉は消さない | `entries` を同じ `parent` へ `request_create_dirs` で投げ直す（既存の段はスキップ） |
| `CreateFiles` | `fs` / `parent` / `template` / `created`（実際に作ったファイル） | 生成物を全件ごみ箱送り | `created` の名前で同じ `template` から作り直す（採番し直さない。#2678） |
| `Delete` | `fs` / `paths` / `names` / `trash_paths` / `virtual_trash` | `trash_paths`（ごみ箱内パス）へ `restore_items`（undelete）で復元。シェルを持たず `supports_trash_restore` を宣言する FS（Google Drive・OneDrive 個人用・OneDrive 業務用 / SharePoint・Box・Dropbox・MEGA）は `RestoreItemsJob` が `restore_trashed` へ分岐する。`trash_paths` は復元の**鍵**（Google Drive / Box は元の `paths` と同じ ID、OneDrive 個人用は item id、Dropbox はファイルなら file id・フォルダーなら削除前に控えた配下 `dbxtree:...`、MEGA は削除時の正規の連鎖 `/<連鎖>/<ハンドル>`、OneDrive 業務用 / SharePoint は `{id}|{親 id}|{item_path}|{site}|{recycleBin id}`）で、元パスは `RestoreItemsJob.origins`（`paths` と同順）が運ぶ（#2712 / #2713 / #2750 / #2751 / #2756）。`virtual_trash` があれば退避先からコピーで戻す（[仮想ごみ箱](#仮想ごみ箱1434)） | 元 `paths` を再度ごみ箱送り（仮想ごみ箱の対象は再退避） |
| `Shortcut` | `fs` / `items`（`(リンク先, 生成した .lnk)` の対, #590） | 生成した `.lnk` 群をごみ箱送り | `items` から再生成（ローカル宛先限定） |
| `Link` | `fs` / `dest_dir` / `mode` / `items: Vec<LinkRecordItem>`（`target` / `link` / 作成直後に控えた同一性 `identity`）/ `overwritten`（上書きして作ったリンクの名前）（#1342 / #2369 / #2380） | 生成したリンクを、控えと照合してからごみ箱送り。照合できなかった項目は消さずに記録へ残す。上書きして作ったリンク（`overwritten`）は元に戻せないので消さず、件数を Undo 時にトーストで知らせる | `items` の名前で同じ `dest_dir` へ作り直す（`dest_name` に記録した名前を載せる）。`overwritten` は新しい記録へ引き継ぐ（ローカル宛先限定） |
| `Copy` | `src_fs` / `dest_fs` / `dest_dir` / `items`（`(src, dest)` 対）/ `placements`（項目ごとの前向きの配置, #1645 / #1479） | 生成した `dest` 群を宛先 FS のごみ箱へ送る（クラウドはサーバー側のごみ箱, #2781） | `src` 群を `dest_dir` へ同じ配置で再コピー |
| `Move` | 上記に加え `src_parent`（戻し先）・`undo_placements`（降下集約の戻し先階層, #2030 / #2033）・`acl_snapshots`（転送時に調整した項目の調整前のアクセス権, #1476 / #1583）・`verify`（元の移動が出所を消す前に照合したか, #2621） | `dest` 群を `src_parent` へ、降下していれば `undo_placements` の相対階層へ move。`acl_snapshots` があれば戻し転送で着地した項目へ書き戻す（移動は同じオブジェクトの付け替えなので、戻し転送だけでは権限が戻らない） | `src` 群を `dest_dir` へ同じ配置で再 move（照合は元の移動の `verify` に従う。下記） |
| `BatchRename` | `fs` / `undo`（`BatchRenameUndo` = 実行した全リネームの列） | 各項目を `new_path → old_name` へ**逆順**で戻す | `old_path → new_name` を前向き順で再適用 |
| `SetAttributes` | `fs` / `items`（`(path, 旧属性, 新属性)` の列） | 各項目を旧属性へ戻す（mask = 旧 ^ 新、#1464） | 各項目を新属性へ付け直す（同じ mask） |
| `UpdateTimestamps` | `fs` / `items`（`(path, 旧日時, 新日時)` の列） | 各項目を旧日時（変更した種別のみ）へ | 各項目を新日時へ |
| `Opaque` | `op_type` のみ | なし（記録のみ・Undo 不可） | なし |

- **`CreateKind`** は `Create` レコードが「どの前向き操作で生成されたか」を保持し、Redo の再生成に使う。
  Undo はいずれも `created` の削除で共通だが、Redo は分岐する。
  - `Dir { parent }` → `create_dir(parent, name)`
  - `File { parent }` → `create_file(parent, name)`
  - `FromTemplate { parent, template }` → テンプレートから再生成（`create_file` に流すと中身が失われる）

  3 つとも**親を控える**（#1855）。`Dir` だけは `created.parent()` で割り戻していたが、
  名前に区切りを持てる FS（Google Drive は `/` と `\` を許す）ではそれが別の場所になる
  ——`C:\dir` に `a/b` を作った生成物 `C:\dir\a/b` の `parent()` は `C:\dir\a`。
- **`Duplicate`**（#1087 / #1427）は複製を **1 回の操作 = 1 レコード**として記録する。`Create` と
  分けるのは生成物が複数になりうるからで、単一複製の頃は `Create` の `CreateKind::Duplicate` で
  足りていた。件数ぶんの `Create` を積む形にはしない——1 回の操作が `Z` を N 回要求するのは、
  `BatchRename` や一括属性変更が「1 バッチ = 1 操作」を選んだのと同じ理由で不誠実になる。
  複数選択では 1 件ずつ独立に成否が決まるので、確定は完了時に `ForwardDuplicate` 文脈で行い、
  ジョブが報告した「実際に作れた `(複製元, 生成物)`」だけへ絞る（batch rename と同じ扱い）。
  **1 件の内部で中止・失敗して途中まで作られた宛先も「作れた」に含める**（#2066）。帰属は
  **FS が `WritableFileSystem::duplicate_item` の戻り値 `(Option<PathBuf>, Result)` で確定する**
  ——フォルダーの階層再現は FS が作った器の実 id、S3 は 1 件でも運んだ宛先キー、ローカルは
  シェル転送後に残った宛先。「呼ぶ前から在った項目を返さない」責務は FS 側にあり、`DuplicateJob`
  は戻り値をそのまま実績へ積む（PR#2067 レビュー P1）。合成パス（`join_child(dest_dir, new_name)`）
  ＋呼ぶ前後の `exists` 比較は採らない——Google Drive / Box のようなフラット ID の FS では合成
  パスが有効な id でなく `exists` が常に false で解決できず、path 系でも呼ぶ前後の比較は他
  プロセスの同名作成を巻き込む TOCTOU だった。
  例外は**やり直しの部分失敗**で、作り直せた分と残りの 2 レコードに分かれる（#2487。一括
  リネームの #2358 と同じ。下の「スタック間の移動」）。
- **`Opaque`** は「記録はするが現状 Undo できない」操作（圧縮・展開、ファイルの分割・結合 #868、
  チェックサムファイルの作成 #1391、テキストの文字コード変換 #1369、可逆条件を満たさなかった
  copy/move、完全削除、ごみ箱の「すべて元に戻す」#1784）の置き場。これがあることで全操作が履歴に乗り、`Opaque` が先頭にある
  ときの Undo は「何もしない」＝厳密な逆順を保ち、古い可逆操作を飛び越えない。
  **取り返しのつかない操作こそ、飛び越えさせてはいけない側**（#1758）。
- **`SetAttributes` / `UpdateTimestamps`**（#939）は属性/タイムスタンプの一括変更を **1 ダイアログ適用 =
  1 操作**として記録する。旧値は投入前（UI スレッド、属性はキャッシュ済み `FileItem.attributes`、日時は
  `read_timestamps` / `last_modified`）に確定できるので投入時にレコードを組み立てるが、**確定は完了時**に
  `ForwardBulkChange` 文脈で行い、ジョブが報告した「実際に適用できたパス」の subset だけへ絞る
  （batch rename と同じ扱い）。全件をそのまま記録すると、途中キャンセルで適用されなかった項目まで Redo が
  変更してしまい、逆に成功時のみ記録すると、部分失敗で数件だけ変わった状態が履歴に載らず次の Undo が
  「その 1 つ前の操作」を取り消してしまう。逆適用は削除を伴わない絶対値設定なので冪等的で、subset に対して
  安全に適用できる。Undo / Redo の部分失敗も同じ実績で済んだ分と残りへ分ける（#2675。下の「スタック間の移動」）。
- **旧値が欠けた項目を含む `UpdateTimestamps` は可逆にしない**（#1621）。Undo は `old` を絶対値で
  書き戻すので、`new` が `Some` の種別に `old` が無いとその種別は据え置きになり、3 種とも欠ければ
  `update_timestamps(None, None, None)` ＝**成功扱いの no-op**（ローカルは `SetFileTime` に NULL を 3 つ、
  Google Drive は `if let Some(mtime)` に入らず `Ok(())`）。エラーも失敗も出ないまま履歴だけが 1 段進み、
  利用者からは「取り消した」と見えて値は戻らない。旧値が欠ける経路は実在する——`read_timestamps` を
  実装しているのはローカル FS だけなので、`ModifiedOnly` の Google Drive では `item.last_modified` が
  唯一の供給元で、`modifiedTime` を返さない項目では空のまま記録される。ローカルでも `read_timestamps` は
  「取得できない種別のみ `None`」を返す契約なので、作成/アクセス日時で同じ形になりうる。1 件でも欠けたら
  **操作ごと**不可とする（欠けた項目だけ落として部分的に戻すのは、黙って一部を残す点で no-op と同じ
  不誠実）。ツリー入口は対象が 1 件なので、そもそも旧値を取れなければ**操作を始めない**（#1527）。
- **属性側には同じ判定を置かない**（#1621、実測して決めた）。属性ダイアログへ到達できるのは
  `supports_attribute_change()` が真＝ローカル FS（とローカル基底の検索 FS）だけで、`old_attributes` の
  供給元は列挙の `dwFileAttributes`。全属性を落としても `FILE_ATTRIBUTE_NORMAL`（0x80）が立つため
  「空の旧属性」を作れず（`local_filesystem::tests::enumerated_attributes_are_never_zero` で固定）、
  仮に 0 でも `SetFileAttributes(0)` は「全属性クリア」という実変更で黙った no-op にはならない。
  ビット集合に空を表す値が無いということは、欠測を書き戻す形も作れないということ。
- `Move` は同一 FS（ローカル, #560）と FS 跨ぎ（ローカル⇔クラウド双方向・別アカウント間, #542）の
  双方を 1 種別で表す。逆操作の `request_move_items` が `is_same_filesystem` でネイティブ move と
  戻し転送を自動選択する。
- **`BatchRename`**（#935）は一括リネームを **1 バッチ = 1 操作**として記録する。逆操作・再適用は
  `BatchRenameUndo::to_undo_plan()` / `to_redo_plan()` で `RenamePlan` に変換し、前向きと同じ
  `request_batch_rename` へ投入する（専用ジョブを増やさない）。前向きは投入時に
  `plan.applicable()` から「全件成功すればこうなる」リストを `PendingBatchRename` として持ち、
  完了時に**実際に改名できた対**（`TransferUndoInfo`）と突き合わせて成功分だけを確定する。
  進捗ダイアログからキャンセルできる（#935）ため部分完了は通常に起こり得るが、その場合も
  半分改名された状態をそのまま `Z`（Undo）で戻せる。

## 可逆性の判定（`is_undoable`）

レコードが現在 Undo 可能かは `OperationRecord::is_undoable()` が決める。安全側に倒し、
**逆操作が「削除」になる種別は、操作対象 FS がごみ箱能力（`fs.as_shell_actionable()`）を持つ
＝ローカル FS のときのみ可逆**とする。これにより Undo 由来の削除が常にごみ箱送りになり、
クラウド FS の永続削除を Undo 経由で引き起こさない。ただし**逆操作が「復元」である `Delete` だけは**、
シェルのごみ箱に加えて `WritableFileSystem::supports_trash_restore` を宣言した FS
（Google Drive・OneDrive 個人用・OneDrive 業務用 / SharePoint・Box・Dropbox・MEGA。#2712 / #2713 / #2750 / #2751 / #2756）も可逆とする（判定は `undo_controller` の `restores_deleted_items`）。

| 種別 | 可逆条件 |
| --- | --- |
| `Rename` | `fs` がごみ箱能力を持つ（ローカル）**かつ `old_path` の末尾が `String` で表せる**（#2376、下記） |
| `Create` | `fs` がごみ箱能力を持つ（ローカル） |
| `BatchRename` | `undo` が非空（1 件以上改名済み）かつ `fs` がごみ箱能力を持つ**かつ全項目の `old_path` の末尾が `String` で表せる**（#2376） |
| `Duplicate` | `items` が非空（1 件以上作成済み）かつ `fs` がごみ箱能力を持つ（#1427） |
| `CreateDirs` | `created_roots` が非空（新規に作った根がある）かつ `fs` がごみ箱能力を持つ（#1365） |
| `Shortcut` / `Link` | `fs` がごみ箱能力を持つ（ローカル。`Create` と同じ条件。#590 / #1342） |
| `CreateFiles` | `created` が非空かつ `fs` がごみ箱能力を持つ（#2678） |
| `Delete` | `trash_paths` が非空（消えた分を捕捉できた）かつ `fs` がごみ箱能力を持つ（シェルのごみ箱、または `supports_trash_restore`＝Google Drive・OneDrive 個人用・OneDrive 業務用 / SharePoint・Box・Dropbox・MEGA。#2712 / #2713 / #2750 / #2751 / #2756）。**または `virtual_trash` がある**（退避先から戻すのでシェルの能力は要らない。#1434） |
| `Copy` / `Move` | 常に `true`（可逆条件を満たしたときだけ構築されるため。`Copy` の条件は宛先の削除が戻せるごみ箱へ入ること＝`restores_deleted_items`、#2781） |
| `SetAttributes` | `items` が非空。逆適用は変えたビットの書き戻しで削除を伴わないため、ごみ箱能力は不要（#939） |
| `UpdateTimestamps` | `items` が非空**かつ全項目が「変更した種別の旧値」を持つ**（#1621） |
| `Opaque` | 常に `false` |

**元の名前を `String` で表せない改名は可逆にしない**（#2376）。改名 API は名前を `String` で受けるため、
未対サロゲートを含む名前（#1563）へは戻せない。記録の `old_name` は一覧の表示名で U+FFFD に落ちており、
それを `RestoreName`（構文の検証だけ, #2366）で戻すと元の名前ではない別の名前を黙って作る。判定は
`old_name` ではなく実名を失っていない `old_path` で行う。一括は 1 バッチ = 1 操作なので、1 件でも
該当すれば全体を不可にする（`UpdateTimestamps` と同じ扱い）。記録は履歴に残るので、ほかの非可逆
操作と同じく `Z` はそこで止まり（`NotReversible`、古い操作を飛び越えない）、それより前の操作は戻せない。
正確に戻せない名前へ近似で戻すより、止まる方を選んでいる。

`Copy`/`Move`/`Delete` は「レコードを作る時点」で可逆条件を判定し、満たさなければ別物
（`Opaque` または `trash_paths` 空の `Delete`）に倒す。`is_undoable` 側はその結果を読むだけ。

## `clean` フラグの意味

`TransferUndoInfo.clean` は copy/move ジョブが「全項目を完全コピーし、かつ上書きが 1 件も
起きなかったか」を表す。**`clean == true` は可逆 `Copy`/`Move` を記録するための必要条件**で、
これが `false` のジョブは `build_transfer_record` が無条件に `Opaque` へ倒す。`clean` は
`TransferUndoAccumulator`（ワーカー側）が集約し、次のいずれかで `false` になる。

- **上書きが発生した**（`overwrote`）。上書きは Explorer 同様 OS が処理し旧内容が失われるため、
  Undo で復元できない（#576 で「事前退避してアプリで復元」を撤回し OS 任せへ回帰）。
- **部分失敗・スキップ・部分コピー・既存物への着地**（`cross_fs_copy_items` の `ItemOutcome` が
  `Copied` / `Converted` 以外）。
- 複数の src_fs グループに跨る、宛先件数が一致しない、などの捕捉不整合。

出所が複数 FS に跨る転送（横断集約一覧 `pinned://` からの一括操作, #1644）は、`clean` を落とすのに加えて
**投入側が `PendingTransfer::src_fs` に `None` を載せる**。逆操作の出所 FS が 1 つに定まらないため、
代表 1 つを選ぶと逆 move が別 FS のパスをその FS へ投げることになる（#1545 の事故形）。判定は二重だが、
`clean` が「実績としてきれいに終わったか」を表すのに対し、`src_fs: None` は**逆操作の材料そのものを
持たせない**という別の役目を持つ。同じ理由で、合成一覧（`pinned://` / `search://`）からの move は戻し先ディレクトリも `None`
（`selection_src_parent`）——項目ごとに親が違うので 1 つに定まらない。

`clean == true` でも可逆になるとは限らない。`clean` の判定はごみ箱能力を見ないため、宛先の削除が
恒久になる copy（SFTP / FTP / WebDAV / S3 / WPD 宛て）も `clean` が true のままワーカーから返り、その先の
`build_transfer_record` が `Opaque` に倒す。copy の可逆条件は**宛先の削除が戻せるごみ箱へ入ること**
（`restores_deleted_items`：シェルのごみ箱か `supports_trash_restore`）だけで、出所の FS は問わない
（#2781。Undo は宛先を消すだけで出所を要さない）。`supports_permanent_delete` では判定しない——既定の
`false` は「保証できない」で、恒久削除の WPD も `false` を返す。仮想ごみ箱（#1434）にも送らない
（[仮想ごみ箱](#仮想ごみ箱1434)の「Undo の生成物の削除」と同じ理由）。同じアカウントの中のサーバーサイド
コピー（REST / Graph / MEGA の `copy_items_partial`）は実宛先を返さず `items` が空なので、これも `Opaque`。

同じく `clean == true` のまま返る move に、**出所が残った move**（`move_source_retained`。変換して
書き出した項目を含む #1874、または出所の削除で消えなかった）がある。変換は運び残しではないので
`clean` は落ちない（Copy の取り消し＝作った `.docx` を消すことは安全で、`clean` を落とすとそれまで
Undo 対象外になる）。`build_transfer_record` は成功経路でもこれを見て `Opaque` に倒す（#2543）——
見ないと可逆 `Move` が積まれ、Undo が `dest` をまだ在る出所の隣へ戻そうとする。失敗経路の
`build_partial_transfer_record` も同じ規則。残った項目の内訳は `TransferUndoInfo::retained_sources`
が項目ごとに持ち、読み手はタグ追従。

Delete の `clean` は意味が違い、**出所 FS が 1 つか**だけを表す（#1757 / #1764）。取りこぼしを
ここで畳まないのは、削除が**実際に消えた分だけ**を記録する形だから——全件捕捉を条件にすると、
2 件中 1 件がロックで残ったときに消えた側まで復元できなくなる。捕捉できた項目との突き合わせは
`build_delete_record` が `items` に対して行う（下記）。

## 前向き操作の配線（履歴への記録）

投入時に文脈を `pending` 登録し、完了通知で確定する。以下の経路がある。

| 経路 | 投入側 | pending 文脈 | 完了時の確定 |
| --- | --- | --- | --- |
| 可逆な単純操作 | `with_job_manager_recorded(record)` | `Forward(record)` | 成功で `record` をそのまま push |
| 属性/タイムスタンプ一括変更 | `with_job_manager_history` → `register_pending` | `ForwardBulkChange(record)` | `build_bulk_change_record` で**実際に適用できた分だけ**に絞って確定（成否を問わない, #939） |
| copy / move | `submit_transfer` → `register_forward_transfer` | `ForwardTransfer(PendingTransfer)` | `build_transfer_record` で `Copy`/`Move`/`Opaque` を確定 |
| delete | `submit_delete` → `register_forward_delete` | `ForwardDelete(PendingDelete)` | `build_delete_record` で**実際に消えた分だけ**の可逆/非可逆 `Delete` を確定（成否を問わない。出所 FS が複数なら `Opaque`。下記） |
| 完全削除（#862） | `submit_delete(permanent = true)` | 登録しない | 文脈を持たないまま完了するので `Opaque` を積む（下記） |
| 一括リネーム | `submit_batch_rename` → `register_forward_batch_rename` | `ForwardBatchRename(PendingBatchRename)` | `build_batch_rename_record` で**実際に改名できた分だけ**を確定（成否を問わない） |
| 複製（#1427） | `submit_duplicate` → `with_job_manager_history` | `ForwardDuplicate(PendingDuplicate)` | `build_duplicate_record` で**実際に作れた分だけ**を確定（成否を問わない。1 件も無ければ積まない） |
| 新規ファイル作成（#1079） | `handle_create_file`（`operations.rs`） | `ForwardCreateFile(PendingCreateFile)` | 成功時に完了通知の生成パスと突き合わせて `Create` を確定（`build_create_file_record`） |
| 一括フォルダー作成（#1365） | `submit_create_dirs`（`operations.rs`） | `ForwardCreateDirs(PendingCreateDirs)` | `build_create_dirs_record` で**実際に新規に作った根**があれば `CreateDirs` を確定（成否を問わない。部分失敗・キャンセルでも作れた分を 1 バッチとして取り消せる） |
| リンク作成（#1342） | `handle_create_links`（`operations.rs`） | `ForwardLink(PendingLink)` | `build_link_record` で**作れた分だけ**の `Link` を確定（成否を問わない）。上書きして作った分は `Link` から外して名前だけ持ち（`overwritten`）、残りが無ければ `Opaque` を積む（#2380） |
| ファイル一括作成（#2678） | `BulkCreateController::submit` → `with_job_manager_history` | `ForwardCreateFiles(PendingCreateFiles)` | `build_create_files_record` で**実際に作れた分だけ**を確定（成否を問わない。1 件も無ければ積まない） |
| フォルダー同期（#940） | `with_job_manager_history(None)` | 登録しない | 履歴に積まない（下記） |
| ごみ箱の恒久削除 / ごみ箱を空にする（#1600 / #1326） | ジョブを起こさない（同期実行） | なし | 完了通知を通らないので、**呼び出し側が実績を見て**`Opaque` を積む（下記） |
| ごみ箱からの復元（#563 / #1326） | ジョブを起こさない（同期実行） | なし | 恒久削除と同じく**呼び出し側が実績を見て**`Opaque` を積む（#1784。下記） |
| ごみ箱の「すべて元に戻す」（#1326） | `request_restore_all_items` | 登録しない | 文脈を持たないまま完了するので `Opaque` を積む。**ただし条件は `success` ではなく実績**（#1784。下記） |

完全削除（`Shift+Delete` / `Ctrl+D`, #862。`Ctrl+D` は #2585 で `Shift+D` から移した）は `WritableFileSystem::delete_items_permanently`
（ローカル FS は `FOF_ALLOWUNDO` を外す）で実行し、ごみ箱内パスが生まれない。`DeleteJob` が
`TransferUndoInfo` に載せるのは「実体が消えた」という印（`changed_any`）だけで、復元の材料は
持たない。`submit_delete` も `ForwardDelete` を登録しないため、完了通知はどの pending にも
該当せず、`Opaque`（記録のみ・Undo 不可）として履歴に積まれる（#1758）。

**`Opaque` すら積まないという扱いにはしない。** 履歴に何も残さないと、直後の `Z` が完全削除を
飛び越えて**一つ前の無関係な操作**を取り消す——全操作を統一履歴に載せ、逆操作が定義済みのものだけ
Undo 可能にするという #541 の柱に反する。取り消せないことは `Z` を押したときの
「取り消せません」（`toast-undo-not-reversible`）で伝える。

`DELETE_ITEMS` を `is_recordable_mutation` に含めても**二重記録にはならない**。文脈を登録しない
削除ジョブは完全削除だけで、通常削除・Undo/Redo 由来の削除・仮想 move の元削除（#597）は
いずれも pending 文脈を持ち、`apply_completion` が消費するためである。この前提（完全削除だけが
文脈を持たない）は投入側の `submit_delete` を通すテストで固定してある。

### Undo 履歴と永続操作ログ（#1449）

Undo 履歴は「取り消せるものを戻す」ための**セッション内**の台帳で、`Opaque` のように積むだけで戻せない
ものも混ざる。**何が行われたかを後から見返す記録**は別物で、永続操作ログ（`operation_log.jsonl`）が
可逆かどうかに関わらず全部を記録するだけ——Undo / Redo もそのログへ「出どころ」付きで載る。
記録点・対象の取り方・限界は [`job_queue_visibility.md`](job_queue_visibility.md) の
「永続操作ログ（#1449）」の節。

### ジョブを起こさない恒久削除（#1765）

ごみ箱の項目の恒久削除（#1600）と「ごみ箱を空にする」（#1326）は、シェルの API を UI スレッドで
**同期実行**する。シェルの確認ダイアログがモーダルで出ている間は利用者が他の操作をしないため
ジョブへ載せていない（載せると確認ダイアログだけが別スレッドから浮く）。その結果、この 2 つは
完了通知を持たず、記録の規則を持つ `handle_completion` を通らない——`is_recordable_mutation` に
`DELETE_ITEMS` を足した #1758 の修正はここには効かない。

そこで、呼び出し側（`FileOperationController`）が `UndoController::record_forward_opaque` で
直接積む。**積むかどうかは戻り値ではなく実績（`DeleteOutcome::deleted_any`）で決める。**

- **どちらも `Result` からはキャンセルを区別できない。** シェルの確認を「いいえ」で閉じても
  `InvokeCommand` は `Ok` を返し、`SHEmptyRecycleBin` は `S_OK` を返す（いずれも実測）。
  後者について #1326 は `HRESULT_FROM_WIN32(ERROR_CANCELLED)` が返ると記録しているが、
  **Windows 11 の現在のシェルでは返らない**（戻り値で判断した版は、実機でキャンセルしただけで
  `Z` が塞がれた）。返す環境のために分岐自体は残してある。
- 無条件に積むと、**何も起きていない操作で `Z` が塞がれる**（「取り消せません」と言われるのに、
  そもそも何もしていない）。積まなければ #1758 と同じ欠陥が残る。だから実績を測る。
- 実績は**実体で**測る。恒久削除は突き合わせた項目の実体（`$R…`）が消えたかを選択件数ぶん確認
  する（`InvokeCommand` は同期で、返った時点で消えた項目は既に無い。実測）。「ごみ箱を空にする」は
  対象を名指しできないので、**実行前にごみ箱の先頭 1 件を標本として控え**、実行後にそれが消えて
  いるかで決める（元から空なら積まない）。
- 件数を数える形は取らない。`SHQueryRecycleBin` は実測 8170 件で 400ms 前後、名前空間の全件列挙は
  さらに重く、ここは UI スレッドだからである（#1571）。**標本 1 件の列挙は件数に依らず定数コスト**
  （実測 8367 件で初回 32.9ms・以降 0.2ms 未満）。
- `DeleteOutcome` を `Result` と別枠で返すのは、一部の項目がごみ箱で見つからず `Err` になる
  ときでも消えた分の実績を届けるため（#1764 と同じ理由）。

`Opaque` を積む条件を「シェルが成功を返したか」に戻す変更は、キャンセルのテスト
（`a_cancelled_recycle_bin_delete_leaves_the_history_alone` / `emptying_is_measured_by_the_sample_not_by_the_return_value`）
で落ちる。逆に積むのをやめる変更は記録側のテストで落ちる。**門番は投入側**（実際のコマンド経路）
にも置いてある。

### ごみ箱からの復元（#1784）

復元にも 2 つの入口があり、**恒久削除と同じ穴が動詞違いで開いていた**。

- 選択項目の復元（`handle_restore_items`）は `undelete` verb を UI スレッドで同期実行する
  ＝ジョブを起こさないので完了通知を通らない。
- 「すべて元に戻す」（`RestoreAllItemsJob`）はジョブを通るが、`is_recordable_mutation` に
  `RESTORE_ITEMS` が無かった。

どちらも履歴に何も残さないので、復元の直後の `Z` が**一つ前の無関係な操作**を取り消す。

**逆操作は持たせず `Opaque` として積む。** 復元は取り返しがつく（もう一度削除すればよい）が、
逆操作を作るには戻した先＝元の場所が要る。それを取り出す機構は持っていないし、「すべて元に
戻す」の対象は**シェルの列挙結果**なので、逆操作の対象集合そのものを持てない。取り消せない
ことは `Z` の「取り消せません」で伝わる。

**積む条件だけが他の操作と違う。** 大半の操作は `success` を実変更の代理にできる（ジョブが
自分で実体を動かすので、成功は「動かした」を意味する）。復元は代理にできない:

- 「すべて元に戻す」は**空のごみ箱でも実行できる**（`needs_recycle_bin` は選択も件数も見ない。
  #1326 が意図してそうしてある）。1 件も無ければ `failed == 0` で成功する。
- `undelete` は衝突ダイアログをキャンセルされても `Ok` を返す（#1765 で `SHEmptyRecycleBin` /
  `delete` verb について実測したのと同じ形）。

どちらも「何もしていない操作」で `Opaque` が積まれる。`Opaque` は取り消せないので
`perform_undo` が消費せず、**その手前の Undo へ永久に届かなくなる**。そこで判定を
`UndoController::has_mutation_evidence` に集約し、`RESTORE_ITEMS` だけは `changed_any`
（＝実績）だけを見る。逆向き（実際に戻したのに積まない）は実績の側が拾う——部分的にしか
戻らず `Err` で終わった回も記録される（#1764 と同じ規則）。

実績は**実体で**測る。戻った項目はごみ箱から消えるので、`$R` パスの不在がそのまま実績になる
（選択復元は突き合わせた項目、全復元は列挙した項目の実体パスを `undelete` の**前**に控える）。
**1 件でも確かめられた時点で打ち切る**——記録に要るのは「1 件でも戻ったか」だけで、ここは
項目数ぶん回りうる。

**削除の Undo とは二重にならない。** `Z` による復元も同じ `RESTORE_ITEMS` を通るが、投入時に
`Undo` 文脈を持つので `apply_completion` が消費する（#1758 で `DELETE_ITEMS` を足したときと
同じ構図）。前向きでここへ来るのは「すべて元に戻す」だけである。

### 仮想ごみ箱（#1434）

ごみ箱の無い保存先の通常削除は、ローカルの退避フォルダーへの移動になる
（[file_operation_jobs.md](file_operation_jobs.md#delete-jobs-and-the-virtual-trash-1434)）。Undo の材料は
`Delete` レコードの `virtual_trash: Option<VirtualTrashRecord>`——退避先の FS（`local_fs`）と
`(元パス, 退避先のローカルパス)` の列——である。ジョブ実績は `TransferUndoInfo::virtual_trashed` /
`virtual_trash_fs` で運び、`build_delete_record` が `clean`（出所 FS が 1 つ）のときだけレコードへ
載せる。`paths` / `names` はシェルのごみ箱へ入った分と退避した分を合わせた「実際に消えた分」。

- **Undo は退避先から元の親フォルダーへ「コピー」して戻し、戻せた分の退避先を恒久削除する**
  （`RestoreVirtualTrashJob`）。移動にしないのは、FS をまたぐ移動が出所を `delete_items_partial`＝
  シェルのごみ箱送りで消すため。戻した物の複製が OS のごみ箱に溜まり、削除した覚えのない物に見える。
  衝突は確認ダイアログで、無人モードは効かせない（取り消しが 2 度目の破壊にならないように）。
- **同じ削除にシェルのごみ箱へ送った分が混ざっていれば**（固定ドライブと共有を同時に消したとき）、
  同じジョブが `restore_items` も行う。`Z` 1 回で両方が戻る。
- **成功でも記録を分割する**（`split_virtual_delete_undo`）。戻し転送の衝突で［スキップ］した項目は
  成功で返り、退避先に残る。全体を Redo 側へ移すと残りがどの記録からも取り消せなくなるので、
  済んだ分と残りを分け、残りを Undo 側へ戻す。シェル側の `undelete` は項目別の結末を返さないため
  **`restore_items` 自身の成否**で決める（ジョブはそのときだけごみ箱内パスを実績へ載せる。ジョブ
  全体の成否で決めると、戻し転送だけの失敗で戻ったシェル側が「残り」に入る）。判定できないものを
  済みに倒すと、戻っていない項目を次の `Y` が消しにいく。
- **実績は `(着地したパス, 退避先)` で、退避先で引き当てる**。衝突で［両方残す］を選ぶと `a~1.txt`
  のような別名に着地する。元パスで引いて「`a.txt` を戻した」と移すと、やり直し（`Y`）が利用者の
  残した既存の `a.txt` を消しにいく。済んだ項目のやり直しの対象は着地したパスへ付け替える
  （全件済みでも付け替えが要れば `Rewritten`）。
- **投入前確認は退避先で行う**。元の場所は削除済みで不在が正常なので、`targets_present` は
  `virtual_trash` を持つ記録の Undo では退避先（`local_fs`）の存在を見る。期限切れで掃除された
  器は不在になり、記録ごと破棄される。
- **設定を切った後でも戻せる**。退避先の FS をレコードが持ち、取り消す時点の設定
  （`virtual_trash_days = 0` など）からは引かない。
- Redo はもう一度退避する（`request_delete_items_to_virtual_trash`）。方針は今の設定、無効なら
  `VirtualTrashPolicy::for_redo`（退避はするが掃除はしない）。やり直しの時点の設定へ素直に従うと、
  `Z` のあとで仮想ごみ箱を切った利用者の `Y` が**確認なしの恒久削除**になる——元は戻せる削除
  だったのに、やり直しだけが戻せない操作に化ける。上限は設定どおりで、超えれば何も消さずに止まる。

#### 復元画面からの戻し・完全削除（#2714）

- 復元画面（コマンド `open-virtual-trash`）からの戻しは、履歴文脈なしで `RestoreVirtualTrashJob` を投入する。
  `RESTORE_ITEMS` の実変更として `Opaque` が積まれる（元の削除の `Delete` レコードとは結ばない）。
- `DISCARD_VIRTUAL_TRASH`（完全削除）は**記録対象外**。退避は利用者の実体ではなく、積むと直前の削除の
  `Z` を塞ぐ。
- 出所の削除が途中で止まった（`partial`）フォルダーを戻すと**結合**になり、退避側は消さずに残す。
- 復元画面で戻した・消した退避を、同じセッションの `Delete` 記録はまだ指している。戻した後の
  `Z` は手前の `Opaque` で止まるが、［完全に削除］［すべて空にする］は記録に積まないので、
  その後の `Z`（と取り消し履歴からの選択）は退避先が無く戻しジョブのエラーで終わる。データは
  失われない（退避側を消すと決めたのは利用者）。

### 出所 FS が複数にまたがる削除（#1757）

横断集約一覧（`tag://{id}`, #1318）からの削除は、1 回の選択がローカルとクラウドにまたがりうる。
このとき `PendingDelete::fs` は `None` になり（`from_sources` が `single_source_fs` で導く）、
`build_delete_record` は `Opaque { DELETE_ITEMS }` を積む。

`trash_paths` を空にした `Delete` レコードにはしない。`Delete` は Undo（`restore_items`）も
Redo（再削除）も**単一 FS へ投げる**形なので、代表 1 つを載せると Redo が別 FS のパスをその FS へ
投げることになる（#1545 の事故形）。転送側で `PendingTransfer::src_fs` を `Option` にしたのと
同じ扱いで、**逆操作の材料そのものを持たせない**のがここの役目である（#1644）。

記録自体は落とさない——`DELETE_ITEMS` は `is_recordable_mutation` に入っているので、「文脈を
登録しない」で非可逆に倒すと記録ごと履歴から消える（#1758）。

### 失敗した削除も、消えたものがあれば記録する（#1757）

複数 FS にまたがる削除は FS ごとに順に実行するので、**グループ 1 が成功しグループ 2 が失敗する**。
`success` だけを見る形では、実体が消えているのに履歴へ何も載らず、直後の `Z` が一つ前の
無関係な操作を取り消す（#1720 と同じ失敗条件）。

判定は `TransferUndoInfo::changed_any`（ジョブ層が実績から立てる）1 本に乗せる。
消費するのは 2 か所で、通常削除は `apply_completion` の `ForwardDelete` 腕、恒久削除は文脈を
持たない（#1758）ので `handle_completion` の `Opaque` 記録の側。

**「どれが消えたか」は別の枠（`deleted_paths`）が答える**（#1764）。`changed_any` は名指し
できない実変更でも立つので、履歴の絞り込みやタグ追従（`TagFollowPlan::Forget`）の材料には
使えない。恒久削除のタグ追従は、以前はジョブ全体の成功を条件にしていた——それだと部分失敗で
**消えた側のタグが残る**（逆に成功へ賭けて全件落とすと、実体は在るのにタグだけ消える）。

**`items` の件数で「消えたか」を測ってはいけない。** 復元の材料を持たない削除が 2 種類あり
（恒久削除はごみ箱内パスが生まれない／捕捉非対応の FS は成功しても `Ok(Vec::new())` を返す）、
件数で見るとどちらも「何も起きなかった」と読める。`items` は復元の材料、`changed_any` は
実変更の印、と役割を分けてある。

転送の失敗経路が `Opaque` を積まない（古い Undo を塞がない）のと分かれるのは、**削除は
取り返しがつかない側**だから。

### 記録するのは「実際に消えた分」だけ（#1764）

`build_delete_record` は、捕捉できた項目に `paths` / `names` / `trash_paths` を**揃えて絞る**
（`build_duplicate_record` / #1427 と同型）。2 件選んで 1 件がロックで残った削除は、

- 全件を載せると Redo（再削除）が**残った側まで**消しにいく
- 何も載せないと直後の `Z` が**一つ前の無関係な操作**を取り消す
- `trash_paths` だけ空にすると（旧実装）、ごみ箱に入った側も**復元できなくなる**

の 3 つを同時に外す形が「実績分だけ」になる。1 件も消えていない失敗は記録自体を積まない
（`None`）——空のレコードを積むと `Z` が「取り消せません」で 1 段消費し、その手前の操作へ
届かなくなる。

**絞る材料は 2 段ある。** 復元の鍵（`items`）を持てるのはローカル FS だけだが、「どれが
消えたか」（`deleted_paths`）は捕捉非対応の FS でも分かる。鍵が無いことを理由に投入した全件へ
戻すと、クラウドの部分失敗が「全部消した」という記録になる——鍵で絞れないときは同一性で絞り、
それも名指しできないときだけ全件へ戻す。

**材料が無いことは「消えなかった」ではない。** 恒久削除と捕捉非対応の FS は消えても `items` が
空なので、そこで鍵の有無だけを見て実績分へ絞ると成功した削除が空のレコードになる（#1757）。

グループ内での部分失敗も同じ経路で載る。FS 境界の `delete_items` は「`Ok` なら全件」の契約で
グループ内の部分失敗を `Result` では表せないため、ジョブ層は実績同梱の
`delete_items_partial` / `delete_items_permanently_partial` を呼ぶ（`copy_items_partial` /
#1720 と同型）。

ただし完全削除として実行されるのは `supports_permanent_delete` を宣言した FS だけで、宣言していない FS
（OneDrive / SharePoint / Box / Dropbox — 削除がサーバー側のごみ箱行き）では
`delete_paths_inner` が通常削除へ倒すため、従来どおり `ForwardDelete` を登録する。
判定は**選択全体で 1 つ**——1 件でも宣言していない FS が混ざれば全体を通常削除にする（#1757）。
利用者が答える確認は 1 つなので、項目ごとに分けると「元に戻せません」と答えたのに一部だけ戻せる
（あるいはその逆）ことになる。
なお登録はされるが、復元の鍵を持てない FS（Seafile / Nextcloud 系 / pCloud、および控えの取れない
Dropbox のフォルダー・鍵を取れなかった OneDrive 業務用 / SharePoint の削除を含む削除）の `delete_items` は鍵を捕捉できず空 `Vec` を返すため、
確定する `Delete` レコードは `trash_paths` が空＝**Undo 不可**（記録のみ）になる。サーバー側の
ごみ箱から復元できることと、NextFiler の `Z` で戻せることは別物なので混同しないこと。

**Google Drive（#2712）・OneDrive 個人用・OneDrive 業務用 / SharePoint（#2750）・Box・Dropbox（ファイル #2713 / フォルダー #2751）・MEGA（#2756）は例外で、通常削除が `Z` で
戻せる**。ごみ箱送りで**復元の鍵**（`TrashedItem::trash`）が得られるため、`delete_items` は
`TrashedItem{src: 元パス, trash: 鍵}` を返せて `trash_paths` が埋まり、`supports_trash_restore` を
宣言していれば可逆になる。鍵は provider ごとに不透明な値で、履歴の照合（等値比較）と `untrash_one` でしか
使わない。

| サービス | 通常削除 | 鍵 | Undo（`restore_trashed`） |
| --- | --- | --- | --- |
| Google Drive | `PATCH /files/{id}` `{trashed: true}` | 入力パス（ID 不変） | `{trashed: false}` |
| OneDrive 個人用 | `DELETE`（削除前に `GET ?$select=id` で item id を控える） | item id | `POST /me/drive/items/{id}/restore`。元の場所に別の項目がいれば呼ばない |
| OneDrive 業務用 / SharePoint（#2750） | 削除前に `GET` で `sharepointIds`（site）と `webUrl` を控え、**Graph beta** のサイト `recycleBin/items` を同名で一覧（前）→ v1.0 `DELETE` → 一覧し直し（新行が無ければ 300ms 間隔で計 4 回）。増えた 1 件の id を鍵に足す（2 件以上は `deletedFromLocation` が元の親の場所のもので絞る）。site を組めない・beta の一覧が失敗・1 件に定まらないときは**鍵なし＝その削除は Undo 不可**（削除自体は成功） | `{driveItem id}\|{元の親 id}\|{item_path}\|{site}\|{recycleBin id}`（recycleBin の id は削除のたびに新しくなるので、Redo の再削除で鍵が替わり `trash_paths` を更新する） | `POST beta/sites/{site}/recycleBin/items/restore {"ids":[1件]}`（207 の項目別 error はエラー）。呼ぶ前に確かめる——元の場所に別の項目 → `AlreadyExists`（呼ぶと既存が改名される）、同じ id → 既に戻っている、ごみ箱に無い（`$filter=id eq` が空）→ 戻せない（記録から外す）、元の親のパスに元の親が居ない → エラーで記録を残す（呼ぶと同名の別フォルダーの中へ戻る）。**beta は予告なく変わりうる**——変わっても削除は成功し、`Z` が使えないだけ。1 件あたり一覧 2 回ぶん往復が増える |
| Box | `DELETE`（ごみ箱行き） | 入力パス（ID 不変） | `POST /{files\|folders\|web_links}/{id}` |
| Dropbox（ファイル） | `files/delete_v2`（応答の file id を控える） | `id:...` | `list_revisions` の最新 rev で `files/restore`。元のパスに別の項目がいれば呼ばない |
| Dropbox（フォルダー） | 削除の**前に** `list_folder {recursive}` で配下のファイル（相対パス・id・rev）と空のフォルダーを控えてから `files/delete_v2`（削除後は中身を列挙できない）。往復の数が 100 を超えるなら控えない | `dbxtree:{控えの JSON}` | 元の場所に控えに無い id のファイル、または控えと別の相対パスに居る控えの id のファイルを含むフォルダーがあれば呼ばない（PR#2786 P2）。足りないファイルを控えた rev で `files/restore`（409 `in_progress` は呼び直さず戻るまで待つ）し、空のフォルダーを `create_folder_v2` で作る |
| MEGA | `m`（ごみ箱ノードへ） | 削除時の正規の連鎖 `/<連鎖>/<ハンドル>`（ハンドル不変。手前が元の親） | 元の親へ `m`。サーバーに追いつき（`sc`。失敗なら `f` で取り直す）、元の親の同名・親がごみ箱に居るかを確かめてから |

`CloudProvider::trash_one` は `Result<Option<PathBuf>>` を返し、`None` は「消せたが戻す鍵が無い」
（控えの取れない Dropbox のフォルダー）。**消せた全項目が鍵を持つときだけ**材料を載せる——一部だけ載せると
`undo_controller::build_delete_record` が鍵の無い項目を記録から落とし、戻せない項目が履歴から黙って消える。
1 件でも `None` があれば、その削除全体が取り消せない記録になる。`restore_trashed(items: &[TrashedItem], ..)`
の実績（`TrashRestoreOutcome`）は**鍵で**返す。

Undo は `RestoreItemsJob` が `restore_trashed` で**削除の逆順に**戻し（親と子を同じ削除に入れると、同じ順では
親がまだごみ箱に居て子の復元が 404 になり「もう戻せない」へ落ちる。#2713）、Redo は再びごみ箱へ送る。完全削除（`Shift+Delete`）は `DELETE` のままで
従来どおり `Opaque`。取り消しの前にサービスのごみ箱から消された項目は戻せずエラーになるが、
**履歴は塞がない**——`restore_trashed` は項目別の実績（`TrashRestoreOutcome`）を返し、戻せた分は
Redo へ移し、確かに無い分（untrash の 404 等＝`PathNotFound`）は記録から外す（`split_trash_restore_undo`、
`HistoryOutcome::Reduced`）。一時的な失敗・キャンセルで未処理の項目は Undo 側に残して再試行できる。元の場所に同名の項目があって止まった項目（`AlreadyExists`）も同じく Undo 側に残る（名前を変えて再び `Z` できる）。
Redo（再びごみ箱へ）も同じく分ける——送れた項目は Undo 側へ、送れなかった項目は Redo 側に残す
（`split_trash_delete_redo`。全体を Redo へ戻すと、ごみ箱にある項目がどの記録にも載らず、直後の `Z` が
一つ前の無関係な操作を取り消す）。

フォルダー同期（#940）は 1 ジョブ（`SyncApplyJob`）の中でコピーと削除が混在するため、逆操作を
1 つの Undo エントリで表せない（コピーを消して削除を戻す、を 1 手で正しくやる手段が無い）。
`SyncApplyJob` は `TransferUndoInfo` を書かず、投入側も `JobHistoryContext` を登録しないので
履歴には何も積まれない。ミラーの削除はごみ箱経由なので、そこからの復元で戻す。

完了通知は `FileOperationController::handle_*`（`file_operation_controller.rs`）が受け、
`UndoController::handle_completion` → `UndoState::apply_completion_with_tag_spans` がスタックを
更新する（以下の `apply_completion` はこの本体を指す。引数の少ない `apply_completion` は
テスト用の包みで、一括リネームのタグ件数を運ばない）。

- どの pending にも該当せず（`apply_completion` が `false`）成功し、かつ変更系の非可逆操作
  （`is_recordable_mutation`。copy/move/compress/extract、分割 `SPLIT_FILE`・結合 `JOIN_FILES`（#868）、
  `CREATE_CHECKSUM`（#1391）、`CONVERT_TEXT`（#1369）、完全削除 `DELETE_ITEMS`（#1758）、「すべて元に戻す」の
  `RESTORE_ITEMS`（#1784。積む条件だけは実績））なら `record_opaque` で `Opaque` を積む。可逆系
  （create/rename/duplicate、および文脈を持つ通常削除）と #939 の属性/タイムスタンプ一括変更は
  `Forward` 経由で実レコードを記録するためここには含めない（含めると `record_opaque` と二重記録になる）。
- 新規前向き操作が `undo_stack` に積まれると `redo_stack` をクリアする（標準的な undo セマンティクス）。
- **失敗でも実ファイルが変わったとき**（完了済み項目あり／上書き／move 出所残存／途中で失敗した項目が
  宛先に残した物 = `changed_any`, #2633）は履歴の分岐
  破壊を防ぐために対応する。完了済みの可逆な部分集合があれば `build_partial_transfer_record` で
  `Copy`/`Move` を積んで手動 Undo を可能にし（#544・Explorer 準拠で部分結果は保持）、可逆レコードを
  作れない場合でも実変更が残るなら `redo_stack` だけクリアする。途中で失敗した項目（FS 跨ぎの
  `Failed { wrote: true }`）は取り消せる記録（`items`）には載せず、`changed_any` で Redo を捨てるだけに
  する——コピーは宛先に残した物の着地を実績に持たず（`Failed` は `dest` を運ばない）、移動は出所が残るので
  宛先の物を戻すと衝突するため。

### TransferUndoInfo の生成（ワーカー側）

copy/move ジョブは実行中に `TransferUndoAccumulator`（`jobs.rs`）で実宛先と上書き有無を集約する。

- ネイティブ転送（OS / サーバーサイドの `copy_items`/`move_items`）は、`PostCopyItem`/`PostMoveItem`
  の `psinewlycreated`（実宛先）を捕捉し、事前存在スナップショットと突き合わせて上書きを判定し、
  トップレベル項目ごとの `TransferDest` を返す（`add_native`）。実宛先を捕捉できない FS（クラウド等）は
  空 `Vec` を返し、件数不一致から非可逆（`clean = false`）と判定される。
- ストリーミング経路（クラウド等）は `cross_fs_copy_items` の `ItemOutcome` から宛先を得る
  （`add_streaming`）。`Copied` / `Converted` 以外は `clean = false`。
- **宛先の既存物へ着地したトップレベル項目は `Landed`**（#2532）。パス型の宛先は `create_dir` が
  既存で失敗しても合成パスへ続ける（S3 は冪等に成功する）ので、フォルダーの結合が戻り値に現れない。
  `copy_one_item` は作る前に `try_exists` で確かめ、`Ok(false)` 以外（既存・確かめられない）を着地と
  する。トップレベルのファイルを［上書き］したときも同じ。`add_streaming` はこれを実績に載せたうえで
  `overwritten` に積み、`clean = false` / `overwrote = true` にする——ネイティブ転送の
  `TransferDest.overwrote` と同じ扱いで、移動の Undo / Redo の分割（`split_move`）がその項目を
  記録から外す。ID ベースの宛先（`requires_create_before_write`）は同名を新しく作るか作成に失敗する
  ので確かめない。**前向きの FS 跨ぎ移動では、着地が 1 件でもあればジョブ全体が取り消せない**
  （成功は `build_transfer_record` が `Opaque` に、途中失敗は `overwrote` で
  `build_partial_transfer_record` が部分記録を作らない）——ネイティブ転送の結合と同じ扱いで、
  同じジョブの新しく運んだ項目も Undo の対象から外れる。
- 上書きは `TransferDest.overwrote`（ネイティブ）と `ConflictResolver::overwrote()`（ストリーミング）で
  検出する。集約結果を `finish` が `JobContext.transfer_undo` へ書き出し、`notify_complete` →
  `CompletePayload.transfer_undo` として UI へ運ばれる。

delete ジョブも同様に、捕捉できたトップレベル項目の `(元パス, ごみ箱内パス)` を `transfer_undo`
へ載せる。**失敗しても、そこまでに消えた分は載せる**——FS 境界の `delete_items_partial` /
`delete_items_permanently_partial` が実績（`DeleteOutcome`）と結果を分けて返すので、`?` で
抜けても実績が失われない（#1764。`copy_items_partial` / #1720 と同型）。

## FS 跨ぎ move の戻し先（#542）

`Move` の Undo は `dest` 群を **元の場所**（`src_parent`）へ戻す。`src_parent` は投入時の
`source_parent_dir` がアクティブペインの状況から FS 境界形で捕捉する。

- **ListView 選択**: 選択項目は現在ディレクトリの子なので、戻し先は現在ディレクトリ自身。
- **TreeView 選択**: 選択ノード自体が move 対象なので、戻し先はその親
  （`VirtualPath::parent()`）。親が取れない（ルート選択等）場合は現在ディレクトリにフォールバック。

`to_path_buf()` が FS 境界形を返すため、ID ベースの FS（Google Drive の `gdrive://{folder_id}`）でも
親フォルダーを正しく指し、cloud→local 方向の Undo で元の場所へ復元できる。`src.parent()` 由来だと
GD で親を導けず壊れるため、**実ディレクトリを保持する**のがポイント。

FS 跨ぎ move の逆操作は「戻し転送 → 戻せた項目のみ削除」の cross_fs 経路を通り、ごみ箱能力に
依存せず双方向（local⇔cloud）で安全に取り消せる。別アカウント間も `is_same_filesystem == false` で
同じ経路を通る。FS 跨ぎ **copy** の Undo は宛先 FS のごみ箱送りで、宛先が戻せるごみ箱を持つとき
だけ可逆（#2781。上の「`clean` フラグの意味」）。

**降下集約（#1984）を含む move も可逆になった（#2030 / #2033）。** `src_parent` 単独では、階層に
散っていた n 件を戻すと 1 つのフォルダーへ吐き出す誤復元になる。`OperationRecord::Move` はこれとは
別に `undo_placements`（宛先パス → 戻し先の相対階層・元の名前）を持ち、記録側
（`build_transfer_record` / `build_partial_transfer_record`）が `PendingTransfer::descended` と
実績を見て組む。**判断は投入側から記録側へ移った**——`FileOperationController` 側の
`undo_src_dir_for` は削除され、投入側は降下の有無に関わらず `selection_src_parent` をそのまま渡す。

**材料は境界パスの綴りではなく、展開時に FS が返した実名**（#2033）。`expand_descended` は配下へ
降りる過程で「その枝の実名セグメント列」と「ファイルの実名」を持っているので、それを
`TransferUndoInfo::descended_placements`（出所パス → `DescendedPlacement`）としてそのまま運び、
記録側は綴りを一度も読まない。#2030 は実績パスを `strip_prefix` で割って導いていたが、それが
成立するのは**境界パスのセグメントが復号済みの実名である FS だけ**で、次の 2 つが非可逆のまま
残っていた——どちらも実名を運ぶ形にしたことで同じ経路に乗る。

- **フラット id のクラウド**（`gdrive://{id}` / `box://{id}`）… 境界形が末尾の id 単体なので
  親子に包含関係が無く、綴りが割れない。
- **https:// URL のクラウド**（SharePoint / OneDrive / Dropbox）… 割れはするが、割れたセグメントが
  パーセントエンコード済みで**実名ではない**（`Photo Album` は `Photo%20Album`）。これを実名として
  `ensure_dest_subdir` へ渡すと、Graph の `create_dir` は受け取った名前を JSON body へそのまま
  載せるので**その綴りのフォルダーができ、API は成功を返す**——「戻せない」より悪い「別の場所へ
  戻して成功を名乗る」になっていた。

**それでも導けない場合は今までどおり `Opaque`。** 判断は `flatten_descend::origin_of` の 1 か所で、
`DescendedPlacement::origin` が `None` になるのは 2 つ:

- **一覧が所在を載せている**項目（検索 / タグ集約から降りたもの）… 戻し先は「選択項目が並んで
  いた場所」なので、そこからの相対を組む材料が無い。判別は `dest_name` が埋まっていること。
- **1 段の子として解釈できない綴り**（`is_plain_child_name` を満たさない）が混ざっている場合。
  Windows の生成規則（`is_generatable_name`）は課さない——戻し先は出所そのものなので、`a*b.txt`
  のような綴りで置けることは実績が示している。

1 件でも導けなければ転送ごと非可逆へ倒す。半端に導いた場所へ戻すのは、戻さないより悪い。

**器は消えていても戻せる（#2029）。** 降下集約の move は運び終えたあとに空になった出所フォルダーを
消すが、戻し転送の `rel_dir` は `ensure_dest_subdir` が中間フォルダーを作り直すので、記録に器を
載せる必要は無い。ただし **Undo で作り直した器は Redo のあとに残る**——Redo は展開済みのファイル列を
前向きの配置で再移動するだけで、降下（＝器の始末）は通らない。**引き上げ（#1439）も同じ制約**——
Undo は `DescendedPlacement.origin`（器の実名 `rel_dir` と子の実名 `name`）から器を作り直して
子を戻すが、Redo は子を運び直すだけで器を消さない。Undo が作り直した器の実パスは記録時には
無く、フラット id の FS では名前から導けないため、器そのものを記録へ載せて Redo でも消す形は
採っていない。配下に**ファイルを 1 つも持たなかった**フォルダーも Undo では戻らない（戻し転送に
載せる項目が無い）。

導出を課すのは降下した転送だけで、普通の move にまで課すとフラット id のクラウドの move が
軒並み非可逆へ落ちる。**前向きの配置（`placements`）も同じ実績から写す**——投入時の値は展開前の
フォルダーを指していて展開後のファイルでは引けず、そのままだと Redo だけが畳んだ名前を失って
平坦化する（#1645 と同じ型の欠陥）。**copy も同じ**（#2033）——あちらの Undo は宛先をごみ箱送り
するだけで戻し先を要さないが、Redo は前向きの配置を要る。ただし copy は**導けなくても記録を
落とさない**（投入時の値へ倒す）——`Opaque` へ倒すと、取り消せるはずのコピーまで履歴から消える。

### 移動の「照合」の実効値は記録に残す（#2621）

移動の検証（出所を消す前に宛先を読み直して照合する）は、設定のほかに宛先入力ダイアログで**その 1 回だけ**
付けることができる。この実効値を `OperationRecord::Move::verify`（`PendingTransfer::verify` から
成功経路・失敗経路の両方の記録へ写す）に残し、Redo は設定から解き直さず記録に従う
（`redo_move_behavior`）。設定から解き直すと、ダイアログで 1 回だけ付けた検証が外れ、同じ移動の
やり直しが照合なしで出所を消す（PR#2623 レビュー P2）。Undo の戻し転送は常に照合しない。記録を
分けたとき（`split_move`）も両側が `verify` を引き継ぐ。

## Undo / Redo の実行と堅牢化（#561）

`perform_undo` / `perform_redo` は対称に動く。

1. **逐次化ガード**: `has_inflight_history_job()` が `true`（Undo/Redo ジョブが in-flight）の間は
   何もしない。連続 Z/Y による並行投入で厳密逆順が乱れたり、失敗時の押し戻しが競合して
   スタックが破綻するのを防ぐ。前向き操作（`Forward*`）は履歴ナビゲーションではないため対象外。
2. **投入前判定 `classify`**: スタック先頭を見て次の 4 つに分類する。

   | 判定 | 条件 | 挙動 |
   | --- | --- | --- |
   | `Empty` | スタックが空 | 情報 toast（履歴端） |
   | `NotReversible` | 先頭が `is_undoable() == false`（`Opaque` 等） | 警告 toast・古い操作を飛び越えない |
   | `TargetMissing` | 逆操作/再適用の対象がローカル上に**確かに**不在（`try_exists` が `Ok(false)`） | レコードを破棄し警告 toast（安全失敗） |
   | `Ready` | 実行可 | pop して JobManager へ投入 |

3. **投入前存在チェック `targets_present`**: 逆操作/再適用が触る対象がローカル FS 上に実在するかを
   `target_paths` で求めて確認する。外部要因で対象が消えていると、ジョブ投入 → ハード失敗 →
   押し戻しで同じレコードを無限リトライしてスタックが詰まるため、投入前に検出して破棄する。
   クラウド FS（ごみ箱能力なし）は `exists()` がネットワーク I/O で UI を塞ぐためスキップし、
   従来どおりジョブ失敗経路に委ねる。存在確認は `FileSystem::try_exists` を使い、`Ok(false)`
   （確かに無い）だけを対象不在としてレコードを破棄する。`Err`（NAS の瞬断など「分からない」）は
   レコードを残し、従来どおりジョブ失敗経路（失敗時は `apply_completion` がスタックへ戻す）に
   委ねる（#2140）。

`target_paths` が返す「成功に必要な対象」は向きで変わる。

| 種別 | Undo が触る先 | Redo が触る元 |
| --- | --- | --- |
| `Rename` | `new_path` | `old_path` |
| `BatchRename` | 全項目の `new_path` | 全項目の `old_path` |
| `Create` | `created` | 親ディレクトリ（`CreateKind` 別） |
| `Duplicate` | 全項目の生成物 | 全項目の複製元 |
| `CreateFiles` | 全項目の生成物 | 作成先 `parent` |
| `CreateDirs` | 新規に作った根（`created_roots`） | 作成先の親 `parent` |
| `Shortcut` | 生成した `.lnk` | リンク先（`src`） |
| `Link` | 事前に確かめない（Undo のジョブが項目ごとに控えと照合し、確かに無いものは片付いた扱いにする。1 件の不在で記録ごと捨てると、残りのリンクまで取り消せなくなる。#2369） | リンク先（`target`） |
| `Delete` | `trash_paths`（ごみ箱内） | 復元済み `paths` |
| `Copy` / `Move` | 生成 `dest` 群 | `src` 群 |
| `SetAttributes` / `UpdateTimestamps` | 全項目の `path`（向きに依らず同じ） | 全項目の `path` |

### スタック間の移動（`apply_completion`）

完了通知の `JobHistoryContext` ごとに成否でレコードを動かす。

- `Undo`: 成功 → `redo_stack` へ。失敗 → `undo_stack` へ戻す（状態整合を保つ）。**戻す位置は
  先頭でなく、その段の `EntryMeta::id` の位置**（`reinsert_undo`, #1463。下の「任意選択 Undo」）。
- `Redo`: 成功 → `undo_stack` へ。失敗 → `redo_stack` へ戻す。
  - **Delete の Redo（再削除）** はごみ箱内に新しい `$R` パスを作るため、`rebuild_redo_record` が
    再削除で捕捉した `undo_info` から `trash_paths` を作り直す。古いパスのままだと次の Undo が
    存在しないパスを復元しようとして失敗する。
- **一括リネームの Undo / Redo が部分失敗したら、記録を「済んだ分」と「残り」へ分ける**（#2358）。
  失敗でも、実際に戻せた（やり直せた）項目は実績（`TransferUndoInfo.items`）に載る。記録を
  そのまま元のスタックへ戻すと、次の `Z` では済んだ項目の `new_path` がもう無いので
  `targets_present` が `TargetMissing` を返し、**記録ごと破棄される**。そうなると、戻せなかった
  項目は二度と取り消せず、戻った項目もやり直せない。#2366 以前は、異常名 `dot.` を直した改名を
  含むバッチの Undo で毎回起きていた（戻し先 `dot.` を `validate_new_file_name` が弾いた）。いまは
  使用中のロックやシェルの［スキップ］で一部だけ戻ったときに起きる。
  - 判定は `split_history_outcome` の 1 関数に集める。Undo は `new_path`、Redo は `old_path` が
    実績の旧パス側に現れた項目を「済んだ」とする。0 件なら従来どおり元のスタックへ戻し、全件なら
    成功と同じ扱いにする（最後にキャンセルが立った等）。
  - 分けたときは、済んだ分を成功時と同じ作り直し（`rebuild_undone_record` / `rebuild_redo_record`）で
    向こうのスタックへ積み、残りを元のスタックへ戻す。前向きの一括リネームが部分成功を実績の
    1 バッチとして積む（`build_batch_rename_record`）のと対称で、**実際に動いた分だけが移る**。
  - タグの付け替え（`tag_changes`）も同じ区切りで分け、済んだ分だけを当てる（`follow_tags`）。
    平らな変更列のままではキー名の照合で項目を決められない（配下だけにタグがある項目は頂点の
    変更が無い。検索結果から同名を一括改名した場合も区別できない）。そこで、前向きの記録時に
    項目ごとの件数 `HistoryEntry::tag_spans` を entries と同順で残しておく。区切りが無いか合わない
    ときは、全部を残りの側に置く（残りを取り消せば全タグが旧キーへ揃う）。
  - `apply_completion_with_tag_spans` と `follow_tags` は同じ判定関数を通す。片方だけで分けると、
    スタックとタグがずれる。
  - 区切りが無いまま分けた記録では、済んだ分を先にやり直してから残りを取り消すと、やり直した
    項目のタグまで旧キーへ戻る。区切りが無くなるのは `align_tag_spans` が整合しない記録を `None`
    にしたときだけ。
  - 分けた残りは、失敗の種類を問わず元のスタックへ戻す（破棄しない）。キャンセル・シェルの
    ［スキップ］・UAC の拒否・使用中のロックは利用者の判断か一時的な状態で、捨てると後で戻せなく
    なる。#2358 では「残りの再試行が 1 件も進まず、名前の検証エラーなら破棄する」仕組みを持って
    いたが、毎回失敗する原因（次項）を #2366 で直したので外した。
- **複製の Redo も、成否を問わず記録を実績で作り直し、部分失敗なら「済んだ分」と「残り」へ分ける**
  （#2487）。
  - 作り直しは前向きと同じ `build_duplicate_record` を通す。ローカルの複製は一時名
    （`名前.nfdup-…`）からの改名に失敗すると一時名のまま完成品を返すので、記録の `created` の
    ままだと、次の Undo がその名前を後から使った**別の項目**を消しに行く。実績が無ければ元の記録を保つ。
  - Undo の後に利用者が片方と同じ名前の項目を作っていると、やり直しは 1 件だけ作り直してもう
    1 件が `AlreadyExists` で失敗する。記録の全体を Redo 側へ戻すと、作り直した項目はどの記録にも
    載らず取り消せない。全体を Undo 側へ移すと、失敗した項目の宛先（利用者の同名項目）へタグが写る。
    そこで `split_duplicate`（Undo と Redo で共用）が、実績に `source` が現れた項目を Undo 側へ、残りを Redo 側へ分ける。
  - タグの写し（`Copied`）は区切り（`tag_spans`）を使わず、各項目の**計画上の**生成物の同一性キーの
    配下にあるかで振り分ける。どの項目にも属さない変更は残りの側へ寄せる。振り分けた後、
    `history_tag_changes` が着地の違った項目の写しを実際の着地のキーへ付け替える（記録の作り直しと
    同じ理由）。振り分けを付け替えの後のキーで行うと、着地が違った項目の写しが残りの側へ落ちる。
  - コピーの Redo の部分失敗も同じ理由で分ける（`split_copy`。#2513）。済みの判定は実績の左
    （やり直しへ渡した出所 `src`。渡したパスのまま返る）。ただし着地が記録の宛先と違う項目
    （衝突回避の別名）は済みにせず Redo 側へ残す。Copy の記録はまだ実績で作り直さない（#2514）ので、
    済みにすると計画上の宛先＝衝突した利用者の同名ファイルが次の `Z` でごみ箱へ送られる。配置
    `placements` は項目と一緒に、タグの写しは区切り `tag_spans` で振り分ける（コピーの Undo #2495 と同じ）。
  - 一括作成（`CreateDirs`。#1365）のやり直しの部分失敗は分けずに全体を Undo 側へ移す。根は
    実績から作り直すので残りを持たず、タグも動かさないため。
  - ファイル一括作成（`CreateFiles`。#2678）は**やり直しの部分失敗でも分ける**（`split_create_files`）。
    `CreateDirs` と違い、作り直せなかった名前（Undo の後に利用者が同じ名前を作った）は Redo 側へ
    残す——全体を Undo 側へ移すと、次の `Z` が利用者のファイルをごみ箱へ送る。済みの判定は、Undo は
    削除ジョブの `deleted_paths`、Redo は実績の右（作ったパス）に生成物があるか。
- **生成物をごみ箱へ送る Undo が部分失敗したら、送れた分と残りへ分ける**（#2492）。複製・一括フォルダー
  作成・ファイル一括作成・ショートカット作成の Undo は、生成物をごみ箱へ送る削除ジョブで、使用中のロック
  などで一部だけ残ることがある。全体を Undo 側へ戻すと次の `Z` の投入前チェック（`targets_present`）が
  送り済みの項目で成り立たず記録ごと破棄され、残った生成物は二度と取り消せない。そこで削除ジョブが
  失敗でも消えた項目を `deleted_paths`（渡したパスのまま）に載せるのを使い、送れた分を Redo 側へ、残りを
  Undo 側へ分ける（`split_duplicate` / `split_create_dirs_undo` / `split_shortcut_undo` /
  `split_create_files`）。
  - 一括フォルダー作成（`CreateDirs`）は根（`created_roots`）で分け、投入した項目（`entries`）は
    `entry_roots`（項目と同順で、その項目が属する根）で振り分ける。根はシェルの実パスで、昇格の作り直し
    （#2344）により入力の綴りと別名（`A` → `A (2)`）になりうるので、入力から合成したパスでは引けない。
    `entry_roots` が `entries` と同数でない（契約違反）ときは分けない。
  - ショートカット・一括作成はタグを動かさないので、`tag_changes` は残す側（`rest`）へ寄せる。複製は生成物の
    頂点キーの配下にあるかでタグの写しを振り分ける。
  - リンク作成（`Link`）の Undo も、控え（`identity`）と照合できず消さずに残した項目があれば同じく分ける
    （`split_link_undo`。#2369）。片付いた分（ごみ箱へ送った・確かに無い・別の項目に入れ替わっていた）を
    Redo 側へ、残した分を Undo 側へ置く。接続が戻ってからの再度の `Z` が送り済みの項目まで照合し直さない
    ようにするためで、入れ替わっていた項目を Redo 側へ移すのは、それがもう作ったリンクではないから。
- **コピーの Undo も、送れた宛先と残りへ分ける**（#2495）。済みの判定は削除ジョブの `deleted_paths`
  （`split_copy`）。前向きの配置 `placements` は項目と一緒に動かし、タグの写しは項目ごとの件数
  `tag_spans` で振り分ける。コピーのやり直しの分け方は上の複製の Redo と同じ型（#2513 / #2514 / #2521）。
- **移動の Undo / Redo は、運べた項目・既存物へ着地した項目・降りて展開した項目・残りの 4 通りに分ける**
  （`split_move`。失敗 #2496、成功でも［スキップ］した項目が残るとき #2502、別名への着地 #2499 / #2507、
  既存物への結合と降下 #2527 / #2528）。
  - 向きは「送った側」と「着いた側」で読む。Undo は宛先 `dest` を送って `src` へ着き、Redo は出所 `src` を
    送って `dest` へ着く。済みは送った側が実績の左に載ったもの。**成功でも分ける**のは、シェルの確認で
    ［スキップ］した項目が成功で返り実績に載らないため（全体を移すと、元の場所に残った項目で次の操作の
    投入前チェックが成り立たず記録ごと破棄される）。
  - 既存物へ着地した項目（`TransferUndoInfo::overwritten`。シェルが無言でフォルダーを結合した・［置き換え］
    を選んだ）は、着いた側に利用者の元の物を含むので、どちらの記録からも外す（前向きの結合・上書きが
    `Opaque` になるのと同じ）。ただし中身は実際に運ばれているので、タグの付け替えだけは今回の完了で当てる
    （`landed_move_tag_changes`）。
  - 無人モードのやり直しは衝突したフォルダーへ降りて子を運ぶ。実績の左は送った側の配下で送った側自身は
    載らないので、運んだ子へ記録を展開する（展開はローカル同士のときだけ）。展開した子のアクセス権の控えは
    実績の `acl_snapshots` から写す（写さないと次の戻しで子の権限が戻らない）。
  - 項目ごとの付随情報（前向きの配置 `placements`・戻し先の配置 `undo_placements`・`acl_snapshots`・`verify`・
    タグ）も項目と一緒に動かす。**出所が残った（`move_source_retained`）ときは分けない**——どちらへ寄せても
    次の操作が残った実体と衝突する。
  - 戻し先・宛先に利用者が同名の項目を作っていると、OS の確認で［両方残す］を選んだ着地は `a (2).txt`
    になる。記録が古いパスのままだと次の操作が**利用者の `a.txt` の方**を動かすので、積み直す前に
    `rebuild_move_landings` が `items` の着いた側・配置の名前・アクセス権の控えのキーを実績の着地へ直し、
    タグの付け替えも着地へ向ける（`tag_follow::retarget_move_landings`。#2496 / #2499）。大小文字だけの違い
    （記録は利用者が開いた綴り、シェルは実体の綴りで返す）は同じ着地とみなして触らない（#2507）。コピーの
    やり直しの別名着地は `rebuild_copy_landings`（#2514）。
- **Undo の戻し転送が別の FS へ作り直すとき、タグは新しい着地へ向ける**（#2508 / #2531）。Google Drive から
  ローカルへ移した項目の Undo は、戻し転送がクラウドへ作り直すので ID が変わる（実績の着地は新しい裸の
  ID）。当てる付け替え（`follow_tags`）も積み直す付け替え（`apply_completion`）も新しい ID のキーへ向ける
  ——記録どおり旧 ID のキーへ戻すと、戻った実体にタグが付かず旧キーは残骸になる（#2508）。フォルダーなら
  配下も作り直されて子の ID も変わるが、子の付け替えは頂点の配下に無いので、ジョブが控えた配下の着地
  （`TransferUndoInfo::descendant_items`）から新しい ID のキーを足す（#2531。
  `tag_follow::descendant_flat_landings`）。この 2 か所は同じ `history_tag_changes` を通す。
- **属性／タイムスタンプ一括変更（`SetAttributes` / `UpdateTimestamps`）の Undo / Redo も、部分失敗なら
  「済んだ分」と「残り」へ分ける**（`split_bulk_change`。#2675）。ジョブは失敗した項目を飛ばして続行し
  （#2668 / #2672）、適用できたパスを成否に関わらず実績の `(p, p)` に載せる。済みの判定は実績の左に
  項目の `path` があるか（向きに依らない。投入したパスのまま返る）。0 件は元のスタックへ戻し、全件は
  成功と同じ扱い。全体を元へ戻すと、たとえば Redo の一部成功でやり直した項目がどの記録にも載らず、
  次の `Z` が一括変更より 1 つ前の操作を取り消す。
- **改名の Undo は「改名前に実在した名前へ戻す」として投入する**（#2366）。`submit_reverse` は単独・
  一括とも `RenameIntent::RestoreName` で、`submit_forward`（Redo）と前向きの改名は
  `RenameIntent::NewName` で `WritableFileSystem::rename_batch` を呼ぶ。
  - ローカルの `rename_batch` は `RestoreName` のとき名前の構文だけを検証し
    （`validate_existing_path_component`）、戻し先がシェルで指せない名前（末尾ピリオド / スペース・
    裸の予約名）なら `rename_without_shell` で戻す。以前は戻し先 `dot.` を `validate_new_file_name`
    が毎回弾き、異常名を直した改名の Undo は必ず失敗して、記録が履歴の先頭に居座っていた
    （それより古い操作へ戻れない）。
  - 検証を外すだけでは足りない。戻しの対象（`dot._x`）は普通の名前なのでシェル経路へ積まれ、
    シェルは末尾ピリオドを落として隣の `dot` に化けうる。だから経路の判定は対象パスと新しい名前の
    両方を見る。`rename_without_shell` は上書きしないので、戻し先が既にあれば `AlreadyExists` になる。
  - 前向きの改名の検証は緩めない。異常名を**作る**改名は引き続き弾く。
  - `rename_without_shell` は昇格しない。改名の後でその場所が管理者の権限を要するようになると、
    Undo はアクセス拒否（`WriteAccessDenied`）で毎回失敗する（#2377。実測:
    `elevation_probe::probe_restore_abnormal_name_after_acl_change`）。前向きと戻しは同じ親への
    改名で権限の条件が対称なので、保護された場所では前向きが先に拒まれて記録は積まれない。届くのは
    前向きの後で権限が変わったときだけである。このとき**記録は破棄せず元のスタックへ戻す**（失敗の
    一般則のまま）。権限は環境の状態で、戻れば同じ `Z` で戻せるが、破棄すると戻す手段が無くなる。
    先頭に残る間はそれより古い操作へ戻れないが、非可逆な記録が古い操作を飛び越えないのと同じ扱い
    になる。破棄するのは対象が確かに無い `TargetMissing` だけにとどめる。

### 並列実行と「直前」の定義（#1475）

履歴は従来どおり**完了通知を受けた順**にレコードを積む。並列実行（`[file_operations]
parallel_transfers`）を選んでも、この規則は変えない。

理由——完了順が投入順と入れ替わる 2 本は、スケジューラ（`job_manager::scheduler`）が並走を
許した組み合わせに限られる。並走を許すのは資源キーが交わらないときだけなので、**その 2 本は
互いに独立**である。キーが交わる 2 本は投入順のまま直列化される（追い越し禁止）ので、そちらは
完了順＝投入順のまま変わらない。したがって、独立でない 2 本の完了順が入れ替わることは無く、
入れ替わりうる 2 本はどちらを先に積んでも可逆性（片方を Undo してももう片方の前提が崩れないこと）
に影響しない。履歴をキーごとに分ける必要は無い。

**付随する注意**: `redo_stack.clear()` は「新しい前向き操作の完了」で走る。Undo ジョブ自体は
前向き操作ではないため対象外だが、Undo と無関係な前向き操作が並走したとき、どちらが先に完了
するかで「redo が残る／消える」の組み合わせが投入順と食い違うことがある（同じ理由で独立な操作
どうしなので、データが壊れるわけではない）。

## 取り消し履歴と任意選択 Undo（#1463）

編集メニュー「取り消し履歴」（コマンド `undo-history`、既定キーなし）は `undo_stack` を新しい順に
「時刻 / 操作 / 対象 / 場所 / 状態」で並べ、**選んだ段だけ**を取り消す（複数選択可）。`Z` が直前の
操作しか戻さないのに対し、途中の段を新しい段を残したまま戻せる。

### 段の同一性と並び（`EntryMeta`）

`HistoryEntry.meta` が `id`（単調増加）と `recorded_at`（積んだ時刻）を持つ。値を振るのは
`undo_stack` へ**新しく**積む `UndoState::push_undo`（前向きの完了・やり直しの完了）だけで、
`undo_stack` は常に `id` の昇順になる。取り消しに失敗した段と部分失敗の残りは、元の `id` のまま
`reinsert_undo` で `id` 順の位置へ差し戻す。

先頭へ積み直す形のままだと、途中から抜いた段が失敗したとき新しい段の上に来て、次の `Z` がそれを先に
取り消し、依存の判定も逆向きに読まれる。`Z` で先頭から抜いた段は元々先頭なので従来どおり先頭へ戻る
——ただし取り消しの最中に別の前向き操作が積まれていれば、その下へ戻る（完了順でなく操作順を保つ）。

### 依存の判定（`undo_controller/selective.rs`）

段 i を単独で取り消せるのは、i より新しく**選ばれていない**段のどれも、i と変更したパスが重ならない
ときだけ（`undo_blockers` / `plan_selective_undo`）。

- **変更したパス**は `OperationRecord::mutated_paths`。作った・消した・名前を変えた・属性や日時を
  変えた項目で、コピー元・複製元・リンク先のように読んだだけのパスは入れない（コピーの Undo は宛先を
  消すだけで、出所が後で変わっていても困らない）。削除のごみ箱内パスも入れない。
- **重なる**は同一パスか祖先・子孫。大文字小文字と `/` `\` の違いは畳む（区別して取りこぼすより、
  畳んで余分に塞ぐ側へ倒す）。
- **ローカル以外の FS を変えた段どうしは、パスに関係なく重なるとみなす**（PR#2699 レビュー）。
  パスの前方一致で親子を言えるのはローカルだけで、Google Drive / Box のようなフラットな ID のパスでは
  子が親の配下に現れない（ローカルのフォルダーを Google Drive へ移動して中にファイルを作った後で移動
  だけ戻すと、作ったファイルごと持ち帰る）。FS は親子を答える手段を持たないので、SFTP などパスで階層を
  表す FS も一緒に塞ぐ側へ倒す（`OperationRecord::touches_non_local`）。
- **`Opaque` は変えたものが分からないので、それより古い段をすべて塞ぐ。** `Opaque` 自身は取り消せない
  ので、一緒に選んでも解けない（#541 の「取り消せない記録を飛び越えない」の、判定できない場合への延長）。
- 阻害元も一緒に選べば取り消せる。そのときは新しい段から順に戻す。

「場所」列は記録が持つ FS 境界形のパスをそのまま出す。SFTP / FTP / WebDAV / S3 ではホストを
含まないサーバー上のパス（`/home/...`）になるので、別々の接続先への操作がこの列だけでは区別できない
（記録が表示用の位置を持たない既存の制約）。

一覧の「状態」列と要約行は同じ規則を行の上で判定する（`components/undo_history.rs` の
`selection_verdict`）。表示用で、取り消すかどうかは下の確定時の判定が決める。

### 実行（`start_selective_undo` / `continue_selective_undo`）

ダイアログは選んだ段の `id` だけを返し、履歴には触れない。閉じた後に `start_selective_undo` が
**今の履歴で**判定し直す——モーダルの間に届いた完了通知で履歴が動いていても、見たものと違う段を
取り消さない。段が消えていた・重なりが生じた・取り消し／やり直しが走っているなら何もせず
`toast-undo-selective-changed` で知らせる。

段は 1 つずつ投入する（#561 の逐次化と同じ）。各段は `targets_present` を見てから既存の
`submit_reverse` に流すので、取り消しの逆操作を新しく書いた経路は無い。続きは完了処理の末尾
（`handle_file_op_complete` の最後。進捗ダイアログを閉じた後）から `continue_selective_undo` が
投入する。

- 投入中の段が丸ごと `redo_stack` へ移ったときだけ次へ進む。元の位置へ戻った（失敗）・残りが戻った
  （部分失敗）なら止める。
- 次の段の投入前に残りをまとめて判定し直し、途中で完了した別の操作が重なっていれば止める。
- 対象が無い段は `Z` と同じく履歴から外して `toast-undo-target-missing` を出し、止める。
- 止めたときは「N 件中 M 件」を `toast-undo-selective-stopped` で知らせる（1 件も戻していなければ
  件数は出さない。失敗そのものはジョブのエラー通知が伝える）。全部済めば `toast-undo-selective-done`。

取り消した段は `redo_stack` へ積まれるので、`Y` は最後に取り消した段からやり直す。やり直した段は
新しい `id` で `undo_stack` の先頭へ積まれる（その時点で再適用された操作として扱う）。

履歴はセッション内だけで、永続の操作ログ（#1449）とは別物（UI も分ける）。

## キーバインドと UI 連携

- **キー**: `Ctrl+Z`（取り消し）/ `Ctrl+Y`（やり直し）（#2587。#2586 で単押しの `Z` / `Y` の割当を外した後継）。
  編集メニューとコマンドパレット（`undo` / `redo`）からも実行できる。
- **メニュー**: Edit メニューの「取り消し(&Z)」/「やり直し(&Y)」（`(Z)` / `(Y)` はキーではなくメニューのニーモニック。`IDM_EDIT_UNDO` /
  `IDM_EDIT_REDO`）。`command_handler/file_ops.rs` が同じ `perform_undo`/`perform_redo` を呼ぶ。
- **進捗ラベル**: 逆操作・再適用ジョブには `progress-operation-undo`（「取り消し中...」）/
  `progress-operation-redo`（「やり直し中...」）を表示する。
- **toast 通知**: 履歴端・非可逆・対象不在をユーザーへ知らせる。
  - `toast-undo-nothing` / `toast-redo-nothing`（これ以上取り消す/やり直す操作がない）
  - `toast-undo-not-reversible` / `toast-redo-not-reversible`（直前の操作は取り消せない）
  - `toast-undo-target-missing` / `toast-redo-target-missing`（対象が見つからず履歴から削除）

すべての user-visible 文字列は Fluent i18n（`assets/i18n/{en,ja}/nextfiler.ftl`）を通す。
