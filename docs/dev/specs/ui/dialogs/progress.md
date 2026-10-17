# 進捗ダイアログ仕様

ファイル操作（コピー・移動・削除・圧縮・展開）実行中に表示されるモードレスダイアログの仕様です。

---

## 1. ダイアログの種別

ファイル数に応じて 2 種類のダイアログを使い分けます。

| 条件 | ダイアログ種別 | クラス名 |
| ---- | -------------- | -------- |
| `total_items == 1` | 1ファイル用ダイアログ | `SingleFileProgressDialog` |
| それ以外（0 を含む） | 複数ファイル用ダイアログ | `MultiFileProgressDialog` |

切り替えは `DialogService::create_progress_dialog(parent, total_items, job_id, slot)` が担います。
`job_id` はキャンセル（ボタン押下・タイトルバーの X）時に対象ジョブを特定するために保持されます。
`total_items == 0` は `IFileOperation` の初期化通知として窓を作る前に無視されるので（§4）、実際に 0 で
作られることはありません。対象の収集が長引いて `ByteProgressScope::Collecting`（§6-1）で窓を出す場合の
`total_items` は「それまでに見つかった件数」で最終の件数ではないため、1 件に固定された窓にならないよう
`total_items.max(2)` で渡して複数ファイル用を選ばせます。

### ジョブごとに 1 枚（#2021）

進捗ダイアログは**ジョブごとに 1 枚**開きます。`FileOperationController` は
`UIState.progress_dialogs: HashMap<JobId, ProgressDialogEntry>` に「ダイアログ・表示済みフラグ・
転送速度の推定器・カスケードの段」をジョブ単位で持ち、進捗通知は `JobId` で自分の 1 枚へ
振り分けます。完了通知も自分の 1 枚だけを閉じます。

以前は 1 枚固定で、表示中と違う `JobId` の進捗は「Exclusive レーンは直列だから」と捨てていました。
しかし Concurrent レーンで進捗ダイアログを出すジョブ（例えばファイルの検証 `HASH_FILES` / 重複検索
`FIND_DUPLICATES` / フォルダー同期の走査 `SYNC_SCAN` / ビュー設定のサブツリー適用
`APPLY_VIEW_PROPS`。ほかに絞り込み削除の対象収集 `FilteredDeleteScanJob`・一覧エクスポート
`ExportListJob`・ディレクトリツリーのコピー `CopyDirTreeJob`・差分／編集用の取得 `DiffFetchJob`・
編集結果の書き戻し `EditWriteBackJob`・文字コードの解析 `AnalyzeTextJob`・チェックサムファイルでの検証
`VerifyChecksumJob`。網羅は `JobLane::Concurrent` を返す `FileJob` を正典とする）はコピーと同時に走るので、後から来た側は進捗もキャンセルボタンも一切出ませんでした。
既定（直列）では同時に開くのは「Exclusive 1 枚 ＋ Concurrent の枚数」で、並列実行（#1475）を
オンにすると Exclusive の窓も並走している数だけ開きます。

**カスケード配置。** `DialogHelper::register_and_create_window` は窓を必ず親の中央へ置くので、
2 枚目以降はそのままだと 1 枚目に重なって下が見えません。`slot` 段目の窓は右下へ
`CASCADE_STEP`（24px × DPI 倍率）× `slot` だけずらします（`file_progress_dialog.rs` の `cascade`）。
段は「開いている窓が使っていない最小の段」（`FileOperationController::next_free_slot`）で、先に開いた窓が
閉じた後に開く窓は空いた段（親の中央）へ戻ります。ずらすのは `show()` 直後・`reveal()` 前なので
ちらつきません。

### 残り件数

Exclusive キューに後続ジョブが溜まっている場合は、操作ラベルに残り件数
（`progress-remaining-jobs`）が付記されます。**付くのは Exclusive レーンのジョブの窓だけ**です
（`FileOperationController::remaining_for`, #2021）——残り件数は Exclusive の順番待ち数なので、
Concurrent の検証の窓に付けると「検証の後ろに N 件並んでいる」と読めてしまいます。

残り件数は `JobManager::list_jobs()`（#2018）の記述子のうち **`lane == Exclusive` かつ
`status == Queued`** のものを数えます（`FileOperationController::queued_exclusive_count`, #2022）。
Concurrent レーンで並行実行中のジョブ（例えばファイルの検証・チェックサムファイルで検証・重複検索・
フォルダー同期の走査・ビュー設定のサブツリー適用）は進捗ダイアログを出しますが順番待ちではないので数えません。
ステータスバーの「処理中 N 件」（`processing_tasks_count`）はレーンを跨いで数える別のカウントで、
残り件数の材料にはしません——1 つのカウントを 2 つの意味で使うと、コピー中に始めた検証が
「（残り 1 件）」として出ます。`status` だけで絞らないのは、Concurrent ジョブも投入直後は
`Queued` に見え、ラベルの更新がその瞬間に同期で走るためです。同じ理由で、**Exclusive レーンに
`Running` が 1 件も無いときは先頭の `Queued` を 1 件差し引きます**——レーンが空いているときに
投入した Exclusive ジョブは、ラベルを組む瞬間まだ `Queued` ですが順番待ちではなく「これから走る」
だけです（差し引かないと、検証ダイアログの表示中にコピーを投入したとき「（残り 1 件）」が付いて
次のイベントまで残ります）。

並列実行がオンのときの残り件数は**待ち行列全体の件数**で、その窓のジョブの後ろに並んでいる数では
ありません（別のキーを待つジョブも数える）。走っているジョブがあるときに投入した非競合のジョブは
投入の瞬間だけ `Queued` に見えて数に入りますが、その窓が開いた瞬間に全窓のラベルを引き直す
（`handle_file_op_progress`）ので、隣の窓に「（残り 1 件）」が残り続けることはありません。

---

## 2. レイアウト仕様

共通定数（すべて 96 DPI 基準。実値は [`file_progress_dialog.rs`](../../../../../src/presentation/dialogs/file_progress_dialog.rs)・[`dialog_helper.rs`](../../../../../src/presentation/dialogs/dialog_helper.rs)・[`layout_constants.rs`](../../../../../src/presentation/dialogs/layout_constants.rs)。`DIALOG_WIDTH` は `layout_constants.rs` に、`BUTTON_WIDTH` / `BUTTON_HEIGHT` / `MARGIN_RIGHT` は `dialog_helper.rs` に、その他は `file_progress_dialog.rs` にあります）:

| 定数 | 値 |
| ---- | -- |
| ダイアログ幅 (`DIALOG_WIDTH`) | 400 px |
| 左右マージン (`DIALOG_MARGIN_X` / `MARGIN_RIGHT`) | 各 12 px |
| コントロール幅 | 376 px（= 400 − 12 − 12） |
| 操作ラベル Y / 高さ (`OPERATION_LABEL_Y` / `_H`) | 15 px / 20 px |
| アイテム名テキスト Y / 高さ (`ITEM_TEXT_Y` / `_H`) | 43 px / 20 px |
| プログレスバー高さ (`PROGRESS_BAR_H`) | 20 px |
| 速度・残り時間の行の高さ (`RATE_TEXT_H`) | 20 px |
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
│  [12.3 MB/秒　残り 約 1 分 20 秒                  ]    │  Y=99
│  完了時: [何もしない ▼]                                 │  Y=127
│                               [キャンセル]              │  Y=175
└─────────────────────────────────────────────────────────┘
 高さ: 217 px
```

| 定数 | 値 |
| ---- | -- |
| ダイアログ高さ (`SINGLE_FILE_DIALOG_HEIGHT`) | 217 px |
| バイト進捗バー Y (`SINGLE_FILE_BYTES_BAR_Y`) | 71 px |
| 速度・残り時間の行 Y (`SINGLE_FILE_RATE_Y`) | 99 px |
| 「完了時」の行 Y (`SINGLE_FILE_FINISH_Y`) | 127 px |
| キャンセルボタン Y (`SINGLE_FILE_CANCEL_Y`) | 175 px |

「完了時」の行（§12、#1460）は**ボタン帯の外**に置きます。帯は `button_area_bg` で塗られますが、STATIC の地は `WM_CTLCOLORSTATIC` でウィンドウの地になるので、帯の中に置くとラベルだけが違う色の箱として浮くためです（`the_finish_action_row_stays_above_the_button_area` が固定）。行の高さは 24 px（`FINISH_ROW_H`）、ラベル（id 105）は行の上端から +4 px、ドロップダウンリストのコンボ（id 106）は行の上端に置きます。

### 2-2. 複数ファイル用ダイアログ

ファイル数バーとバイト進捗バーの 2 本を表示します。

```
┌──────────────────────── 400 px ────────────────────────┐
│  [操作ラベル                                       ]    │  Y=15
│  [アイテム名（省略表示）                           ]    │  Y=43
│  [████████████████████████████ ファイル数バー    ]    │  Y=71
│  [████████████████████████████ バイト進捗バー    ]    │  Y=99
│  [12.3 MB/秒                                      ]    │  Y=127
│  完了時: [何もしない ▼]                                 │  Y=155
│                               [キャンセル]              │  Y=203
└─────────────────────────────────────────────────────────┘
 高さ: 245 px
```

| 定数 | 値 |
| ---- | -- |
| ダイアログ高さ (`MULTI_FILE_DIALOG_HEIGHT`) | 245 px |
| ファイル数バー Y (`MULTI_FILE_COUNT_BAR_Y`) | 71 px |
| バイト進捗バー Y (`MULTI_FILE_BYTES_BAR_Y`) | 99 px |
| 速度・残り時間の行 Y (`MULTI_FILE_RATE_Y`) | 127 px |
| 「完了時」の行 Y (`MULTI_FILE_FINISH_Y`) | 155 px |
| キャンセルボタン Y (`MULTI_FILE_CANCEL_Y`) | 203 px |

「完了時」の行の置き方は 1 ファイル用と同じです（§12）。

---

## 3. コントロール仕様

| コントロール | Win32 クラス | スタイル |
| ------------ | ------------ | -------- |
| ファイル名テキスト | `STATIC` | `SS_PATHELLIPSIS`（長いパスを省略表示） |
| プログレスバー | `msctls_progress32` | `PBS_SMOOTH` |
| 速度・残り時間の行 | `STATIC` | 既定（ID = `RATE_TEXT_ID` = 104） |
| キャンセルボタン | `BUTTON` | `BS_PUSHBUTTON`、ID = `IDCANCEL` (2) |
| 「完了時:」ラベル | `STATIC` | 既定（ID = `FINISH_LABEL_ID` = 105、幅 72 px） |
| 「完了時」コンボ | `COMBOBOX` | `CBS_DROPDOWNLIST`、ID = `FINISH_COMBO_ID` = 106（幅 140 px、ドロップダウン込みの高さ 160 px） |

プログレスバーの範囲は `PBM_SETRANGE32` で設定します。

- **バイト進捗バー**: 範囲を 0–1000 に正規化し、`processed_bytes / total_bytes * 1000` を位置として設定します。`total_bytes == 0` のときは範囲・位置ともに 0 にします。
- **ファイル数バー**: 範囲を `0–total_items`、位置を `processed_items` として設定します。

---

## 4. 表示タイミング

ダイアログはウィンドウ生成直後には表示せず、**実際の処理が始まった最初の進捗**
（`processed_items > 0`、ファイルサイズが判明して `total_bytes > 0`、または対象の収集が長引いて
`ByteProgressScope::Collecting` が届いた）時点で `FileOperationController` が `reveal()` を呼んで
表示します。

```
handle_file_op_progress()
  └─ 最初の進捗 → create_progress_dialog + show()（この時点では非表示）
  └─ processed_items > 0 || total_bytes > 0 || collecting → dialog.reveal()（一度だけ）
```

これにより、上書き確認ダイアログが先に出ている間は進捗ダイアログを出さずに済みます。
その前に操作が終われば、ダイアログは一度も表示されないまま破棄されます。

窓の生成そのものにも条件があります。`total_items == 0` は `IFileOperation` の初期化通知（スキャン前）
なので無視し、生成するのは `total_items > 0 || collecting` のときだけです。

**収集中（`Collecting`、#2577）は例外で、上書き確認より先でも出ます。** 展開がメタデータを 1 件ずつ
読むなどで対象の収集が 0.5 秒を超えたときだけ `Collecting` が送られます。出さないと処理件数 0 のまま
何も見えず、キャンセルの手段も無いまま待たせるためです。トレードオフとして、一度出した窓は収集の後に
来る上書き確認の間も表示されたままになります（転送の途中で衝突したときと同じ見え方）。一瞬で終わる展開では
従来どおり確認より先には出ません。

---

## 5. ダイアログの種別選択フロー

```
FileOperationController::handle_file_op_progress()
  └─ ProgressPayload{JobId, info} を回収し、JobId でダイアログを振り分け
  └─ 最初の進捗通知受信時のみダイアログを生成（total_items > 0 || collecting のとき。total_items == 0 は無視）
       └─ slot = next_free_slot(開いている窓の段)
       └─ DialogService::create_progress_dialog(window, total_items, job_id, slot)
            │    （collecting のときの total_items は info.total_items.max(2)）
            ├─ total_items == 1 → SingleFileProgressDialog
            └─ それ以外 → MultiFileProgressDialog
       └─ dialog.show(title, operation, h_font)（slot > 0 なら右下へずらす）
       └─ progress_dialogs.insert(job_id, ProgressDialogEntry { dialog, shown: false, rate, slot, verifying: false })
  └─ 以降の進捗は progress_dialogs[job_id] の 1 枚だけを更新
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
    pub byte_scope: ByteProgressScope,
}
```

`set_progress(&info)` が呼ばれるたびに以下が更新されます。

- ファイル名テキスト（`current_item_name`）
- バイト進捗バー（`processed_bytes / total_bytes`）
- ファイル数バー（複数ファイル用のみ、`processed_items / total_items`）

これとは別に、`set_rate(&text)` が毎回呼ばれて速度・残り時間の行を更新します（後述）。

---

## 6-1. 転送速度と残り時間（#904）

`ByteProgressScope` は `total_bytes` / `processed_bytes` が何を表すかの宣言で、速度・残り時間を
出せるかがこれで決まります。

| 値 | 意味 | 速度 | 残り時間 |
| -- | ---- | ---- | -------- |
| `Job` | ジョブ全体の総量／処理済み量 | 出す | 出す |
| `Item` | 処理中の 1 項目分 | 出す | `total_items <= 1` のときだけ |
| `Ratio` | バイトでない代用スケール（Graph サーバーサイドコピーの百分率） | 出さない | 出さない |
| `Calculating` | 総量を算出中（バイト値は 0） | 出さない（代わりに「計算中」） | 出さない |
| `Collecting` | 運ぶ対象を集めている最中（降下・マスクの展開、#2577）。バイト値は 0 で、`total_items` はそれまでに見つかった件数 | 出さない（代わりに `progress-collecting-items`） | 出さない |
| `Verify` | コピー後の検証段階（#1387）。総量は検証段階のジョブ全体で、出所と宛先の両方を読むので対象の合計の 2 倍 | 出す | 出す（`Job` と同じ） |

推定は [`TransferRateEstimator`](../../../../../src/application/transfer_rate.rs) が担い、直近 3 秒の窓に
入るサンプルから移動平均で速度を出します（観測が 500 ms に満たないうちは値を出さず、行は空のまま）。
`Item` スコープの `processed_bytes` はファイルごとに 0 へ戻るため、累積量は差分を足して自前で持ちます。

進捗の出どころごとのスコープは次のとおりです。

| 出どころ | スコープ | 備考 |
| -------- | -------- | ---- |
| `cross_fs_copy_items`（クラウド up/download・アーカイブ内・SFTP/FTP 等） | `Item` | 8 KiB ごとの実バイト |
| ローカル `IFileOperation`（copy/move） | `Job` / 走査中は `Calculating` | 下記参照 |
| Graph サーバーサイドコピー | `Ratio` | `total_bytes = 100` に進捗率を載せる代用 |
| 件数のみを通知する FS（WebDAV / 簡易REST三種 / 接続型） | `Item`（バイトは 0） | 速度・残り時間とも出ない |
| ローカル削除（ごみ箱送り／完全削除） | `Item`（バイトは 0） | バイトを運ばないので総量を持たせない |

ローカル転送の `IFileOperation` はバイト数を通知しませんが、`UpdateProgress` の**作業単位が
バイトに比例**します（実測: 1 単位 = 32 KiB ＋ ファイルあたり 2 単位の固定費）。そこで単位そのもの
ではなく比率を実バイト総量へ掛け戻しています。

### 総量の算出（#1234）

分母は [`total_bytes.rs`](../../../../../src/infrastructure/local_filesystem/total_bytes.rs) の
`ScanGuard` が用意します。状態は 3 つで、通知側（`ProgressSink::bytes_for`）はこれをそのまま
スコープへ写します。

| 状態 | いつ | スコープ |
| ---- | ---- | -------- |
| `Ready(u64)` | 総バイト量が期限内に確定（1 以上） | `Job` |
| `Scanning` | 走査の途中 | `Calculating` |
| `Unavailable` | 時間予算切れ・中止・合計 0 バイト・トップレベルの `metadata` 失敗 | `Item`（バイトは 0） |

- **`ScanGuard::start()` はファイルシステムに触れません。** トップレベルの `metadata` も含めて
  全ての I/O を専用スレッドで行い、`PerformOperations()` は走査を待たずに始まります。stat 1 回でも
  呼び出し側に置くと、選択元が SMB/UNC のときそこで数十秒止まります（#1198）。フォルダーを 1 件
  選ぶ典型経路がまさにそれにあたります。
- 走査は**リパースポイント（シンボリックリンク／ジャンクション）を辿りません**。辿ると走査が
  終わらず実体を二重に数えます。そのぶんリンク先まで運ばれる転送では総量を少なめに見積もります。
  ただし**トップレベルの項目そのものは辿ります**（ユーザーが選んだ対象の評価であり、
  `IFileOperation` もその中身を運ぶため）。
- 走査に許す時間は **30 秒**。超えたら諦めて `Unavailable`（速度・残り時間なし）へ落とします。
  転送本体と同じディスク／回線を使うため、いつまでも続けると転送そのものを遅くするからです。
  期限は次の 3 箇所で守ります。
  - **ブロックしうる呼び出しの直後**（`read_dir` / `file_type` / `metadata`）。エントリ数で
    間引くと「1 ディレクトリぶん全部が無確認」になります。`Instant::now()` は数十ナノ秒で、
    ここで守っている syscall より 2 桁以上安いので毎回確認します。
  - **確定時**。1 回の呼び出しが長引けば途中確認をどれだけ刻んでも予算を超えて走り切りうるため、
    期限を過ぎてから出てきた総量は採用しません。
  - **読み取り側**（`status()`）。走査スレッドが単一の I/O でブロックしていると確認点へ到達
    できず状態は `Scanning` のまま固まるので、これが無いと表示が「計算中」のまま転送を終えます。
- 転送が終わった時点（成功・失敗・キャンセルのいずれでも）で `ScanGuard` の `Drop` が走査へ
  中止を伝えます。

走査が終わって `Calculating` から `Job` へ切り替わった瞬間、`processed_bytes` にはそれまでに
進んだぶんが一度に載ります。`TransferRateEstimator` は `Calculating` の間サンプルを 1 つも
積まないため、移動平均の窓は分母が判明した瞬間から始まり、初速は跳ねません。

> **`Calculating` が画面に出ることは実際にはほとんどありません。** `IFileOperation` 自身も
> 転送前にツリーを数え上げるため、最初の進捗通知が届く時点ではこちらの走査も終わっています
> （実測: 52 万ファイルを SMB 越しにコピーしても、最初の通知は 2.4 秒後で、その時点で総量は
> 確定済み）。表示としては保険ですが、状態としては必要です——「まだ分からない」を `Item` の 0 と
> 同じ値で表すと、**走査中と「そもそも総量を出せない転送」を区別できず**、UI は黙るしかなく
> なります。

---

## 6-2. コピー後／移動前の検証（#1387 / #2621）

コピーの後に宛先を読み戻して照合する検証段階（#1387）と、移動で削除の前に行う照合（#2621）は、進捗を
`ByteProgressScope::Verify` で届けます。`Job` と分けているのは、UI が段階の切り替わりを知るためです
——コピー段階の値と同じ顔で届くと、総量が急に変わった進捗として読まれます。

`FileOperationController::handle_file_op_progress` は次の規則で `ProgressDialogEntry`（`window_state/state.rs`）の
`verifying` を動かします。

- **`Verify` の最初の進捗で**（`verifying` が偽のとき）印を立て、操作ラベルに「（検証中）」
  （`progress-operation-verifying`）を添え、速度推定（`TransferRateEstimator`）をやり直します。コピー段階の
  総量・速度の観測を持ち越すと、最初の推定が狂うためです。
- **`Verify` 以外に戻ったら**（`verifying` が真のとき）印を外し、推定をやり直し、ラベルを組み直します。
  移動はグループごとに「コピー → 照合 → 削除」を繰り返すので、進捗は `Job` → `Verify` → `Job` … と行き来します。
  「（検証中）」を残したままだと、次のグループのコピーや削除まで検証中と読めてしまいます。
- **操作ラベルは `compose_operation_label` が組む唯一の場所です。** 投入時の操作名へ、検証段階なら「（検証中）」を、
  順番待ちがあれば「（残り N 件）」（§1）を添えます。順番待ちの件数が変わるたびに引き直されるので、検証中の印も
  ここで付けないと次の引き直しで消えます。

---

## 7. キャンセル

キャンセルボタンを押すと以下の処理が行われます。

1. `AppMessage::FileOpCancel { job_id }` を親ウィンドウへ `post_app_message`（`PostMessageW`）で送信
2. ファイル名テキストを i18n 文字列 `progress-dialog-cancelling` に変更
3. `FileOperationController::handle_file_op_cancel(JobId)`（`file_operation_controller/operations.rs`）が `JobManager::request_cancel(JobId)` を呼び出し、当該ジョブのキャンセルトークンに `true` をセット
4. バックグラウンドスレッドがトークンを確認して処理を中断

**タイトルバーの X / Alt+F4 / システムメニューの「閉じる」も同じ意味です**（#2037）。これらは
Win32 側で `WM_CLOSE` に畳まれ、`DialogHandler::on_close` が上の 1〜2 を行います。**ここでは窓を
破棄しません**——閉じるのは §8 の完了通知だけで、中止が効くまでは「キャンセル処理中...」の窓が
残ります（エクスプローラーの進捗ウィンドウと同じ意味。以前は既定の `on_close` が窓を壊すだけで、
転送は見えないまま完走していました）。

中止の合流点は 1 つ（`handle_file_op_cancel`）で、ジョブ一覧（#2019）の「中止」も同じところへ
投函します。

---

## 8. クローズ

操作完了（成功・失敗・キャンセルのいずれも）時、`FileOperationController::handle_file_op_complete()`
が呼び出され、`progress_dialogs` から**そのジョブの 1 枚だけ**を取り出して `dialog.close()` で破棄します。
`close()` は `DialogHelper::restore_parent_and_close`（`DestroyWindow`）を直接呼び、**`WM_CLOSE` は通しません**
——`WM_CLOSE` は §7 の利用者の入口で、通すと完了のたびに中止を投函する形になります。
残っている他のジョブの窓は、Exclusive の順番待ちが減った可能性があるので操作ラベルを更新します
（`refresh_progress_dialog_labels`。投入時にも同じ関数で全窓を更新します）。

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
     │ ──── AppMessage::FileOpCancel ────────→ │ (キャンセル要求: ボタン / X / Alt+F4)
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
| `progress-remaining-jobs` | `{" "}（残り {$count} 件）`（先頭に半角空白。操作ラベルへそのまま連結するため） | `{" "}({$count} queued)` |
| `progress-speed` | {$size}/秒 | {$size}/s |
| `progress-eta` | 残り {$time} | {$time} left |
| `progress-rate-line` | {$speed}　{$eta}（区切りは U+3000） | {$speed}  {$eta}（区切りは半角空白 2 つ） |
| `duration-hours-minutes` | 約 {$hours} 時間 {$minutes} 分 | about {$hours} hr {$minutes} min |
| `duration-minutes` | 約 {$minutes} 分 | about {$minutes} min |
| `duration-minutes-seconds` | 約 {$minutes} 分 {$seconds} 秒 | about {$minutes} min {$seconds} sec |
| `duration-seconds` | 約 {$seconds} 秒 | about {$seconds} sec |
| `progress-calculating-size` | サイズを計算中... | Calculating size... |
| `progress-collecting-items` | 対象を集めています…（{ $found } 件） | Collecting items... ({ $found } found) |
| `progress-operation-verifying` | { $operation }（検証中） | { $operation } (verifying) |
| `finish-action-label` | 完了時: | When done: |
| `finish-action-none` | 何もしない | Do nothing |
| `finish-action-sleep` | スリープ | Sleep |
| `finish-action-hibernate` | 休止状態 | Hibernate |
| `finish-action-shutdown` | シャットダウン | Shut down |
| `finish-action-countdown-title` | すべてのジョブが完了しました | All jobs finished |
| `finish-action-countdown` | カウントダウン窓の本文（`$seconds` `$action`） | 同左 |
| `finish-action-countdown-paused` | モーダル待ちで止めている間の本文（`$seconds` `$action`） | 同左 |
| `finish-action-execute-now` | 今すぐ実行 | Run now |
| `finish-action-failed` | 「{ $action }」を実行できませんでした: { $detail } | Could not run "{ $action }": { $detail } |
| `finish-action-orphaned` | ジョブの途中でウィンドウが閉じられたので予約を取り消した旨 | 同左 |
| `finish-action-unavailable` | 孤児があるので予約できない旨（再起動で戻る） | 同左 |
| `finish-action-cancelled-window-closed` | カウントダウンの窓が閉じられたので「{ $action }」を取り消した旨 | 同左 |

---

## 11. 実装ファイル

| ファイル | 内容 |
| -------- | ---- |
| [src/presentation/dialogs/file_progress_dialog.rs](../../../../../src/presentation/dialogs/file_progress_dialog.rs) | `SingleFileProgressDialog` / `MultiFileProgressDialog` の実装 |
| [src/presentation/dialogs/service.rs](../../../../../src/presentation/dialogs/service.rs) | `ProgressDialog` トレイト / `DialogService::create_progress_dialog()` |
| [src/presentation/windows/window_state/file_operation_controller.rs](../../../../../src/presentation/windows/window_state/file_operation_controller.rs) | 進捗・完了ハンドラー。キャンセルの `handle_file_op_cancel` は [file_operation_controller/operations.rs](../../../../../src/presentation/windows/window_state/file_operation_controller/operations.rs) |
| [src/presentation/windows/window_state/state.rs](../../../../../src/presentation/windows/window_state/state.rs) | `ProgressDialogEntry`（ダイアログ・表示済みフラグ・速度推定器・段・検証中の印）の定義 |
| [src/domain/file_system.rs](../../../../../src/domain/file_system.rs) | `ProgressInfo` 構造体 / `ByteProgressScope` |
| [src/application/transfer_rate.rs](../../../../../src/application/transfer_rate.rs) | 転送速度・残り時間の推定（移動平均） |
| [src/presentation/utils.rs](../../../../../src/presentation/utils.rs) | 速度・残り時間の表示整形（`format_transfer_rate` / `duration_parts`） |
| [src/infrastructure/local_filesystem/progress_sink.rs](../../../../../src/infrastructure/local_filesystem/progress_sink.rs) | `IFileOperation` の作業単位 → 実バイト量の写し込み |
| [src/infrastructure/local_filesystem/total_bytes.rs](../../../../../src/infrastructure/local_filesystem/total_bytes.rs) | 総バイト量の算出（フォルダーを含む場合の非同期走査） |
| [src/application/job_manager.rs](../../../../../src/application/job_manager.rs) | 進捗コールバック（`FileOperationNotifier` トレイト）/ `request_cancel()` |
| [src/presentation/windows/main_window/app_message.rs](../../../../../src/presentation/windows/main_window/app_message.rs) | `AppMessage::FileOpProgress` / `FileOpComplete` / `FileOpCancel` の定義と搬送 |
| [src/domain/finish_action.rs](../../../../../src/domain/finish_action.rs) | `FinishAction`（何もしない / スリープ / 休止状態 / シャットダウン）と `FinishAction::ALL` |
| [src/presentation/windows/finish_action.rs](../../../../../src/presentation/windows/finish_action.rs) | 完了時アクションの予約・全窓の「処理中」台帳・コンボの同期・`tick_decision`（#1460） |
| [src/presentation/windows/attention.rs](../../../../../src/presentation/windows/attention.rs) | 注意喚起（タスクバー点滅・最小化からの復帰）の判定 `decide` と適用（#2669、§13） |
| [src/presentation/dialogs/finish_action_countdown_dialog.rs](../../../../../src/presentation/dialogs/finish_action_countdown_dialog.rs) | カウントダウン窓（`NextFilerFinishActionWindow`） |
| [src/infrastructure/power.rs](../../../../../src/infrastructure/power.rs) | 電源操作の可否（`is_available`）と実行（`execute`） |

---

## 12. 完了時アクション（#1460）

進捗ダイアログ（1 ファイル用・複数ファイル用の両方）に、キャンセルボタンの上の**ボタン帯の外の独立した行**（§2-1）として「完了時」コンボを置き、
ジョブがすべて終わったあとの電源操作を予約できます。

### 項目と予約

- 項目は **何もしない / スリープ / 休止状態 / シャットダウン**。この機で使えない操作は項目に載せません
  （コンボの項目は個別に無効化できず、載せると選べて 0 秒で失敗するため）。可否は
  `power::is_available`（`GetPwrCapabilities`）で、スリープは S1〜S3 かモダンスタンバイ（AoAc）、
  休止は S4 かつ休止ファイルあり。項目の位置は `FinishAction::ALL` の位置と一致しないので、
  項目データに `ALL` での位置を持たせて読み書きします。
- 予約は**プロセスで 1 つ**。どのダイアログで変えても `finish_action::set_reservation` が
  登録済みの全コンボへ `CB_SETCURSEL` で映します。config には保存しません。
- 実行・取り消しのあとは「何もしない」へ戻ります（1 回きり）。

### 「全ジョブ完了」の判定

- 判定はプロセス全体（全窓）。各窓が `processing_tasks_count > 0 || command_sequence.is_some()` を
  台帳（`finish_action.rs` のスレッドローカル）へ書き、全窓が空になった瞬間が「完了」です。
- 書く地点は、投入の合流点 `record_job_submission`、完了の合流点 `handle_file_op_complete`、
  内蔵コマンドの列（#1536）の開始・終了、窓の `WM_DESTROY`（`forget_window`）。
  **処理中のまま壊れた窓は「落ち着いた」に数えません**——窓を閉じても `JobManager` は走っているジョブを止めず、
  完了は壊れた窓へ届かないので数えられません。そうした窓は孤児として数え続け、そのプロセスでは予約を発火させません（安全側）。
  孤児が出た時点で予約があれば外し（全コンボの表示も「何もしない」へ戻す）、残っている窓へトーストで知らせます
  （`finish-action-orphaned`）。以降コンボで予約を選んでも「何もしない」へ戻し、予約できない旨を知らせます
  （`finish-action-unavailable`）。
  `Dedicated` 経路のジョブ（一覧取得など）は数えません。
- 全窓が落ち着いた瞬間に予約があれば `AppMessage::CheckFinishAction` を**投函**し、配送先で
  再確認してからカウントダウン窓を開きます。落ち着いた地点は完了処理や列の判定の途中で、
  その残り（次の投入）より先に判定を確定させないためです。

### カウントダウン

- モードレス・最前面の窓（`NextFilerFinishActionWindow`）で、60 秒（`COUNTDOWN_SECONDS`）。
- 1 秒ごとに `tick_decision`:
  - 予約が外れた／ジョブが再び走った → 窓を閉じて待ちへ戻る（予約は残す）。「走った」は状態だけでなく
    台帳の世代（窓が処理中へ入った回数）でも見る——1 秒の間に始まって終わる短いジョブ（リネーム等）は、
    見直しの時点では落ち着いて見えるため。開いている間にもう一度見直しが届いたら、その時点の予約の操作で
    60 秒から数え直す（開いている間に予約を変えていても、新しい操作へ差し替わる）
  - どれかの主窓がモーダルで無効化されている → 秒数を止める（主窓を owner にしたエラー・転送レポート・
    同期プレビューなど、利用者の判断待ちの画面がある間は実行しない。主窓以外を owner にしたモーダルは
    主窓を無効化しないので、この判定には掛からない）
  - 0 秒 → 実行
- ［今すぐ実行］で待たずに実行、［キャンセル］（既定ボタン。Enter・×も取り消し）で予約ごと取り消します。
  ［今すぐ実行］も 1 秒ごとの見直しと同じ条件を通します。ジョブが再び走った・予約が変わったなら実行せずに
  閉じて待ちへ戻り、判断待ちのモーダルがあるなら何もしません（見直しを待たずに押されると、別の窓で始めた
  コピーの書き込み中に電源を落とせてしまうため）。
  Esc（`IDCANCEL`）が効くのは主窓の通常のメッセージループの間だけです（モーダルループの中では
  `pretranslate` を通らない。その間はカウントダウン自体が止まっている）。
- カウントダウン窓は主窓が所有するので、主窓を閉じると一緒に壊れます。自分で閉じた（取り消し・実行・
  中断）以外の破棄は取り消しとして扱い、予約を外して、残っている窓へトーストで知らせます
  （`finish-action-cancelled-window-closed`）。主窓を最小化すると一緒に隠れます（`WS_EX_TOPMOST` は Z 順を
  変えるだけ）が、その間もカウントダウンは進みます。

### 実行

- スリープ・休止は `SetSuspendState`。シャットダウンは `SeShutdownPrivilege` を有効化して
  `ExitWindowsEx(EWX_SHUTDOWN | EWX_POWEROFF)`。設定は既存の `WM_ENDSESSION` で保存されます（#2194）。
- 失敗と予約の取り消しは `AppMessage::FinishActionNotice` でトースト。
- debug ビルドは**既定で空実行**です。環境変数 `NEXTFILER_FINISH_ACTION_LIVE` が無い限り、実行の代わりに
  `finish action: would execute <X>` をログへ書きます（release では読まず常に実行）。開発機では複数の
  セッションが debug ビルドを同時に検証するので、付け忘れで開発機ごと落とさないよう既定を安全側に置いています。

## 13. 注意喚起（#2669）

ジョブが終わったとき・ジョブが利用者の応答を待って止まったときに、窓へ注意を向けさせます。
電源操作（§12）と違い**常設の設定**（`[file_operations]` の `attention_flash_taskbar` /
`attention_restore_minimized`、どちらも既定オフ）で、設定ダイアログの「一般 › ファイル操作 › 注意喚起」から
切り替えます。判定と適用は `presentation/windows/attention.rs`。

### 契機

- **窓が落ち着いた**: §12 と同じ台帳で、**その窓の** `processing_tasks_count > 0 || command_sequence.is_some()` が
  真から偽へ変わった瞬間。全窓は待ちません（別の窓が処理中でも、この窓の完了は知らせる）。ジョブ 1 本ごとでは
  ないので、内蔵コマンドの列（#1536）のステップの合間や並列ジョブの途中では鳴らず、列の最後・窓の最後の
  ジョブが終わったときに 1 回鳴ります。
- **入力待ち**: 上書きの確認と書庫のパスワード。ジョブから尋ねる経路は `Win32JobUiDelegate` の
  `ask_overwrite` / `ask_archive_password` だけなので、そこでダイアログを出す直前に頼みます
  （ジョブ由来モーダルの門の内側——門で待っている間はまだ尋ねていない）。
- 投入前に UI が出す確認（削除の確認など）は対象外です（その時点で利用者は操作している）。

どちらも `AppMessage::RequestAttention` を**投函**し、UI スレッドで適用します。落ち着いた遷移からの投函は、
配送先で「その窓がまだ落ち着いているか」を確かめ直します——完了処理の後に続けて投入されるジョブ
（新規フォルダーへの移動・列の次のステップ）があれば鳴らさず、そのジョブの完了で鳴らします。

### 動作

- 最小化されていて `attention_restore_minimized` がオン → `ShowWindow(SW_SHOWNOACTIVATE)`。**アクティブにせずに**
  戻します。`SW_RESTORE` は窓をアクティブにし、前面が別プロセスでも前面を取り（実測）、全主窓が同じ UI スレッドに
  乗る（#798）ので別の主窓からも取ります——利用者が別の場所へ打っていたキー（Del・Enter）が戻した窓の選択に
  当たります。`SW_SHOWNOACTIVATE` は前面を動かさず、最小化する前に最大化していた窓は最大化で戻ります（実測）。
  ただしジョブの完了では、進捗ダイアログを閉じる `restore_parent_and_close` が最小化中の主窓をスレッドの
  アクティブ窓にしているため、戻したとたんに前面へ来ます（`WM_ACTIVATE` のバックトレースで実測）。前面が移ったら
  直前の前面窓へ `SetForegroundWindow` で返します（このプロセスが前面になった直後なので通る。ログ
  `attention: restored window took the foreground; returned=…`）。
- `attention_flash_taskbar` がオンで、前面の窓がこの主窓（またはその owned 窓）でない →
  `FlashWindowEx(FLASHW_TRAY | FLASHW_TIMERNOFG)`。窓が前面に来ると OS が止めます。最小化から戻しただけでは
  前面に来ないので、戻した後も点滅させます。点滅の条件は `flash_enabled && (foreground != ThisWindow || iconic)`
  （`attention::decide`）で、**最小化中の窓は前面扱いに見えていても点滅**させます——利用者には見えていないためです。
- 判定は `attention: reason=… iconic=… foreground=… restore=… flash=…` としてログへ書きます。
- 常駐でトレイへ隠している窓（`IsWindowVisible` が偽。タスクバーのボタンが無い）には何もしません。
