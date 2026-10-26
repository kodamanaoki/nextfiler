# ファイル操作ジョブと JobManager

ファイル操作（作成・リネーム・削除・コピー・移動・複製・圧縮・展開・分割・結合・タイムスタンプ更新など）は、
操作ごとに独立した **ジョブオブジェクト** として実体化され、バックエンドの **`JobManager`** が
`JobId` を払い出して実行・状態追跡を行う。Dolphin の KIO（`KIO::copy(...)` が `CopyJob` を生成して
バックエンドへ手渡す構造）を参考にしている。

関連 Issue: #444 / #445 / #446 / #455 / #456 / #457（親 Epic #443）

## レイヤー構成

```text
Application  JobManager (job_manager.rs)
               ├── JobId 採番 / submit()（レーンで振り分け）
               ├── Exclusive レーン: Dispatcher（投入口は channel の Sender<Submission> だけ。待ち行列は Dispatcher 自身の
               │     queue: VecDeque<Pending> 1 本で、資源キーの予約で並走を決める。既定は直列）
               ├── Concurrent レーン: ジョブごとに spawn（無制限・並列実行）
               ├── cancellation_tokens: CancellationTokenStore（JobId → Arc<AtomicBool>。Dispatcher と共有）
               └── registry: JobRegistry（JobId → JobEntry: 状態 / レーン / op_type / 投入時刻。Dispatcher と共有）
                        └── list_jobs() -> Vec<JobDescriptor>（未完了ジョブを投入順に列挙）
                        │ holds / executes
             FileJob (trait, job_manager/jobs.rs)
               ├── lane() -> JobLane { Exclusive | Concurrent }
               ├── resource_keys() -> Vec<ResourceKey>（既定 All。Copy/Move/Duplicate/Compress/Extract が宣言）
               │   （一覧は `impl FileJob for` の実装を数えたもの。網羅は各 `impl` と `file_op::*` の宣言を正典とする）
               ├── [Exclusive] CreateDirJob / CreateDirsJob / CreateFileJob / CreateFromTemplateJob / CreateFilesFromTemplateJob
               ├── [Exclusive] CreateShortcutsJob / CreateLinksJob / UndoLinksJob
               ├── [Exclusive] RenameJob / BatchRenameJob / ChangeAttributesJob / UnblockJob
               ├── [Exclusive] DeleteJob / RestoreItemsJob / RestoreAllItemsJob
               ├── [Exclusive] CopyJob / MoveJob / DuplicateJob
               ├── [Exclusive] CompressJob / ExtractJob / SplitFileJob / JoinFilesJob
               ├── [Exclusive] UpdateTimestampsJob / CreateChecksumJob / ConvertTextJob
               ├── [Exclusive] SyncApplyJob
               ├── [Concurrent] ListDirectoryJob / TreeExpansionJob
               ├── [Concurrent] RoleResolveJob / MetadataScanJob / SortJob / PreviewJob / InfoMetadataJob
               ├── [Concurrent] ShortcutResolveJob / DuplicateNameResolveJob
               ├── [Concurrent] ApplyViewPropsJob / SyncScanJob / FileHashJob / FolderSizeJob
               ├── [Concurrent] DuplicateScanJob / VerifyChecksumJob / ContentCompareJob / AnalyzeTextJob
               └── [Concurrent] FilteredDeleteScanJob / ExportListJob / CopyDirTreeJob / DiffFetchJob / EditWriteBackJob
```

## 実行レーン（#445）

ジョブは `FileJob::lane()` が返す `JobLane` に応じて 2 つのレーンへ振り分けられる。

| レーン | 実行方式 | 用途 |
| --- | --- | --- |
| `Exclusive`（既定） | 投入順の待ち行列を `Dispatcher` が捌く。**既定は 1 件ずつ直列**。並列化（`[file_operations] parallel_transfers`, #1475）を選ぶと、`resource_keys` の交わらないジョブどうしだけが並走し、交わるジョブは投入順のまま | ファイル操作全般（コピー/移動/削除/作成/リネーム/一括リネーム/属性/圧縮/展開/分割/結合/同期の実行など）。クラウドストレージで時間がかかり得るため既定は全て直列。 |
| `Concurrent` | ジョブごとに `thread::spawn`（**無制限・並列**） | 読み取り系（一覧取得・ツリー展開・ロール解決・並べ替え計算・プレビュー生成・ショートカット解決）と、読み取り主体で他のファイル操作をブロックすべきでない走査（ビュー設定のサブツリー適用・フォルダー同期の走査）。例外として、書き込みを伴うが Concurrent で走るジョブもある（リモート編集の書き戻し `EditWriteBackJob`、一覧の書き出し `ExportListJob`）。 |

`Concurrent` を返すジョブは以下のとおり（2026-10 時点で 22 種。増減したらこの表も直す）。

| ジョブ | `op_type` | 導入 |
| --- | --- | --- |
| `ListDirectoryJob` | `LIST_DIR` | #451 |
| `TreeExpansionJob` | `TREE_EXPAND` | #452（宛先は `ExpansionTarget`（6 種）。ツリー展開・パンくずのシェブロンフライアウト #825・プレビューの隣フォルダー探し #1408・パス補完 #1377 / #2317・カスケード宛先メニュー #1359 が共用） |
| `RoleResolveJob` | `ROLE_RESOLVE` | #477 |
| `ApplyViewPropsJob` | `APPLY_VIEW_PROPS` | #485 |
| `SortJob` | `SORT` | #540 |
| `PreviewJob` | `PREVIEW` | #795 |
| `SyncScanJob` | `SYNC_SCAN` | #940 |
| `ShortcutResolveJob` | `RESOLVE_SHORTCUT` | #1054 |
| `DuplicateNameResolveJob` | `RESOLVE_DUPLICATE_NAME` | #1087 |
| `FileHashJob` | `HASH_FILES` | #643 / #1240 |
| `FolderSizeJob` | `FOLDER_SIZE` | #39 |
| `DuplicateScanJob` | `FIND_DUPLICATES` | #879 |
| `VerifyChecksumJob` | `VERIFY_CHECKSUMS` | #1391 |
| `MetadataScanJob` | `METADATA_SCAN` | #1385（メタデータ列・条件のための全件走査） |
| `InfoMetadataJob` | `INFO_METADATA` | #1507（詳細タブ） |
| `FilteredDeleteScanJob` | `COLLECT_FILTERED_DELETE` | #2240（条件付き削除の確認前走査） |
| `ExportListJob` | `EXPORT_LIST` | #1366（一覧の CSV/TSV エクスポート） |
| `CopyDirTreeJob` | `COPY_DIR_TREE` | #1365（フォルダー構造のコピー） |
| `ContentCompareJob` | `COMPARE_CONTENT` | #1349（フォルダー比較マークの内容比較） |
| `DiffFetchJob` | `FETCH_FOR_DIFF` / `FETCH_FOR_EDIT` | #1382 / #1458（リモートのファイルを一時ファイルへ取得。取得の目的で `op_type` が変わる） |
| `EditWriteBackJob` | `EDIT_WRITE_BACK` | #1458（リモート編集の書き戻し） |
| `AnalyzeTextJob` | `ANALYZE_TEXT` | #1369（文字コード・改行コードの判定） |

**進捗ダイアログを出すかはレーンではなく `op_type` で決まる。** どちら扱いかは `op_type` 定数と同じ
入力から `define_file_ops!` が宣言する `file_op::CompletionRoute` が正典で、
`FileOperationController::handle_file_op_complete` は `completion_route(op_type)` だけを見る
（列挙を受信側に持たないので、新しいジョブを足したときの載せ忘れが起きない）。

| `CompletionRoute` | 扱い | 該当 `op_type` |
| --- | --- | --- |
| `Dedicated` | 汎用の完了経路（進捗ダイアログ・processing カウント・全ペイン再列挙）から除外し、結果データは専用の `AppMessage` バリアントが運ぶ | `LIST_DIR` / `TREE_EXPAND` / `ROLE_RESOLVE` / `METADATA_SCAN` / `SORT` / `PREVIEW` / `INFO_METADATA` / `RESOLVE_SHORTCUT` / `RESOLVE_DUPLICATE_NAME` / `FOLDER_SIZE` |
| `Generic` | 汎用の完了経路に載せる | 上記以外（書き込み系全般 ＋ `APPLY_VIEW_PROPS` / `SYNC_SCAN` / `EDIT_WRITE_BACK`） |
| `GenericNoRefresh` | 汎用の完了経路に載せるが、**再列挙（`refresh_ui_after_op`）だけ飛ばす**。進捗ダイアログ・processing カウント・エラー通知は `Generic` と同じ | `HASH_FILES` / `FIND_DUPLICATES` / `VERIFY_CHECKSUMS` / `COLLECT_FILTERED_DELETE` / `EXPORT_LIST` / `COPY_DIR_TREE` / `COMPARE_CONTENT` / `FETCH_FOR_DIFF` / `FETCH_FOR_EDIT` / `ANALYZE_TEXT` |

`Dedicated` にする理由は 2 つある。完了で再列挙すると読み取り系ジョブが再投入されて無限ループになる
こと（#477 で `ROLE_RESOLVE` の漏れによりフリッカが発生した）、そしてループにならなくても背景ソートは
完了ごとに全ペイン再列挙を招き、重いソートを UI スレッドから外した #540 の意図をその再列挙が相殺する
こと（#1098）。`Generic` 側は投入時に processing カウントを +1 していることが前提で、増やさずに完了
すると減算だけが走り「処理中 N 件」が過少になる（#1098 で `SORT` が実際にそうなっていた）。

Concurrent レーンでも `APPLY_VIEW_PROPS` / `SYNC_SCAN` / `HASH_FILES` / `FIND_DUPLICATES` を汎用側へ
載せているのは意図的で、進捗ダイアログに載せてそのキャンセルボタンで中断できるようにするため。
`APPLY_VIEW_PROPS` / `SYNC_SCAN` は総数が走査完了まで未知なので `total_items = 1` の件数バー無し表示で、
走査済み件数を項目名欄に出す。`HASH_FILES`（#643）は対象が投入時に確定しているため件数バーも使え、
全対象のサイズを先に合計できるので `ByteProgressScope::Job` を名乗って転送速度・残り時間（#904）まで
出せる。

`HASH_FILES` はハッシュ計算に加えてデジタル署名（Authenticode）の検証も行う（#1240）。**`WinVerifyTrust` は
失効確認（CRL / OCSP）でネットワークに出るため、UI スレッドから呼んではならない**（#1198 / #1206 / #1214）。
このジョブに載せているのはそのためで、対象がローカルのときだけ呼び出し側（`FileVerifyController`）が
`SignatureVerifier` を渡す。ジョブ側でパスの見た目からローカルかどうかを判定してはいけない（アーカイブ内の
項目も絶対パスに見える）。`WinVerifyTrust` 自体は中断できないので、キャンセルの判定はファイル単位になる。

ハッシュ（`open_read`）と署名（`WinVerifyTrust` がパスから開き直す）は**別々にファイルを開く**ため、
その間に差し替えられると異なる実体の結果が 1 行に並ぶ。ジョブは読み取りの前後で
`SignatureVerifier::identity`（ボリューム連番・128 bit ファイル ID・サイズ・更新日時・変更時刻）を
突き合わせ、変わっていればそのエントリを失敗として返す（片方だけ残すと、残した側が確かめ済みに見える）。
**サイズと更新日時だけでは足りない**（同じ長さへ差し替えて日時を書き戻せば一致する）。目印を取得
できなかった場合も「変わっていない」とは言えないので、理由を分けたうえで同じく失敗として返す。

`FOLDER_SIZE`（#39）は同じ読み取り専用の走査でも `Dedicated` にしてある。**進捗ダイアログを出さない**
ためで、オンデマンドで気軽に押す操作のたびにダイアログが開いては閉じるのを避ける（`GenericNoRefresh` でも
進捗が届いた時点でダイアログは開く）。総数が走査完了まで未知なので件数バーも使えず、汎用側に載せる利点が
無い。代わりに途中経過と結果を `AppMessage::FolderSizeUpdate` でステータスバーへ流し、中断は UI 側の
`request_cancel`（移動・再要求）で起こす。通知は `FolderSizePhase` を持ち、**中断を完了と区別する**——
同じ扱いにすると途中までの合計が最終値の顔で表示に残る。

`FIND_DUPLICATES`（#879）は**同じジョブの中で両方を使う**。列挙のあいだは分母が無いので
`ByteProgressScope::Calculating`（#1234）で「計算中」と言い、走査が終わって候補が確定してから
`Job` へ切り替えて件数バーと残り時間を出す。速度推定は `Calculating` のあいだサンプルを積まないので、
分母が判明した瞬間に「それまでに進んだぶん」を一気に足した初速の跳ねは起きない。

`HASH_FILES` / `FIND_DUPLICATES`（と、同じ理由で表に挙げた他の `GenericNoRefresh`）が `GenericNoRefresh` なのは、
**読み取るだけで何も変えない**（一時ファイルや新しい出力ファイルを作るだけで、表示中の実体は変わらない）ため。
なお `FIND_DUPLICATES` の結果ダイアログから削除へ進んだ場合は、別途 `DELETE_ITEMS` が投入される
（そちらは当然 `Generic` として再列挙する）。完了で再列挙しても
新しい情報は 1 つも得られないのに、両ペインの選択状態が揺れ、クラウド FS では不要な一覧 API を叩く。
`APPLY_VIEW_PROPS` はビュー設定を実際に書き換えるので再列挙が要る。`SYNC_SCAN` も走査自体は何も
変えないが、続く `SYNC_APPLY` の前提となる一覧の鮮度に関わるため現状は `Generic` のまま（切り替えは
別途検討）。

待機中のジョブを一覧で見せる UI（#1354）と、宛先デバイス単位でこのレーンを分割して無関係な操作を
並列化する案（#1475）の検討結論は [job_queue_visibility.md](job_queue_visibility.md) にある。

### 資源キーと並列化（#1475）

`Exclusive` レーンは `Dispatcher`（`job_manager.rs`）が持つ投入順の待ち行列 1 本と、実行中ジョブが
保持しているキーの集合とで構成する。設定 `[file_operations] parallel_transfers`（既定 `false`）が
オフの間は、投入されたジョブに解決を行わず一律 `ResourceKey::All` を与えるので #445 以来の FIFO 直列と
変わらない。オンにすると、各ジョブが宣言する `FileJob::resource_keys()` が交わらないジョブどうしだけを
並走させる（規則は `job_manager::scheduler`）。

**キーの種類と解決順**（`ResourceKey`。`domain::file_system`）:

| 種類 | 対象 | 解決 |
| --- | --- | --- |
| `Volume` | ローカルボリューム・書庫内 | ネットワーク判定が先（`is_network_path`）。ネットワークでなければボリューム GUID（`GetVolumeNameForVolumeMountPointW`）。ドライブレターでは代用しない。ただし `subst` ドライブはボリュームのマウントポイントではなく GUID が引けないので、`QueryDosDeviceW` で実体のパスへ読み替えてから解き直す（`resource_key.rs` の `subst_target`。入れ子は `MAX_SUBST_HOPS` まで）。書庫内パスは**書庫ファイルが載っているボリューム**のキーになる（`ArchiveFileSystem::resource_key`。引数のパスは見ない） |
| `Share` | ネットワーク共有 | ネットワークなら UNC へ正規化（割り当て済みドライブは `WNetGetUniversalNameW` / `WNetGetConnectionW`）してから `\\server\share` を取る |
| `Instance` | クラウド / 接続型 FS（`FileSystem::resource_key` の既定 `None`） | 委譲ラッパーを剥がした基底 FS インスタンス（＝アカウント）の番地（`resource_key_of`。`is_same_filesystem` と同じ取り方） |
| `All` | 解決に失敗した、または宣言しない FS の既定値 | 他のあらゆるキー（`All` 自身も含む）と競合する。安全側（＝常に直列化される）へ倒す |

**比較規則**: `Volume` / `Share` は大小を区別せず比べる（`infrastructure::path_identity::same_wide`。
`\\SERVER\Share` と `\\server\share` は同じ共有）。`ResourceKey` は比較器（`PartialEq` / `Hash`）を
持たず `HashMap` の鍵にはしない——保持中のキーは同時実行ジョブの数だけしか無いので、`Vec` に持って
線形に比べる。

**予約の規則（追い越し禁止）**: ジョブが走り出せるのは、保持中のキーとも、自分より前で待っている
ジョブのキーとも交わらないときだけ（`scheduler::runnable`）。走り出せないジョブのキーも予約済みとして
後続に見せる——そうしないと、混雑したキーを待つ大きな転送の脇を無関係な小さなジョブが延々と追い越し
続けられる。例: A（`C:`→`D:`）が走っている間に B（`D:`→`E:`）・C（`E:`→`F:`）・X（`X:`→`Y:`）が
投入されると、B は `D:` が空くまで待ち、C は B が予約した `E:` を追い越せずに待つ（A と C は
キーが交わらないので本来は同時に走れるが、C が B を追い越すことは禁じる）。X は誰とも交わらない
のですぐ走る。

**宣言するのは転送系 5 型**（`CopyJob` / `MoveJob` / `DuplicateJob` / `CompressJob` / `ExtractJob`。
`transfer_keys` ヘルパーが各項目の `(FS, パス)` と宛先の `(FS, パス)` から組む）で、それ以外
（リネーム・削除・作成・同期の適用・ごみ箱からの復元等）は `FileJob::resource_keys` の既定
（`vec![ResourceKey::All]`）のまま——触る場所が投入時に全部わかっている操作だけに限ってある。

**キーはディスパッチャスレッドで解く**（`submit()` を呼ぶ UI スレッドでは解かない）。
`WNetGetUniversalNameW` による割り当て済みネットワークドライブの UNC 化は実 I/O を伴いうるため。
並列化がオフの利用者には、この Win32 呼び出しもスレッドの並走も一切増やさない——`Submit` 受信時に
即 `ResourceKey::All` を積むだけで済む。**項目は 1 件ずつ解く**（`transfer_keys`）——同じ親を持つ
兄弟でもマウントされたフォルダー / ジャンクションは別のボリュームに解決されるので、親からは
推定しない。使い回すのは共有（`Share`）を同じドライブレターで引いたときだけ（1 レター ＝ 1 共有
なので推定ではない）。1 か所でも `All` に落ちたジョブは `All` だけを持つ（安全側の既定を畳み込みで
消さない）。

ジョブ由来モーダル（上書き確認・書庫パスワード）の排他は、#1475 より前はレーンが 1 本であることが
根拠だったが、レーンが並走しうるようになったので `Win32JobUiDelegate` の門（`modal_gate`）へ移した
（下記「UI 委譲インターフェース」参照）。

## FileJob トレイト

各操作は `FileJob` を実装した struct として表現される。

```rust
pub trait FileJob: Send {
    fn op_type(&self) -> usize;                              // file_op::* （完了通知に載せる種別）
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError>;
    fn lane(&self) -> JobLane { JobLane::Exclusive }         // 実行レーン（既定は Exclusive）
    fn resource_keys(&self) -> Vec<ResourceKey> { vec![ResourceKey::All] } // 並列化キー（既定 All。#1475）
}

pub struct JobContext<'a> {
    pub job_id: JobId,                                       // 結果通知へ自身の JobId を載せる用
    pub progress: &'a (dyn Fn(ProgressInfo) + Send + Sync),  // 進捗コールバック
    pub cancellation_token: &'a AtomicBool,                  // キャンセルトークン
    pub ui: &'a dyn JobUiDelegate,                           // 上書き競合などの UI 委譲先（#446）
    pub archive_password: Option<&'a ArchivePassword>,       // 暗号化書庫の鍵の預かり所（#1397 / #2187。None は鍵を尋ねない経路）
    pub transfer_undo: RefCell<Option<TransferUndoInfo>>,    // copy/move が実宛先を書き戻す枠（#560）
    pub transfer_report: RefCell<Option<TransferReport>>,    // 運ばれなかった項目の記録枠（#1904）
}
```

`execute()` が対応する `FileSystem` 能力トレイト（`WritableFileSystem` / `CompressibleFileSystem`）を
呼び出す。`CopyJob` / `MoveJob` は **ネイティブ転送 / ストリーミングの分岐を内部に持ち**、透過的に扱う。

### per-item FS とグルーピング（#457 / #1644 / #1757）

`CopyJob` / `MoveJob` / `DeleteJob` は **項目ごとに出所 FS を持つ** 入力 `items: Vec<TransferSource>`
（`{ path（FS 境界形）, name（表示名）, fs（出所 FS） }`）を受け取る。1 ユーザー操作＝1 ジョブを
保ったまま、単体/複数、さらに **複数 FS 跨ぎの選択** を統一的に扱える。

多 FS の選択を作るのは横断集約一覧（`pinned://` / `tag://{id}`）で、UI 側の解決は
`FileOperationController::selection_transfer_sources` に閉じている（#1644。詳細は
[listview.md](../specs/ui/listview.md) の内部 D&D の節）。全項目が同一 FS の呼び出し元
（通常の一覧・ツリー・`CF_HDROP`）は `TransferSource::all_from` で組み立てる——**入口は 1 つ**で、
単一 FS 用の別 API は持たない。

`execute()` は items を出所 FS の **インスタンス同一性**（`is_same_filesystem` = `Arc::ptr_eq`）で
グループ化する。転送は `(出所 FS, 宛先の相対階層)` で切り（`group_transfer_items`。相対階層は
階層再現コピー #1645）、**削除は出所 FS だけで切る**（`group_by_src_fs`）——削除には宛先が無く、
したがって「宛先の下に切るサブフォルダー」も無いので、`rel_dir` で割ると同じ FS の項目が意味の
無い理由で複数グループに分かれる。

集中複写 / 集中移動（#1479）は**グループを割らない**——所在をサブフォルダーではなく名前の頭へ
畳むので、宛先は 1 つのままだからである。畳んだ名前は `TransferSource::dest_name` が項目ごとに
運び、グループから `(パス列, 表示名列, 宛先名列)` の 3 本へ割って `copy_items` / `move_items` の
`dest_names` へ渡す。**割る場所は `TransferGroup::split` の 1 か所**にしてある（3 本を別々に
組むと、片方だけ絞ったときに黙って並びがずれる）。`dest_names` の要素が `None` なら出所の名前の
まま置く＝従来の転送で、列ごと `None` を渡すのも同じ意味になる。

集中複写 / 集中移動でマークされたのが**フォルダー**なら、`execute()` は**グループ分けの前**に
配下全階層を降りて 1 ファイル 1 項目へ展開する（#1984。`job_manager::flatten_descend`）。指示は
`TransferSource::descend`（`Descend::Flatten { separator }` / `Descend::Lift`）で項目ごとに運び、
載せるのは `apply_placement` の 1 か所——ディレクトリの項目にだけ載る。

「フォルダーの中身を引き上げ」（#1439）も同じ入口（`expand_descended` → `Descend::Lift` は
`expand_lifted`）で展開する。`Descend::Flatten` との違いは 3 つ——**1 段だけ降りる**（配下全階層は
降りない）、**名前を畳まない**（`dest_name` は付けない）、**サブフォルダーは階層ごと 1 項目**
（`Flatten` はファイルへ展開するがサブフォルダー自身は項目にしない）。器は深さ 0 の
`OpenedSource` としてだけ持ち帰る——直下の子は展開しないので、これより深い `OpenedSource` は
積まない。器と同名の子（名前の比較は出所 FS の `name_equivalence`）と、実体がフォルダーで
なくなっていた項目はどちらも運ばず `unfinished` へ載る。

**降りるのを `copy_one_item` の中に書けない**のが位置の理由である。ローカル同士のネイティブ転送
（`copy_items_partial` ＝ `IFileOperation`）はトップレベル項目のままシェルへ渡るので、器を作らず
配下を撒く判断がその内側には届かない。逆に入口で展開してしまえば、以降の項目は**すべてファイル**
になり、畳んだ名前は #1479 が両経路へ通してある `dest_name` にそのまま乗る——ネイティブ /
ストリーミングのどちらも 1 行も変えずに済む。

降下で決めてあることは 5 つ。

- **起点はマークしたフォルダーの親**（＝一覧の起点）。フォルダー自身の名前が畳んだ名前の頭に
  残るので、`img/a/x.png` と `doc/a/x.png` を同時にマークしても宛先で衝突しない。
- **サブフォルダー自身は項目にしない。** 集めるのはファイルなので、空のフォルダーは宛先に
  現れない。起点より下の reparse point には降りない（#1516）。
- **空になった出所フォルダーは、移動では消す**（#2029）。`delete_items` は空でなくても消すので
  使えない。原語は `WritableFileSystem::remove_empty_dir`——**空でなければ必ず失敗する**削除で、
  「空か」を先に列挙して確かめてから再帰削除を呼ぶ形は禁止（確認と削除の間に競争が入り、列挙が
  返さなかった子・方針どおりスキップした子・運べなかった子が残っていても消える）。ローカルの
  シェル経路が `remove_emptied_sources`（PR#1909）で `std::fs::remove_dir` に乗っていたのと同じ
  規約を FS 非依存の層へ持ち上げた形。**持たない FS は既定実装で何もしない**（消せないことは
  失うことではない。どの FS が持つかは `filesystem_requirements.md` §3.4）。展開
  （`expand_descended`）が開いたフォルダーを `OpenedSource`（起点＝深さ 0）として持ち帰り、
  `MoveJob` が運び終えたあとに**深い順**で試す——親を先に試すとまだ子フォルダーが残っていて
  必ず失敗する。深さを `path.components()` で数えないのは、フラット id の FS では 1 セグメント
  しか無いため。空でないフォルダーは原語が失敗するので残り、それは警告にしない。**対象にしない
  もの**: 列挙に失敗したフォルダー（返さなかった子が居るかもしれない）・起点が reparse point
  （`remove_dir` はジャンクションをリンク先が空でなくても消す）。copy では出所が残るのが正しいので
  呼ばず、中断した move も呼ばない（利用者が止めたのだからクラウドへ往復を足さない）。失敗した
  転送では呼ぶ（運べた子のぶんだけ空になった殻を残さない）。
- **降下した move も可逆**（#2030 / #2033）。`OperationRecord::Move` が `undo_placements`（宛先
  パス → 戻し先の相対階層と元の名前）を持ち、Undo の戻し転送がそれを `TransferSource::rel_dir` /
  `dest_name` に載せる。`ensure_dest_subdir` が中間フォルダーを作るので、転送の仕組みは
  1 行も変えていない。判断は投入側から記録側へ移った——投入側は降下の有無に関わらず
  `selection_src_parent` をそのまま渡し、記録側（`build_transfer_record` /
  `build_partial_transfer_record`）が `PendingTransfer::descended` を見て組む。
- **材料は綴りではなく実名**（#2033）。展開（`expand_descended`）は降りる過程で「その枝の実名
  セグメント列」と「ファイルの実名」を持っているので、それを `DescendedPlacement` として
  `TransferUndoInfo::descended_placements`（キーは出所パス）へ積み、記録側は境界パスの綴りを
  一度も読まない。#2030 は実績パスを `strip_prefix` で割っていたが、それが成立するのは境界形の
  セグメントが復号済み実名である FS だけで、フラット id のクラウド（`gdrive://{id}` /
  `box://{id}`。親子に包含関係が無く割れない）と https:// URL のクラウド（SharePoint /
  OneDrive / Dropbox。割れはするがパーセントエンコード済みで実名でない）が非可逆のまま残って
  いた。後者はとくに危うく、`Photo%20Album` を実名として受け取った `create_dir` が**その綴りの
  フォルダーを作って成功を返す**——「戻せない」より悪い。実名を運ぶ形にしたことで両方が同じ
  経路に乗る。**それでも導けなければ非可逆**（`Opaque`）で、判断は `origin_of` の 1 か所
  ——一覧が所在を載せている項目（戻し先からの相対を組む材料が無い）と、1 段の子として解釈
  できない綴りが混ざる場合。
- **copy も同じ配置を積む**（#2033）。copy の Undo は生成した宛先をごみ箱送りするだけなので
  戻し先は要らないが、**Redo は前向きの配置を要る**——投入時の配置のキーは展開前のフォルダーで、
  展開後のファイルでは引けないため、無いと Redo だけが宛先直下へ元の名前で落ちる。

進捗の分母は展開後に確定するので、`cross_fs_copy_items` の `total_items` は**真のファイル数**に
なる（#904 / #1234）。列挙中は `processed_items` が 0 のままの通知を間引いて出す——進捗ダイアログ
は `processed_items > 0` になるまで現れないので、分母だけが先に届く。列挙はジョブスレッドで走り、
1 項目ごとに中断を見る（クラウドでは列挙自体が遅い。#445）。

**画面に出ている間の分母がこの値とは限らない。** 実測（#1984 の実機検証。100 ファイルを
ローカル → ローカルへ）では、件数バーの上限が `0 → 64 → 100 → 66 → 6600` と動いた。

- `64` は列挙中の中間通知（`PROGRESS_EVERY`）、`100` が展開後の確定値。どちらも
  ダイアログが**まだ非可視**の間の値である。
- `66` / `6600` は転送が始まってからの値で、ネイティブ経路（`IFileOperation`）の
  `progress_sink` が**作業単位**を `total_items` に載せるため（2 MiB / 32 KiB = 64、
  100 件で 6600）。#904 / #1234 の既存仕様で、降下集約が持ち込んだものではない。
- さらに、`FileOperationWindowsNotifier::notify_progress` のジョブ単位 100ms スロットルが
  `collecting(64)` 直後の `collecting(100)` を捨てることがある（列挙が 100ms 未満で終わり、
  かつ 64 件を超える木で起きる）。捨てられても害は無い——その値が使われるのはダイアログの
  生成時だけで、可視になる前に転送側の通知が上書きするからである。

つまり**確定した分母を利用者が見るのは、ネイティブ経路を通らない転送（FS 跨ぎ）だけ**である。

`DeleteJob` はグループごとに `delete_items_partial` / `delete_items_permanently_partial` を
呼ぶ。**途中で失敗しても、そこまでの実績を `?` の前に `transfer_undo` へ書く**（#1720 の型）。
これを書かないと、実体が消えているのに履歴へ何も載らず、直後の `Z` が一つ前の無関係な操作を
取り消す。

**`Result` は「成功」と「実績」を同じ枠に載せている。** `delete_items` は「`Ok` なら全件」の
契約なので、**グループ内の部分失敗を表せない**——2 件のうち 1 件がロックで残ると `Err` になり、
ごみ箱へ入った 1 件が戻り値から消える。実績を別の枠（`DeleteOutcome`）で返す `*_partial` を
呼ぶのはそのため（#1764。`copy_items_partial` / #1720 と同型）。既定実装が `delete_items` へ
委譲するので、部分成功を返せる FS だけが override すればよい。

`TransferUndoInfo` の主な枠は役割が違う（実体は 14 フィールド前後で、ここは削除の判断に関わるものを挙げる。
網羅は `TransferUndoInfo` の定義を正典とする）。

| 枠 | 意味 |
| --- | --- |
| `items` | **復元の材料**（捕捉した `(元パス, ごみ箱内パス)`） |
| `deleted_paths` | **消えたものの同一性**（材料を持たない FS でも埋まる） |
| `deleted_src_fs` | `deleted_paths` の各項目の**出所 FS**（同順・同数。#2073） |
| `changed_any` | **実体が 1 件以上動いたか**（同一性を名指しできない実変更でも真。復元も使う） |
| `clean` | **出所 FS が 1 つか**（削除では取りこぼしを表さない） |

**「消えたか」を `items` の件数で測ってはいけない。** 材料を持たない削除が 2 種類ある——恒久
削除はごみ箱内パスがそもそも生まれず、捕捉非対応の FS（クラウド等）は削除に成功しても
`delete_items` が `Ok(Vec::new())` を返す。件数で見ると、どちらも「何も起きなかった」と読める。

**`deleted_src_fs` は `deleted_paths` を FS 跨ぎで区別するための列**（#2073）。境界パスは FS を
持たないので、横断集約一覧から別の接続先の同じパス（`/home/a.txt`）を同時に消すと、パスだけでは
どちらが消えたか言えない。ジョブは出所 FS ごとに束ねて削除しているので、そのグループの FS を
`deleted_paths.extend` と同じ場所で同数だけ伸ばす。読むのはタグ追従（`TagFollowPlan::Forget`）
だけで、履歴は複数 FS の削除を `Opaque` に倒す。

**`deleted_paths` と `changed_any` を兼ねてもいけない。** `deleted_paths` は消費者（履歴の
絞り込み・タグ追従）が「この項目に触ってよい」と読む枠なので**控えめ**でなければならない
——実際には残っている項目を載せると、実在するファイルのタグが黙って消える。`changed_any` は
「履歴を飛び越えさせない」ための枠なので**強気**でなければならない——名指しできないだけで
実体が失われていることがある（S3 でフォルダーの配下キーだけ消えた／`Advise` が通らず捕捉が
1 件も立たなかった）。`changed_any == true && deleted_paths.is_empty()` は正常な状態である。

`changed_any` に削除固有の名前を付けないのは、**印を要する操作が 2 つある**から（#1784）。
ごみ箱からの復元（`RestoreAllItemsJob`）も同じ枠へ実績を載せる——あちらは逆に、`Result` の
成功が実変更の代理にならない（空のごみ箱でも実行でき、`undelete` はキャンセルでも `Ok` を
返す）ので、印だけが判定材料になる。判定規則は `UndoController::has_mutation_evidence`。

取りこぼしを `clean` で畳まないのは、履歴が**実際に消えた分だけ**を記録する形だから
（`build_delete_record`。[undo_redo.md](undo_redo.md) の「記録するのは『実際に消えた分』だけ」）。
`clean` に残したのは出所 FS の本数だけで、複数なら全件捕捉できても可逆レコードには載せられない
——逆操作も再削除も単一 FS へ投げる形だから（投入側の `PendingDelete::from_sources` と二重に
倒してある）。

### 削除ジョブと仮想ごみ箱（#1434）

通常削除（`permanent == false`）の `DeleteJob` は、`virtual_trash: Option<VirtualTrashPolicy>` が
`Some` のとき、各グループの項目を `split_virtual` で次の 2 つに分ける。

1. **仮想ごみ箱へ退避する分** — `WritableFileSystem::supports_virtual_trash(path)` が真で、
   退避フォルダーの配下ではない項目（配下を退避すると自分自身へ入れ子になる）。
2. **従来どおり消す分** — それ以外。シェルのごみ箱送り、または FS の恒久削除。

退避する分は `trash_into_virtual`（`virtual_trash_jobs.rs`）が次の順で進める。

1. **サイズ測定** — 動かす前に合計を測り、`max_bytes` を超えれば `AppError::VirtualTrashTooLarge`
   で**何もせず**返す。測れなかったときも同じ。
2. **期限切れの掃除** — 名前が器の形のものだけ恒久削除する。失敗は削除を止めない（ログのみ）。
3. **器とマニフェスト** — `<root>\<YYYYMMDD-HHMMSS-xxxxxxxx>\` を作り、`manifest.toml` を書く。
4. **移動ジョブの再利用** — 元の親ごとの番号を `rel_dir` として `MoveJob` に渡す。部分失敗・照合・
   出所が残った項目の扱いは移動と同じ規約に乗る。
5. **実績の読み替え** — 移動の実績のうち「出所が消えたもの」だけを退避扱い
   （`TransferUndoInfo::virtual_trashed` / `virtual_trash_fs`）にし、`deleted_paths` と
   `changed_any` にも載せる。出所を消せなかった**ファイル**の退避先の複製は消す（1 回の削除の
   成否で、出所は無傷）。**フォルダー**は消さない——接続型の再帰削除は子を順に消し、途中で止まると
   トップレベルが残る（`retained`）が、配下の無変更は保証されない。複製は消えた子の唯一のコピー
   なので器ごと残し、記録には載せずに `outcome.partial`（実変更の印）だけを立てる。1 件も退避
   できず部分削除も無ければ器ごと消す。

グループの先頭で退避を処理し、失敗なら `?` で抜ける——実績は抜ける前に書く規約のとおり。
恒久削除（`permanent`）には効かない。

#### manifest・一覧・完全削除・復元画面からの戻し（#2714）

- **manifest の元の場所** — 各項目に `location`（`FileSystem::item_location` が返す正規 URL。再起動後も
  同じ FS へ解決できる。Local / SFTP・FTP / WebDAV / S3 が実装）と `partial`（出所の削除が途中で止まった
  フォルダー。退避後に manifest を書き直す）を書く。これらの無い旧形式は、`restore_target` が
  ローカルの絶対パスだけ補い、それ以外は戻し先なし（戻せない）になる。
- **一覧** — `application::virtual_trash_catalog::list_entries` が退避ルート直下の**退避単位の形の名前だけ**
  を新しい順に読む（利用者が置いた物は出さない）。実体の残る項目だけを返し、読めない manifest の単位は
  `unreadable` にする。
- **完全削除** — `DiscardVirtualTrashJob`（`file_op::DISCARD_VIRTUAL_TRASH`）。対象がルート外・ルート自身
  でないかを**先に全件検査し、1 件でも違反があれば何も消さない**。消した結果、空になった退避単位は
  片付ける。
- **復元画面の戻し** — 既存の `RestoreVirtualTrashJob` を**退避単位ごとに 1 本**投入する。元の FS は
  manifest の場所からアクティブペインのナビゲーターで引き当て、引き当てられない単位は投入しない。

**退避するのは利用者が削除として選んだ操作だけ**である。`DeleteJob` の `virtual_trash` は
既定で `None` で、方針を載せるのは `JobManager::request_delete_items_to_virtual_trash` だけ——
呼ぶのは一覧・ツリーの削除（`FileOperationController::submit_delete` に `virtual_trash = true` を
渡す経路。条件付き削除を含む）と、退避した削除のやり直し（`Y`）。`request_delete_items` は
方針を載せない。これを使う次の経路は退避しない。

- **Undo の生成物の削除**（コピー・作成・複製・一括作成・ショートカットの取り消し）——退避すると
  上限で取り消しそのものが止まり（NAS へ 3 GiB コピーして `Z`）、上限以下でも取り消すたびに
  生成物の複製が退避フォルダーへ溜まる。
- **外部への移動の出所削除**（`submit_virtual_move_delete`, #597）——中身は移動先へ運び終えて
  いるので、退避すると転送量が倍になり、上限で移動が「コピーだけ」に終わる。

`DeleteJob` を通らず、FS の削除（`delete_items` / `delete_items_partial`）を直接呼ぶ次の経路も
退避しない。

- **移動の出所削除** — 運んだ先に中身があるので、出所の複製を退避しても意味がない（移動の
  Undo も宛先側で行う）。
- **リンクの Undo** — 作ったリンクを消すだけで、中身は別の場所にある。
- **フォルダー同期の適用・ファイル分割** — ジョブ内部の後始末（同期の削除計画の適用・分割や
  結合の途中失敗で出た生成物の片付け。`file_split.rs`）であり、利用者が削除として選んだ
  ものではない。

上限（`max_bytes`）は**出所 FS のグループごと**に測る。横断集約一覧で複数の FS を同時に消すと、
前のグループが退避されたあとで後ろのグループだけが上限で止まりうる（グループごとに実績を
書く削除ジョブの規約どおり、止まる前に退避した分は記録に載る）。

転送（`CopyJob` / `MoveJob`）はグループ単位で次のいずれかへ振り分ける。

- ネイティブ転送: グループの出所 FS が宛先と **同一インスタンス** かつ
  `WritableFileSystem::supports_native_transfer()`（既定 `true`）のとき、ネイティブの
  `copy_items` / `move_items` を一括使用。`MoveJob` のネイティブグループはアトミック移動（コピー＋削除不要）。
  この経路は `cross_fs_copy_items` を通らないため、**衝突解決は FS 側の責務**になる（下記参照）。
- ストリーミング: 異 FS／別アカウントの同種クラウド／ネイティブ転送非対応の同一 FS は
  `cross_fs_copy_items`（ストリームコピー＋競合解決）へフォールバック。`MoveJob` のストリーミング
  グループは「コピー → コピー成功項目のみ削除」で実現する。
  - インスタンス同一性で判定するため、別アカウントの同種クラウド（例: 個人 OneDrive ＋ 職場 OneDrive）が
    誤って「同一 FS」と判定され、別アカウント間でサーバーサイド copy を試みることはない（#456）。
  - **委譲ラッパーは同一性を答える前に剥がす**（#1763）。`FileSystem::delegation_base` を名乗る FS
    ——検索結果の `SearchFileSystem`——は `as_writable` / `as_shell_actionable` / `as_web_openable` を
    基底 FS へそのまま流すので、実際に `copy_items` を実行するのは基底である。ラッパー自身の番地で
    答えると基底がまったく同じでも「別の FS」になり、ローカル→ローカルの転送までストリーミング経路を
    通っていた。剥がすのは委譲の層だけで、剥がした後の基底どうしには上の規約がそのまま効く
    （ごみ箱基点の検索は `ShellFileSystem`、クラウド基点は各クラウド FS のままである）。
  - **宛先に実体を作るのは `open_read` に成功してから**（#1878）。フラット id の FS
    （`requires_create_before_write()` が真＝Box / Google Drive）は `open_write` に実 id が要るので
    書き込み先を `create_file` で先に作るが、それを `open_read` より前に置くと、**出所を読めなかった
    ときに名前まで正しい 0 バイトの器だけが宛先に残る**——利用者からは「コピーできたが中身が空」に
    見え、失敗したことすら伝わらない。到達性は `open_read` が失敗しうる組み合わせすべて
    （Google Drive の**書き出しに対応しない**ネイティブ形式 #1868 / Box の `web_link` #1864 /
    通信断・クォータ超過。#1874 で書き出せるようになった種別はここを通らず `open_export` を通る）。
    `copy_one_item` は書き込み先の**決定**（衝突解決・別名採番）と**実体化**を `PlannedWriteTarget`
    で分け、実体化だけを `open_read` の後ろへ置いている。**失敗後に消す形は採らない**——転送は
    自動ロールバックせず部分結果を残す方針（#544 / PR#575）なので、そもそも作らない側に寄せる。
    - FS 側の遅延をやめる（#1864）だけでは閉じない。あれは `open_read` の**戻り値**で失敗を
      表面化させたもので、`create_file` がその手前にある限り器はできる。**FS の契約とジョブの
      順序は対で初めて成立する。**
  - **同じインスタンスの中で運ぶとき、出所を読み切ってから宛先を開く FS がある**（#2796）。
    `WritableFileSystem::needs_source_closed_before_write()`（既定 `false`）が真で、出所と宛先が
    同一インスタンス（`is_same_filesystem`）なら、`copy_one_item` は `open_read` の直後に出所を
    一時ファイル（`application/source_spool.rs` の `spool_source`）へ読み切って読み取りを閉じ、それから
    `create_file` / `open_write` へ進む。サイズヒントは読み切った実長。WPD は 1 台への要求を
    1 本ずつしか受けず、ダウンロードを開いたままの書き込み開始・改名（上書きの退避）を
    `ERROR_BUSY` で拒むため（[WPD 仕様](../specs/filesystem/wpd.md) §10）。進捗は 1 本のバーで、
    分母を実長の 2 倍にして前半を読み切り・後半を書き込みに充てる。別インスタンスへの転送は
    従来どおり読みながら書く。分割・結合（`file_split.rs`）も同じ判定で、分割は出所を、結合は全パートを
    1 本の一時ファイルへ読み切ってから書き込みを開き、実際に書く長さを申告する（#2800）。
  - **同じ保存先の中で、衝突の相手が出所そのものなら尋ねずに Skip にする**（#2796 / #2801）。
    `copy_one_item` は、出所と宛先が同じ保存先（`is_same_store`）で、既存の `canonicalize_path` が
    出所と一致する項目を、競合を尋ねる前に（［上書き］／［両方残す］の答えや無人モードの方針より先に）
    Skip へ倒す（スキップ一覧に載る）。［両方残す］まで止めるのは、全項目がその場なら UI が転送ごと
    捨てるのと結果を揃えるため（その場への複製は頼まれた転送ではない）。上書きは宛先を開いた時点で出所を切り詰め（SFTP の CREATE|TRUNCATE・FTP の
    `STOR`）、読み切る FS（WPD）でも自分自身へ書き戻すだけで、移動はその後に同じパスを出所として
    消す——唯一の実体が消える。UI の `is_redundant_transfer` は全項目がその場のときしか弾かないので、
    一部だけ宛先に居る項目を混ぜた選択や配下を畳む転送（#1984）は素通りする。ここに来るのは
    ネイティブ転送を使わない同一保存先の組（SFTP / FTP / WPD / 書き込み可能な書庫）だけで、REST
    系のクラウドは自前の `is_same_item` で同じことをしている。大文字小文字だけが違う名前（大小を
    区別しない SFTP サーバー）は、パスの比較では同一と分からず対象外。
  - **シンボリックリンク越しの別名は、SFTP ではサーバーの `realpath` で解決してから比べる**（#2805。
    リンクを解決するのは realpath がリンクを解決するサーバー（OpenSSH 等）で、SFTP v3 の仕様が
    保証するのは `.`/`..` の正規化だけ）。
    `/link` → `/upload` のとき、`/upload/a.txt` を `/link` へ運ぶと既存 `/link/a.txt` は出所自身だが、
    パスの文字列は違う。`ConnectionFileSystem::canonicalize_path` が provider の `canonicalize`
    （SFTP は `SSH_FXP_REALPATH`）で両側を解決するので、上の比較がそのまま同一と分かる。検索結果を
    出所にしたとき（出所 FS が `SearchFileSystem`）も、正規化は基底 FS へ委譲される。往復は
    衝突した項目のうち生パスが違うものだけ、1 項目 2 往復で払う（生パスが一致すれば往復なしで
    同一と確定する。`canonicalize_path` を呼ぶのは競合が見つかった後）。解決できないとき
    （サーバーが応答しない・接続できない）は入力のパスのまま比べる＝従来どおり。FTP には解決手段が
    無いので、FTP 上のリンク越しの別名は見逃す。UI の `is_redundant_transfer` は UI スレッドで往復
    できないのでパスの比較のまま。

### 共有 ConflictResolver と項目単位の結果記録（#457）

- ジョブは **1 つの `ConflictResolver` を生成** し、ネイティブ `copy_items` / `move_items` と
  `cross_fs_copy_items` の各経路へ `&mut` で注入する。これにより「すべて上書き/スキップ」状態が
  ジョブ内の全グループ・全 FS を跨いで一貫する。
- `cross_fs_copy_items` は **項目単位の結果**（`ItemOutcome`: `Copied { dest }` /
  `Converted { dest }` / `Landed { dest }` / `CopiedPartial { dest }` / `Skipped` / `Failed { wrote }`）を記録して返す。これは履歴登録・Undo の基盤。
  `wrote` は失敗（中断を含む）するまでに宛先へ作った・書いた物が残るか（#2633）。残るなら
  `TransferUndoInfo::changed_any` へ写して Redo を捨てる材料にする（取り消せる項目には載せない）。
  `MoveJob` はこの記録を使って **残らず運んだ（`Copied` / `Landed`）項目のみ** を出所 FS から削除するため、
  部分失敗時に未コピー項目を消さない。`Landed`（宛先の既存フォルダーへ結合した・トップレベルの
  ファイルを［上書き］した, #2532）は運び残しが無いので出所を消すが、Undo の記録では既存物への
  着地（`TransferUndoInfo::overwritten`）として扱い、取り消せる項目にしない。`CopiedPartial`（配下に競合スキップされた項目が残る
  ディレクトリ）と `Converted`（変換して書き出した項目 #1874）は削除対象から除外する。判定は
  `sources_safe_to_delete` の 1 本。配下のフォルダーの列挙に失敗した項目は、子のファイルの
  読み書きの失敗と同じく `Failed`（fail-fast）になり一覧に載る——黙って飛ばすと運んでいない子を
  残したまま `Copied` になり、Move が出所ごと消す（#2625）。同じ合流点を通る FS 跨ぎのフォルダー同期も
  ここで止まる（読めないサブフォルダーを飛ばして完走しない）。
  - **`Converted` を `CopiedPartial` に畳まない**（PR#1884 レビュー P2）。畳むと 2 つの帰結が同時に
    効き、Move の出所削除を抑えるのと**引き換えに宛先が Undo の記録から落ちる**。変換したコピーは
    運び残しが無く、取り消し（作った `.docx` を消す）は何も失わないので、`items` には記録して
    `clean` も落とさない。Move での「宛先はできたが出所も残る」中間状態は**項目ごとに
    `TransferUndoInfo::retained_sources`** が表す（`Converted` の出所と、出所の削除で消えなかった
    出所。#2543。鍵は出所 FS と境界パスの対——`item_src_fs` と同じ理由で、横断集約一覧の別の接続先の
    同じパスを区別する）。ジョブ全体の `move_source_retained` はそこから導く。出所削除に失敗したときと
    同じ状態なので同じ印を立て、可逆 Move の記録は成功・失敗の両経路（`build_transfer_record` /
    `build_partial_transfer_record`）で抑える。
  - **Move の出所削除は `delete_items_partial` で行う。** 途中で落ちても消えた項目
    （`DeleteOutcome::deleted`）は残存に数えない（#1764 の実績同梱の規則を Move の出所削除にも
    適用）。全件を残存にすると、消えた項目の配下のタグが残骸になる。タグ追従はこの集合を見て、
    残った項目の頂点と配下を移さず写す。
  - **同じ不変条件を守る場所がもう 1 つある。** 外部 D&D の MOVE 完了は `ItemOutcome` を通らず、
    `presentation` の `deletable_move_sources` が `Collected::retained_tops` で判断する（#1535 の
    リンク省略と #1874 の変換を**同じ 1 本のリスト**へ入れる）。片方だけ直すと、外へドラッグ
    したときだけ出所の Google ドキュメントが消える（PR#1884 レビュー P1）。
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
- **`items` の各項目の出所 FS を `item_src_fs` に同順・同数で添える**（#2073）。`items` の出所側は
  FS を持たない境界パスなので、横断集約一覧で別の接続先の同じパスを同時に運ぶと、宛先の対から
  どちらの項目かを区別できない。`TransferUndoAccumulator::add_native` / `add_streaming` は
  グループの出所 FS を受け取り、`items.push` と同じ場所で `item_src_fs` を伸ばす（複製ジョブも
  同じ列を埋める）。読むのはタグ追従（`TagFollowPlan::Transfer`）だけ——Undo 基盤は複数 FS の
  転送を `Opaque` に倒すので、`items` の突き合わせは単一 FS＝境界パスが一意のときしか走らない。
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
    fn ask_overwrite(&self, conflict: &ConflictInfo, multiple: bool) -> OverwriteChoice;
    /// 暗号化書庫のパスワード（#1397）。None は利用者の中断。既定は尋ねずに中断
    fn ask_archive_password(&self, archive_name: &str, retry: bool) -> Option<String> { None }
}
```

- **比較材料**（#801）: `ConflictInfo` はファイル名に加え、コピー元とコピー先それぞれの
  `ConflictSide`（サイズ・更新日時・ディレクトリか）を運ぶ。ダイアログはこれを並べて新しい方 / 大きい方を
  示す。FS によって取れない値があるためどのフィールドも `Option` で、取れなかった行は空のまま出す。
  宛先側は競合検出の往復で既に取れており、コピー元側だけが 1 往復増えるが、走るのは
  **材料が要るときだけ**である（`ConflictResolver::needs_conflict_info()`（`domain/job_ui.rs`）が偽、つまり
  「すべて〜」が確定した後や、名前を見ずに答えが決まる無人モードの方針では収集ごと省き、`ConflictInfo::named()` を渡す）。
  **「尋ねるか」ではない**（#1448）: 無人モードの「新しい方を残す」（`KeepNewer`）は delegate へ尋ねないが、両側の
  更新日時を比べるので材料は要る。ここを省かないと、
  多数選択の一括コピーで件数ぶんの往復を無駄に払う。
- **更新日時の許容誤差は `ConflictResolver` が刻む**（#1485）: `ConflictInfo::timestamp_tolerance`
  は「新しい」の印を付ける幅で、設定から来る。競合を作るのは FS 実装（クラウド / WebDAV / S3 /
  FS 跨ぎ）で、そこに設定は届いていない——**どの経路も必ず通る `resolve()` の 1 点**、delegate へ
  尋ねる直前で足す。無人モードの「新しい方を残す」はこれを見ない（ローカル同士は
  `FOFX_KEEPNEWERFILE` に預けており、許容差を渡す手段が無いため。`domain::job_ui::keep_newer`）。
- **名前は片側だけでは足りない**（#1186）: `NameEquivalence` が `Exact` でない FS
  （ローカル / OneDrive / SharePoint / Dropbox は `IgnoreCase`、Box は `IgnoreCaseAndAccents`）は
  名前を**畳んで**衝突を検出するため、`ConflictInfo::name`（これから書く名前）と宛先の実体の名前は
  食い違いうる。`Test.txt` を書こうとして `tèst.txt` に当たる、`Report.txt` で `report.txt` に当たる、
  といったことが起きる。上書きで消えるのは宛先側なので、その実名を `with_dest_name()` で添える
  （検出した経路はどこも既存の `FileItem` を手にしているため追加の往復は要らない）。ダイアログは
  `dest_name()` を見出しに出し、`names_differ()` が真のときだけ両セクションへ実名を添える。
  ここを 1 つの名前で通すと、**ユーザーは存在しないファイル名を見せられたまま上書きを承認する**。
- **状態管理**: `ConflictResolver`（ドメイン層）が「すべて上書き / すべてスキップ / すべて両方残す」状態を
  保持し、必要なときだけ delegate に尋ねる。ジョブが 1 つ生成し、`cross_fs_copy_items` および
  ネイティブ転送を行う FS（Graph = OneDrive / SharePoint、WebDAV、簡易REST三種 = Dropbox / Box /
  Google Drive）の `copy_items` / `move_items` の各経路へ `&mut` で注入することで、
  状態をジョブ横断で共有する（#457。以前は各所に `overwrite_all` / `skip_all` を直書き、または経路ごとに
  resolver を個別生成していた重複ロジックを集約）。
  **ネイティブ転送側で解決を怠ると既存を無確認で壊す**——簡易REST三種はこれを実装しておらず、
  同一アカウント内の copy/move が上書き確認を出していなかった（#1153）。
- **「両方残す」**（#801）: `ConflictResolution::KeepBoth` は「既存を残して別名で書け」という指示だけを運び、
  **名前は呼び出し側が決める**。生成規則は `application::unique_name::resolve_duplicate_name`
  （`foo.txt` → `foo~1.txt`）の単一ソースを全経路で使い、空き判定の手段だけを FS ごとに変える
  （クロス FS は `name_exists`、Graph と簡易REST三種は宛先フォルダーの列挙、WebDAV は候補名へ
  `Overwrite: F` で投げたときの 412）。Graph の `@microsoft.graph.conflictBehavior=rename` には委ねない —— 経路によって
  付く名前が変わるうえ、`conflictBehavior` 自体が OneDrive Consumer では非対応のため（#1102）。
  既存を消さないので `ConflictResolver::overwrote()` は立たず、Undo 対象から外れない。
- **注入**: `JobManager::new_with_ui_delegate(notifier, ui_delegate, ...)` で委譲先を受け取り、`JobContext.ui`
  として各ジョブへ渡す（残りの引数は読み取り系ジョブごとの結果通知先）。本番は presentation の
  `Win32JobUiDelegate`（`AtomicIsize` で保持した HWND と `DialogService` 経由でダイアログ表示）を注入する。
  `JobManager::new()` は `NoopJobUiDelegate`（常に上書き）と各 `Noop*Notifier` 既定で、HWND 不在の
  テスト・ヘッドレス向け。
- **`WritableFileSystem`**: `copy_items` / `move_items` は `owner: Option<isize>`（ネイティブ
  `IFileOperation` 用の親ウィンドウ）に加え `conflict: &mut ConflictResolver` を受け取る（#457。以前の
  `ui: Option<&dyn JobUiDelegate>` を置換）。ローカル FS は自前の競合 UI を持つため `conflict` を無視し、
  cloud FS は注入された `conflict` で競合を解決する。
- **対象外**: エラー通知（`FileOperationNotifier` → `AppMessage::FileOpComplete` → `ErrorPresenter`）と
  操作前の確認（削除確認など、UI スレッドで `DialogService` 経由）は既に疎結合のため delegate には含めない。

ワーカースレッドから同時に 2 枚のモーダルが出ないことは `Win32JobUiDelegate` の門（`modal_gate`）が
保つ。#1475 より前はレーンが 1 本であることが根拠だった（`job_ui_delegate.rs` の module doc）。

## JobManager

```rust
let items = TransferSource::all_from(srcs, names, &src_fs); // 混在なら自前で組む（#1644）
let id: Option<JobId> = job_manager.request_copy_items(items, dst, dest_fs, hwnd);
let status: Option<JobStatus> = job_manager.job_status(id);
let jobs: Vec<JobDescriptor> = job_manager.list_jobs(); // 未完了ジョブを投入順に（#2018）
```

- `request_*` メソッドは対応するジョブを生成して `submit()` し、`Option<JobId>` を返す
  （空リスト等で未投入の場合は `None`）。
- `submit()` は `JobId` を採番し、`registry` に `JobEntry`（`Queued` ＋ レーン・`op_type`・投入時刻）と
  `cancellation_tokens` にトークンを登録した上で、
  ジョブの `lane()` に応じてディスパッチャへ送る（`Submission`。ディスパッチャが資源キーを解いて
  `Pending` として待ち行列 `queue` の末尾へ積む）／Concurrent スレッドを spawn する。
  **記述子の材料が採れるのはここだけ**で、この後ジョブ本体は channel か spawn したスレッドへ渡る。
- 各レーンは受信したジョブを `Queued` → `Running` と状態遷移させながら `execute()` し、完了時に
  `FileOperationNotifier` で UI スレッドへ通知する。Exclusive はディスパッチャが走り出せるジョブ
  ごとにスレッドを起こす。
- `registry` は**実行中ジョブの追跡専用**で、完了（成功/失敗/キャンセル）したジョブのエントリは
  完了通知の直前に削除する（#450）。これにより長時間セッションでの緩やかなメモリ増加を防ぐ。
  終了状態は registry に残らないため、`job_status()` は完了後 `None` を返す（成否は通知側で伝える）。
  なお Undo/Redo は registry を参照せず、`FileOperationNotifier::notify_complete` の成否と
  `TransferUndoInfo` から独自の履歴スタックを更新する（#541）。
- **ジョブ本体の panic は `run_job` が受け止める**（#2626）。`execute()` を `catch_unwind` で包み、
  panic を `AppError::InternalError`（`error-detail-job-panicked`、panic の文言つき）へ変えて
  通常の失敗と同じく registry 削除 → 完了通知へ流す。UI 側は `Err` の完了として進捗ダイアログ・
  processing カウント・`pending_*` を片付ける。Exclusive の実行スレッドはディスパッチャへの完了を
  Drop（`DoneOnDrop`）で送るので、`run_job` の外側（完了通知など）が panic してもレーンは塞がらない。
  前提はビルドが `panic = "unwind"`（Cargo.toml に `[profile]` の `panic` 指定が無い既定）であること。
  **受け止められるのは `execute()` から Rust の呼び出しだけで戻ってくる panic に限る。** COM / Win32 の
  コールバック（`IFileOperationProgressSink` の実装など、`extern "system"` の vtable の内側）で起きた
  panic は境界を越えられずプロセスごと abort する。
  テストでは `CapturingFileOperationNotifier` が panic 由来の完了を見つけると `wait_*` で落とす——
  ジョブ内の `assert!` や mock のガード `panic!` が `is_err()` だけを見るテストで「期待どおりの失敗」に
  化けないため。panic を期待するテストは `accept_job_panics()` で作る。
  結果を専用メッセージで運ぶ `CompletionRoute::Dedicated` のジョブは、panic すると専用メッセージが
  出ない。そこで `handle_file_op_complete` は Dedicated の早期 return の内側で、panic 由来の `Err`
  （`is_job_panic`）のときだけ `release_dedicated_wait`（`file_operation_controller/dedicated_panic.rs`）へ
  回して種別ごとに待ちを解く（#2646）。**汎用経路（再列挙・processing カウント）には載せない**（#477）。
  - 作り直せる種別（LIST_DIR / TREE_EXPAND / PREVIEW / INFO_METADATA / FOLDER_SIZE）は専用メッセージの
    失敗版を組んで投函し、通常の完了と同じ受け手・借用規約を通す。TREE_EXPAND は 6 つの待ちから
    `job_id` の持ち主を探して宛先を決める。
  - 材料が UI 側に残らない種別（SORT / RESOLVE_SHORTCUT / RESOLVE_DUPLICATE_NAME / METADATA_SCAN）は
    待ちのフィールドを直接外す。METADATA_SCAN は再投入もパターンマークの適用もしない
    （決まって panic する入力で panic → 再投入のループになるため）。メタデータ条件の即時フィルターが
    掛かっていれば一覧のプレースホルダーを失敗へ切り替えて通知する——「読み込み中」の表示はジョブの
    有無でなくキーに `Unscanned` が残るかで決まるので、待ちを外すだけでは消えない。
  - ROLE_RESOLVE は何もしない。`resolve` の `Err` でも in_flight が残る既存の扱いと揃え、
    可視範囲の同期のたびに再投入して panic を繰り返さないため（範囲外へのスクロールか再列挙で解ける）。
  - 利用者の操作が無反応で終わる種別（フォルダーサイズ・ショートカットを開く・複製・待ちのあった
    パターンマーク）はエラーを通知する。例外は SORT で、通知しない（ヘッダーの表示が元の並びへ戻り、
    操作が効かなかったことは見て分かるため）。
- `list_jobs()` は**未完了ジョブ（待機中・実行中の両方）**を `JobDescriptor`
  （`JobId` / `JobStatus` / `JobLane` / `op_type` / 投入時刻）として `JobId` 昇順で返す（#2018）。
  採番が単調なので昇順＝投入順で、**同じ時刻に投入された 2 件でも並びが決定的**になる。
  完了したジョブは registry から消えるので現れない。
  **表示文言は載せない**——application 層へ i18n（`fl!`）を持ち込まないため、UI 側が `op_type` から
  引く。対象の要約（「`report.txt` ほか 3 件 → `D:\backup`」）も UI 側の持ち物で、
  `WindowState.ui.pending_op_labels` の `OpLabel` にある。
- `request_cancel(JobId)` は対象ジョブのトークンを立てる。キュー待機中のジョブも対象で、
  実行直前にトークンが立っていれば実行せず `Cancelled` として完了する。

## UI スレッドとの連携（Win32 互換）

- 完了/進捗/キャンセルは `AppMessage::FileOpComplete` / `FileOpProgress` / `FileOpCancel` で UI スレッドへ
  伝達する。搬送は単一の `WM_APP_DISPATCH` で、`LPARAM` は常に `Box::into_raw(Box<AppMessage>)` の生
  ポインタ、`WPARAM` は未使用（`0`）。#685 で旧 `WM_APP_FILE_OP_*` 等の個別メッセージから集約した。
- 進捗・完了はペイロード（`ProgressPayload` / `CompletePayload`）をバリアントに内包し、含まれる `JobId` で
  UI 側がジョブを区別してダイアログへ振り分ける。送信は `FileOperationNotifier` の本番実装
  `FileOperationWindowsNotifier`（presentation）が `post_app_message` で行う。
- キャンセルは進捗ダイアログのキャンセルボタンが `AppMessage::FileOpCancel { job_id }` を投函し、UI 側が
  `request_cancel(JobId)` を呼ぶ。`job_id` はバリアントに内包する（旧方式の `WPARAM` 搬送は廃止）。
- 進捗のスロットリング（100ms）は `JobId` 単位で行う。最終進捗（`total_items > 0` かつ
  `processed_items >= total_items`）はスロットルをバイパスし、同時にそのジョブのスロットル状態を解放する。
- 読み取り系ジョブは結果データ（`Vec<FileItem>` や解決値）を `Result<(), AppError>` に載せられないため、
  `ListDirComplete` / `ListDirPartial` / `TreeExpandComplete` / `RoleResolved` / `SortDone` / `PreviewReady` /
  `ShortcutResolved` / `DuplicateNameResolved` / `FolderSizeUpdate` の専用バリアントと、対応する専用
  Notifier トレイトを持つ。`FolderSizeUpdate`（#39）だけは完了時の 1 回ではなく**走査中も届く**
  （100ms で間引く。間引かないと小さいフォルダーが大量にある木でメッセージキューが埋まる）。
  `DuplicateNameResolved`（#1087）だけは結果を表示に使うのではなく、受け取った UI が**そこで初めて入力
  ダイアログを開く**（解決した一意名がダイアログの初期値になる）。
- 詳細なメッセージフローは [`async_message_flow.md`](async_message_flow.md) を参照。
- 未完了ジョブの一覧は `JobManager::list_jobs()`（#2018）が返し、**ジョブ一覧**（#2019、
  `presentation/dialogs/job_list_dialog.rs`）が出す。待機中か実行中かを知っているのは
  `JobManager` だけで、対象の要約を持っているのは投入時に控えた UI 側の `pending_op_labels`
  だけなので、行はその 2 つを突き合わせて組む（`presentation/components/job_list.rs`）。
  一覧からの中止は進捗ダイアログの中止ボタンと同じ `AppMessage::FileOpCancel` へ落ち、
  合流点は `handle_file_op_cancel` の 1 つのまま。
  - 旗が**項目の内部**まで届くかは FS 側の配線で決まる。複製（`DuplicateJob` →
    `WritableFileSystem::duplicate_item`）は #2066 まで旗の引数を持たず、項目の間でしか止まれなかった
    ——利用者が選ぶのは大抵 1 件なので「ジョブを中止」が一度も効かない形。いまはローカルが
    中止専用の `ProgressSink`（進捗コールバック無し）を `Advise` してシェル転送の内部で止まり、
    子を 1 つずつ運ぶ FS（REST クラウド／S3）は子の間で見る。進捗通知を足していないので
    自前の進捗ダイアログの生成条件には触れず、シェルの進行状況窓（#1021）と二重にはならない。
    **サーバー側で運ぶ Graph は旗を受けても見ない**——202 の後に打ち切れるのは monitor URL の
    監視だけで、コピーは向こうで完了し宛先が遅れて現れる。「中止」と記録した生成物は実績に
    載らず Undo できないので、止められないものを中止と言わない（完走を待って実績に載せる）。
- 完了したジョブは registry に残らない（上の #450）ので、完了通知の合流点
  `handle_file_op_complete` が `UIState::job_history`（#2020、
  `presentation/components/job_history.rs`。直近 100 件・セッション内のみ）へ種別・対象・
  結末・エラー本文を積み、ジョブ一覧の下段「完了」の区画が新しい順に出す。判断の記録は
  [`job_queue_visibility.md`](job_queue_visibility.md) の「完了ジョブの履歴」。

### 完了時アクションの台帳（#1460）

進捗ダイアログの「完了時」コンボで予約した電源操作は、**プロセス内の全窓でジョブが無くなった**ときに
実行します。`JobManager` と `processing_tasks_count` は窓ごとにある（#798）ので、窓 1 枚の数だけを
見ると別の窓のコピー中に実行してしまいます。そこで各窓が自分の「処理中」
（`processing_tasks_count > 0 || command_sequence.is_some()`）を
`presentation/windows/finish_action.rs` のスレッドローカルな台帳へ書き、判定は台帳全体で行います
（窓どうしの `WindowState` は覗き合わない）。

- 書く地点は、投入の合流点 `record_job_submission`、完了の合流点 `handle_file_op_complete`、
  内蔵コマンドの列（#1536）の開始・終了、窓の `WM_DESTROY`（`forget_window`）。**処理中のまま壊れた
  窓は孤児として数え続ける**（`JobManager` は `Drop` でジョブを止めず、完了通知は壊れた窓へ届かない。
  外して落ち着いた扱いにすると残ったジョブの書き込み中に電源を落とす）。`Dedicated` 経路は
  `processing_tasks_count` と同じ線引きで数えない。
- 全窓が落ち着いた遷移で予約があれば `AppMessage::CheckFinishAction` を**投函**する。その場で
  カウントダウンを出さないのは、落ち着いた地点が完了処理や列の判定の途中で、次の投入より先に
  判定を確定させないため。配送先で再確認してから `NextFilerFinishActionWindow` を開く。
- カウントダウン中の中断・停止・実行の判定は純関数 `tick_decision`。実行は
  `infrastructure/power.rs`、失敗と予約の取り消しは `AppMessage::FinishActionNotice`。
- 予約は台帳に 1 つだけで config には書かず、実行・取り消しで「何もしない」へ戻る。
- UI 仕様: [progress.md §12](../specs/ui/dialogs/progress.md)
- 同じ台帳の**窓ごとの**「処理中→落ち着いた」遷移で、注意喚起（#2669、タスクバー点滅・最小化からの
  復帰）の `AppMessage::RequestAttention` も投函する。こちらは全窓を待たず、配送先で「その窓がまだ
  落ち着いているか」を確かめ直す。ジョブの入力待ち（`Win32JobUiDelegate` の上書き確認・書庫の
  パスワード）はワーカースレッドから同じメッセージを投函する。判定は `presentation/windows/attention.rs`、
  UI 仕様は [progress.md §13](../specs/ui/dialogs/progress.md)

## 後続子 Issue のスコープ外

- **Undo/Redo**（`FileUndoManager` 相当）— Epic #443 の対象外。後に #541（コマンドスタック基盤）以降で
  実装し、copy/move のジョブ側配線は #560 で入った（[Undo / Redo サブシステム](undo_redo.md)）。

なお #445 で用意した Concurrent レーンへの読み取り系ジョブ移行（一覧取得 #451 / ツリー展開 #452）は
完了済みで、その後も新規の読み取り系ジョブが同レーンへ追加されている（上記「実行レーン」の表を参照）。
