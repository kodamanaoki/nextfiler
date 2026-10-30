use crate::domain::FileSystem;
use crate::domain::archive_format::CompressOptions;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileTimestamps, ProgressInfo, ResourceKey, TransferSource};
use crate::domain::fs_boundary_path::join_child;
use crate::domain::job_ui::{
    ConflictInfo, ConflictResolution, ConflictResolver, ConflictSide, JobUiDelegate,
    NoopJobUiDelegate,
};
use crossbeam_channel::{Receiver, Sender, select, unbounded};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;

use crate::infrastructure::com_scope::ComScope;

mod checksum_jobs;
mod diff_fetch;
mod edit_write_back;
mod flatten_descend;
mod image_rotate_jobs;
mod jobs;
pub(crate) use jobs::create_dirs_entry_key;
mod scheduler;
mod text_convert_jobs;
mod transfer_timestamps;
mod virtual_trash_jobs;
pub use checksum_jobs::{CreateChecksumJob, VerifyChecksumJob};
pub use diff_fetch::{DiffFetchJob, DiffFetchTarget, FetchPurpose};
pub use edit_write_back::EditWriteBackJob;
pub use image_rotate_jobs::{RotateImagesJob, RotateImagesOutcome, RotateTarget};
pub use jobs::{
    ApplyViewPropsJob, BatchRenameJob, ChangeAttributesJob, CompressJob, ContentCompareJob,
    CopyDirTreeJob, CopyDirTreeOutcome, CopyJob, CreateDirJob, CreateDirsJob, CreateDirsOutcome,
    CreateFileJob, CreateFilesFromTemplateJob, CreateFilesOutcome, CreateFromTemplateJob,
    CreateLinksJob, CreateShortcutsJob, DeleteJob, DirTreeRoot, DuplicateJob,
    DuplicateNameResolveJob, DuplicateNameResolveRequest, DuplicateReference, DuplicateScanJob,
    DuplicateScanRoot, DuplicateSeries, ExportListJob, ExportOutcome, ExportTarget, ExtractJob,
    FileHashJob, FileJob, FilteredDeleteScan, FilteredDeleteScanJob, FolderSizeJob,
    InfoMetadataJob, JobContext, JobLane, JoinFilesJob, LinkSubject, ListDirectoryJob,
    MetadataScanJob, MetadataScanTarget, MoveJob, PreviewJob, RenameJob, RestoreAllItemsJob,
    RestoreItemsJob, RoleResolveJob, ShortcutResolveJob, ShortcutResolveRequest, SortJob,
    SplitFileJob, SyncApplyJob, SyncScanJob, TreeExpansionJob, TreeExpansionProducer, UnblockJob,
    UndoLinksJob, UpdateTimestampsJob,
};
pub use text_convert_jobs::{
    AnalyzeTextJob, AnalyzedText, ConvertItem, ConvertTextJob, ConvertTextOutcome,
};

/// ウィンドウハンドルの application 境界表現。presentation 層の `HWND`（windows crate 型）を
/// そのまま受け取ると application が Win32 に依存するため、入口でこの newtype に変換して渡す
/// （変換は presentation 側の `From<HWND>` 実装が担う）。内部では即 `isize` として各ジョブへ運ぶ。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct WindowHandle(pub isize);

/// ジョブ完了通知 (`notify_complete`) に載せる操作種別。`JobManager` の各ジョブが自身の
/// 種別を返し、UI（presentation）側は受信時にこの値で分岐する。定義元は種別を発行する
/// application 側に置く。
pub mod file_op {
    /// 完了通知 (`AppMessage::FileOpComplete`) を UI 側の汎用完了経路
    /// (`FileOperationController::handle_file_op_complete`) に載せるかどうか。
    ///
    /// `run_job` は**全ジョブについて必ず** `notify_complete` を呼ぶため、結果を専用の
    /// `AppMessage` バリアントで運ぶジョブにも `FileOpComplete` は届く。どちらの扱いなのかは
    /// 実行レーン（`FileJob::lane`）では決まらない——`Concurrent` でも汎用経路に載せるものが
    /// ある——ので、操作種別ごとに `define_file_ops!` の中で宣言する。
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    pub enum CompletionRoute {
        /// 汎用完了経路に載せる。進捗ダイアログの開閉・processing カウントの減算・
        /// `refresh_ui_after_op`（全ペイン再列挙＋ツリー強制再同期）が走る。
        ///
        /// 投入側が processing カウントを **+1 していること**が前提（`with_job_manager_history`
        /// 等を通す）。増やさずにここへ来ると完了時の減算だけが走り、同時進行の操作の
        /// 「処理中 N 件」表示が過少になる。
        Generic,
        /// 汎用完了経路に載せるが、**再列挙だけはしない**（#643 レビュー指摘 P2）。
        /// 進捗ダイアログの開閉・processing カウントの減算・エラー通知は [`Generic`] と同じで、
        /// `refresh_ui_after_op`（全ペイン再列挙＋ツリー強制再同期）を飛ばす。
        ///
        /// **何も変えないジョブ**のためにある。再列挙する理由が無いだけでなく、走らせると害が
        /// ある——両ペインの選択状態が揺れ、クラウド FS では不要な一覧 API を叩く。
        ///
        /// [`Dedicated`] とは別物で、あちらは「結果を専用メッセージで運ぶので完了通知自体を
        /// 無視する」。こちらは進捗もキャンセルも使い、完了で結果ダイアログまで開く。
        ///
        /// [`Generic`]: Self::Generic
        /// [`Dedicated`]: Self::Dedicated
        GenericNoRefresh,
        /// 汎用完了経路には載せない（受信側で早期 return する）。結果データは専用の
        /// `AppMessage` バリアントが運び、進捗ダイアログも processing カウントも使わない。
        ///
        /// 汎用経路へ載せると完了で全ペイン再列挙が走り、その再列挙がさらに読み取り系ジョブを
        /// 投入して「完了 → 再列挙 → 完了」の無限ループになる（#477）。
        Dedicated,
    }

    /// 操作種別の採番開始値（#1158）。以降は宣言順に 1 ずつ増える。0 は「操作種別ではない」
    /// 値として空けてある。
    const FILE_OP_BASE: usize = 1;

    /// 操作種別 (`file_op::*`) を宣言順に採番し、完了通知の扱い（[`CompletionRoute`]）とともに
    /// 定義する。
    ///
    /// 定数と分類が同じ入力から導出されるので、「定数は足したが早期 return の列挙に載せ忘れる」が
    /// 構造的に起きない（#1098 で `SORT` がまさにこの穴に落ちた）。`define_menu_ids!`（#1015・
    /// #1158）と同じ型で、値を書かないのも同じ理由——手書きの「最大値 + 1」は並行 PR が
    /// それぞれ分岐時点の最大値を見るため全員が同じ番号を採り、各ブランチでは緑のまま
    /// マージ後に初めて衝突する（#1156 の実例、経緯は #1158）。宣言順の自動採番なら
    /// 別々の位置への追記がマージされても値は自動的に一意になる。
    macro_rules! define_file_ops {
        ($(
            $(#[$attr:meta])*
            $name:ident => $route:ident;
        )*) => {
            /// 宣言順を値へ変える補助（#1158）。フィールドなし enum の判別子は宣言順に
            /// 0, 1, 2 … と振られ、`as usize` は定数式なのでそのままオフセットに使える。
            #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
            enum FileOpIndex {
                $($name),*
            }

            $(
                $(#[$attr])*
                pub const $name: usize = FILE_OP_BASE + FileOpIndex::$name as usize;
            )*

            /// この操作種別の完了通知を UI 側でどう扱うか。
            ///
            /// 未知の値は `Generic`（従来どおりの汎用経路）とする。値はすべてこのモジュール内で
            /// 定義されるため実際には到達しない。
            pub fn completion_route(op_type: usize) -> CompletionRoute {
                match op_type {
                    $( $name => CompletionRoute::$route, )*
                    _ => CompletionRoute::Generic,
                }
            }
        };
    }

    // JobManager の各ジョブが完了通知で送る操作種別。`=>` の右は完了通知の扱い。
    define_file_ops! {
        CREATE_DIR => Generic;
        CREATE_DIRS => Generic;
        CREATE_FILE => Generic;
        RENAME => Generic;
        CHANGE_ATTRIBUTES => Generic;
        DELETE_ITEMS => Generic;
        COPY_ITEMS => Generic;
        MOVE_ITEMS => Generic;
        DUPLICATE_ITEM => Generic;
        COMPRESS_ITEMS => Generic;
        EXTRACT_ITEMS => Generic;
        /// 選択ファイルを指定サイズのパートへ分割するジョブ（#868）。
        SPLIT_FILE => Generic;
        /// 連番パートを 1 本のファイルへ結合するジョブ（#868）。
        JOIN_FILES => Generic;
        UPDATE_TIMESTAMPS => Generic;
        /// 選択項目の `Zone.Identifier` を一括削除するジョブ（#1373）。フォルダーは配下を再帰。
        UNBLOCK_ITEMS => Generic;
        /// list view のディレクトリ列挙ジョブ（Concurrent レーン）。結果は
        /// `AppMessage::ListDirComplete`。
        LIST_DIR => Dedicated;
        /// tree view の子要素展開ジョブ（Concurrent レーン）。結果は
        /// `AppMessage::TreeExpandComplete`。
        TREE_EXPAND => Dedicated;
        /// 可視範囲ロール解決ジョブ（Concurrent レーン）。結果は `AppMessage::RoleResolved`。
        ROLE_RESOLVE => Dedicated;
        /// 表示中フォルダーの未走査ファイルを全件読むメタデータ走査ジョブ（#1385。Concurrent
        /// レーン）。結果は完了時に 1 回だけ `AppMessage::MetadataScanned` が運ぶ。`ROLE_RESOLVE` と
        /// 同じく汎用経路に載せると、完了のたびに全ペイン再列挙が走り走査が再投入される。
        METADATA_SCAN => Dedicated;
        /// ごみ箱からの復元ジョブ（Undo の delete 逆操作。#541）
        RESTORE_ITEMS => Generic;
        /// ショートカット（.lnk）作成ジョブ（右ドラッグ／Ctrl+Shift D&D。#590）
        CREATE_SHORTCUTS => Generic;
        /// 列ヘッダー再ソートの背景ジョブ（#540 Phase 2b 経路B。Concurrent レーン）。結果は
        /// `AppMessage::SortDone`。
        SORT => Dedicated;
        /// サブツリーへビュー設定を一括適用する走査ジョブ（#485。Concurrent レーン）。走査結果は
        /// 共有バッファに集め、config への適用は汎用経路の受信側（UI スレッド）で行うため
        /// `Generic`。進捗ダイアログのキャンセルで中断できるのもこの経路による。
        APPLY_VIEW_PROPS => Generic;
        /// 選択ファイルのプレビュー生成ジョブ（#795。Concurrent レーン）。結果は
        /// `AppMessage::PreviewReady`。
        PREVIEW => Dedicated;
        /// 詳細タブ（#1507）の選択項目メタデータ読み取りジョブ（Concurrent レーン）。結果は
        /// `AppMessage::InfoMetadataReady`。`PREVIEW` と同じく汎用経路に載せると、完了のたびに
        /// 一覧の再取得 → 選択リセット → 再投入のループになる。
        INFO_METADATA => Dedicated;
        /// 一括リネームジョブ（#934, 親 #43）。プランの実行対象を 1 ジョブで順次 rename する。
        BATCH_RENAME => Generic;
        /// フォルダー同期の走査ジョブ（#940。Concurrent レーン）。差分を集めるだけで何も変えない。
        /// 差分プレビューは汎用経路の受信側が進捗ダイアログを閉じた後に出すため `Generic`。
        SYNC_SCAN => Generic;
        /// フォルダー同期の実行ジョブ（#940）。走査で確定したプランを削除 → コピーの順に流す。
        SYNC_APPLY => Generic;
        /// ショートカット（.lnk）の参照先解決ジョブ（#1054。Concurrent レーン）。結果は
        /// `AppMessage::ShortcutResolved`。
        RESOLVE_SHORTCUT => Dedicated;
        /// シェルの「新規作成」テンプレートからのファイル生成ジョブ（#884）。
        CREATE_FROM_TEMPLATE => Generic;
        /// シェルの「新規作成」テンプレートからのファイル一括作成ジョブ（#2678）。
        CREATE_FILES_FROM_TEMPLATE => Generic;
        /// 複製の一意名解決ジョブ（#1087。Concurrent レーン）。名前を決めるだけで何も変えない。
        /// 結果は `AppMessage::DuplicateNameResolved`。
        RESOLVE_DUPLICATE_NAME => Dedicated;
        /// 選択ファイルのハッシュ計算ジョブ（#643。Concurrent レーン）。進捗ダイアログ・
        /// キャンセルを使い、結果ダイアログは汎用経路の受信側が進捗ダイアログを閉じた後に出す。
        /// ただし**読み取るだけで何も変えない**ので再列挙はしない（`GenericNoRefresh`）——
        /// 走らせると両ペインの選択状態が揺れ、クラウド FS では不要な一覧 API を叩く。
        HASH_FILES => GenericNoRefresh;
        /// 選択ファイルのチェックサムファイル（`.sha256` 等）を作るジョブ（#1391）。新しいファイルを
        /// 作るので再列挙する（`Generic`）。分割と同じく生成物を消す逆操作は持たず、履歴に記録だけ。
        CREATE_CHECKSUM => Generic;
        /// チェックサムファイルを読んで同じフォルダー以下のファイルを一括検証するジョブ（#1391。
        /// Concurrent レーン）。読むだけで何も変えないので `HASH_FILES` と同じ `GenericNoRefresh`。
        VERIFY_CHECKSUMS => GenericNoRefresh;
        /// 選択項目の合計サイズを求める走査ジョブ（#39。Concurrent レーン）。途中経過と結果は
        /// `AppMessage::FolderSizeUpdate` が運ぶ。汎用経路に載せないのは、オンデマンドで気軽に
        /// 押す操作のたびに進捗ダイアログを開かないため（`GenericNoRefresh` でも開いてしまう）。
        FOLDER_SIZE => Dedicated;
        /// 重複ファイル検索の走査ジョブ（#879。Concurrent レーン）。列挙とハッシュ計算だけで
        /// 何も変えないので `HASH_FILES` と同じ `GenericNoRefresh`。結果ダイアログは汎用経路の
        /// 受信側が進捗ダイアログを閉じた後に出す。**削除はこのジョブではなく**、結果ダイアログで
        /// 選ばれた対象に対して別途 `DELETE` を投入する（そちらは当然再列挙する）。
        FIND_DUPLICATES => GenericNoRefresh;
        /// リンク（シンボリックリンク / ハードリンク / ジャンクション）の作成ジョブ（#1342）。
        /// 実際に作ったリンクは `TransferUndoInfo` で UI へ返し、そこで Undo レコードが確定する。
        CREATE_LINKS => Generic;
        /// 条件付き削除（#2240）の確認前走査ジョブ（Concurrent レーン）。マスク付きフォルダーを
        /// 配下のファイルへ展開して件数を集めるだけで、**何も削除しない**——`FIND_DUPLICATES` と
        /// 同じ理由で `GenericNoRefresh`。削除はこのジョブではなく、確認ダイアログで承認された
        /// 対象に対して別途 `DELETE_ITEMS` を投入する（そちらは当然再列挙する）。
        COLLECT_FILTERED_DELETE => GenericNoRefresh;
        /// 一覧の CSV/TSV エクスポート（#1366。Concurrent レーン）。走査して新しい出力ファイルを
        /// 1 つ作るだけで、**既存の実体は変えない**ので `FIND_DUPLICATES` と同じ理由で
        /// `GenericNoRefresh`。結果（書き出した行数など）は汎用経路の受信側が進捗ダイアログを
        /// 閉じた後に完了トーストへ出す。
        EXPORT_LIST => GenericNoRefresh;
        /// フォルダー構造のコピー（#1365。Concurrent レーン）。配下のフォルダーだけを相対パスの
        /// 行として集めるだけで**何も変えない**ので `GenericNoRefresh`。クリップボードへ載せるのは
        /// 汎用経路の受信側が進捗ダイアログを閉じた後。
        COPY_DIR_TREE => GenericNoRefresh;
        /// フォルダー比較マークの内容比較ジョブ（#1349。Concurrent レーン）。同名・同サイズの
        /// ファイルの組が内容まで一致するかを段階比較で調べるだけで、**何も変えない**——
        /// `FIND_DUPLICATES` と同じ理由で `GenericNoRefresh`。結果は完了後に UI がマークへ使う。
        COMPARE_CONTENT => GenericNoRefresh;
        /// 差分ツールへ渡すリモートのファイルを一時ファイルへ取得するジョブ（#1382。Concurrent
        /// レーン）。進捗ダイアログとキャンセルを使い、完了後に UI が差分ツールを起動する。
        /// 一時ディレクトリへ書くだけで**表示中の実体は何も変えない**ので `GenericNoRefresh`。
        FETCH_FOR_DIFF => GenericNoRefresh;
        /// 外部エディターで編集するリモートのファイルを一時ファイルへ取得するジョブ（#1458。
        /// Concurrent レーン）。`FETCH_FOR_DIFF` と同じ取得で、書き込み可能なまま渡す。
        /// 一時ディレクトリへ書くだけで**表示中の実体は何も変えない**ので `GenericNoRefresh`
        /// （書き戻しは編集中の保存を検知したときに別途行う）。
        FETCH_FOR_EDIT => GenericNoRefresh;
        /// 関連付けのアプリで開くリモートのファイルを一時ファイルへ取得するジョブ（#2880。
        /// Concurrent レーン）。読み取り専用にして渡す。表示中の実体は何も変えないので
        /// `GenericNoRefresh`。
        FETCH_FOR_OPEN => GenericNoRefresh;
        /// リモート編集の書き戻し（#1458。Concurrent レーン）。一時コピーの写しを、編集した
        /// 項目そのもの（取得に使ったパス・ID）へ上書きする。表示中の実体のサイズと更新日時が
        /// 変わるので `Generic`（再列挙する）。
        EDIT_WRITE_BACK => Generic;
        /// テキストファイルの文字コード・改行コードを調べるジョブ（#1369。Concurrent レーン）。
        /// 読むだけで何も変えないので `HASH_FILES` と同じ `GenericNoRefresh`。結果は汎用経路の
        /// 受信側が進捗ダイアログを閉じた後に変換ダイアログへ出す。
        ANALYZE_TEXT => GenericNoRefresh;
        /// テキストファイルの文字コード・改行コードを変換して書き換えるジョブ（#1369）。サイズと
        /// 更新日時が変わり、`.bak` が増えうるので再列挙する（`Generic`）。
        CONVERT_TEXT => Generic;
        /// 画像ファイルを回して書き戻すジョブ（#2016）。画素を書き換え、寸法・サイズ・更新日時が
        /// 変わるので再列挙する（`Generic`）。
        ROTATE_IMAGES => Generic;
        /// 仮想ごみ箱（#1434）の退避を完全に削除する（#2714 の復元画面）。退避フォルダーは
        /// 利用者の実体ではないので取り消し履歴に積まない。退避フォルダーを一覧で開いている
        /// こともあるので再列挙する（`Generic`）。
        DISCARD_VIRTUAL_TRASH => Generic;
    }
}

// UI スレッドへの通知メッセージは #685 で `AppMessage` enum + 単一 `WM_APP_DISPATCH` へ集約した。
// 送信は `FileOperationWindowsNotifier` が `post_app_message` を通じて行う（本モジュールは値のみ提供）。
/// copy/move 完了時に UI へ運ぶ「**運ばれなかった項目**」の一覧（#1904）。
///
/// 無人モードは確認で止まらない代わりに、**何が運ばれなかったかを後から確認する手段**と
/// 対で初めて実用になる。ジョブが FS から受け取った顛末をそのまま束ねたもので、判断は
/// 載せない——再試行するかどうかは利用者が一覧を見て決める。
///
/// # 空とは限らないが、空が「全部運べた」を意味しない
///
/// 項目ごとの顛末を返さない FS（サーバーサイド転送のクラウド）では常に空になる。UI は
/// 「0 件なら出さない」で扱うが、それは**報せることが無い**のであって「全件運べた」の
/// 保証ではない。保証を語るのは完了通知の `result` のほう。
#[derive(Debug, Clone, Default)]
pub struct TransferReport {
    /// 届かなかった項目。トップレベルとは限らない（配下の葉も入る）。
    pub unfinished: Vec<crate::domain::file_system::UnfinishedItem>,
    /// `unfinished` の各行の出所 FS（**同順・同数**。#2648）。
    ///
    /// 横断集約一覧（`tag://{id}` / `pinned://`）では別の SFTP 接続の同じサーバー内パス
    /// （`/home/u/a.txt`）が 1 転送に混ざりうるので、行の `top_src` だけでは再試行の owner を
    /// 引き当てられない。読み手は再試行の owner 引き当て（FS の同一性は `is_same_filesystem`）。
    /// 積むのは [`UnfinishedRows`] に限る——行と FS を対でしか積めない。
    pub unfinished_src_fs: Vec<SourceFs>,
    /// **ジョブが実際にトップレベルとして扱った項目列**（#1984）。
    ///
    /// 通常は投入されたものと同じだが、降下集約（`flatten_descend`）は入口でフォルダーを
    /// 配下のファイルへ**展開する**ので、そこから先のトップレベルは投入時の項目列に
    /// 存在しない。一覧の行はその展開後の項目を `top_src` として名乗るため、
    /// **投入時の列だけでは再試行の owner を引き当てられない**——`retry_sources` は
    /// 引き当てに失敗した行を落とすので、「再試行」が何も起きないボタンになる
    /// （PR#1915 の P2 と同じ壊れ方）。
    ///
    /// 一覧の側は投入時の列と**両方**を見る。降下の起点そのもの（降りられなかった
    /// フォルダー・降りなかった reparse point）は展開後の列に居らず、投入時の列にしか
    /// 居ないため、どちらか片方では足りない。
    pub sources: Vec<crate::domain::file_system::TransferSource>,
    /// 包含マスク（保持フィルター #2229・条件付きコピー / 移動 #1451）付きの転送で、展開の結果
    /// 運ぶファイルが 1 件も無かったか（#2577）。取りこぼし（`unfinished`）が無いのに 0 件なら、
    /// 確認で承認した転送が何もせずに終わったことを UI がトーストで知らせる——メタデータ条件は
    /// 入口で読めず、確認には名前などで残った件数が出るので、黙って終わると壊れて見える。
    pub nothing_matched: bool,
}

impl TransferReport {
    /// 報せることが 1 件でもあるか。UI はこれが偽なら一覧もトーストも出さない。
    pub fn has_anything(&self) -> bool {
        !self.unfinished.is_empty() || self.nothing_matched
    }
}

/// 運ばれなかった行を、その出所 FS と**対で**積む集約（#2648）。
///
/// 行の列と FS の列を別々に持つと、積み込み箇所のどれかが片方だけ足して同順・同数が崩れる。
/// `push` / `extend` は必ず両方を足し、[`TransferReport`] へは [`into_parts`](Self::into_parts)
/// でしか出せない。
#[derive(Debug, Default)]
pub struct UnfinishedRows {
    items: Vec<crate::domain::file_system::UnfinishedItem>,
    fs: Vec<SourceFs>,
}

impl UnfinishedRows {
    pub fn new() -> Self {
        Self::default()
    }

    /// 1 行を、その出所 `fs` と対で積む。
    pub fn push(
        &mut self,
        fs: &Arc<dyn FileSystem>,
        row: crate::domain::file_system::UnfinishedItem,
    ) {
        self.items.push(row);
        self.fs.push(SourceFs(fs.clone()));
    }

    /// 同じ出所 `fs` の行をまとめて積む。
    pub fn extend(
        &mut self,
        fs: &Arc<dyn FileSystem>,
        rows: impl IntoIterator<Item = crate::domain::file_system::UnfinishedItem>,
    ) {
        for row in rows {
            self.push(fs, row);
        }
    }

    /// 別の集約を、行と FS の対を保ったまま末尾へ足す。
    pub fn append(&mut self, other: UnfinishedRows) {
        self.items.extend(other.items);
        self.fs.extend(other.fs);
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn items(&self) -> &[crate::domain::file_system::UnfinishedItem] {
        &self.items
    }

    /// `(行, 行と同順・同数の出所 FS)` に分ける（[`TransferReport`] の組み立て用）。
    pub fn into_parts(
        self,
    ) -> (
        Vec<crate::domain::file_system::UnfinishedItem>,
        Vec<SourceFs>,
    ) {
        (self.items, self.fs)
    }
}

/// 実績 1 件の出所 FS（#2073）。`Arc<dyn FileSystem>` は `Debug` を持たないので、
/// `TransferSource` と同じくポインタで表す（グループ分けの検証でどの FS だったかを追えるようにする）。
#[derive(Clone)]
pub struct SourceFs(pub Arc<dyn FileSystem>);

impl std::fmt::Debug for SourceFs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SourceFs")
            .field(&Arc::as_ptr(&self.0).cast::<()>())
            .finish()
    }
}

/// リンクの同一性に関する控え（#2369。[`TransferUndoInfo::links`]）。
#[derive(Debug, Clone, Default)]
pub struct LinkUndoFacts {
    /// リンク作成ジョブ（前向き・Redo）が作ったリンクのパス→作成直後の控え。
    /// 取れなかったリンクはキーが無い。
    pub identities: std::collections::HashMap<PathBuf, crate::domain::link::LinkIdentity>,
    /// リンク Undo ジョブ（`UndoLinksJob`）が「片付いた」とした項目（ごみ箱へ送った・
    /// 確かに無い・別の項目に入れ替わっていた）。照会できず消さずに残した項目は入らない。
    pub settled: Vec<PathBuf>,
    /// リンク作成ジョブ（前向き・Redo）が既存の項目を置き換えて作ったリンクのパス
    /// （置き換えに**成功した**ものだけ。失敗して巻き戻した回は入らない）。Undo は置き換えを
    /// 元に戻せないので、これらは記録から外し、件数を Undo 時に知らせる（#2380）。
    pub overwritten: Vec<PathBuf>,
}

/// 移動の後始末（#2029）が実際に消した出所フォルダー（[`TransferUndoInfo::removed_sources`]）。
///
/// `top_src` は投入時トップレベル項目（`TagSourceKeys` の鍵と同じ境界パス）、`sub_dirs` は
/// 起点からの実名列（起点自身は空）。読み手はタグ追従（#2784）。
#[derive(Debug, Clone)]
pub struct RemovedSource {
    pub fs: SourceFs,
    pub path: PathBuf,
    pub top_src: PathBuf,
    /// 起点の実名。戻し先 `src_parent` からのフォルダーの階層は `[top_name] + sub_dirs`。
    pub top_name: String,
    pub sub_dirs: Vec<String>,
}

/// copy/move 完了時に UI（Undo 基盤 #560）へ運ぶ「実際に作られた宛先」情報。
///
/// `items` はトップレベル項目の `(src, dest)` 対。`clean` は全項目が完全コピーされ、かつ
/// 上書きが 1 件も無かったか（＝逆操作で既存を失わず安全に Undo できる状態か）。
/// `clean == false` のときは記録のみ（Undo 対象外）とする。
///
/// **削除での `clean` は「出所 FS が 1 つか」だけを表す**（#1757 / #1764）。取りこぼしを
/// ここで畳まないのは、削除が**実際に消えた分だけ**を記録する形になったから——全件捕捉を
/// 条件にすると、2 件中 1 件がロックで残ったときに消えた側まで復元できなくなる。突き合わせは
/// `build_delete_record` が `items` に対して行う。
#[derive(Debug, Clone, Default)]
pub struct TransferUndoInfo {
    pub items: Vec<(PathBuf, PathBuf)>,
    pub clean: bool,
    /// この操作で 1 件でも上書きが起きたか（#544）。上書きは Explorer 同様 OS が処理し旧内容は
    /// 失われ Undo 復元できないため（#576）、可逆 Copy/Move 記録および途中失敗時の部分 Undo
    /// 記録を `overwrote == true` のとき抑止する。
    ///
    /// **既存フォルダーへの結合も含む**（#2528）。確認ありの結合はシェルが `TransferDest::overwrote`
    /// で返し、無人モードの降下（衝突したフォルダーの子を直接運ぶ）は実績の左が投入した出所自身で
    /// ないことで `add_native` が見分ける。どちらも記録の項目がトップレベルでなくなるか、利用者の
    /// 既存物を宛先に持つので、取り消せる記録にしない。
    pub overwrote: bool,
    /// 宛先の**既存物へ着地した**項目の出所（#2521）。上書きしたファイルと、OS の確認で結合した
    /// フォルダー（無人モードの上書き・新しい方を残すがマージしたフォルダーも）。
    /// [`overwrote`](Self::overwrote) の項目単位版。ネイティブ転送（`add_native`）は
    /// `TransferDest::overwrote` から、ストリーミング経路（FS 跨ぎ、`add_streaming`）は
    /// [`ItemOutcomeKind::Landed`]（既存フォルダーへの結合・トップレベルファイルの［上書き］,
    /// #2532）から埋める。シェルの完了通知を取り逃して「運べた」と推定した項目も、安全側で
    /// 上書き扱いになりここへ載る（`build_outcomes` の `AssumeTransferred`）——新しく作った項目
    /// でも取り消しの対象から外れうるが、利用者の物を消す向きには倒れない。
    ///
    /// 読み手はコピーのやり直しの分割（`split_copy`）と移動の Undo / Redo の分割（`split_move`）
    /// ——ここに載った項目の着いた側は利用者の既存物なので、取り消しの対象へ移さない。
    pub overwritten: Vec<PathBuf>,
    /// move で「コピー済みだが出所も残る」中間状態が生じたか（#544 Phase 2）。出所が残るのは
    /// 出所削除で消えなかった項目と、変換して書き出した項目（`Converted`、#1874）。true のとき
    /// 完了済み項目は完全な move ではない（出所が残存）ため、dest を出所へ戻す Undo は現存する
    /// 出所と衝突する。可逆 Move 記録を抑止するのに使う——成功・失敗の両経路で読む（#2543）。
    ///
    /// 内訳は [`retained_sources`](Self::retained_sources) が項目ごとに持ち、この印はそれが空で
    /// ないことと同値（ジョブは `mark_sources_retained` だけで両方を立てる）。
    pub move_source_retained: bool,
    /// **この操作で実体が 1 件以上動いたか**（#1757 / #1784）。削除ジョブと復元ジョブが立てる。
    ///
    /// [`items`](Self::items) と役割を分けてある——あちらは**復元の材料**（捕捉したごみ箱内
    /// パス）で、こちらは**実変更があったか**。同じ枠で兼ねると、材料を持たない削除が
    /// 「何も起きなかった」と読まれる（成功と実績を同じ枠へ載せる #1720 の型）。材料を
    /// 持たない削除は 2 種類ある:
    ///
    /// - 恒久削除（#862）… ごみ箱内パスがそもそも生まれない
    /// - 捕捉非対応の FS（クラウド等）のごみ箱送り … `delete_items` が `Ok(Vec::new())` を返す
    ///
    /// 失敗したジョブでもこれが立っていれば、履歴に `Opaque` を積んで直後の `Z` が一つ前の
    /// 無関係な操作を取り消すのを防ぐ。取り返しのつかない操作こそ履歴を飛び越えさせない
    /// （#541 の柱 / #1758）。
    ///
    /// **削除固有の名前にしないのは、印を要する操作が 2 つあるから**（#1784）。ごみ箱からの
    /// 復元（`RESTORE_ITEMS`）も同じ枠を使う——あちらは逆に、**成功が実変更の代理にならない**
    /// ので印だけが判定材料になる（`undelete` verb はごみ箱が空でも、衝突ダイアログを
    /// キャンセルされても `Ok` を返す）。判定規則は
    /// `UndoController::has_mutation_evidence` に 1 か所だけ置く。
    ///
    /// 転送（copy/move）は **`items` に載らない実変更だけ**をここで運ぶ（#2633）——途中で失敗・
    /// 中断した項目が宛先に残した物（[`ItemOutcomeKind::Failed`] の `wrote`）。取り消せる記録には
    /// 載らないが、`apply_completion` の `ForwardTransfer` 腕が `items` / `overwrote` /
    /// `move_source_retained` と並べて実変更と読み、Redo の系列を捨てる。`items` と同じものを
    /// 二重に表さないので、完了済み項目があってもここは立たないことがある。履歴文脈を持たない
    /// 転送の完了通知では `UndoController::has_mutation_evidence` 経由で `Opaque` が積まれる
    /// （成功した転送と同じ扱い。今日の投入口はすべて文脈を登録するので通らない）。
    pub changed_any: bool,
    /// アクセス権を調整した項目の**調整前**のアクセス権（#1583）。移動ジョブだけが埋める。
    ///
    /// 移動は同じオブジェクトの付け替えなので、調整した権限は逆操作（戻し転送）では戻って
    /// こない——取り消したはずの操作が「私的フォルダーの遮断が外れたまま」を残す。ここに
    /// 控えた値を `OperationRecord::Move` が持ち帰り、Undo の戻し転送へ
    /// [`AclAction::Restore`](crate::domain::acl::AclAction::Restore) として渡して書き戻す。
    ///
    /// コピーは埋めない——Undo が宛先ごとごみ箱へ送るので、調整もそれと一緒に消える。
    pub acl_snapshots: Vec<crate::domain::acl::AclSnapshot>,
    /// 降下集約（#1984）の転送で、ジョブが扱った項目ごとの配置（#2033）。**キーは出所パス**
    /// （[`items`](Self::items) の `src` と同じ値）。降下の指示を含まない転送では空。
    ///
    /// 記録側（`build_transfer_record`）が Undo の戻し先と Redo の前向き配置を**両方ともここから**
    /// 写す。実績パスの綴りを割って導く形の置き換えで、割った結果が実名にならない FS
    /// （パーセントエンコード済みの URL クラウド）や、そもそも割れない FS（フラット id）でも
    /// 同じ経路で扱えるようにするためのもの。
    ///
    /// **転送ジョブだけが埋める**（copy / move の双方）。copy の Undo は宛先をごみ箱送りするので
    /// 戻し先は要らないが、**Redo は前向きの配置を要する**——展開後のファイルは投入時の配置
    /// （キーが展開前のフォルダー）では引けないため。
    pub descended_placements: std::collections::HashMap<
        std::path::PathBuf,
        crate::domain::file_system::DescendedPlacement,
    >,
    /// 跨 FS 転送が降りながら控えた、配下の各項目の着地（#2531）。**キーはトップレベル項目の
    /// 出所の境界パス**（[`items`](Self::items) の `src`）。
    ///
    /// 転送の跨 FS 経路（`add_streaming`）だけが、`Copied` / `Converted` の項目について埋める
    /// （`CopiedPartial` / `Skipped` / `Failed` は入れない——宛先の木が出所と対応していない）。
    /// `Converted` を入れるのはコピーで配下のタグを写すため。移動で出所が残ったかは
    /// [`retained_sources`](Self::retained_sources) が項目ごとに表す。
    /// 出所または宛先が ID ベース FS のときだけ中身がある。
    ///
    /// キーを境界パスだけにするのは [`descended_placements`](Self::descended_placements) と同じ
    /// 理由——フラット ID の出所は ID で一意で、戻し（パス型 → ID ベース）は単一 FS の記録から
    /// 起きる。
    ///
    /// 読み手はタグ追従（`TagFollowPlan::resolve`）と Undo/Redo の着地の付け替え。
    pub descendant_items: std::collections::HashMap<PathBuf, Vec<DescendantLanding>>,
    /// 移動で出所が残ったトップレベル項目の出所（[`items`](Self::items) の `src` と同じ値）。
    /// `Converted`（出所を消さない）と、出所の削除で消えなかった項目（#2543）。コピーでは空。
    ///
    /// [`move_source_retained`](Self::move_source_retained) はこれが空でないことと同値で、ジョブは
    /// `mark_sources_retained` だけで両方を立てる（片方だけ立つ経路を作らない）。
    ///
    /// **鍵は `(出所 FS, 境界パス)` の対**（#2073 の [`item_src_fs`](Self::item_src_fs) と同じ理由——
    /// 横断集約一覧で別の接続先の同じパスを同時に扱うと、パスだけでは消えた側まで残存になる）。
    /// 引くには [`is_source_retained`](Self::is_source_retained) を使う。
    ///
    /// 読み手はタグ追従（`TagFollowPlan::resolve`）で、該当項目の頂点と配下を移さず写す。
    pub retained_sources: Vec<(SourceFs, PathBuf)>,
    /// [`items`](Self::items) の各項目の**出所 FS**（#2073）。`items` と**同順・同数**。
    ///
    /// 出所の境界パスは FS を持たないので、横断集約一覧（`tag://{id}` / `pinned://`）で
    /// **別の接続先の同じパス**（`sftp://host-a/home/a.txt` と `sftp://host-b/home/a.txt` は
    /// どちらも `/home/a.txt`）を同時に扱うと、パスだけでは項目を区別できない。ジョブは出所 FS
    /// ごとに束ねて処理している（`group_transfer_items`）ので、そのグループの FS をここへ写す。
    ///
    /// **読むのはタグ追従（`TagFollowPlan::resolve`）だけ。** Undo 基盤は複数 FS の転送を
    /// `Opaque` に倒す（`PendingTransfer::src_fs == None`）ので、`items` の突き合わせは単一 FS
    /// ＝境界パスが一意のときしか走らない。転送（copy / move）と複製だけが埋め、他の操作は空。
    pub item_src_fs: Vec<SourceFs>,
    /// [`deleted_paths`](Self::deleted_paths) の各項目の出所 FS（#2073）。`deleted_paths` と
    /// **同順・同数**。理由と読み手は [`item_src_fs`](Self::item_src_fs) と同じ。削除ジョブだけが埋める。
    pub deleted_src_fs: Vec<SourceFs>,
    /// リンクの同一性の控え（#2369）。リンク作成ジョブだけが `identities` を埋める。
    /// `settled` は Undo ジョブ（`UndoLinksJob`）が書く。
    pub links: LinkUndoFacts,
    /// **消えたと確かに言えるトップレベル項目**（#1764）。削除ジョブだけが埋める。
    ///
    /// [`changed_any`](Self::changed_any) が「何かは失われた」までしか言わないのに対し、
    /// こちらは**どれが**を言う。消費者は 2 つ:
    ///
    /// - 履歴（`build_delete_record`）… 実績分だけのレコードにする。材料（ごみ箱内パス）を
    ///   持たない FS でも、ここがあれば「投入した全件」へ戻さずに済む。
    /// - タグ追従（`TagFollowPlan::Forget`）… 消えた項目の付与だけを落とす。全件成功に
    ///   賭けて落とすと、**実体は在るのにタグだけ黙って消える**。
    ///
    /// **控えめであること**が枠の役目。名指しできないだけで消えたものは
    /// [`changed_any`](Self::changed_any) が拾うので、迷ったらここへは載せない。
    pub deleted_paths: Vec<PathBuf>,
    /// 仮想ごみ箱（#1434）へ退避したトップレベル項目の `(元パス, 退避先のローカルパス)`。
    /// 削除ジョブだけが埋める。[`items`](Self::items)（シェルのごみ箱内パス）と枠を分けるのは
    /// 戻し方が違うから——あちらは `undelete`、こちらは退避先からの戻し転送。同じ枠に混ぜると、
    /// 記録が 1 つの削除のどちらの材料かを項目ごとに見分けられない。
    pub virtual_trashed: Vec<(PathBuf, PathBuf)>,
    /// [`virtual_trashed`](Self::virtual_trashed) の退避先（ローカル）の FS。退避した削除だけが
    /// `Some`。取り消しはこの FS から戻す——設定で仮想ごみ箱を切ったあとでも、既に退避した分は
    /// 戻せなければならないので、取り消す時点の方針からは引かない。
    pub virtual_trash_fs: Option<SourceFs>,
    /// ごみ箱からの復元（`RestoreItemsJob` の `restore_trashed` 経路, #2712）で確かに無かった項目。
    /// 戻せないので記録から外す（外さないと同じ記録が Undo スタックに居座り、`Z` が古い履歴へ
    /// 届かなくなる）。
    pub trash_gone: Vec<PathBuf>,
    /// 移動の後始末（#2029）が実際に消した出所フォルダー。移動ジョブだけが埋める（降下集約・
    /// 引き上げの後始末で消えたフォルダー）。それ以外の操作は空。読み手はタグ追従（#2784）。
    pub removed_sources: Vec<RemovedSource>,
    /// 移動ジョブが `ensure_dest_subdir` で宛先の下に確かめた／作った中間フォルダー。キーは宛先
    /// `dest` からの相対セグメント列（各接頭辞）、値は実際のフォルダーの境界パス（ID 型 FS では
    /// 作り直した新しい ID）。読み手は移動の Undo のタグ付け替え（#2784）。移動ジョブ以外は空。
    pub ensured_dirs: std::collections::HashMap<Vec<String>, PathBuf>,
}

impl TransferUndoInfo {
    /// 出所 FS `fs` の境界パス `src` が、移動で出所が残ったトップレベル項目か
    /// （[`retained_sources`](Self::retained_sources)）。
    ///
    /// 読み手はタグ追従。FS の同一性は [`is_same_filesystem`](crate::domain::file_system::is_same_filesystem)
    /// （`Arc` の番地。委譲ラッパーは剥がす）で判定する。
    pub fn is_source_retained(&self, fs: &dyn FileSystem, src: &std::path::Path) -> bool {
        self.retained_sources.iter().any(|(retained_fs, p)| {
            p == src && crate::domain::file_system::is_same_filesystem(retained_fs.0.as_ref(), fs)
        })
    }
}

pub trait FileOperationNotifier: Send + Sync {
    fn notify_progress(&self, job_id: JobId, info: crate::domain::file_system::ProgressInfo);
    /// `transfer_undo` は実績を運ぶジョブ（copy/move・削除・作成・複製・リンク・一括変更・リネーム
    /// など、ジョブが `ctx.transfer_undo` を埋めたもの）だけ `Some`。それ以外は `None`。単独
    /// リネームは FS が実際の宛先を知っているときだけ `Some`（#2353）。
    fn notify_complete(
        &self,
        job_id: JobId,
        op_type: usize,
        result: Result<(), AppError>,
        transfer_undo: Option<TransferUndoInfo>,
        // 運ばれなかった項目の一覧（#1904）。**報せることがあるときだけ `Some`**——
        // 受け取り側は `Some` を「一覧を出す」の合図として使う。
        transfer_report: Option<TransferReport>,
        // ジョブの `log_subjects()`（#1449）。記録しないジョブは `None`。
        subjects: Option<crate::application::operation_log::OperationSubjects>,
    );
}

/// list view のディレクトリ列挙完了をワーカースレッドから UI スレッドへ通知する。
///
/// `FileOperationNotifier::notify_complete` は `Result<(), AppError>` 固定で
/// `Vec<FileItem>` を運べないため、`ListDirectoryJob` 専用に別経路を持つ。
pub trait ListDirectoryNotifier: Send + Sync {
    fn notify_list_complete(&self, completion: ListDirCompletion);

    /// 列挙スキャン途中で到着したバッチを UI へ逐次通知する (#533)。巨大ディレクトリで
    /// 全件スキャン完了を待たずに行を表示するために使う。完了は別途
    /// `notify_list_complete` で確定する。デフォルトは no-op（部分表示は任意の最適化）。
    fn notify_list_partial(&self, _partial: ListDirPartial) {}
}

/// `AppMessage::ListDirComplete` のペイロード。
///
/// 受信側 (UI スレッド) は `pane_index` と `job_id` で対象タブを照合し、
/// 一致したタブにのみ `Navigator::commit_navigation` と描画を適用する
/// (`Tab.in_flight_listing != Some(job_id)` の場合は古い結果として破棄)。
pub struct ListDirCompletion {
    pub job_id: JobId,
    pub pane_index: usize,
    /// 投入時の要求パス（ログ・アドレスバー補助用）。最終確定パスは `result` 側に入る。
    pub path: crate::domain::virtual_path::VirtualPath,
    pub result: Result<crate::application::navigator::PreparedListing, AppError>,
}

/// `AppMessage::ListDirPartial` のペイロード (#533)。
///
/// 受信側 (UI スレッド) は `pane_index` と `job_id` で対象タブを照合し、アクティブ可視
/// タブにのみバッチを逐次描画する（`Tab.in_flight_listing != Some(job_id)` の場合は
/// 古い/キャンセル済みの結果として破棄）。確定は別途 `ListDirCompletion` で行う。
pub struct ListDirPartial {
    pub job_id: JobId,
    pub pane_index: usize,
    pub items: Vec<crate::domain::FileItem>,
    /// 初回バッチのみ `Some`。UI 側が到着時点で `Navigator::begin_navigation` を呼び、
    /// 列挙完了前に `current_path` を遷移先へ確定するための情報 (#557)。
    pub nav: Option<crate::application::navigator::NavCommit>,
}

/// テスト/ヘッドレス向けの no-op `ListDirectoryNotifier`。`JobManager::new` のほか、
/// UI を持たないテスト用の `WindowServices` 構築でも使用する。
pub struct NoopListDirectoryNotifier;
impl ListDirectoryNotifier for NoopListDirectoryNotifier {
    fn notify_list_complete(&self, _completion: ListDirCompletion) {}
}

/// tree view の子要素展開完了をワーカースレッドから UI スレッドへ通知する。
///
/// `FileOperationNotifier::notify_complete` は `Result<(), AppError>` 固定で
/// `Vec<FileItem>` を運べないため、`TreeExpansionJob` 専用に別経路を持つ。
pub trait TreeExpansionNotifier: Send + Sync {
    fn notify_tree_expansion_complete(&self, completion: TreeExpansionCompletion);
}

/// 子フォルダー列挙ジョブ（`TreeExpansionJob`）の要求元。
///
/// 「子フォルダーを 1 階層だけ非同期に読む」処理はツリー展開とパンくずのシェブロン
/// フライアウト（#825）で完全に同型なので、ジョブ型・レーン・通知経路を共有し、**結果の
/// 宛先だけ**をこの enum で区別する。受信側（`app_messages`）がここで分岐する。
///
/// 番兵値（負の `h_item` 等）で区別しないのは、値の意味が呼び出し側と受信側の暗黙の
/// 取り決めになり、片方だけ変えても気付けないため。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpansionTarget {
    /// ツリービューのノード。値は presentation 層のノードハンドル（オペークな isize）。
    TreeNode(isize),
    /// パンくずのシェブロンフライアウト（#825）。どの要求かは `job_id` が識別するため、
    /// ここに追加の情報は要らない。
    BreadcrumbFlyout,
    /// プレビューの送りがフォルダーの端に達したときの、隣のフォルダー探し（#1408）。
    ///
    /// 列挙するのは**いま居るフォルダーの親**で、結果はペインへ描かない——「次はどのフォルダーか」
    /// を決めるためだけに読む。フライアウト（#825）と同じく、どの要求かは `job_id` が識別する
    /// ので、ここに追加の情報は要らない（宛先のタブは要求側が控える）。
    PreviewSibling,
    /// アドレスバーのパス編集中のサブフォルダー補完（#1377）。列挙するのは**打ちかけの
    /// セグメントの親**で、結果は候補ドロップダウンへ流す。フライアウトと同じく、どの要求かは
    /// `job_id` が識別する（照合する親の綴りは要求側が控える）。
    PathCompletion,
    /// 移動先・宛先ダイアログの入力欄のサブフォルダー補完（#2317）。列挙するものは
    /// [`PathCompletion`](Self::PathCompletion) と同じだが、結果はメインウィンドウの状態では
    /// なく**モーダル中のダイアログ**へ転送する。宛先のダイアログと照合する親の綴りは、主窓側の
    /// 控え（`dialog_path_completion`）が `job_id` と組で持つ。
    DialogPathCompletion,
    /// カスケード宛先メニュー（#1359）のサブメニューの子フォルダー。結果はポップアップの
    /// 受け箱へ入れる。どのノード宛てかは主窓側の控え（`cascade_dest`）が `job_id` と組で持つ。
    CascadeDestMenu,
}

/// `AppMessage::TreeExpandComplete` のペイロード。
///
/// 受信側 (UI スレッド) は `target` で宛先を振り分け、ツリーなら `h_item` から対象ツリー
/// アイテムを特定して `tree_view_state.in_flight_expansions[h_item] == job_id` の場合のみ
/// 結果を反映する（古い展開要求は破棄）。フライアウトも同じく `job_id` の照合で
/// 陳腐化した結果を捨てる。
pub struct TreeExpansionCompletion {
    pub job_id: JobId,
    pub target: ExpansionTarget,
    pub result: Result<Vec<crate::domain::file_system::FileItem>, AppError>,
}

/// テスト/ヘッドレス向けの no-op `TreeExpansionNotifier`。
pub struct NoopTreeExpansionNotifier;
impl TreeExpansionNotifier for NoopTreeExpansionNotifier {
    fn notify_tree_expansion_complete(&self, _completion: TreeExpansionCompletion) {}
}

/// 可視範囲ロール解決ジョブ（`RoleResolveJob`）の完了をワーカースレッドから UI スレッドへ通知する。
///
/// 1 アイテム × 1 ロール毎に通知される。受信側は対象ビュー（LV/TV）の該当 index を更新する。
pub trait RoleResolvedNotifier: Send + Sync {
    fn notify_role_resolved(&self, payload: RoleResolvedPayload);
}

/// `AppMessage::RoleResolved` のペイロード。
pub struct RoleResolvedPayload {
    /// この結果を生んだジョブの ID。受信側は解決層の in-flight エントリと照合し、**同じジョブの
    /// 結果だけ**を適用する（#883）。
    ///
    /// `(view_id, index, kind)` だけでは足りない。取り消したジョブが「取り消し確認を通過した後・
    /// 通知を送る前」で止まっていると、UI スレッドが同じキーで次のジョブを投入した後にその通知が
    /// 届く。ID が無いと受信側はそれを新ジョブの結果として受け入れ、古い値を適用したうえで
    /// in-flight を消してしまい、**後から来る本物の結果は stale として捨てられる**。アイコン
    /// サイズ変更（#883）は同じキーを cancel 直後に再投入するため、この窓に最も入りやすい。
    pub job_id: JobId,
    pub view_id: crate::application::roles_updater::ViewId,
    pub index: usize,
    pub kind: crate::application::roles_updater::RoleKind,
    pub value: crate::application::roles_updater::RoleValue,
}

/// テスト/ヘッドレス向けの no-op `RoleResolvedNotifier`。
pub struct NoopRoleResolvedNotifier;
impl RoleResolvedNotifier for NoopRoleResolvedNotifier {
    fn notify_role_resolved(&self, _payload: RoleResolvedPayload) {}
}

/// 列ヘッダー再ソートの背景ジョブ（`SortJob`、#540 Phase 2b 経路B）の完了をワーカースレッドから
/// UI スレッドへ通知する。算出した新しい表示順 `order` を運ぶため専用経路を持つ。
pub trait SortDoneNotifier: Send + Sync {
    fn notify_sort_done(&self, completion: SortDoneCompletion);
}

/// `AppMessage::SortDone` のペイロード（#540 Phase 2b 経路B）。
///
/// 受信側（UI スレッド）は `view_id` で対象タブを特定し、`in_flight_sort == Some(job_id)` かつ
/// `generation == Tab.sort_generation` のときだけ `order` を適用する。世代不一致（ソート中に
/// ファイル監視差分等でモデルが変化）なら破棄して同期で再ソートする。
pub struct SortDoneCompletion {
    pub job_id: JobId,
    pub view_id: crate::application::roles_updater::ViewId,
    /// 投入時のモデル世代。適用時に `Tab.sort_generation` と一致するかで陳腐化を判定する。
    pub generation: u64,
    pub spec: crate::application::item_model::SortSpec,
    /// 算出された新しい表示順（source index 列）。
    pub order: Vec<usize>,
}

/// テスト/ヘッドレス向けの no-op `SortDoneNotifier`。
pub struct NoopSortDoneNotifier;
impl SortDoneNotifier for NoopSortDoneNotifier {
    fn notify_sort_done(&self, _completion: SortDoneCompletion) {}
}

/// メタデータ走査ジョブ（`MetadataScanJob`、#1385）の完了をワーカースレッドから UI スレッドへ
/// 通知する。**完了時に 1 回だけ**呼ぶ（途中で小分けに配ると、走査中に一覧が並び替わり続ける）。
/// キャンセルされた走査は呼ばない。
pub trait MetadataScanNotifier: Send + Sync {
    fn notify_metadata_scanned(&self, completion: MetadataScanCompletion);
}

/// 1 項目ぶんの走査結果。
pub struct MetadataScanResult {
    /// 一覧モデルの安定 ID（source index）。
    pub stable_id: usize,
    /// 走査を投入した時点の更新日時。適用時にモデル上の値と比べ、走査中に更新された項目へ
    /// 古い値を載せないために使う。
    pub modified: Option<std::time::SystemTime>,
    /// 走査を投入した時点の項目のパス。適用時にモデル上のパスと比べ、走査中にリネームされた
    /// 項目へ旧パスの結果を載せないために使う（リネームは安定 ID も更新日時も保つので、
    /// 更新日時だけでは見分けられない）。
    pub source_path: std::path::PathBuf,
    /// 読み取った値。`None` は「メタデータを持たない／読めなかった」（走査済みとして扱う）。
    pub metadata: Option<Arc<crate::domain::item_metadata::ItemMetadata>>,
}

/// `AppMessage::MetadataScanned` のペイロード（#1385）。受信側は `view_id` でタブを特定し、
/// `Tab.metadata_scan == Some(job_id)` のときだけ適用する。
pub struct MetadataScanCompletion {
    pub job_id: JobId,
    pub view_id: crate::application::roles_updater::ViewId,
    pub results: Vec<MetadataScanResult>,
}

/// テスト/ヘッドレス向けの no-op `MetadataScanNotifier`。
pub struct NoopMetadataScanNotifier;
impl MetadataScanNotifier for NoopMetadataScanNotifier {
    fn notify_metadata_scanned(&self, _completion: MetadataScanCompletion) {}
}

/// プレビュー生成ジョブ（`PreviewJob`、#795）の完了をワーカースレッドから UI スレッドへ通知する。
///
/// 生成結果（画像/テキスト/ハンドラー/メタ）を `WM_APP` 経由で運ぶ専用経路。受信側は `target` の
/// 世代を現在の選択と比較し、古い結果は破棄する。
pub trait PreviewReadyNotifier: Send + Sync {
    fn notify_preview_ready(&self, payload: PreviewReadyPayload);
}

/// プレビュー生成結果のペイロード（#795）。
///
/// 受信側（UI スレッド）は `target` が現在の選択世代と一致するときだけ `result` を採用し、
/// ホスト HWND を再描画する。`job_id` は投入時に UI 側が保持した in-flight ID との照合に使える。
pub struct PreviewReadyPayload {
    pub job_id: JobId,
    pub target: crate::application::preview::PreviewTarget,
    pub result: crate::application::preview::PreviewResult,
}

/// テスト/ヘッドレス向けの no-op `PreviewReadyNotifier`。
pub struct NoopPreviewReadyNotifier;
impl PreviewReadyNotifier for NoopPreviewReadyNotifier {
    fn notify_preview_ready(&self, _payload: PreviewReadyPayload) {}
}

/// 詳細タブのメタデータ読み取りジョブ（`InfoMetadataJob`、#1507）の完了を UI スレッドへ通知する。
/// キャンセルされたジョブは呼ばない。`MetadataScanNotifier` と同じく、`JobManager` の構築には渡さず
/// 投入のたびに渡す。
pub trait InfoMetadataNotifier: Send + Sync {
    fn notify_info_metadata(&self, payload: InfoMetadataPayload);
}

/// 詳細タブのメタデータ読み取り結果（#1507）。受信側は `target` が現在の世代と一致するときだけ採用する。
pub struct InfoMetadataPayload {
    pub job_id: JobId,
    pub target: crate::application::preview::PreviewTarget,
    /// 読み取った値。`None` は「メタデータを持たない／読めなかった」（読み終えた結果として扱う）。
    pub metadata: Option<crate::domain::item_metadata::ItemMetadata>,
}

/// テスト/ヘッドレス向けの no-op `InfoMetadataNotifier`。
pub struct NoopInfoMetadataNotifier;
impl InfoMetadataNotifier for NoopInfoMetadataNotifier {
    fn notify_info_metadata(&self, _payload: InfoMetadataPayload) {}
}

/// ショートカット解決ジョブ（`ShortcutResolveJob`、#1054）の完了をワーカースレッドから
/// UI スレッドへ通知する。
///
/// 参照先の実体確認は応答しないネットワーク共有で長時間ブロックしうるため、UI スレッドでは
/// 行わない。結果は `WM_APP` 経由でこの経路に乗せ、UI 側が遷移／通知へ振り分ける。
pub trait ShortcutResolvedNotifier: Send + Sync {
    fn notify_shortcut_resolved(&self, payload: ShortcutResolvedPayload);
}

/// ショートカット解決結果のペイロード（#1054）。
///
/// 受信時の陳腐化判定に 2 つの識別子を使う。`job_id` は UI 側が保持した in-flight ID との
/// 照合用。`view_id` は**投入元のタブ**で、これが無いと解決の完了前にタブを切り替えた／
/// 閉じた場合に、同じペインの別のタブへ結果を適用してしまう（タブ切替は `refresh_pane()`
/// ＝`NavKind::Replace` なのでナビゲーション側のキャンセル対象外）。
pub struct ShortcutResolvedPayload {
    pub job_id: JobId,
    pub pane_index: usize,
    pub view_id: crate::application::roles_updater::ViewId,
    /// 解決を要求したリンクファイル（`.lnk` / `.url`）またはシンボリックリンク（#2879）。従来経路へフォールバックするとき、
    /// 実行対象になるのは解決後のパスではなく**このファイル自体**。
    pub link_path: PathBuf,
    /// リンクファイルの表示名。従来経路がクラウドの Office URI / ブラウザー URL 振り分けに要る
    /// （パスが不透明 ID の FS では `link_path` から実名を復元できない、#1062）。
    pub link_name: String,
    /// シンボリックリンクの解決（#2879）なら投入時の一覧の行。参照先がフォルダーだったとき、
    /// UI 側がこの行をフォルダー行として同じ入口へ流す。リンクファイルの解決では `None`。
    pub symlink_item: Option<crate::domain::FileItem>,
    pub target: crate::domain::shortcut::ShortcutTarget,
}

/// テスト/ヘッドレス向けの no-op `ShortcutResolvedNotifier`。
pub struct NoopShortcutResolvedNotifier;
impl ShortcutResolvedNotifier for NoopShortcutResolvedNotifier {
    fn notify_shortcut_resolved(&self, _payload: ShortcutResolvedPayload) {}
}

/// 複製の一意名解決ジョブ（`DuplicateNameResolveJob`、#1087）の完了をワーカースレッドから
/// UI スレッドへ通知する。
///
/// 判定（`exists` / `resolve_existing`）はクラウド FS で同期 HTTP になり、同名の複製が増える
/// ほど往復が増える。UI スレッドで回すと入力ダイアログが出るまでウィンドウが固まり、応答しない
/// サーバーではタイムアウトまで戻らない。結果は `WM_APP` 経由でこの経路に乗せ、UI 側は受け取って
/// から入力ダイアログを開く。
pub trait DuplicateNameResolvedNotifier: Send + Sync {
    fn notify_duplicate_name_resolved(&self, payload: DuplicateNameResolvedPayload);
}

/// 「どの項目を、どんな名前で複製するか」の 1 件（#1427）。
///
/// 一意名の解決（[`DuplicateNameResolveJob`]）から複製ジョブ（[`DuplicateJob`]）、Undo レコード
/// （`OperationRecord::Duplicate`）まで**同じ形のまま流れる**。3 つの層で別々の組を作ると、
/// 表示名だけが落ちる／新しい名前だけが落ちるといった取りこぼしが層の境界ごとに生まれる。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateItem {
    /// 複製元の項目のパス（FS 境界形）。
    pub source: PathBuf,
    /// 複製元の表示名。入力ダイアログの「変更されていない」判定と、取りこぼしの報告に使う
    /// （`source.file_name()` はフラット ID のクラウドで file_id になる）。
    pub display_name: String,
    /// 解決した一意名。単一複製では入力ダイアログの初期値になり、複数複製ではそのまま生成名。
    pub new_name: String,
    /// 複製先フォルダー。**項目ごとに持つ**——検索結果からの複製は項目ごとに親フォルダーが
    /// 違うため（#2261）。通常ビューではバッチ内の全項目が同じ値（ペインのカレント）を持つ。
    /// FS へ渡すときは [`VirtualPath::fs_boundary_path`] で境界形へ落とす。
    pub dest_dir: crate::domain::virtual_path::VirtualPath,
}

/// 複製の一意名解決結果のペイロード（#1087）。
///
/// 陳腐化判定は `.lnk` の解決（[`ShortcutResolvedPayload`]）と同じ 2 段（`job_id` / `view_id`）。
/// 解決に使った `fs` をそのまま運ぶのは、完了時点でアクティブペインが別へ移っていても、
/// **投入元の場所へ**複製を投げるため（受信側で引き直すと別の FS へ投げうる）。複製先は
/// 項目ごとに `DuplicateItem::dest_dir` が持つ（#2261）。
pub struct DuplicateNameResolvedPayload {
    pub job_id: JobId,
    pub pane_index: usize,
    /// 投入元のタブ。受信側が現在の active tab と照合して陳腐化を判定する。
    pub view_id: crate::application::roles_updater::ViewId,
    /// 複製する項目と解決した名前。要求と同順・同数（#1427）。
    pub items: Vec<DuplicateItem>,
    /// 複製元と各項目の `dest_dir` が属する FS。
    pub fs: Arc<dyn FileSystem>,
    /// 連番の解決結果なら `Some`（#2677）。名前と複製数を訊いたダイアログが承認を兼ねたので、
    /// 受信側は確認を重ねず、陳腐化の判定（`job_id` / `view_id`）にもかけずに投入する。中身は
    /// 承認時点の投入元の一覧（[`DuplicateSeries::listing`]）。
    pub approved_listing: Option<crate::domain::virtual_path::VirtualPath>,
}

/// テスト/ヘッドレス向けの no-op `DuplicateNameResolvedNotifier`。
pub struct NoopDuplicateNameResolvedNotifier;
impl DuplicateNameResolvedNotifier for NoopDuplicateNameResolvedNotifier {
    fn notify_duplicate_name_resolved(&self, _payload: DuplicateNameResolvedPayload) {}
}

/// フォルダーサイズ計算ジョブ（`FolderSizeJob`、#39）の途中経過と完了をワーカースレッドから
/// UI スレッドへ通知する。
///
/// **完了だけでなく途中経過も同じ経路で運ぶ。** 走査は数十秒かかりうるので、終わるまで何も
/// 出さないと押したことすら分からない。汎用の進捗経路（`FileOpProgress` → 進捗ダイアログ）を
/// 使わないのは、オンデマンドで気軽に押す操作のたびにダイアログを開きたくないため
/// （`FOLDER_SIZE` は `Dedicated`）。
pub trait FolderSizeNotifier: Send + Sync {
    fn notify_folder_size(&self, payload: FolderSizeUpdate);
}

/// フォルダーサイズ計算の局面（#39）。
///
/// 中断を [`Finished`](Self::Finished) と区別するのが要点。区別せずに途中までの合計を最終値と
/// して出すと、**キャンセルした結果が実際より小さい「正しい数字」の顔で表示される**。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderSizePhase {
    /// 走査中の途中経過。
    Running,
    /// 全対象を測り終えた。`collected` に対象ごとの結果が揃っている。
    Finished,
    /// 中断された。`totals` は測り終えた対象ぶんだけで、最終値ではない。
    Cancelled,
}

/// フォルダーサイズ計算の通知ペイロード（#39）。
///
/// 陳腐化判定は `job_id` だけで足りる。UI 側は in-flight の `JobId` を 1 つだけ持ち、移動や
/// 再要求のたびに古いものを `request_cancel` して差し替えるため、一致しない通知は捨ててよい。
pub struct FolderSizeUpdate {
    pub job_id: JobId,
    /// ここまでに確定した合計（[`FolderSizePhase::Running`] では走査中の対象の途中経過も含む）。
    pub totals: crate::application::folder_size::FolderSizeTotals,
    pub phase: FolderSizePhase,
}

/// テスト/ヘッドレス向けの no-op `FolderSizeNotifier`。
pub struct NoopFolderSizeNotifier;
impl FolderSizeNotifier for NoopFolderSizeNotifier {
    fn notify_folder_size(&self, _payload: FolderSizeUpdate) {}
}

type CancellationTokenStore =
    Arc<std::sync::Mutex<HashMap<JobId, Arc<std::sync::atomic::AtomicBool>>>>;

/// 1 ジョブ (`JobId`) に対応するキャンセルトークンを管理する構造体。
///
/// トークンはジョブ投入時 (`submit`) にストアへ登録され、本ガードが実行スレッドで
/// 当該 `JobId` のトークンを取得（無ければ生成）して保持し、Drop 時にストアから削除する。
/// これにより、キュー待機中のジョブも `request_cancel(JobId)` でキャンセルできる。
struct CancellationGuard {
    store: CancellationTokenStore,
    id: JobId,
    token: Arc<std::sync::atomic::AtomicBool>,
}

impl CancellationGuard {
    fn new(store: &CancellationTokenStore, id: JobId) -> Self {
        let token = if let Ok(mut guard) = store.lock() {
            guard
                .entry(id)
                .or_insert_with(|| Arc::new(std::sync::atomic::AtomicBool::new(false)))
                .clone()
        } else {
            Arc::new(std::sync::atomic::AtomicBool::new(false))
        };
        Self {
            store: store.clone(),
            id,
            token,
        }
    }

    fn token(&self) -> &std::sync::atomic::AtomicBool {
        &self.token
    }
}

impl Drop for CancellationGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.store.lock() {
            guard.remove(&self.id);
        }
    }
}

/// バックエンドへ投入された 1 ジョブを識別するハンドル。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct JobId(u64);

impl JobId {
    /// Win32 メッセージの `WPARAM` 等へ載せるための生値へ変換する。
    pub fn to_raw(self) -> u64 {
        self.0
    }

    /// `to_raw` で得た生値から `JobId` を復元する。
    pub fn from_raw(value: u64) -> Self {
        JobId(value)
    }
}

/// JobManager が追跡する**実行中**ジョブの状態。
///
/// registry は実行中ジョブの追跡専用で、完了（成功/失敗/キャンセル）したジョブのエントリは
/// `run_job` の完了時に即削除する（#450）。このため終了状態（`Succeeded`/`Failed`/`Cancelled`）は
/// registry に残らず、`job_status()` は完了後 `None` を返す。完了の成否は `FileOperationNotifier`
/// 経由で UI へ通知され、registry を介して問い合わせる経路は無い。
///
/// 未完了ジョブの一覧は [`JobManager::list_jobs`] で引く（#2018）。
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum JobStatus {
    Queued,
    Running,
}

/// registry が 1 ジョブについて覚えている全部（#2018）。
///
/// 状態だけでは一覧の 1 行を組めない——「何のジョブで、どのレーンで、いつ投入されたか」は
/// **投入時にしか分からない**ので、`submit()` がここへ書き込む。
///
/// **表示文言は持たない。** application 層に i18n（`fl!`）を持ち込まないため、UI 側が
/// `op_type` から文言を引く（`op_type` は `define_file_ops!` が単一ソースとして宣言している）。
/// 対象の要約（「`report.txt` ほか 3 件 → `D:\backup`」）も UI 側の持ち物で、
/// `WindowState.ui.pending_op_labels` にある。
#[derive(Clone, Debug)]
struct JobEntry {
    status: JobStatus,
    lane: JobLane,
    op_type: usize,
    submitted_at: std::time::SystemTime,
}

/// 未完了ジョブ 1 件の記述子（#2018）。[`JobManager::list_jobs`] が返す。
///
/// 完了したジョブは registry から消える（#450）ので、ここに現れるのは
/// **待機中（`Queued`）か実行中（`Running`）のどちらか**である。
#[derive(Clone, Debug)]
pub struct JobDescriptor {
    pub id: JobId,
    /// 待機中か実行中か。**これを知っているのは `JobManager` だけ**で、UI 側の
    /// `processing_tasks_count` はレーンも状態も区別しない。
    pub status: JobStatus,
    pub lane: JobLane,
    /// 完了通知に載るのと同じ操作種別（`file_op::*`）。
    pub op_type: usize,
    /// 投入時刻（`submit()` が採番した瞬間）。
    pub submitted_at: std::time::SystemTime,
    /// 中止が要求済みか（#2019）。
    ///
    /// **`status` だけでは中止したことが分からない。** [`request_cancel`] が立てるのは
    /// トークンだけで、待機中のジョブの registry エントリは `Queued` のまま——**ワーカーが
    /// そのジョブを取り出すまで何も変わらない**（`run_job` の冒頭でトークンを見て、
    /// 立っていれば実行せず `Cancelled` として完了する）。先頭で 1 時間の転送が走っていれば、
    /// 中止を頼んだジョブは 1 時間ぶん `Queued` のまま居座る。
    ///
    /// 一覧はこの旗を見て「中止しています」と出す。出さないと、待機中の行に対する中止が
    /// **押しても何も起きないボタン**になる（#1183 と同じ壊れ方。2026-09-09 の実機検証で
    /// 実際にそう見えた）。実行中のジョブでも同じで、進捗ダイアログの中止ボタンを押した
    /// 直後からこの旗が立つ。
    ///
    /// [`request_cancel`]: JobManager::request_cancel
    pub cancel_requested: bool,
}

type JobRegistry = Arc<std::sync::Mutex<HashMap<JobId, JobEntry>>>;

/// ファイル操作ジョブを受け取り、`JobId` を払い出して実行・状態を追跡するバックエンド。
///
/// 2 つのレーンを持つ:
/// - `Exclusive`: 投入順の待ち行列 1 本をディスパッチャスレッドが捌く（ファイル操作全般）。
///   各ジョブが宣言する資源キー（[`FileJob::resource_keys`]）が**交わらないジョブだけ**を
///   並走させ、交わるジョブは投入順に直列にする（#1475。規則は [`scheduler`]）。
///   並列化は設定で選ぶ（[`set_parallel_transfers`]）。既定はオフで、そのときは全ジョブに
///   [`ResourceKey::All`] を与えるので #445 以来の FIFO 直列と同じになる。
/// - `Concurrent`: ジョブごとにスレッドを生成して並列実行する（ダイアログを伴わない読み取り系）。
///
/// [`set_parallel_transfers`]: JobManager::set_parallel_transfers
pub struct JobManager {
    /// Exclusive レーンの投入口。**この送信端を持つのは `JobManager` だけ**——落ちたときに
    /// ディスパッチャが「もう投入は来ない」と知る手段がこれしか無い。
    sender: Sender<Submission>,
    // Drop 時にディスパッチャスレッドのライフタイムを管理するために保持する（値の読み取りは不要）
    _dispatcher_thread: Option<thread::JoinHandle<()>>,
    /// Exclusive レーンで資源キーの交わらないジョブを並走させるか（#1475）。**`submit()` が
    /// 投入の瞬間に読んで [`Submission`] へ同梱する**——切り替えは以後の投入から効き、投入済みの
    /// ジョブには遡らない。ディスパッチャ側で読むと、前のジョブのキー解決でディスパッチャが
    /// 止まっている間に投入した分が、切り替え後のモードで解かれる（PR#2072 レビュー P2）。
    parallel_transfers: AtomicBool,
    /// 仮想ごみ箱の方針（#1434）。`None` は無効（ごみ箱の無い保存先の削除は恒久のまま）。
    /// [`parallel_transfers`](Self::parallel_transfers) と同じく **投入の瞬間に読んで**
    /// 削除ジョブへ同梱する——切り替えは以後の削除から効く。
    virtual_trash: std::sync::Mutex<Option<crate::domain::virtual_trash::VirtualTrashPolicy>>,
    cancellation_tokens: CancellationTokenStore,
    next_id: AtomicU64,
    registry: JobRegistry,
    // Concurrent レーンの spawn スレッドへ渡すために保持する。
    notifier: Arc<dyn FileOperationNotifier>,
    // ジョブが上書き競合などの UI を委譲する先。Concurrent スレッドへ渡すため保持する。
    ui_delegate: Arc<dyn JobUiDelegate>,
    // ListDirectoryJob 専用の結果通知先。`Vec<FileItem>` を UI へ運ぶ別経路。
    list_notifier: Arc<dyn ListDirectoryNotifier>,
    // TreeExpansionJob 専用の結果通知先。tree view の子要素を UI へ運ぶ別経路。
    tree_notifier: Arc<dyn TreeExpansionNotifier>,
    // RoleResolveJob 専用の結果通知先。可視範囲アイコン解決結果を UI へ運ぶ別経路。
    role_notifier: Arc<dyn RoleResolvedNotifier>,
    // SortJob 専用の結果通知先。背景ソートの新しい表示順を UI へ運ぶ別経路（#540 経路B）。
    sort_notifier: Arc<dyn SortDoneNotifier>,
    // PreviewJob 専用の結果通知先。生成したプレビュー内容を UI へ運ぶ別経路（#795）。
    preview_notifier: Arc<dyn PreviewReadyNotifier>,
    // ShortcutResolveJob 専用の結果通知先。`.lnk` の参照先を UI へ運ぶ別経路（#1054）。
    shortcut_notifier: Arc<dyn ShortcutResolvedNotifier>,
    // DuplicateNameResolveJob 専用の結果通知先。複製の一意名を UI へ運ぶ別経路（#1087）。
    duplicate_name_notifier: Arc<dyn DuplicateNameResolvedNotifier>,
    // FolderSizeJob 専用の通知先。走査の途中経過と合計を UI へ運ぶ別経路（#39）。
    folder_size_notifier: Arc<dyn FolderSizeNotifier>,
    // 暗号化書庫の鍵の預かり所（#2187）。閲覧側 provider へ配ったのと同じ `Arc`。
    // Concurrent レーンの spawn スレッドと `Dispatcher` へ渡すために保持する。
    archive_password: Arc<crate::application::archive_password::ArchivePassword>,
    // 重複検索のハッシュをこの JobManager の生涯（＝ウィンドウのセッション）で再利用する（#2565）。
    duplicate_hash_cache: Arc<crate::application::duplicate_finder::DuplicateHashCache>,
}

/// コピー / 移動の投入時に渡す「転送の振る舞い」。どれも**設定から解いた値**で、
/// 既定（[`Default`]）はすべて現行挙動。
///
/// 3 つを束ねてあるのは、出どころが同じ（`AppConfig` を 1 回読んで解く）で、増えるたびに
/// 投入 API の引数が伸びるため。組み立てるのは
/// `file_operation_controller::TransferPolicy`（設定を読む唯一の場所）。
#[derive(Debug, Clone, Default)]
pub struct TransferBehavior {
    /// 転送後に宛先のアクセス権へ加える調整（#1583）。移動の Undo（戻し転送）だけは設定では
    /// なく記録から来る（[`AclAction::Restore`](crate::domain::acl::AclAction::Restore)）。
    pub acl: crate::domain::acl::AclAction,
    /// 作られたフォルダーの更新日時を出所へ揃えるか（#1486）。同一ボリュームの移動は OS が
    /// 日時ごと付け替える（実測済み）ので、そこでは同じ値を書き直すだけの no-op になる。
    pub preserve_dir_timestamps: bool,
    /// 無人モードの既定動作（#1448）。**Undo の戻し転送は `None`**——戻し先に何かあるのは
    /// 「取り消したい操作が上書きしていた」ときで、その既存を無人の方針で黙って処理すると
    /// 取り消しが 2 度目の破壊になる。
    pub unattended: Option<crate::domain::job_ui::UnattendedPolicy>,
    /// 更新日時を「同時刻」とみなす許容差（#1485）。上書き確認ダイアログが「新しい」印を
    /// 付ける判定に使う。**Undo の戻し転送でも設定どおり**——ここは表示の規則で、何が
    /// 上書きされるかを変えないため、向きで分ける理由が無い。
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// コピー後に出所と宛先を読み直して照合するか（#1387）。コピーにだけ効き、移動では
    /// 無視する。
    pub verify: bool,
}

impl JobManager {
    /// UI 委譲先・list/tree/role 通知先を省略して生成する。HWND 不在（テスト・ヘッドレス）向けで、競合時は常に上書きする。
    pub fn new(notifier: Arc<dyn FileOperationNotifier>) -> Self {
        Self::new_with_ui_delegate(
            notifier,
            Arc::new(NoopJobUiDelegate),
            Arc::new(NoopListDirectoryNotifier),
            Arc::new(NoopTreeExpansionNotifier),
            Arc::new(NoopRoleResolvedNotifier),
            Arc::new(NoopSortDoneNotifier),
            Arc::new(NoopPreviewReadyNotifier),
            Arc::new(NoopShortcutResolvedNotifier),
            Arc::new(NoopDuplicateNameResolvedNotifier),
            Arc::new(NoopFolderSizeNotifier),
            // 誰も見ない預かり所でよいのは `NoopJobUiDelegate` が鍵を答えないから。
            Arc::new(crate::application::archive_password::ArchivePassword::new()),
        )
    }

    /// 通知先・UI 委譲先・list/tree/role/sort/preview/shortcut/duplicate-name/folder-size 通知先を
    /// 指定して生成する。
    /// 本番（presentation）はこちらを使う。
    ///
    /// 引数はジョブ種別ごとの結果通知先が 1 本ずつ並ぶだけで、束ねても呼び出し側の
    /// 情報量は変わらないため列挙のままにする。
    ///
    /// `archive_password` は暗号化書庫の鍵の預かり所（#2187）。閲覧側 provider へ配ったのと
    /// **同じ `Arc`** を渡す。
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_ui_delegate(
        notifier: Arc<dyn FileOperationNotifier>,
        ui_delegate: Arc<dyn JobUiDelegate>,
        list_notifier: Arc<dyn ListDirectoryNotifier>,
        tree_notifier: Arc<dyn TreeExpansionNotifier>,
        role_notifier: Arc<dyn RoleResolvedNotifier>,
        sort_notifier: Arc<dyn SortDoneNotifier>,
        preview_notifier: Arc<dyn PreviewReadyNotifier>,
        shortcut_notifier: Arc<dyn ShortcutResolvedNotifier>,
        duplicate_name_notifier: Arc<dyn DuplicateNameResolvedNotifier>,
        folder_size_notifier: Arc<dyn FolderSizeNotifier>,
        archive_password: Arc<crate::application::archive_password::ArchivePassword>,
    ) -> Self {
        let (sender, receiver) = unbounded();
        let (done_tx, done_rx) = unbounded();
        let cancellation_tokens: CancellationTokenStore =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        let registry: JobRegistry = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let dispatcher = Dispatcher {
            submissions: receiver,
            done_rx,
            done_tx,
            notifier: notifier.clone(),
            cancellation_tokens: cancellation_tokens.clone(),
            registry: registry.clone(),
            ui_delegate: ui_delegate.clone(),
            queue: VecDeque::new(),
            running: Vec::new(),
            archive_password: archive_password.clone(),
        };
        let thread_handle = thread::spawn(move || dispatcher.run());

        Self {
            sender,
            _dispatcher_thread: Some(thread_handle),
            parallel_transfers: AtomicBool::new(false),
            virtual_trash: std::sync::Mutex::new(None),
            cancellation_tokens,
            next_id: AtomicU64::new(1),
            registry,
            notifier,
            ui_delegate,
            list_notifier,
            tree_notifier,
            role_notifier,
            sort_notifier,
            preview_notifier,
            shortcut_notifier,
            duplicate_name_notifier,
            folder_size_notifier,
            archive_password,
            duplicate_hash_cache: Arc::new(
                crate::application::duplicate_finder::DuplicateHashCache::new(),
            ),
        }
    }

    /// Exclusive レーンで資源キーの交わらないジョブを並走させるか（#1475）。
    ///
    /// 起動時と設定変更時に presentation 側が設定値を流し込む。**既定はオフ**——媒体の自動判別
    /// はしない（HDD のヘッドシーク競合は直列が速く、SSD は並列が速いが、NAS・仮想ドライブでは
    /// seek penalty の「取れなかった」と「無し」を区別できない）ので、速いと分かっている環境の
    /// 利用者だけが選ぶ。
    pub fn set_parallel_transfers(&self, enabled: bool) {
        self.parallel_transfers.store(enabled, Ordering::Relaxed);
    }

    /// 仮想ごみ箱の方針を差し替える（#1434）。起動時と設定変更時に presentation 側が流し込む。
    /// `None` で無効。
    pub fn set_virtual_trash(
        &self,
        policy: Option<crate::domain::virtual_trash::VirtualTrashPolicy>,
    ) {
        *self.virtual_trash.lock().unwrap_or_else(|e| e.into_inner()) = policy;
    }

    /// [`set_virtual_trash`](Self::set_virtual_trash) の現在値。
    pub fn virtual_trash(&self) -> Option<crate::domain::virtual_trash::VirtualTrashPolicy> {
        self.virtual_trash
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// [`set_parallel_transfers`](Self::set_parallel_transfers) の現在値。
    pub fn parallel_transfers(&self) -> bool {
        self.parallel_transfers.load(Ordering::Relaxed)
    }

    /// 指定した `JobId` のジョブをキャンセルする。実行中・キュー待機中のいずれも対象。
    pub fn request_cancel(&self, id: JobId) {
        if let Ok(tokens) = self.cancellation_tokens.lock()
            && let Some(token) = tokens.get(&id)
        {
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// 実行中ジョブの現在の状態を返す。未知の `JobId`、または既に完了して registry から
    /// 削除されたジョブ（#450）なら `None`。完了の成否は `FileOperationNotifier` 経由で通知される。
    pub fn job_status(&self, id: JobId) -> Option<JobStatus> {
        self.registry
            .lock()
            .ok()
            .and_then(|r| r.get(&id).map(|e| e.status.clone()))
    }

    /// 次に採番される `JobId`（#1536）。これ以降に投入されたジョブを [`has_pending_since`]
    /// で問うための目印にする。
    ///
    /// [`has_pending_since`]: Self::has_pending_since
    pub fn next_job_id(&self) -> JobId {
        JobId(self.next_id.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// `since` 以降に採番されたジョブが未完了（待機中・実行中）で残っているか（#1536）。
    ///
    /// 種別を問わない——結果を専用メッセージで運ぶ `Dedicated` のジョブ（複製名の解決など）も
    /// 数える。それらは UI 側の記帳（processing カウント）を通らないので、ここでしか見えない。
    /// registry からの削除は完了通知より前（[`run_job`](Self::run_job)）なので、偽になった
    /// 時点で結果のメッセージも完了通知も投函済みである。
    pub fn has_pending_since(&self, since: JobId) -> bool {
        self.registry
            .lock()
            .map(|reg| reg.keys().any(|id| id.0 >= since.0))
            .unwrap_or(false)
    }

    /// テストから任意のジョブを投入する（#1536。完了を止めておけるジョブで「未完了」を作る）。
    #[cfg(test)]
    pub(crate) fn submit_for_test(&self, job: Box<dyn FileJob>) -> JobId {
        self.submit(job)
    }

    /// 未完了ジョブ（待機中・実行中の両方）を**投入順**に返す（#2018）。
    ///
    /// 完了したジョブは registry から消える（#450）ので、ここには現れない。並びは `JobId`
    /// 昇順——採番が単調なので投入順と一致し、**同じ時刻に投入された 2 件でも決定的**になる
    /// （`submitted_at` で並べるとシステムクロックの分解能次第で順が揺れる）。
    ///
    /// ロックが汚染されていれば空を返す（`job_status()` と同じ作法）。一覧が一時的に空に
    /// 見えるだけで、panic を伝播させて UI スレッドを落とさない。
    ///
    /// **2 つのロックを入れ子にしない。** registry を読み終えて解放してから
    /// `cancellation_tokens` を読む。`submit()` も `run_job` もこの 2 つを順に（入れ子に
    /// せず）取るので、ここだけが入れ子にすると順序の規約が 1 か所だけ増える。
    pub fn list_jobs(&self) -> Vec<JobDescriptor> {
        let mut jobs: Vec<JobDescriptor> = {
            let Ok(reg) = self.registry.lock() else {
                return Vec::new();
            };
            reg.iter()
                .map(|(id, entry)| JobDescriptor {
                    id: *id,
                    status: entry.status.clone(),
                    lane: entry.lane,
                    op_type: entry.op_type,
                    submitted_at: entry.submitted_at,
                    // 下で埋める。registry のロックを持ったままトークンを取りに行かない。
                    cancel_requested: false,
                })
                .collect()
        };
        if let Ok(tokens) = self.cancellation_tokens.lock() {
            for job in &mut jobs {
                job.cancel_requested = tokens
                    .get(&job.id)
                    .is_some_and(|t| t.load(std::sync::atomic::Ordering::Relaxed));
            }
        }
        jobs.sort_by_key(|d| d.id.to_raw());
        jobs
    }

    /// ジョブを採番し、レーンに応じて実行へ回して `JobId` を返す。
    ///
    /// 投入時点でキャンセルトークンを登録するため、キュー待機中のジョブも
    /// `request_cancel(JobId)` でキャンセルできる。
    fn submit(&self, job: Box<dyn FileJob>) -> JobId {
        let id = JobId(
            self.next_id
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        // 記述子の材料は**ここでしか採れない**（#2018）。ジョブ本体はこの後 channel か
        // spawn したスレッドへ渡ってしまい、`Box<dyn FileJob>` の中を後から覗く手段は無い。
        let lane = job.lane();
        if let Ok(mut reg) = self.registry.lock() {
            reg.insert(
                id,
                JobEntry {
                    status: JobStatus::Queued,
                    lane,
                    op_type: job.op_type(),
                    submitted_at: std::time::SystemTime::now(),
                },
            );
        }
        if let Ok(mut tokens) = self.cancellation_tokens.lock() {
            tokens.insert(id, Arc::new(std::sync::atomic::AtomicBool::new(false)));
        }

        match lane {
            JobLane::Exclusive => {
                let _ = self.sender.send(Submission {
                    id,
                    job,
                    parallel: self.parallel_transfers(),
                });
            }
            JobLane::Concurrent => {
                let notifier = self.notifier.clone();
                let tokens = self.cancellation_tokens.clone();
                let registry = self.registry.clone();
                let ui = self.ui_delegate.clone();
                let archive_password = self.archive_password.clone();
                thread::spawn(move || {
                    let _com = ComScope::new();
                    Self::run_job(
                        id,
                        job,
                        &notifier,
                        &tokens,
                        &registry,
                        &ui,
                        &archive_password,
                    );
                });
            }
        }
        id
    }

    /// フォルダーを作成するジョブを投入する。`parent_path` は**親**の FS 境界パスで、`name` は
    /// 作るフォルダーの名前（#1855）。連結して渡さないのは、フラット id 系の FS が綴りから
    /// 親 id を割り戻せないため——Google Drive は名前に `/` `\` を許すので、`a/b` を連結すると
    /// 名前が `b`・親が実在しない id に割れる。
    pub fn request_create_dir(
        &self,
        parent_path: PathBuf,
        name: String,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(CreateDirJob {
            parent_path,
            name,
            fs,
            hwnd: hwnd.map(|h| h.0),
        })))
    }

    /// 複数の階層パスをまとめて作るジョブを投入する（#1365）。`entries` の各項目は `parent_path`
    /// からのセグメント列で、既にある段はそのまま使い、無い段だけ作る。結果は `outcome` へ
    /// 書かれる（完了通知の受信時に読む）。
    pub fn request_create_dirs(
        &self,
        parent_path: PathBuf,
        entries: Vec<Vec<String>>,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
        outcome: Arc<std::sync::Mutex<CreateDirsOutcome>>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(CreateDirsJob {
            parent_path,
            entries,
            fs,
            hwnd: hwnd.map(|h| h.0),
            outcome,
        })))
    }

    /// 空ファイルを作成するジョブを投入する。`base_name` は**基底名**で、同名が既にあれば
    /// ジョブ側（ワーカースレッド）が `(2)`, `(3)` … を付けて解決する（#1079）。
    ///
    /// 一意名の解決を UI スレッドで行わないのが要点。クラウド FS では判定が同期 HTTP になり、
    /// SharePoint は 1 回の判定で複数往復するため UI が固まっていた。生成された実パスは完了
    /// 通知（`TransferUndoInfo`）で UI へ返り、そこで Undo レコードが確定する（#541）。
    pub fn request_create_file(
        &self,
        parent_path: PathBuf,
        base_name: String,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(CreateFileJob {
            parent_path,
            base_name,
            fs,
            hwnd: hwnd.map(|h| h.0),
        })))
    }

    /// シェルの「新規作成」テンプレートからファイルを作るジョブを投入する（#884）。生成パスは
    /// 呼び出し側で一意化済み（`request_create_file` と同じく Undo 対象を決定的にするため）。
    pub fn request_create_from_template(
        &self,
        template: crate::domain::shell_new::ShellNewTemplate,
        dest: PathBuf,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(CreateFromTemplateJob { template, dest })))
    }

    /// テンプレートから、確定済みの名前列でファイルを一括作成するジョブを投入する（#2678）。
    /// 結果は `outcome` へ書かれる（完了通知の受信時に読む）。`names` が空なら投入しない。
    pub fn request_create_files_from_template(
        &self,
        template: crate::domain::shell_new::ShellNewTemplate,
        parent: PathBuf,
        names: Vec<String>,
        outcome: Arc<std::sync::Mutex<CreateFilesOutcome>>,
    ) -> Option<JobId> {
        if names.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(CreateFilesFromTemplateJob {
            template,
            parent,
            names,
            outcome,
        })))
    }

    /// ショートカット（`.lnk`）作成ジョブを投入する（#590）。`items` は `(リンク先, .lnk フルパス)`。
    /// 生成パスは呼び出し側で一意化済み（Undo 対象を決定的に特定するため）。
    pub fn request_create_shortcuts(&self, items: Vec<(PathBuf, PathBuf)>) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(CreateShortcutsJob { items })))
    }

    /// リンク作成ジョブを投入する（#1342）。`items` は `(出所パス, 表示名, 出所 FS)`、`dest_name` が
    /// `Some` ならその名前で置く（Redo が記録した名前を再現するのに使う）。宛先の同名衝突は
    /// ジョブ内の `ConflictResolver` が捌く。空なら投入しない。
    pub fn request_create_links(
        &self,
        items: Vec<TransferSource>,
        dest_dir: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
        mode: crate::domain::link::LinkMode,
        unattended: Option<crate::domain::job_ui::UnattendedPolicy>,
        timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(CreateLinksJob {
            items,
            dest_dir,
            dest_fs,
            mode,
            unattended,
            timestamp_tolerance,
            failure_recorded_for_undo: true,
        })))
    }

    /// リンク作成の Redo を投入する（#1342）。中身は [`request_create_links`] と同じだが、
    /// 失敗した回の実績は Undo 履歴に載らない（失敗した Redo は記録を redo 側へ戻すだけ。
    /// `undo_controller::split_history_outcome`）ので、巻き戻しで残ったリンクを「元に戻すで
    /// 消せる」と案内しない（#2365、PR#2378 レビュー P2）。
    ///
    /// 無人モードは効かせない（戻し転送と同じ理由。#1448）。
    ///
    /// [`request_create_links`]: Self::request_create_links
    pub fn request_redo_create_links(
        &self,
        items: Vec<TransferSource>,
        dest_dir: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
        mode: crate::domain::link::LinkMode,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(CreateLinksJob {
            items,
            dest_dir,
            dest_fs,
            mode,
            unattended: None,
            timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance::default(),
            failure_recorded_for_undo: false,
        })))
    }

    pub fn request_rename(
        &self,
        target: PathBuf,
        new_name: String,
        intent: crate::domain::file_system::RenameIntent,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(RenameJob {
            target,
            new_name,
            intent,
            fs,
            hwnd: hwnd.map(|h| h.0),
        })))
    }

    /// 一括リネームジョブを投入する（#934, 親 #43）。`plan` は呼び出し側（#935）が
    /// [`batch_rename::build_plan`] で算出したもの。実行対象（`Ok`）が 0 件なら投入しない。
    pub fn request_batch_rename(
        &self,
        plan: crate::application::batch_rename::RenamePlan,
        intent: crate::domain::file_system::RenameIntent,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        if !plan.has_applicable() {
            return None;
        }
        Some(self.submit(Box::new(BatchRenameJob {
            plan,
            intent,
            fs,
            hwnd: hwnd.map(|h| h.0),
        })))
    }

    /// 複数対象の属性を一括変更する（#939）。`entries` は各 `(パス, 属性値, mask)`。
    /// `mask` のビットだけを属性値にし、残りは適用時点の実際の属性を保つ（#1464）。空なら
    /// ジョブを起こさず `None`。
    pub fn request_change_attributes(
        &self,
        entries: Vec<(PathBuf, u32, u32)>,
        fs: Arc<dyn FileSystem>,
    ) -> Option<JobId> {
        if entries.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(ChangeAttributesJob { entries, fs })))
    }

    /// 削除（ごみ箱送り）を投入する。`items` は項目ごとに出所 FS を持つ（#1757）——
    /// 横断集約一覧（`tag://{id}`, #1318）の 1 回の選択はローカルとクラウドにまたがりうる。
    ///
    /// **単一 FS の呼び出し元も同じ入口を使う**（[`TransferSource::all_from`] で包む）。
    /// 「単一 FS 用」を別に残すと、per-item に解けていない経路がどれか分からなくなる。
    ///
    /// **仮想ごみ箱（#1434）は通さない。** ここを通るのは Undo の生成物の削除・外部への移動の
    /// 出所削除など、利用者が「削除」として選んだのではない削除で、退避すると上限で取り消しや
    /// 移動そのものが止まり、運び終えた中身を二重に持つ。利用者の削除は
    /// [`request_delete_items_to_virtual_trash`](Self::request_delete_items_to_virtual_trash)。
    pub fn request_delete_items(
        &self,
        items: Vec<TransferSource>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        self.submit_delete(items, hwnd, false, None)
    }

    /// 利用者が選んだ通常削除を投入する（#1434）。`policy` が `Some` なら、ごみ箱の無い保存先の
    /// 項目は仮想ごみ箱へ退避する。`None` なら [`request_delete_items`](Self::request_delete_items)
    /// と同じ。方針は呼び出し側が決める——やり直し（`Y`）は記録の退避先から組み直すので、
    /// 投入の時点の設定（[`virtual_trash`](Self::virtual_trash)）とは限らない。
    pub fn request_delete_items_to_virtual_trash(
        &self,
        items: Vec<TransferSource>,
        hwnd: Option<WindowHandle>,
        policy: Option<crate::domain::virtual_trash::VirtualTrashPolicy>,
    ) -> Option<JobId> {
        self.submit_delete(items, hwnd, false, policy)
    }

    /// ごみ箱を経由しない恒久削除を投入する（#862）。Undo 対象外。
    pub fn request_delete_items_permanently(
        &self,
        items: Vec<TransferSource>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        self.submit_delete(items, hwnd, true, None)
    }

    fn submit_delete(
        &self,
        items: Vec<TransferSource>,
        hwnd: Option<WindowHandle>,
        permanent: bool,
        virtual_trash: Option<crate::domain::virtual_trash::VirtualTrashPolicy>,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(DeleteJob {
            items,
            hwnd: hwnd.map(|h| h.0),
            permanent,
            virtual_trash,
        })))
    }

    /// 仮想ごみ箱からの戻しを投入する（削除の Undo。#1434）。`items` は `(元パス, 退避先)`、
    /// `shell_paths` は同じ削除でシェルのごみ箱へ送った項目のごみ箱内パス。両方空なら投入せず
    /// `None`。
    pub fn request_restore_virtual_trash(
        &self,
        items: Vec<(PathBuf, PathBuf)>,
        shell_paths: Vec<PathBuf>,
        fs: Arc<dyn FileSystem>,
        local_fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        if items.is_empty() && shell_paths.is_empty() {
            return None;
        }
        Some(
            self.submit(Box::new(virtual_trash_jobs::RestoreVirtualTrashJob {
                items,
                fs,
                local_fs,
                shell_paths,
                hwnd: hwnd.map(|h| h.0),
            })),
        )
    }

    /// 仮想ごみ箱の退避を完全に削除するジョブを投入する（#2714）。`targets` は退避単位の中の項目
    /// または退避単位のフォルダー。`root` の外を含むと、ジョブは何も消さずに失敗する。空なら
    /// 投入せず `None`。
    pub fn request_discard_virtual_trash(
        &self,
        targets: Vec<PathBuf>,
        root: PathBuf,
        local_fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        if targets.is_empty() {
            return None;
        }
        Some(
            self.submit(Box::new(virtual_trash_jobs::DiscardVirtualTrashJob {
                root,
                local_fs,
                targets,
                hwnd: hwnd.map(|h| h.0),
            })),
        )
    }

    /// リンク作成の Undo（作ったリンクをごみ箱へ送る）を投入する（#2369）。
    ///
    /// 各項目は `(リンクのパス, 作成直後の控え)`。控えがあれば、ジョブが今の項目と照合し、
    /// 同じ項目だと確かめられたものだけを送る（別の項目に入れ替わっていたもの・照会できない
    /// ものは消さない）。控えが無い項目は照合せずに送る。照合はジョブ側で行うので、SMB 等の
    /// 照会が UI スレッドを塞がない。空なら投入せず `None`。
    pub fn request_undo_create_links(
        &self,
        items: Vec<(PathBuf, Option<crate::domain::link::LinkIdentity>)>,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(UndoLinksJob {
            items,
            fs,
            hwnd: hwnd.map(|h| h.0),
        })))
    }

    /// ごみ箱に送られた項目を元のパスへ復元するジョブを投入する（Delete の Undo。#541）。
    pub fn request_restore_items(
        &self,
        paths: Vec<PathBuf>,
        origins: Vec<PathBuf>,
        names: Option<Vec<String>>,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        if paths.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(RestoreItemsJob {
            paths,
            origins,
            names,
            fs,
            hwnd: hwnd.map(|h| h.0),
        })))
    }

    /// ごみ箱の全項目を元のパスへ復元するジョブを投入する（#1326）。
    ///
    /// 対象は実行時点のごみ箱の中身なので、投入時に空かどうかは見ない
    /// （[`request_restore_items`](Self::request_restore_items) の `paths.is_empty()` に
    /// 相当する早期 return は持たない）。
    pub fn request_restore_all_items(
        &self,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> JobId {
        self.submit(Box::new(RestoreAllItemsJob {
            fs,
            hwnd: hwnd.map(|h| h.0),
        }))
    }

    /// コピーを投入する。`items` は**項目ごとに出所 FS を持つ**（#1644）。
    ///
    /// 全項目が同一 FS の呼び出し元は [`TransferSource::all_from`] で組み立てる。合成一覧
    /// （`pinned://`）のように FS が混ざる選択はそのまま渡してよく、
    /// [`CopyJob`] が FS ごとに束ね直して実行する。
    ///
    /// `behavior` は転送の振る舞い（[`TransferBehavior`]）。設定から解いた値を投入元が渡す
    /// ——ジョブ層は `AppConfig` を持たないし、綴りの解釈は `AppConfig` 側の窓口が 1 か所で
    /// 持つ。
    pub fn request_copy_items(
        &self,
        items: Vec<TransferSource>,
        dst: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
        behavior: TransferBehavior,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        let TransferBehavior {
            acl,
            preserve_dir_timestamps,
            unattended,
            timestamp_tolerance,
            verify,
        } = behavior;
        Some(self.submit(Box::new(CopyJob {
            items,
            dest: dst,
            dest_fs,
            hwnd: hwnd.map(|h| h.0),
            acl,
            preserve_dir_timestamps,
            unattended,
            timestamp_tolerance,
            verify,
        })))
    }

    /// 移動を投入する。`items` の規約は [`request_copy_items`](Self::request_copy_items) と同じ。
    ///
    /// `behavior.acl` は前向きの移動なら設定から解いた値、Undo の戻し転送なら
    /// [`AclAction::Restore`](crate::domain::acl::AclAction::Restore)。
    pub fn request_move_items(
        &self,
        items: Vec<TransferSource>,
        dst: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
        behavior: TransferBehavior,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        let TransferBehavior {
            acl,
            preserve_dir_timestamps,
            unattended,
            timestamp_tolerance,
            verify,
        } = behavior;
        Some(self.submit(Box::new(MoveJob {
            items,
            dest: dst,
            dest_fs,
            hwnd: hwnd.map(|h| h.0),
            acl,
            preserve_dir_timestamps,
            unattended,
            timestamp_tolerance,
            verify,
        })))
    }

    /// 複製を投入する（#1427 で複数件へ拡張）。対象が空なら投入しない——ジョブが 1 件も
    /// 触らずに完了すると、進捗ダイアログと再列挙だけが起きて履歴に空のレコードが積まれる。
    ///
    /// `acl` は**コピーと同じ設定**から解いた値（#1583）。複製先も新しく作られたオブジェクトで、
    /// 継承の遮断が外れるのはコピーと同じ。
    pub fn request_duplicate_items(
        &self,
        items: Vec<DuplicateItem>,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
        acl: crate::domain::acl::AclAction,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(DuplicateJob {
            items,
            fs,
            hwnd: hwnd.map(|h| h.0),
            acl,
        })))
    }

    pub fn request_compress_items(
        &self,
        srcs: Vec<PathBuf>,
        src_fs: Arc<dyn FileSystem>,
        dst: PathBuf,
        _dest_fs: Arc<dyn FileSystem>,
        options: CompressOptions,
    ) -> Option<JobId> {
        if srcs.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(CompressJob {
            srcs,
            src_fs,
            dest: dst,
            options,
        })))
    }

    pub fn request_extract_items(
        &self,
        src: PathBuf,
        src_fs: Arc<dyn FileSystem>,
        dst: PathBuf,
        _dest_fs: Arc<dyn FileSystem>,
        options: crate::domain::archive_format::ExtractOptions,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(ExtractJob {
            src,
            src_fs,
            dest: dst,
            options,
        })))
    }

    /// 選択ファイルを `part_size` バイトずつのパートへ分割する（#868）。
    ///
    /// パートは `base_name.001`, `.002`, … として `dest_dir` へ作られる。`size_display` は
    /// ユーザーが打ったサイズの綴りで、パート数が多すぎるときのエラー文に使う。
    #[allow(clippy::too_many_arguments)]
    pub fn request_split_file(
        &self,
        src: PathBuf,
        fs: Arc<dyn FileSystem>,
        dest_dir: PathBuf,
        base_name: String,
        total_bytes: u64,
        part_size: u64,
        size_display: String,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(SplitFileJob {
            src,
            fs,
            dest_dir,
            base_name,
            total_bytes,
            part_size,
            size_display,
        })))
    }

    /// `selected_part` と同じ基底名の連番（`.001` から）を `out_name` へ結合する（#868）。
    pub fn request_join_files(
        &self,
        selected_part: String,
        fs: Arc<dyn FileSystem>,
        dest_dir: PathBuf,
        out_name: String,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(JoinFilesJob {
            selected_part,
            fs,
            dest_dir,
            out_name,
        })))
    }

    /// 複数対象のタイムスタンプを一括変更する（#939）。`entries` は各 `(パス, 設定する日時)`。
    /// 各 `FileTimestamps` は `Some` の種別のみ設定し `None` は据え置く。空ならジョブを起こさず
    /// `None`。
    ///
    /// `names` は `entries` と同じ並びの表示名。クラウドのフラット ID パスでは `file_name` が ID
    /// になるため投入側が運ぶ（#2672）。
    pub fn request_update_timestamps(
        &self,
        entries: Vec<(PathBuf, FileTimestamps)>,
        names: Vec<String>,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        if entries.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(UpdateTimestampsJob {
            entries,
            names,
            fs,
            hwnd: hwnd.map(|h| h.0),
        })))
    }

    /// 選択項目の `Zone.Identifier`（Mark of the Web）を一括削除するジョブを投入する（#1373）。
    ///
    /// `roots` は投入側が選択から採った対象（ファイルとフォルダーの混在可）。`removed` は
    /// 実際に消したストリーム数の出力枠で、完了通知には載らないため UI 側が投入時に
    /// 持っておく（`ApplyViewPropsJob` の `collected` と同じ形）。
    pub fn request_unblock_items(
        &self,
        roots: Vec<PathBuf>,
        fs: Arc<dyn FileSystem>,
        removed: Arc<std::sync::atomic::AtomicUsize>,
    ) -> Option<JobId> {
        if roots.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(UnblockJob { roots, fs, removed })))
    }

    /// list view のディレクトリ列挙を Concurrent レーンに投入する。
    ///
    /// `req` は UI スレッドで `Navigator::prepare_*` から得たもの。完了結果は
    /// `list_notifier.notify_list_complete` 経由で `AppMessage::ListDirComplete`
    /// として UI スレッドへ通知される。古いナビゲーション要求は `request_cancel`
    /// で中断できる。
    pub fn request_list_directory(
        &self,
        req: crate::application::navigator::NavigationRequest,
        pane_index: usize,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(ListDirectoryJob {
            req,
            pane_index,
            list_notifier: self.list_notifier.clone(),
        })))
    }

    /// 子フォルダーの標準的なディレクトリ列挙を Concurrent レーンに投入する。
    ///
    /// 宛先（ツリーのノード / パンくずのフライアウト）は `target` が決める。完了結果は
    /// `tree_notifier.notify_tree_expansion_complete` 経由で `AppMessage::TreeExpandComplete`
    /// として UI スレッドへ通知される。古い要求は `request_cancel` で中断できる。
    pub fn request_tree_expansion(
        &self,
        fs: Arc<dyn FileSystem>,
        path: PathBuf,
        target: ExpansionTarget,
        visibility: crate::application::visibility_filter::VisibilityFilter,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(TreeExpansionJob::new_for_directory(
            fs,
            path,
            target,
            self.tree_notifier.clone(),
            visibility,
        ))))
    }

    /// tree view のカスタム子要素展開を Concurrent レーンに投入する。
    /// `producer` クロージャ内で任意ロジック (OneDrive ルートの OAuth 取得 + ラベル動的構築等)
    /// を実行し、`Vec<FileItem>` を返す。完了通知経路は `request_tree_expansion` と同じ。
    pub fn request_tree_expansion_custom(
        &self,
        target: ExpansionTarget,
        producer: TreeExpansionProducer,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(TreeExpansionJob::new_custom(
            target,
            producer,
            self.tree_notifier.clone(),
        ))))
    }

    /// 1 アイテム × 1 ロールの解決を Concurrent レーンに投入する。
    ///
    /// 完了は `role_notifier.notify_role_resolved` → `AppMessage::RoleResolved` で UI へ通知される。
    /// スクロールで範囲外に出た要求は `request_cancel` で中断できる。
    pub fn request_role_resolve(
        &self,
        view_id: crate::application::roles_updater::ViewId,
        item: crate::application::roles_updater::RoleItem,
        kind: crate::application::roles_updater::RoleKind,
        resolver: Arc<dyn crate::application::roles_updater::RoleResolver>,
    ) -> JobId {
        self.submit(Box::new(RoleResolveJob {
            view_id,
            item,
            kind,
            resolver,
            role_notifier: self.role_notifier.clone(),
        }))
    }

    /// メタデータ全件走査を Concurrent レーンに投入する（#1385）。
    ///
    /// `resolver` は `RoleKind::Metadata` の解決バックエンド（可視範囲の解決と同じもの）。結果は
    /// 完了時に 1 回だけ `notifier.notify_metadata_scanned` → `AppMessage::MetadataScanned` で
    /// 届く。通知先は他のジョブと違い呼び出しごとに渡す（`new_with_ui_delegate` の引数を増やさない）。
    pub fn request_metadata_scan(
        &self,
        view_id: crate::application::roles_updater::ViewId,
        targets: Vec<MetadataScanTarget>,
        resolver: Arc<dyn crate::application::roles_updater::RoleResolver>,
        notifier: Arc<dyn MetadataScanNotifier>,
    ) -> JobId {
        self.submit(Box::new(MetadataScanJob {
            view_id,
            targets,
            resolver,
            notifier,
        }))
    }

    /// 列ヘッダー再ソートを Concurrent レーンに投入する（#540 Phase 2b 経路B）。
    ///
    /// `snapshot` はモデルから O(1) で取得したキー＋表示順。ワーカーが新しい表示順を算出し、
    /// `sort_notifier.notify_sort_done` → `AppMessage::SortDone` で UI へ通知する。`generation` は
    /// 投入時のモデル世代で、適用時に陳腐化判定に使う。返す `JobId` を `Tab.in_flight_sort` に
    /// 保持し、再クリック時に `request_cancel` で旧ソートを破棄する。
    pub fn request_sort(
        &self,
        view_id: crate::application::roles_updater::ViewId,
        generation: u64,
        snapshot: crate::application::item_model::SortSnapshot,
        spec: crate::application::item_model::SortSpec,
    ) -> JobId {
        self.submit(Box::new(SortJob {
            view_id,
            generation,
            snapshot,
            spec,
            sort_notifier: self.sort_notifier.clone(),
        }))
    }

    /// サブツリーへのビュー設定一括適用（走査）を Concurrent レーンに投入する（#485）。
    ///
    /// `start` 以下を再帰列挙し、子孫フォルダーの正規 URL を `collected`（UI スレッドと共有）へ
    /// 積む。汎用の進捗（`FileOpProgress`）・完了（`FileOpComplete`, `op_type=APPLY_VIEW_PROPS`）
    /// 通知に載るため進捗ダイアログ・キャンセルは既存機構が扱う。UI スレッドは完了時に
    /// `collected` を読み出してスナップショットを一括適用・保存する（config 書き込みは
    /// UI スレッド単独の不変条件を保つため）。
    pub fn request_apply_view_props(
        &self,
        fs: Arc<dyn FileSystem>,
        start: crate::domain::virtual_path::VirtualPath,
        collected: Arc<std::sync::Mutex<Vec<String>>>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(ApplyViewPropsJob {
            start,
            fs,
            collected,
        })))
    }

    /// フォルダー同期の走査を Concurrent レーンに投入する（#940）。
    ///
    /// 左右の起点以下を再帰的に突き合わせ、差分を `collected`（UI スレッドと共有）へ積む。
    /// 進捗ダイアログ・キャンセルは汎用の通知機構が扱う（`op_type=SYNC_SCAN`）。UI スレッドは
    /// 完了時に `collected` を読み出してプレビューを出し、そこで選ばれたモードから
    /// [`SyncPlan`](crate::application::folder_sync::SyncPlan) を組んで
    /// [`request_sync_apply`](Self::request_sync_apply) へ渡す。
    ///
    /// `timestamp_tolerance`（#1485）は呼び出し側が設定から解いて渡す。ジョブ側で設定を読み
    /// 直さないのは、走査の途中で設定が変わると同じ 1 回の比較に 2 つの世代が混ざるため。
    ///
    /// `compare_content`（#1383）が真なら、同サイズのファイル組の内容まで読んで比べる。
    #[allow(clippy::too_many_arguments)]
    pub fn request_sync_scan(
        &self,
        source_root: crate::domain::virtual_path::VirtualPath,
        target_root: crate::domain::virtual_path::VirtualPath,
        source_fs: Arc<dyn FileSystem>,
        target_fs: Arc<dyn FileSystem>,
        collected: Arc<std::sync::Mutex<crate::application::folder_sync::SyncScan>>,
        timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
        compare_content: bool,
    ) -> JobId {
        self.submit(Box::new(SyncScanJob {
            source_root,
            target_root,
            source_fs,
            target_fs,
            collected,
            timestamp_tolerance,
            compare_content,
        }))
    }

    /// フォルダー同期の実行を投入する（#940）。プレビューで承認されたプランをそのまま流す。
    ///
    /// `timestamp_tolerance`（#1485）は**走査に渡したものと同じ値**を渡す。承認済みの上書きは
    /// 尋ねないので効かないが、走査から実行までの間に別プロセスが同名を作った「想定外の衝突」
    /// では実際にダイアログが出る——そこだけ既定に落ちると、同じ 1 回の同期のなかで
    /// プレビューとダイアログが別々の規則で「新しい」を決める。
    ///
    /// 何も変えるものが無ければジョブを起こさず `None`。コピーと削除が混在するため Undo 情報は
    /// 載らない（[`SyncApplyJob`] 参照）。
    pub fn request_sync_apply(
        &self,
        plan: crate::application::folder_sync::SyncPlan,
        source_fs: Arc<dyn FileSystem>,
        target_fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
        timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    ) -> Option<JobId> {
        if plan.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(SyncApplyJob {
            plan,
            timestamp_tolerance,
            source_fs,
            target_fs,
            hwnd: hwnd.map(|h| h.0),
        })))
    }

    /// 選択ファイルのチェックサムファイルを `dest_dir` へ作るジョブを投入する（#1391）。
    ///
    /// 対象が空ならジョブを起こさず `None`。結果（作ったファイル）は成功時に `outcome` へ入る。
    pub fn request_create_checksum(
        &self,
        items: Vec<crate::application::file_hash::HashTarget>,
        fs: Arc<dyn FileSystem>,
        dest_dir: PathBuf,
        format: crate::application::checksum_file::ChecksumFormat,
        mode: crate::application::checksum_file::ChecksumCreateMode,
        outcome: Arc<
            std::sync::Mutex<Option<crate::application::checksum_file::ChecksumCreateOutcome>>,
        >,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(CreateChecksumJob {
            items,
            fs,
            dest_dir,
            format,
            mode,
            outcome,
        })))
    }

    /// テキストファイルの文字コード・改行コードの分析を Concurrent レーンに投入する（#1369）。
    ///
    /// 読むだけ。対象が空ならジョブを起こさず `None`。結果は入力と同じ順で `outcome` へ入る。
    /// `ansi` は BOM も UTF-8 の妥当性も無い本文を読む候補（システムの ANSI コードページ）。
    pub fn request_analyze_text(
        &self,
        items: Vec<crate::application::file_hash::HashTarget>,
        fs: Arc<dyn FileSystem>,
        ansi: crate::application::preview::TextEncoding,
        outcome: Arc<std::sync::Mutex<Vec<AnalyzedText>>>,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(AnalyzeTextJob {
            items,
            fs,
            ansi,
            outcome,
        })))
    }

    /// テキストファイルの文字コード・改行コード変換（元のファイルの書き換え）を投入する（#1369）。
    ///
    /// 対象が空ならジョブを起こさず `None`。結果（書き換えた／変更なし／残した `.bak`）は
    /// エラーで終わっても途中経過まで `outcome` に入る。
    pub fn request_convert_text(
        &self,
        items: Vec<ConvertItem>,
        fs: Arc<dyn FileSystem>,
        target: crate::application::text_convert::TargetEncoding,
        eol: crate::application::text_convert::EolTarget,
        keep_backup: bool,
        outcome: Arc<std::sync::Mutex<ConvertTextOutcome>>,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(ConvertTextJob {
            items,
            fs,
            target,
            eol,
            keep_backup,
            outcome,
        })))
    }

    /// 画像ファイルの回転（実ファイルの書き換え）を投入する（#2016）。
    ///
    /// 前向き・再エンコードの確認後の頼み直し・Undo/Redo のすべてがこの 1 本を通る。対象が空なら
    /// ジョブを起こさず `None`。結果は、エラーで終わっても途中経過まで `outcome` に入る。
    pub fn request_rotate_images(
        &self,
        items: Vec<RotateTarget>,
        turn: crate::application::image_rotate::QuarterTurn,
        mode: crate::application::image_rotate::RotateMode,
        rotator: Arc<dyn crate::application::image_rotate::ImageRotator>,
        outcome: Arc<std::sync::Mutex<RotateImagesOutcome>>,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(RotateImagesJob {
            items,
            turn,
            mode,
            rotator,
            outcome,
        })))
    }

    /// 選んだチェックサムファイルによる一括検証を Concurrent レーンに投入する（#1391）。
    ///
    /// `base_dir` は全 `sources` の置かれたフォルダーで、チェックサム中の相対パスの基準。
    /// 対象が空ならジョブを起こさず `None`。
    pub fn request_verify_checksums(
        &self,
        sources: Vec<crate::application::file_hash::HashTarget>,
        fs: Arc<dyn FileSystem>,
        base_dir: PathBuf,
        ansi: crate::application::preview::TextEncoding,
        outcome: Arc<std::sync::Mutex<crate::application::checksum_file::ChecksumVerifyOutcome>>,
    ) -> Option<JobId> {
        if sources.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(VerifyChecksumJob {
            sources,
            fs,
            base_dir,
            ansi,
            outcome,
        })))
    }

    /// 選択ファイルのハッシュ計算と署名検証を Concurrent レーンに投入する（#643 / #1240）。
    ///
    /// 対象が空ならジョブを起こさず `None`（`request_sync_apply` と同じ扱い——何も計算する
    /// ものが無いのに進捗ダイアログだけが開いて閉じるのを避ける）。進捗ダイアログ・キャンセルは
    /// 汎用の通知機構が扱う（`op_type = HASH_FILES`）。UI スレッドは完了時に `collected` を
    /// 読み出して結果ダイアログを出す。
    ///
    /// `verifier` は対象がローカルのときだけ渡す（`WinVerifyTrust` は実ファイルパスを要求
    /// する）。`None` なら署名の欄は「未検証」のまま残り、「署名が無い」とは表示しない。
    pub fn request_file_hashes(
        &self,
        items: Vec<crate::application::file_hash::HashTarget>,
        fs: Arc<dyn FileSystem>,
        algorithms: Vec<crate::application::file_hash::HashAlgorithm>,
        verifier: Option<Arc<dyn crate::application::file_signature::SignatureVerifier>>,
        collected: Arc<std::sync::Mutex<Vec<crate::application::file_hash::FileHashEntry>>>,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(FileHashJob {
            items,
            fs,
            algorithms,
            verifier,
            collected,
        })))
    }

    /// 選択項目の合計サイズ計算を Concurrent レーンに投入する（#39）。
    ///
    /// 対象が空ならジョブを起こさず `None`。途中経過と結果は `folder_size_notifier` →
    /// `WM_APP` で UI へ届き、対象ごとの内訳は `collected` に積まれる。返す `JobId` を UI 側が
    /// 保持し、移動や再要求のときに `request_cancel` で捨てる。
    pub fn request_folder_size(
        &self,
        targets: Vec<crate::application::folder_size::FolderSizeTarget>,
        fs: Arc<dyn FileSystem>,
        collected: Arc<std::sync::Mutex<Vec<crate::application::folder_size::FolderSizeEntry>>>,
        mask: Option<String>,
        on_disk: bool,
    ) -> Option<JobId> {
        if targets.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(FolderSizeJob {
            targets,
            fs,
            collected,
            notifier: self.folder_size_notifier.clone(),
            mask,
            on_disk,
        })))
    }

    /// 指定フォルダー配下の重複ファイル検索を Concurrent レーンに投入する（#879）。
    ///
    /// 対象が空になることはない（起点フォルダーは必ず 1 つある）ので `request_sync_scan` と
    /// 同じく `JobId` を必ず返す。進捗ダイアログ・キャンセルは汎用の通知機構が扱う
    /// （`op_type = FIND_DUPLICATES`）。UI スレッドは完了時に `collected` を読み出して結果
    /// ダイアログを出す。
    pub fn request_duplicate_scan(
        &self,
        roots: Vec<DuplicateScanRoot>,
        references: Vec<DuplicateReference>,
        filter: Option<crate::application::item_condition::ItemCondition>,
        collected: Arc<std::sync::Mutex<crate::application::duplicate_finder::DuplicateScan>>,
    ) -> JobId {
        self.submit(Box::new(DuplicateScanJob {
            roots,
            references,
            filter,
            hash_cache: self.duplicate_hash_cache.clone(),
            collected,
        }))
    }

    /// 条件付き削除（#2240）の確認前走査を Concurrent レーンに投入する。
    ///
    /// 読み取りのみ——何も削除しない。マスク付きフォルダーを配下のファイルへ展開して
    /// `collected` へ集め、確認ダイアログが「実際に消すファイル数」を出すために使う
    /// （`op_type = COLLECT_FILTERED_DELETE`）。削除の実行は別途 `DELETE_ITEMS` を投入する。
    pub fn request_filtered_delete_scan(
        &self,
        items: Vec<TransferSource>,
        collected: Arc<std::sync::Mutex<FilteredDeleteScan>>,
    ) -> JobId {
        self.submit(Box::new(FilteredDeleteScanJob { items, collected }))
    }

    /// 一覧の CSV/TSV エクスポート（#1366）を Concurrent レーンに投入する。
    ///
    /// `targets` を走査して `dest` へ 1 ファイルを書き出すだけで、既存の実体は変えない
    /// （`op_type = EXPORT_LIST`）。UI スレッドは完了時に `outcome` を読み出して完了トーストを
    /// 出す。
    pub fn request_export_list(
        &self,
        targets: Vec<ExportTarget>,
        options: crate::application::list_export::ExportOptions,
        display_path: crate::application::list_export::DisplayPathFn,
        dest: PathBuf,
        outcome: Arc<std::sync::Mutex<ExportOutcome>>,
    ) -> JobId {
        self.submit(Box::new(ExportListJob {
            targets,
            options,
            display_path,
            dest,
            outcome,
        }))
    }

    /// フォルダー構造のコピー（#1365）の走査を Concurrent レーンに投入する。
    ///
    /// 読み取りのみ（`op_type = COPY_DIR_TREE`）。UI スレッドは完了時に `outcome` を読み出して
    /// クリップボードへ載せる。
    pub fn request_copy_dir_tree(
        &self,
        roots: Vec<DirTreeRoot>,
        outcome: Arc<std::sync::Mutex<CopyDirTreeOutcome>>,
    ) -> JobId {
        self.submit(Box::new(CopyDirTreeJob { roots, outcome }))
    }

    /// フォルダー比較マークの内容比較（#1349）を Concurrent レーンに投入する。
    ///
    /// `pairs` は同名・同サイズまで絞り込み済みの組（判定は `FolderIndex::content_counterpart`）。
    /// 読み取りのみで何も変えない（`op_type = COMPARE_CONTENT`）。UI スレッドは完了時に
    /// `collected` を読み出し、[`crate::application::folder_compare::FolderIndex::record_content_equal`]
    /// へ流し込んでからマークを打ち直す。
    pub fn request_content_compare(
        &self,
        pairs: Vec<crate::application::folder_compare::ContentComparePair>,
        own_fs: Arc<dyn FileSystem>,
        other_fs: Arc<dyn FileSystem>,
        collected: Arc<std::sync::Mutex<crate::application::folder_compare::ContentCompareResult>>,
    ) -> JobId {
        self.submit(Box::new(ContentCompareJob {
            pairs,
            own_fs,
            other_fs,
            collected,
        }))
    }

    /// 差分ツールへ渡すリモートのファイルの取得（#1382）を Concurrent レーンに投入する。
    ///
    /// `op_type = FETCH_FOR_DIFF`。UI スレッドは完了通知で、成功なら差分ツールを起動し、
    /// それ以外なら一時ディレクトリを消す。
    pub fn request_diff_fetch(&self, targets: Vec<DiffFetchTarget>) -> JobId {
        self.submit(Box::new(DiffFetchJob {
            targets,
            purpose: FetchPurpose::Diff,
        }))
    }

    /// 外部エディターで編集するリモートのファイルの取得（#1458）を Concurrent レーンに投入する。
    ///
    /// `op_type = FETCH_FOR_EDIT`。差分用（[`request_diff_fetch`](Self::request_diff_fetch)）との
    /// 違いは、取得したファイルを読み取り専用にしないことと、`target.digest` へ内容の SHA-256 を
    /// 返すこと。UI スレッドは完了通知で、成功ならエディターを起動して監視を始め、それ以外なら
    /// 一時ディレクトリを消す。
    pub fn request_edit_fetch(&self, target: DiffFetchTarget) -> JobId {
        self.submit(Box::new(DiffFetchJob {
            targets: vec![target],
            purpose: FetchPurpose::Edit,
        }))
    }

    /// 関連付けのアプリで開くリモートのファイルの取得（#2880）を Concurrent レーンに投入する。
    ///
    /// `op_type = FETCH_FOR_OPEN`。取得したファイルは読み取り専用にする。UI スレッドは完了通知で、
    /// 成功なら関連付けで開き、それ以外なら一時ディレクトリを消す。
    pub fn request_open_fetch(&self, target: DiffFetchTarget) -> JobId {
        self.submit(Box::new(DiffFetchJob {
            targets: vec![target],
            purpose: FetchPurpose::Open,
        }))
    }

    /// リモート編集の書き戻しを Concurrent レーンに投入する（#1458）。
    ///
    /// `op_type = EDIT_WRITE_BACK`。`source`（一時コピーの写し）を、`dest_fs` の `dest_path`
    /// ——取得に使った項目のパスそのもの——へ上書きする。転送（コピー）を通さない理由は
    /// [`EditWriteBackJob`] のモジュール doc。
    pub fn request_edit_write_back(
        &self,
        source: std::path::PathBuf,
        dest_fs: Arc<dyn crate::domain::FileSystem>,
        dest_path: std::path::PathBuf,
        name: String,
    ) -> JobId {
        self.submit(Box::new(EditWriteBackJob {
            source,
            dest_fs,
            dest_path,
            name,
        }))
    }

    /// 選択ファイルのプレビュー生成を Concurrent レーンに投入する（#795）。
    ///
    /// `resolver` が `request` を解決（画像 WIC デコード/テキスト読み/メタ）し、
    /// `preview_notifier.notify_preview_ready` → `WM_APP` で UI へ通知する。返す `JobId` を UI 側が
    /// 保持し、選択変更時に `request_cancel` で旧生成を破棄する。`target` は結果の陳腐化判定に使う。
    pub fn request_preview(
        &self,
        target: crate::application::preview::PreviewTarget,
        request: crate::application::preview::PreviewRequest,
        resolver: Arc<dyn crate::application::preview::PreviewResolver>,
    ) -> JobId {
        self.submit(Box::new(PreviewJob {
            target,
            request,
            resolver,
            preview_notifier: self.preview_notifier.clone(),
        }))
    }

    /// 詳細タブの選択項目のメタデータ読み取りを Concurrent レーンに投入する（#1507）。
    ///
    /// `resolver` は `RoleKind::Metadata` の解決バックエンド（一覧の列と同じもの。仮想パスと
    /// ディレクトリは値なしで返す）。結果は `notifier.notify_info_metadata` →
    /// `AppMessage::InfoMetadataReady` で届く。`target` は結果の陳腐化判定に使う。
    pub fn request_info_metadata(
        &self,
        target: crate::application::preview::PreviewTarget,
        item: crate::application::roles_updater::RoleItem,
        resolver: Arc<dyn crate::application::roles_updater::RoleResolver>,
        notifier: Arc<dyn InfoMetadataNotifier>,
    ) -> JobId {
        self.submit(Box::new(InfoMetadataJob {
            target,
            item,
            resolver,
            notifier,
        }))
    }

    /// リンクファイル（`.lnk` / `.url`）の参照先解決を Concurrent レーンに投入する
    /// （#1054 / #1055 / #1062）。
    ///
    /// 解決には `IShellLinkW::Resolve` と参照先の実体確認（`.lnk`）やリンクファイルの読み取り
    /// （`.url`）が含まれ、応答しないネットワーク共有では長時間ブロックしうる。リモート FS 上の
    /// リンクファイルは実体のダウンロード（`open_read()`）も加わる。UI スレッドで
    /// 行うと「開く」操作でウィンドウが固まるため、
    /// ここへ逃がして結果を `shortcut_notifier` → `WM_APP` で UI へ返す。返す `JobId` を UI 側が
    /// 保持し、次の要求や離脱時に `request_cancel` で破棄する。
    pub fn request_resolve_shortcut(
        &self,
        request: ShortcutResolveRequest,
        resolver: Arc<dyn crate::domain::shortcut::ShortcutResolver>,
        cloud_fs: Arc<crate::application::navigator::CloudFileSystems>,
    ) -> JobId {
        self.submit(Box::new(ShortcutResolveJob {
            request,
            resolver,
            cloud_fs,
            shortcut_notifier: self.shortcut_notifier.clone(),
        }))
    }

    /// 複製の一意名解決を Concurrent レーンに投入する（#1087）。
    ///
    /// 判定はクラウド FS で同期 HTTP になり、既存の `foo~1`, `foo~2` … が増えるほど往復が
    /// 増える（同じ項目を繰り返し複製するとブロックが線形に伸びる）。UI スレッドで回すと入力
    /// ダイアログが出るまでウィンドウが固まるため、ここへ逃がして結果を
    /// `duplicate_name_notifier` → `WM_APP` で UI へ返す。返す `JobId` を UI 側が保持し、次の
    /// 要求や離脱時に `request_cancel` で破棄する（`request_resolve_shortcut` と同じ形）。
    pub fn request_resolve_duplicate_name(&self, request: DuplicateNameResolveRequest) -> JobId {
        self.submit(Box::new(DuplicateNameResolveJob {
            request,
            duplicate_name_notifier: self.duplicate_name_notifier.clone(),
        }))
    }

    /// 1 ジョブを実行し、状態遷移と完了通知を行う。
    ///
    /// Exclusive レーン（[`Dispatcher`] が起こすスレッド）と Concurrent レーン（`submit` の
    /// spawn）の双方から呼ばれる。COM の初期化は呼び出し側スレッドの責務とする。
    fn run_job(
        id: JobId,
        job: Box<dyn FileJob>,
        notifier: &Arc<dyn FileOperationNotifier>,
        cancellation_tokens: &CancellationTokenStore,
        registry: &JobRegistry,
        ui_delegate: &Arc<dyn JobUiDelegate>,
        archive_password: &Arc<crate::application::archive_password::ArchivePassword>,
    ) {
        let op_type = job.op_type();
        // 操作ログ（#1449）に載せる対象。待機中キャンセルの経路にも渡すため、判定より前に取る。
        let mut subjects = job.log_subjects();
        let cancellation_guard = CancellationGuard::new(cancellation_tokens, id);

        // キュー待機中にキャンセルされていた場合は実行せず Cancelled として完了する。
        // registry は実行中追跡専用のため、完了時にエントリを削除する（#450）。
        if cancellation_guard
            .token()
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            Self::remove_status(registry, id);
            notifier.notify_complete(
                id,
                op_type,
                Err(AppError::OperationCancelled),
                None,
                None,
                subjects,
            );
            return;
        }

        Self::set_status(registry, id, JobStatus::Running);

        let notifier_clone = notifier.clone();
        let progress_callback = move |info: ProgressInfo| {
            notifier_clone.notify_progress(id, info);
        };

        let ctx = JobContext {
            job_id: id,
            progress: &progress_callback,
            cancellation_token: cancellation_guard.token(),
            ui: ui_delegate.as_ref(),
            archive_password: Some(archive_password.as_ref()),
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        // ジョブ本体の panic はここで受け止め、通常の失敗と同じ後始末へ流す（#2626）。
        // 受け止めないとスレッドごと unwind して、registry 削除も完了通知も飛ぶ——UI では
        // 進捗ダイアログ・processing カウント・`pending_*` が残り、Exclusive レーンでは
        // ディスパッチャへの完了が届かず以後のファイル操作が再起動まで始まらない。
        // `AssertUnwindSafe` は `ctx` の `RefCell` のため。panic 後に読むのはジョブが
        // 書き終えた実績だけで、書きかけの借用は unwind で解放済み。
        // COM / Win32 のコールバック（progress sink など `extern "system"` の内側）で起きた
        // panic はここまで戻らずプロセスごと abort する——受け止められるのは Rust の呼び出し
        // だけで戻ってくる panic に限る。
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.execute(&ctx)))
            .unwrap_or_else(|payload| {
                let message = panic_message(payload.as_ref());
                log::error!(
                    "job {} (op_type={op_type}) panicked: {message}",
                    id.to_raw()
                );
                Err(AppError::InternalError(
                    crate::domain::error::ErrorDetail::key_with(
                        JOB_PANICKED_KEY,
                        vec![("message", message)],
                    ),
                ))
            });

        // copy/move ジョブが捕捉した「実際に作られた宛先」を取り出し、完了通知へ載せる（#560）。
        let transfer_undo = ctx.transfer_undo.borrow_mut().take();
        // 同じく「運ばれなかった項目」（#1904）。**報せることが無いなら載せない**——
        // 受け取り側が「`Some` なら一覧を出す」で書けるよう、空の報告はここで落とす。
        let transfer_report = ctx
            .transfer_report
            .borrow_mut()
            .take()
            .filter(TransferReport::has_anything);
        // 宣言は走らせる前の計画値なので、実績があれば着地で確かめ直す（#1449。改名の衝突回避
        // などで計画と違う場所に着くことがある）。
        if let (Some(subjects), Some(landed)) = (subjects.as_mut(), transfer_undo.as_ref()) {
            job.land_subjects(subjects, landed);
        }

        // 完了したジョブは registry から削除する（#450）。実行中追跡専用のため終了状態は保持しない。
        // notify_complete より前に削除することで、完了通知を観測した時点で job_status が確実に
        // `None` を返す（成否は通知の `result` で伝える）。
        Self::remove_status(registry, id);
        notifier.notify_complete(
            id,
            op_type,
            result,
            transfer_undo,
            transfer_report,
            subjects,
        );
        // cancellation_guard の Drop でトークンを自動クリア
    }

    /// 既存エントリの状態だけを差し替える（#2018）。**エントリ自体は作らない**——レーン・
    /// 操作種別・投入時刻は `submit()` でしか採れないので、ここで作ると記述子が欠けた行が
    /// 一覧に出る。エントリが無い＝既に完了して消えた（#450）ということなので何もしない。
    fn set_status(registry: &JobRegistry, id: JobId, status: JobStatus) {
        if let Ok(mut reg) = registry.lock()
            && let Some(entry) = reg.get_mut(&id)
        {
            entry.status = status;
        }
    }

    /// 完了したジョブのエントリを registry から削除する（#450）。registry を実行中ジョブの
    /// 追跡専用に保ち、長時間セッションでの緩やかなメモリ増加を防ぐ。
    fn remove_status(registry: &JobRegistry, id: JobId) {
        if let Ok(mut reg) = registry.lock() {
            reg.remove(&id);
        }
    }
}

/// Exclusive レーンへの投入 1 件。並列化の旗は**投入の瞬間の値**を同梱する。
struct Submission {
    id: JobId,
    job: Box<dyn FileJob>,
    /// 投入時点で並列化が選ばれていたか。ディスパッチャはこれだけを見てキーを解くかを決める。
    parallel: bool,
}

/// Exclusive レーンで待っているジョブ 1 件。
struct Pending {
    id: JobId,
    job: Box<dyn FileJob>,
    keys: Vec<ResourceKey>,
}

/// ジョブ本体の panic を変えた `InternalError` の文言キー（#2626）。テストの通知器が
/// 「panic 由来の失敗」を見分けるのにも使う（`CapturingFileOperationNotifier`）。
pub(crate) const JOB_PANICKED_KEY: &str = "error-detail-job-panicked";

/// この失敗が「ジョブ本体の panic を `run_job` が受け止めたもの」か（#2646）。
///
/// `CompletionRoute::Dedicated` のジョブは結果を専用メッセージで運ぶので、panic すると専用の
/// 通知が出ない。UI 側が待ちを解くべきかの見分けに使う。
pub(crate) fn is_job_panic(err: &AppError) -> bool {
    matches!(
        err,
        AppError::InternalError(crate::domain::error::ErrorDetail::Localized { key, .. })
            if *key == JOB_PANICKED_KEY
    )
}

/// panic のペイロードから文言を取り出す（#2626）。`panic!("…")` は `&str` か `String` を
/// 載せるが、`panic_any` は任意の型を載せうるので、読めないときは型が分からない旨だけ返す。
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "<non-string panic payload>".to_string()
    }
}

/// Exclusive の実行スレッドが終わるときに、ディスパッチャへ完了を報せる（#2626）。
///
/// `run_job` の後に `send` を書くだけだと、`run_job` 自身が panic したとき（ジョブ本体の
/// panic は `run_job` が受け止めるが、完了通知など外側の panic は受け止めない）に送られず、
/// ディスパッチャの `running` に残ったジョブが以後の Exclusive ジョブをすべて塞ぐ。
/// Drop は unwind 中にも走るので、どう終わっても必ず送られる。
struct DoneOnDrop {
    done: Sender<JobId>,
    id: JobId,
}

impl Drop for DoneOnDrop {
    fn drop(&mut self) {
        // ディスパッチャは実行中が空になるまで居るので、必ず受け取られる。
        let _ = self.done.send(self.id);
    }
}

/// Exclusive レーンのディスパッチャ（#1475）。
///
/// 投入順の待ち行列を 1 本持ち、[`scheduler::runnable`] が選んだジョブをスレッドを起こして
/// 走らせる。ジョブ本体はディスパッチャでは実行しない——実行中のジョブが待ち行列を塞ぐと、
/// 交わらないキーのジョブも起こせなくなる。
///
/// **資源キーはここで解く**（[`FileJob::resource_keys`]）。ローカルパスの解決は Win32 を叩き、
/// 割り当て済みネットワークドライブでは実 I/O を伴いうるので、UI スレッド（`submit`）ではなく
/// このスレッドで行う。並列化がオフなら解かずに [`ResourceKey::All`] を与える——オフの利用者に
/// Win32 の呼び出しもスレッドの並走も一切増やさない。**オンかオフかは投入の瞬間の値**
/// （[`Submission::parallel`]）で決め、ここで設定を読み直さない。
///
/// # 投入と完了は別のチャネル
///
/// 完了通知の送信端（`done_tx`）は実行スレッドへ配るためにディスパッチャ自身が持つ。これを
/// 投入と同じチャネルに載せると、**受信側が自分で送信端を握っている**ので切断が永久に成立せず、
/// `JobManager` が落ちてもディスパッチャスレッドが `recv` で眠ったまま残る（テストは
/// `JobManager` を百回以上作るので、その数だけスレッドが溜まる）。投入の送信端は
/// `JobManager` だけが持ち、その切断＋待ち行列と実行中の両方が空、をこのスレッドの終了条件にする。
struct Dispatcher {
    /// 投入口の受信端。切断＝`JobManager` が落ちた。
    submissions: Receiver<Submission>,
    /// 実行スレッドからの完了。保持していたキーを返す。
    done_rx: Receiver<JobId>,
    /// 実行スレッドへ配る完了の送信口。
    done_tx: Sender<JobId>,
    notifier: Arc<dyn FileOperationNotifier>,
    cancellation_tokens: CancellationTokenStore,
    registry: JobRegistry,
    ui_delegate: Arc<dyn JobUiDelegate>,
    queue: VecDeque<Pending>,
    /// 実行中ジョブと、そのジョブが保持しているキー。
    running: Vec<(JobId, Vec<ResourceKey>)>,
    /// 暗号化書庫の鍵の預かり所（#2187）。`run_job` へ渡すために保持する。
    archive_password: Arc<crate::application::archive_password::ArchivePassword>,
}

impl Dispatcher {
    /// `JobManager` が落ち、待ち行列と実行中のジョブが両方空になるまで回す。
    ///
    /// 落ちた後も待ち行列に残っているジョブは捨てずに走らせ切る（#445 の単一ワーカーが
    /// channel に残った分を処理し切っていたのと同じ）。
    fn run(mut self) {
        let mut submissions_closed = false;
        loop {
            select! {
                recv(self.submissions) -> message => match message {
                    Ok(submission) => self.enqueue(submission),
                    Err(_) => {
                        submissions_closed = true;
                        // 切断したチャネルは `select!` で即座に選ばれ続けるので外す。
                        self.submissions = crossbeam_channel::never();
                    }
                },
                recv(self.done_rx) -> message => {
                    // `done_tx` は自分が持っているので切断は無い。
                    if let Ok(id) = message {
                        log::debug!("dispatcher: finished job {}", id.to_raw());
                        self.running.retain(|(running_id, _)| *running_id != id);
                    }
                }
            }
            self.dispatch();
            if submissions_closed && self.queue.is_empty() && self.running.is_empty() {
                return;
            }
        }
    }

    /// 投入されたジョブの資源キーを解いて待ち行列の末尾へ積む。
    fn enqueue(&mut self, submission: Submission) {
        let Submission { id, job, parallel } = submission;
        let keys = if parallel {
            let keys = job.resource_keys();
            // 空集合は「何とも競合しない」になってしまう。宣言し忘れは安全側へ。
            if keys.is_empty() {
                vec![ResourceKey::All]
            } else {
                keys
            }
        } else {
            vec![ResourceKey::All]
        };
        log::debug!(
            "dispatcher: queued job {} keys={keys:?} queue={}",
            id.to_raw(),
            self.queue.len() + 1
        );
        self.queue.push_back(Pending { id, job, keys });
    }

    /// 走り出せるジョブを全部起こす。
    fn dispatch(&mut self) {
        let queued: Vec<&[ResourceKey]> = self.queue.iter().map(|p| p.keys.as_slice()).collect();
        let held: Vec<&[ResourceKey]> = self.running.iter().map(|(_, k)| k.as_slice()).collect();
        let start = scheduler::runnable(&queued, &held);
        // 後ろから抜けば手前の添字がずれない。
        for index in start.into_iter().rev() {
            let Some(pending) = self.queue.remove(index) else {
                continue;
            };
            // 実機検証の観測点（`RUST_LOG=debug`）。何がどのキーで並走したかはここでしか分からない。
            log::debug!(
                "dispatcher: start job {} keys={:?} running={}",
                pending.id.to_raw(),
                pending.keys,
                self.running.len() + 1
            );
            self.running.push((pending.id, pending.keys));
            let notifier = self.notifier.clone();
            let tokens = self.cancellation_tokens.clone();
            let registry = self.registry.clone();
            let ui = self.ui_delegate.clone();
            let archive_password = self.archive_password.clone();
            let done = self.done_tx.clone();
            let id = pending.id;
            let job = pending.job;
            thread::spawn(move || {
                // `_done` は `_com` より後に宣言して先に落とす（完了を報せてから COM を畳む順は
                // 従来どおり）。
                let _com = ComScope::new();
                let _done = DoneOnDrop { done, id };
                JobManager::run_job(
                    id,
                    job,
                    &notifier,
                    &tokens,
                    &registry,
                    &ui,
                    &archive_password,
                );
            });
        }
    }
}

/// コピー/移動 1 項目（ユーザーが選択したトップレベル項目）の結果。
///
/// 履歴登録・Undo の基盤として記録する。`src` は出所のパス、`kind` は成否・宛先を表す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemOutcome {
    /// 出所のパス（その項目の `src_fs` 上）。
    pub src: PathBuf,
    pub kind: ItemOutcomeKind,
    /// 配下の各項目の着地（#2531）。出所または宛先が ID ベース FS の跨 FS 転送で
    /// 降りながら控えたときだけ埋まる。失敗・キャンセル・スキップの項目は空。
    pub descendants: Vec<DescendantLanding>,
}

/// トップレベル項目の配下 1 件の、出所と着地の対応（#2531）。
///
/// - `src`: 出所の境界パス（`src_fs` が列挙で返したもの）
/// - `dest`: 実際の着地。`create_dir` / `create_file` の戻り値で、ID ベース FS では実 ID、
///   パス型では合成パス。境界パスの区間が同一性の FS（MEGA、#2763）ではファイルも書いたノードの
///   境界パス（`landed_identity`）
/// - `rel_dir`: 走査のキュー（`CopyStop::queue`）の `rel_dir`。ジョブの宛先ディレクトリの下に切ったセグメント列で、
///   先頭はトップレベル項目が宛先で名乗る名前
///
/// 読み手はタグ追従。フラット ID（Google Drive / Box）では子の境界パスが親の配下にならない
/// ので、パスから導けず、降りながら控えるしかない。MEGA へ運んだ子も新しいハンドルになるので
/// 同じ（#2763）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescendantLanding {
    pub src: PathBuf,
    pub dest: PathBuf,
    pub rel_dir: Vec<String>,
}

/// 1 項目の処理結果の種別。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemOutcomeKind {
    /// 完全コピー成功。`dest` は宛先の実パス/実 ID（ネイティブ転送では合成パス）。
    /// 配下まで残らず複製できているため、Move では出所を削除してよい。
    Copied { dest: PathBuf },
    /// ディレクトリは作成・複製したが、配下に競合スキップされた項目が残る部分コピー。
    /// 未コピー項目の消失を防ぐため、Move では出所を削除してはならない。
    CopiedPartial { dest: PathBuf },
    /// **変換して書き出した**（#1874）。運び残しは無いが、宛先にあるのは出所と同一の物ではない
    /// （Google ドキュメントを `.docx` にすると、コメント・変更履歴・共同編集の状態が落ちる）。
    ///
    /// **`CopiedPartial` と分けるのは、抑止したいものが 1 つだけだから**（PR#1884 レビュー P2）。
    /// 畳んでしまうと 2 つの帰結が同時に効く:
    ///
    /// - Move が出所を削除しない ← **これは欲しい**（消すと復元できない）
    /// - `dest` が Undo の記録（[`TransferUndoInfo::items`]）から落ちる ← **これは要らない**。
    ///   Copy で作った `.docx` を消すだけの取り消しは安全で、落とすと Issue が挙げた
    ///   「コピーの取り消し＝変換結果の削除」ができなくなる
    ///
    /// Move での「宛先はできたが出所も残る」中間状態は
    /// [`TransferUndoInfo::move_source_retained`] が表す——出所削除に失敗したときと同じ状態な
    /// ので、同じ印を立てて可逆 Move の記録だけを抑える。
    Converted { dest: PathBuf },
    /// **宛先の既存物へ着地した**（#2532）——既にあったフォルダーへ結合した、または既にあった
    /// ファイルを［上書き］した。配下は残らず運んだので、Move では出所を削除してよい（`Copied` と
    /// 同じ）。ただし `dest` は利用者の既存物で、結合したフォルダーは運んだ物以外の中身を含みうる
    /// ——Undo の記録へ取り消せる項目として載せると、次の取り消しが利用者の中身ごと運んでしまう。
    /// ネイティブ転送の `TransferDest::overwrote` にあたる。
    ///
    /// **`Copied` と分けるのは、違う帰結が 1 つだけだから**（`Converted` と同じ理由）。フォルダーの
    /// 結合は書き込み先 FS の `create_dir` が失敗しても合成パスを親にして続ける形で無言で起き
    /// （[`copy_one_item`]）、ファイルの上書きは [`ConflictResolver::overwrote`] がジョブ全体の
    /// 印しか持たない——`Copied` に畳むと「どの項目か」が消える。取り込み側
    /// （`TransferUndoAccumulator::add_streaming`）がこれを `TransferUndoInfo::overwritten` へ積む。
    Landed { dest: PathBuf },
    /// 競合により（トップレベル項目が）スキップされた。
    Skipped,
    /// 失敗した（中断も含む）。
    ///
    /// `wrote` は**失敗するまでに宛先へ作った・書いたものが残るか**（#2633）。ストリーミングは
    /// 配下を 1 件ずつ運ぶので、途中で失敗すると作ったフォルダーと書き終えた子が宛先に残る
    /// （#544 で自動ロールバックはしない）。取り消せる記録には載せない——コピーは FS 跨ぎの
    /// 取り消しを持たず、移動は出所が残るので戻すと衝突する——が、実変更ではあるので
    /// `TransferUndoInfo::changed_any` へ写して Redo の系列を捨てる材料にする。
    Failed { wrote: bool },
}

/// `cross_fs_copy_items` のストリーミングコピーで項目間を通して使う不変コンテキスト。
struct CrossFsCtx<'a> {
    src_fs: &'a Arc<dyn FileSystem>,
    dest_fs: &'a dyn FileSystem,
    w_dest_fs: &'a dyn crate::domain::file_system::WritableFileSystem,
    progress_callback: &'a (dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
    cancellation_token: Option<&'a std::sync::atomic::AtomicBool>,
    /// トップレベル項目の総数（進捗表示用）。
    total_items: usize,
    /// 作ったフォルダーの更新日時を出所へ揃えるか（#1486）。設定から解いた値をジョブが運ぶ。
    /// 宛先 FS が日時の書き換えを受け付けない場合はここが `true` でも何も起きない。
    preserve_dir_timestamps: bool,
    /// 暗号化書庫の鍵の調達先（#2187）。`None` の経路は尋ねない（フォルダー同期など）。
    /// 出所が書庫（`ArchiveFileSystem`）でなければ触られない。
    password_source: crate::domain::file_system::PasswordSource<'a>,
    /// **配下も含めて**運ばれなかった項目（#1904）。
    ///
    /// トップレベルの顛末は [`ItemOutcome`] が返すが、`CopiedPartial` は「配下に運べなかった
    /// ものがある」としか言わない——**どれが**残ったかは走査の中でしか分からない。完了時の
    /// 一覧はそこを名指しするためのものなので、降りている最中に控える。
    unfinished: std::cell::RefCell<Vec<crate::domain::file_system::UnfinishedItem>>,
    /// 配下の `(出所, 着地, rel_dir)` を控えるか（#2531）。出所または宛先が ID ベース FS のとき
    /// だけ `true`。パス型どうしでは子のキーが親のキーの配下になり、タグは接頭辞で拾えるので
    /// 要らない。数万件の転送で、使わない対をためないために `CrossFsCtx` 構築時に 1 回だけ求める。
    record_descendants: bool,
    /// 書き込み完了したファイルの対を控える先（#1387。コピー後の検証の材料）。`None` は検証しない。
    /// 変換して書き出した項目（Google ドキュメント → .docx 等）は、バイト列で比べられないので積まない。
    verify_pairs: Option<&'a std::cell::RefCell<Vec<crate::application::copy_verify::VerifyPair>>>,
}

impl CrossFsCtx<'_> {
    fn is_cancelled(&self) -> bool {
        self.cancellation_token
            .is_some_and(|token| token.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// 出所を一時ファイルへ読み切ってから宛先を開く転送か（#2796）。同一インスタンスで、宛先が
    /// 読み取りを閉じないと書けない FS（WPD）のとき。
    fn spools_source(&self) -> bool {
        crate::domain::file_system::is_same_filesystem(self.src_fs.as_ref(), self.dest_fs)
            && self.w_dest_fs.needs_source_closed_before_write()
    }

    /// 出所と宛先が同じ保存先か（#2801）。衝突の相手が出所自身かを比べてよい組。同じ物理書庫を
    /// 背負う別インスタンスも含む（`is_same_store`）。読み切るかどうか（`spools_source`）は
    /// インスタンス同一性のままで、これとは別の問い。
    fn same_store(&self) -> bool {
        crate::domain::file_system::is_same_store(self.src_fs.as_ref(), self.dest_fs)
    }

    /// 運ばなかった項目を控える（#1904）。トップレベル・配下のどちらも同じ口を通す。
    ///
    /// **表示名は呼び出し側が渡す。** `src` から `file_name()` で導くと、フラット id 系
    /// （Google Drive の `gdrive://{id}`）で一覧に id が並ぶ。名前を知っているのは
    /// 列挙が返した [`FileItem`](crate::domain::file_system::FileItem) のほう。
    ///
    /// `top_src` / `rel_dir` は**再試行の材料**。フラット id 系ではパスの包含から導けない
    /// （`gdrive://PARENT` の子は `gdrive://CHILD`）ので、降りている側が控えて渡す。
    fn note_skipped(
        &self,
        src: &std::path::Path,
        name: &str,
        top_src: &std::path::Path,
        rel_dir: &[String],
    ) {
        self.unfinished
            .borrow_mut()
            .push(crate::domain::file_system::UnfinishedItem {
                src: src.to_path_buf(),
                name: name.to_string(),
                top_src: top_src.to_path_buf(),
                rel_dir: rel_dir.to_vec(),
                kind: crate::domain::file_system::UnfinishedKind::Skipped,
                landed_name: None,
            });
    }
}

/// 競合ダイアログへ渡す比較材料を組み立てる（#801）。
///
/// 宛先側のメタデータ取得（`get_item`）は**競合が起きたときだけ**走る。クラウド FS では
/// 1 往復ぶんの同期 HTTP になるが、直後にユーザーへ尋ねて待つ場面なので体感には出ない。
/// 取得に失敗した FS では宛先側を空のまま渡し、ダイアログがその行を省く。
///
/// 宛先の**実名**も同じ 1 往復から取る（#1186）。`existing` は大小を畳んで引き当てた合成パス
/// なので、そこから `file_name()` を導くとコピー元の表記に戻ってしまう——ローカル FS の
/// `get_item` は `FindFirstFileW` の `cFileName`、つまりディスク上の実表記を返すので、
/// `Report.txt` で引いても `report.txt` が出る。
///
/// `name` / `source` を [`FileItem`](crate::domain::file_system::FileItem) から導かずに受けるのは、
/// **変換して書き出す項目では両方が出所と違う**ため（#1874）。名前は拡張子の付いた宛先の名前で、
/// サイズは「まだ分からない」（一覧の値は本体バイトの量ではない）。
fn conflict_info(
    ctx: &CrossFsCtx,
    name: &str,
    source: ConflictSide,
    existing: &std::path::Path,
) -> ConflictInfo {
    let existing_item = ctx.dest_fs.get_item(existing).ok();
    let info = ConflictInfo::new(
        name,
        source,
        existing_item
            .as_ref()
            .map(ConflictSide::of)
            .unwrap_or_default(),
    );
    match existing_item {
        Some(item) => info.with_dest_name(item.name),
        None => info,
    }
}

/// [`copy_one_item`] が衝突解決まで済ませて決めた「ファイル 1 件の書き込み先」（#1878）。
///
/// **決めることと作ることを分ける**ための型。フラット id の FS（Box / Google Drive）は
/// `open_write` に実 id が要るので書き込み先の実体を先に作らねばならないが、それを
/// `open_read` より前に置くと、出所を読めなかったときに 0 バイトの器だけが残る。
/// 決定は上（衝突解決と同じ場所）に置いたまま、実体化だけを `open_read` の後ろへ送る。
enum PlannedWriteTarget {
    /// もう指せる宛先。パスベース FS の合成パス、または上書き対象として解決済みの実体
    /// （＝新しく作るものが無いので、この後で失敗しても器は増えない）。
    Resolved(PathBuf),
    /// これから `create_file` して実 id を得る宛先。名前は衝突解決を通した後のもの
    /// （「両方残す」なら採番済みの別名）。
    ToCreate(String),
}

/// [`copy_one_item`] が失敗したとき、**どの葉で止まったか**（#2632）。
///
/// トップレベル項目の中のフォルダーやファイルで失敗しても、`Err` はエラーしか運ばないので、
/// 呼び出し側はトップレベルを名指しするしかなかった。一覧の失敗行が指す先をこの型で運ぶ。
/// `src` は出所側の実パス / 実 id、`name` は**列挙が返した表示名**（フラット id 系では
/// `src` の `file_name()` が id になるので導かない）、`rel_dir` は宛先の下の置き場所
/// （器が宛先で名乗る名前の列）。
///
/// 同じ形で**未試行の項目**（失敗で止まったときキューに残っていた配下）も運ぶ。
struct FailedLeaf {
    src: PathBuf,
    name: String,
    rel_dir: Vec<String>,
}

/// [`copy_one_item`] の走査のうち、`Err` で抜けた後も呼び出し側が読むもの（#2632）。
///
/// 失敗した葉を名指しすると、再試行はその葉だけを運ぶ。ところがキューは LIFO なので、
/// 失敗した時点で**兄弟や祖先の兄弟がまだ積まれたまま**残っている（`dir\{a.txt, sub\}` で
/// `sub` が先に取り出されて失敗すれば、`a.txt` は一度も試されない）。トップレベルを名指し
/// していた頃は再試行が木ごと運び直して拾えていたが、葉の名指しではそれが一覧からも
/// 再試行からも黙って消える。**キューを呼び出し側が持つ**ことで、抜けた後に残りを
/// 「未試行」の行として積めるようにする。
#[derive(Default)]
struct CopyStop {
    /// 失敗した葉。失敗がトップレベル項目自身なら `None`。
    failed: Option<FailedLeaf>,
    /// 走査のキュー `(出所, 宛先の親, rel_dir, 列挙が返した表示名)`。3 つめは**宛先の下に
    /// 切るサブフォルダーのセグメント列**（#1904）で、トップレベル項目自身は空（宛先直下）、
    /// 子は「親のぶん ＋ 親の名前」。一覧に載せた項目を再試行するときの着地点がこれで決まる
    /// ——**フラット id 系ではパスから導けない**（`gdrive://PARENT` の子は `gdrive://CHILD` で
    /// 包含関係が無い）ので、降りながら控えるしかない。4 つめはルートが `None`、子は
    /// `child.name`——行の名前欄に使い、`src` の `file_name()` からは導かない（フラット id 系
    /// では id になる）。完走すれば空、`Err` で抜けたら残りが未試行。
    queue: Vec<(PathBuf, PathBuf, Vec<String>, Option<String>)>,
    /// 宛先に何かを作った・書いたか（#2633。[`ItemOutcomeKind::Failed`] の `wrote`）。
    /// `create_dir` / `create_file` / `open_write` の成功で立つ。トップレベルのフォルダーが既存へ
    /// 着地した（#2532）ときの `create_dir` は数えない（新しく作った物ではない）。配下の結合は
    /// 見分けないので立ちうるが、それは Redo を捨てる側＝安全側に倒れるだけ。
    wrote: bool,
    /// 作ったフォルダーの `(実宛先, 出所の更新日時)`（#1486）。**親が必ず子より先**に並ぶ
    /// （子はその親を作った後にキューへ積まれるため）。呼び出し側が持つのは、`Err` で抜けた
    /// ときにもそこまでに作ったフォルダーへ書き戻すため（#2633）。
    dir_times: Vec<(PathBuf, std::time::SystemTime)>,
}

impl CopyStop {
    /// `Err` で抜けた後に残っている配下を、**次に試すはずだった順**で取り出す（LIFO なので
    /// 末尾から）。ルートは最初に取り出されるので残らない。
    fn take_untried(&mut self) -> Vec<FailedLeaf> {
        std::mem::take(&mut self.queue)
            .into_iter()
            .rev()
            .filter_map(|(src, _, rel_dir, name)| {
                Some(FailedLeaf {
                    src,
                    name: name?,
                    rel_dir,
                })
            })
            .collect()
    }
}

/// トップレベル項目 1 件（ディレクトリなら配下も含めて）をストリーミングコピーする。
///
/// 戻り値はその項目の結果種別。配下に**運べなかったもの**——競合スキップされたファイル、
/// 降りなかった reparse point（#1516）、または**変換して書き出した項目**（#1874）——が 1 つでも
/// 残る場合は `CopiedPartial`（Move で出所を削除してはならない）として記録し、未コピー項目の
/// 消失を防ぐ。残らず**そのまま**複製できた場合は `Copied`、ただしトップレベル項目が宛先の
/// 既存物へ着地した（既存フォルダーへの結合・既存ファイルの［上書き］, #2532）なら `Landed`。
/// `processed_items` はファイル単位で加算する。
///
/// 配下のファイルの読み書きやフォルダーの列挙に失敗したら `Err` を返す（fail-fast）。列挙の失敗を
/// 黙って飛ばすと、運んでいない子を残したまま `Copied` になり Move が出所を消す（#2625）。
/// そのとき**失敗した葉**（配下の項目）を `stop.failed` に、まだ試していない配下を `stop.queue`
/// に残す（#2632）。失敗がトップレベル項目自身なら `stop.failed` は `None`。呼び出し側は `Err` が
/// 来たときだけ読む（キャンセルでは読まない）。宛先に作った・書いた物が残るかは `stop.wrote` に、
/// そこまでに作ったフォルダーの更新日時は `stop.dir_times` に残す（#2633。こちらは中断でも
/// `wrote` だけ読む）。葉の名指しは「ループの中の `Err` はすべて
/// **その反復で取り出した項目**の失敗」という前提に立つ——ディレクトリの反復の中で子に対する
/// 往復を足すと、失敗した子ではなく親フォルダーを名指しすることになる。
///
/// **ユーザーが明示的に選んだ起点（`top_src`）だけは、それ自体が reparse point でも 1 回降りる。**
/// フォルダーサイズ（`application::folder_size`）と同じ規約で、「このジャンクションをコピーしたい」
/// に対して空のフォルダーを作るのは答えになっていない。ローカル同士のコピーが `IFileOperation` に
/// よってリンク先の実体を複製するのとも揃う。起点を 1 段降りた先の reparse point は弾かれるので、
/// 起点が自分の親を指していてもこのループは有限で終わる。
fn copy_one_item(
    ctx: &CrossFsCtx,
    top_src: &std::path::Path,
    top_dest_name: Option<&str>,
    dest_dir: &std::path::Path,
    processed_items: &mut usize,
    conflict: &mut ConflictResolver,
    stop: &mut CopyStop,
) -> Result<(ItemOutcomeKind, Vec<DescendantLanding>), AppError> {
    // 配下の着地（#2531）。ルート自身は含めない（`ItemOutcomeKind` の `dest` が運ぶ）。
    let mut descendants: Vec<DescendantLanding> = Vec::new();
    // 戻り値となるトップレベル項目の宛先。ディレクトリ作成 or ファイル書き込みで設定する。
    let mut root_dest: Option<PathBuf> = None;
    // 配下に運べなかった項目（競合スキップ / 降りなかった reparse point）があれば true。
    // トップレベルを完全コピー扱いにしない＝Move が出所を消さない。
    let mut skipped_descendant = false;
    // 変換して書き出した項目が 1 つでもあれば true（#1874）。**これも「運びきっていない」**
    // ——書き出した `.docx` は Drive のネイティブ文書と同一物ではなく、コメント・変更履歴・
    // 共同編集の状態が落ちる。Move がここで出所を消すと、それらは復元できない。
    // `skipped_descendant` と同じ扱いに寄せるのは、守りたい不変条件（Move は出所を消さない）が
    // 同一で、既に MoveJob 側が `Copied` だけを削除の対象にしているため——新しい仕掛けが要らない。
    let mut converted = false;
    // トップレベル項目が宛先の既存物へ着地したか（#2532）。既存フォルダーへの結合と、既存
    // ファイルの［上書き］。配下の結合は見ない——トップレベルが新しく作ったフォルダーなら配下も
    // 新しく、トップレベルが結合したならその項目ごと取り消しの対象から外れる。
    let mut landed = false;
    // 走査のキュー（要素の意味は `CopyStop::queue`）。呼び出し側が持つので、`Err` で抜けた後の
    // 残りが未試行として読める（#2632）。
    stop.failed = None;
    stop.queue.clear();
    stop.wrote = false;
    stop.dir_times.clear();
    stop.queue.push((
        top_src.to_path_buf(),
        dest_dir.to_path_buf(),
        Vec::new(),
        None,
    ));
    // キューの最初の 1 件がトップレベル項目自身。以降は配下。
    let mut is_root = true;
    // 作ったフォルダーの更新日時は `stop.dir_times` へ控える（#1486）。適用はこのループを
    // 抜けてから——フォルダーの更新日時は子を書き込んだ時点で進むので、作った直後に設定しても
    // 消える。`Err` で抜けたときは呼び出し側が適用する（#2633）。

    while let Some((src_path, current_dest_dir, rel_dir, listed_name)) = stop.queue.pop() {
        // 以降の `?` で抜けたときに、どの項目で止まったかを呼び出し側へ残す（#2632）。
        stop.failed = listed_name.map(|name| FailedLeaf {
            src: src_path.clone(),
            name,
            rel_dir: rel_dir.clone(),
        });
        if ctx.is_cancelled() {
            return Err(AppError::OperationCancelled);
        }

        let item = ctx.src_fs.get_item(&src_path)?;
        // この項目が宛先で名乗る名前（#1479）。畳んだ名前が効くのは**トップレベルだけ**で、
        // 降りた先の子は出所の名前のまま——器の名前が変わるので、子はその下にそのまま入る。
        let placed_name = match (is_root, top_dest_name) {
            (true, Some(name)) => name,
            _ => item.name.as_str(),
        };
        let target_path = join_child(&current_dest_dir, placed_name);

        if item.is_dir() {
            // トップレベルのフォルダーが宛先に既にあるかを、**作る前に**確かめる（#2532）。
            // パス型 FS は下の `create_dir` が既存で失敗しても合成パスを親にして続ける
            // （ローカル `AlreadyExists` / WebDAV 405 / SFTP・FTP EEXIST / Graph `fail`）か、
            // そもそも成功する（S3 のマーカー PUT は冪等）——どちらも利用者のフォルダーへ無言で
            // 結合し、戻り値からは見分けられない。確かめられないとき（`Err`）は結合として扱う
            // （取り消せる記録から外れるだけで、利用者の物を運ぶ向きには倒れない）。
            //
            // ID ベース FS（`requires_create_before_write`）は見ない。同名を新しく作る
            // （Google Drive）か、作成の失敗を下で伝播する（Box の 409）ので結合は起きず、
            // 合成パスは有効な id でもない。
            //
            // 「作った物か」（`stop.wrote`, #2633）は逆向きに倒す——既存だと**確かめた**ときだけ
            // 作っていないと読む。確かめられなかったのに作れていたら、それは新しい実体で、数え
            // 落とすと Redo が実態とずれたまま残る。
            let mut confirmed_existing = false;
            if is_root && !ctx.w_dest_fs.requires_create_before_write() {
                let presence = ctx.dest_fs.try_exists(&target_path);
                confirmed_existing = matches!(presence, Ok(true));
                landed = !matches!(presence, Ok(false));
            }
            // ディレクトリを作成し、子の親には作成先の「実パス/実 id」を使う。
            // ID ベース FS（GD）では合成パスが無効 id になるため、戻り値の伝播が必須。
            let created_dir = match ctx
                .w_dest_fs
                .create_dir(&current_dest_dir, placed_name, None)
            {
                Ok(p) => {
                    // 既存だと確かめたトップレベルは作った物ではない（#2532）。
                    stop.wrote |= !confirmed_existing;
                    p
                }
                // ID ベース FS は親 id が無いと先へ進めないため失敗を伝播する。境界パスの区間が
                // 同一性の FS（MEGA、#2763）も同じ——`親/名前` の合成パスは子の親として解けず、
                // 中身の無いフォルダーなら作れていないのに `Copied` になる。
                Err(e)
                    if ctx.w_dest_fs.requires_create_before_write()
                        || ctx.w_dest_fs.reports_landed_identity() =>
                {
                    return Err(e);
                }
                // パスベース FS は従来どおりエラーを無視し、合成パスを親として続行する。
                Err(_) => target_path.clone(),
            };

            if is_root {
                root_dest = Some(created_dir.clone());
            } else if ctx.record_descendants {
                descendants.push(DescendantLanding {
                    src: src_path.clone(),
                    dest: created_dir.clone(),
                    rel_dir: rel_dir.clone(),
                });
            }

            // 出所の更新日時を控える（#1486）。`create_dir` の戻り値＝実パス / 実 id なので、
            // ID ベース FS（`gdrive://{id}`）でも後から指し直せる唯一の値。
            if ctx.preserve_dir_timestamps
                && let Some(modified) = item.last_modified
            {
                stop.dir_times.push((created_dir.clone(), modified));
            }

            // 中身を列挙する。**失敗は伝播する**（#2625）——列挙できないフォルダーには運べない
            // 子が居るかもしれず、黙って飛ばすとこの項目が `Copied` になって Move が出所ごと消す。
            // 子のファイルの読み書きの失敗（下の `?`）と同じ fail-fast に揃え、トップレベルを
            // `Failed` にして、このフォルダーを失敗の葉として一覧へ載せる（`cross_fs_copy_items`。
            // #2632）。
            // （".." 項目は無限再帰を避けるため飛ばす）
            let children =
                crate::domain::file_system::collect_directory(ctx.src_fs.as_ref(), &src_path)?;
            for child in children {
                if child.file_type == crate::domain::file_system::FileType::ParentDir {
                    continue;
                }
                // reparse point（ジャンクション / シンボリックリンク）には降りない（#1516）。
                // ローカル FS はディレクトリのジャンクションを `FileType::Directory` + 属性
                // ビットで返すため `is_dir()` が true になり、自分の祖先を指すジャンクション
                // （例: `C:\Users\<user>\Application Data`）を辿るとこのキューが際限なく
                // 深くなる。辿り切れる場合でもリンク先の実体を二重に転送することになる。
                //
                // 唯一の歯止めは `MAX_PATH` という偶然である。実測（#1516。`TempDir` 直下を
                // 起点に自分自身を指すジャンクションを 1 つ置いた）では 42 階層降ったところで
                // 列挙が `ERROR_PATH_NOT_FOUND` を返し、宛先に空フォルダーを 43 個作った末に
                // fail-fast でジョブ全体が失敗した。キューが LIFO なのでリンクの側から降り、
                // **本来運ぶべきファイルは 1 つも書かれない**。宛先がクラウドならこの 43 回が
                // そのまま実 API 往復になり、残るのは失敗したジョブとゴミのフォルダーだけになる。
                //
                // 判定を `get_item` の手前——列挙が返した属性——で行うのは、再帰する他の
                // 5 箇所（フォルダーサイズ / 同期 / 重複検索 / 検索 / 表示プロパティの一括
                // 適用）と揃えるためで、クラウド FS ではリンク 1 件ぶんの往復も省ける。
                //
                // 飛ばした項目は「運べなかったもの」として扱う。リンクを運ばないまま Move が
                // 出所を消すと、リンク先の実体は無傷でもリンクそのものが黙って消えるため。
                //
                // 中身を透過的に読める tag（重複除去など）は実体なので飛ばさず運ぶ（#2402）。
                // ここで飛ばすのは読めない reparse point（リンク・AppExecLink 等）だけ。
                if child.is_opaque_reparse_point() {
                    skipped_descendant = true;
                    // 降りなかったリンクも一覧に載せる（#1904）。運ばれていないのは
                    // 競合スキップと同じで、**利用者から見て宛先に無い**ことに変わりはない。
                    // 降りなかったリンクの置き場所は「この器のぶん ＋ この器の名前」。
                    let mut link_rel = rel_dir.clone();
                    link_rel.push(placed_name.to_string());
                    ctx.note_skipped(&child.path, &child.name, top_src, &link_rel);
                    continue;
                }
                // 子の置き場所は「この器のぶん ＋ この器の名前」。**器が宛先で名乗って
                // いる名前**（#1479）——出所の名前を積むと、集中複写で畳んだ器の再試行先が
                // 存在しないフォルダーを指す。
                let mut child_rel = rel_dir.clone();
                child_rel.push(placed_name.to_string());
                stop.queue
                    .push((child.path, created_dir.clone(), child_rel, Some(child.name)));
            }
        } else {
            // **この項目は変換して書き出すのか**（#1874）。Google Drive のネイティブ形式は
            // 本体バイトを持たず（#1868）、`export` で別の形式へ変換して初めて運べる。
            //
            // 決めるのは `open_read` を呼ぶ前——**宛先の名前が変わる**（`メモ` → `メモ.docx`）
            // ので、衝突判定・別名採番・`create_file` が全部この名前を使う必要がある。元の名前で
            // 判定すると、宛先に既に `メモ.docx` が在っても衝突として拾えず、確認を出さないまま
            // 上書きしてしまう。
            //
            // 見に行くのは**この経路と外部への D&D／貼り付けだけ**。ハッシュ検証・ファイル分割・
            // 重複走査は `open_read` を直に呼び、#1868 の診断で止まるのが正しい（変換結果を
            // 相手にしても、出所の同一性も Drive 上の重複も分からない）。
            //
            // **書き出す FS を計画と一緒に持ち回る。** 後で引き直す形にすると「計画は在るのに
            // 書き出せない」という到達しない腕を書くことになり、そこへ置いたエラーは決して
            // 出ないまま診断だけが増える。
            //
            // **変換の計画も畳んだ名前から立てる**（#1479）。`メモ` を `2024_メモ` として置く
            // 集中複写なら、書き出す名前は `2024_メモ.docx` でなければならない。
            let export = ctx.src_fs.as_exportable().and_then(|fs| {
                fs.export_plan(placed_name, item.subkind)
                    .map(|plan| (fs, plan))
            });
            converted |= export.is_some();
            let dest_name = export
                .as_ref()
                .map_or(placed_name, |(_, plan)| plan.file_name.as_str());
            let target_path = join_child(&current_dest_dir, dest_name);
            // 競合ダイアログへ出す出所側の材料。**変換するならサイズは「不明」**——一覧の
            // `size` は本体バイトの量ではなく（Drive のネイティブ形式では桁が違う）、変換後の
            // 実バイト数は `open_export` の応答まで分からない。ここで往復を先払いして確かめる
            // 形は採らない（尋ねる前にダウンロードが始まることになる）。
            let source_side = match export {
                Some(_) => ConflictSide {
                    size: None,
                    ..ConflictSide::of(&item)
                },
                None => ConflictSide::of(&item),
            };

            // 既存検出（競合判定）: ID ベース FS は resolve_existing で実体（実 id）を探す。
            // 既定（None）の場合はパスベースとして合成パスの存在を汎用 exists で確認する。
            let existing = match ctx
                .w_dest_fs
                .resolve_existing(&current_dest_dir, dest_name)?
            {
                Some(handle) => Some(handle),
                None if !ctx.w_dest_fs.requires_create_before_write() => ctx
                    .dest_fs
                    .exists(&target_path)
                    .then(|| target_path.clone()),
                None => None,
            };

            // コピー先に同名ファイルが存在する場合はユーザーに確認し、書き込み先を決める。
            // **ここで決めるのは「どこへ書くか」だけで、実体はまだ作らない**（#1878）。
            //
            // 宛先で実際に名乗る名前（検証の行の再試行先。#1387）。通常と上書きは `dest_name`、
            // 「両方残す」は別名。`planned_target` と並べて 1 か所で決める。
            let mut landed_name = dest_name.to_string();
            let planned_target = if let Some(existing_handle) = existing {
                // 比較材料は**尋ねるときだけ**集める。「すべて〜」が確定した後も集めると、
                // 宛先の `get_item`（クラウドでは 1 往復）を項目数ぶん無駄に払う。
                // 既存が出所そのもの（同じフォルダーへ戻す、配下を畳む移動で一部が既に宛先に居る、
                // 一部だけ宛先に居る項目を混ぜた選択など）なら尋ねずに飛ばす（#2796 / #2801）。
                // 上書きは宛先を開いた時点で出所を切り詰め（SFTP の CREATE|TRUNCATE・FTP の
                // STOR）、読み切る FS（WPD）でも中身を書き戻すだけで、移動はその後に同じパスを
                // 出所として消す——唯一の実体が消える。UI のガード（`is_redundant_transfer`）は
                // 全項目がその場のときしか弾かないので、ここが最後の砦。保存先が別なら同一性は
                // 無いので見ない。シンボリックリンク越しの別名も同じ実体として扱う（realpath が
                // リンクを解決するサーバー（OpenSSH 等。SFTP v3 の仕様が保証するのは `.`/`..` の
                // 正規化だけ）では `canonicalize_path` が解決する。#2805）。FTP は解決手段が無く、
                // 別名経由の自分自身は見逃す。生のパスが一致すれば往復なしで確定する（片側だけ
                // 解決に失敗しても同じパスは同じと分かる。往復は文字列が違うときだけ）。
                //
                // **［両方残す］の答えも尋ねる前に Skip にする。** 出所を切り詰めはしないが、それは
                // 「その場への複製」で利用者が頼んだ転送ではない——全項目がその場なら UI が転送ごと
                // 捨てる（`is_redundant_transfer`）ので、一部だけその場の選択でも同じ結果に揃える
                // （REST の `is_same_item` も答えを問わず Skip）。
                //
                // 綴りが違っても同じ項目のことがある（大小を区別しない SFTP / FTP サーバーで、
                // 宛先を大小だけ違う綴りで開いた場合。#2804）。パスの比較が外れたときだけ FS に
                // 確かめさせる——往復は衝突した項目だけで払う。同じインスタンスに限るのは、
                // 2 つのパスを 1 つの FS へ問うため。
                let is_source_itself = ctx.same_store()
                    && (existing_handle == src_path
                        || ctx.dest_fs.canonicalize_path(&existing_handle)
                            == ctx.src_fs.canonicalize_path(&src_path)
                        || (crate::domain::file_system::is_same_filesystem(
                            ctx.src_fs.as_ref(),
                            ctx.dest_fs,
                        ) && ctx
                            .dest_fs
                            .aliases_same_entry(&existing_handle, &src_path)?));
                let resolution = if is_source_itself {
                    ConflictResolution::Skip
                } else {
                    let info = if conflict.needs_conflict_info() {
                        conflict_info(ctx, dest_name, source_side, &existing_handle)
                    } else {
                        ConflictInfo::named(dest_name)
                    };
                    conflict.resolve(&info)
                };
                match resolution {
                    // 既存ハンドル（実 id）へ上書きする。新規 id を作らないため重複が生じない。
                    // トップレベルなら項目単位の着地として控える（#2532）——ジョブ全体の
                    // `ConflictResolver::overwrote` だけでは、Undo / Redo の分割がどの項目を
                    // 記録から外すべきか分からない。
                    ConflictResolution::Overwrite => {
                        landed |= is_root;
                        PlannedWriteTarget::Resolved(existing_handle)
                    }
                    // 既存はそのまま残し、`foo~1.txt` のような別名で新規に書く（#801）。
                    // 名前の生成規則と FS 能力に応じた既存判定は `application::unique_name`
                    // が単一ソースで持つ（フラット ID 系は合成パスの `exists` が常に false に
                    // なるため `resolve_existing` を使う #774）。
                    ConflictResolution::KeepBoth => {
                        let unique = crate::application::unique_name::resolve_duplicate_name(
                            dest_name,
                            |n| {
                                crate::application::unique_name::name_exists(
                                    ctx.dest_fs,
                                    &current_dest_dir,
                                    n,
                                )
                            },
                        );
                        landed_name = unique.clone();
                        if ctx.w_dest_fs.requires_create_before_write() {
                            PlannedWriteTarget::ToCreate(unique)
                        } else {
                            PlannedWriteTarget::Resolved(join_child(&current_dest_dir, &unique))
                        }
                    }
                    ConflictResolution::Skip => {
                        *processed_items += 1;
                        // **どの項目を外したかを控える**（#1904）。トップレベルも配下も同じ
                        // 一覧に載るので、ここ 1 か所で記録する——`is_root` の分岐より前に
                        // 置かないと、トップレベルのスキップだけが一覧から落ちる。
                        ctx.note_skipped(&src_path, &item.name, top_src, &rel_dir);
                        // トップレベルファイルのスキップは項目全体のスキップとして記録する。
                        if is_root {
                            return Ok((ItemOutcomeKind::Skipped, Vec::new()));
                        }
                        // 配下ファイルのスキップ: トップレベル（ディレクトリ）を完全コピー扱いに
                        // しないことで、Move が出所ディレクトリを削除して未コピー項目を失うのを防ぐ。
                        skipped_descendant = true;
                        is_root = false;
                        continue;
                    }
                    ConflictResolution::Cancel => return Err(AppError::OperationCancelled),
                }
            } else if ctx.w_dest_fs.requires_create_before_write() {
                // ID ベース FS は実体を作って実 id を得てから書き込む。
                PlannedWriteTarget::ToCreate(dest_name.to_string())
            } else {
                PlannedWriteTarget::Resolved(target_path.clone())
            };

            // copy file content (per-file progress)
            // **変換する項目の分母は一覧の `size` では埋めない**（#1874）。Drive はネイティブ
            // 形式にも `size` を返すが本体バイトの量ではなく、`export` の実バイト数とは桁が違う
            // （実測: 25,403 に対し 3,032,344 ＝約 119 倍）。ここへ入れるとバーが最初の 1 チャンクで
            // 振り切れる。本当の総量は `open_export` の応答（`Content-Length`）が名乗るので、
            // それまでは 0 ＝「バイト進捗を持たない通知」（`ByteProgressScope::Item` の規約）。
            let mut file_total_bytes = match export {
                Some(_) => 0,
                None => item.size,
            };
            let mut file_processed_bytes: u64 = 0;

            (ctx.progress_callback)(crate::domain::file_system::ProgressInfo {
                total_items: ctx.total_items,
                processed_items: *processed_items,
                total_bytes: file_total_bytes,
                processed_bytes: 0,
                current_item_name: item.name.clone(),
                byte_scope: crate::domain::file_system::ByteProgressScope::Item,
            });

            // 変換する項目は `export` で開く（#1874）。**応答が名乗った実バイト数をここで
            // 受け取れる**のは、`open_read` が `open_write` より前にあるから（#1878）——順序が
            // 逆なら、アップロードを始めた後にしか本当の総量が分からず、進捗にもサイズヒントにも
            // 間に合わない。名乗らなかった（チャンク転送）なら 0 のまま＝総量不明で運ぶ。
            let mut reader = match &export {
                Some((exportable, plan)) => {
                    let (reader, size) = exportable.open_export(&src_path, plan)?;
                    file_total_bytes = size.unwrap_or(0);
                    reader
                }
                // 書庫が出所なら `ArchiveFileSystem` がここで鍵を尋ねる（#2187）。他の FS は
                // 既定実装で `open_read` と同じ。
                None => ctx
                    .src_fs
                    .open_read_with_password(&src_path, ctx.password_source)?,
            };
            // **同一インスタンスで、出所の読み取りを閉じないと書き込めない FS**（WPD。#2796）は、
            // 出所を一時ファイルへ読み切って reader を落としてから宛先を触る。上書きの退避改名・
            // `create_file`・`open_write` はすべてこの後ろで走るので、どれも `ERROR_BUSY` で
            // 拒まれる「ダウンロードを開いたまま」の状態を踏まない。
            //
            // 進捗は 1 本のバーで単調にする: 分母を「読み切った長さ×2」とし、読み切り中は
            // 0..len、書き込みは len..2len（`progress_offset`）。読み切る前は長さが分からないので
            // `item.size * 2`（変換する項目で総量不明なら 0 のまま＝バイト進捗なし）で出す。
            let mut spooled_len: Option<u64> = None;
            let mut progress_offset: u64 = 0;
            if ctx.spools_source() {
                let spool_total = file_total_bytes.saturating_mul(2);
                let (file, len) = crate::application::source_spool::spool_source(
                    &mut *reader,
                    &|| ctx.is_cancelled(),
                    &mut |read| {
                        (ctx.progress_callback)(crate::domain::file_system::ProgressInfo {
                            total_items: ctx.total_items,
                            processed_items: *processed_items,
                            total_bytes: spool_total,
                            processed_bytes: read,
                            current_item_name: item.name.clone(),
                            byte_scope: crate::domain::file_system::ByteProgressScope::Item,
                        });
                    },
                )?;
                drop(reader);
                reader = Box::new(file);
                spooled_len = Some(len);
                progress_offset = len;
                file_total_bytes = len.saturating_mul(2);
            }
            // **宛先の実体を作るのは `open_read` に成功してから**（#1878）。フラット id 系は
            // 書き込み先を指すのに実 id が要るので `open_write` より前に作る必要があるが、
            // それを `open_read` より前に置くと、出所が読めなかったときに**名前まで正しい
            // 0 バイトの器**だけが宛先に残る（Google Drive のネイティブ形式 #1868 / Box の
            // web_link #1864 / 通信断・クォータ超過）。利用者からは「コピーできたが中身が空」に
            // 見えるので、失敗そのものより悪い。
            //
            // 失敗した後に消す形は採らない——転送は自動ロールバックせず、部分結果を残して
            // 可逆な分だけ手動 Undo へ記録する（#544 / PR#575。Explorer 準拠）。
            // **そもそも作らない**ほうが方針に合う。順序を入れ替えても衝突解決（別名採番も
            // 含む）は上で済んでおり、`create_file` へ渡すのは解決後の名前と `current_dest_dir`
            // ——どちらも `open_read` を挟んで変わらない。
            let write_target = match planned_target {
                PlannedWriteTarget::Resolved(path) => path,
                PlannedWriteTarget::ToCreate(name) => {
                    let created = ctx.w_dest_fs.create_file(&current_dest_dir, &name, None)?;
                    stop.wrote = true;
                    created
                }
            };
            // サイズヒントは**運ぶバイト列のもの**。変換する項目で一覧の `size` を渡すと、
            // 宛先がクラウドなら誤った総量で `Content-Range` を組むことになる（#1874）。
            // `Content-Length` を採れなかったときは `None`＝「不明」で、再開可能セッションが
            // 終端を `is_last` で確定する既定の経路へ落ちる。
            //
            // 出所を読み切った項目（#2796）は実長が確定しているので、それを渡す。分母
            // `file_total_bytes` は長さの 2 倍になっているため、ヒントには使わない。
            let write_size_hint = match (spooled_len, &export) {
                (Some(len), _) => Some(len),
                (None, Some(_)) => (file_total_bytes > 0).then_some(file_total_bytes),
                (None, None) => Some(item.size),
            };
            let mut writer =
                ctx.w_dest_fs
                    .open_write(&write_target, write_size_hint, None, None)?;
            // 開いた後は、この先で失敗しても宛先に実体が残りうる——パス型は開いた時点で空の実体が
            // でき（上書きなら切り詰まる）、アップロードセッション型も書き込みハンドルを落とせば
            // 確定する（`DropboxWriter::drop`。#1080）。
            stop.wrote = true;

            let mut chunk = [0u8; 8192];
            loop {
                if ctx.is_cancelled() {
                    return Err(AppError::OperationCancelled);
                }
                let n = reader.read(&mut chunk).map_err(AppError::Io)?;
                if n == 0 {
                    break;
                }
                writer.write_all(&chunk[..n]).map_err(AppError::Io)?;
                file_processed_bytes += n as u64;

                (ctx.progress_callback)(crate::domain::file_system::ProgressInfo {
                    total_items: ctx.total_items,
                    processed_items: *processed_items,
                    total_bytes: file_total_bytes,
                    processed_bytes: progress_offset + file_processed_bytes,
                    current_item_name: item.name.clone(),
                    byte_scope: crate::domain::file_system::ByteProgressScope::Item,
                });
            }
            writer.flush().map_err(AppError::from_io)?;
            // **書き込みハンドルを先に落とす**（#1827）。宛先の実体が確定するのが `flush()`
            // だとは限らない——`DropboxWriter::drop` はここでアップロードセッションを確定する
            // （`finish(false)`。#1080）。落とす前に日時を書くと、まだ在らない / これから
            // 置き換わる実体を相手にすることになる。
            drop(writer);
            // 実績に載せる着地。境界パスの区間が同一性の FS（MEGA、#2763）では、書き込み前に組んだ
            // `親/名前` の合成パスは一覧の行のキーにならない（新規も上書きも新しいハンドルになる）。
            // 書いたノードの境界パスへ引き直し、タグ追従がそこから宛先キーを組めるようにする。
            // **次の書き込みより前に**引く（FS はスレッドごとに直前の書き込みしか控えない）。
            let landed_at = landed_dest(ctx.w_dest_fs, &write_target);
            // 出所の更新日時を宛先へ戻す（#1827）。値は運ぶ前の `get_item` が返したもので、
            // 出所側の往復は増えない。
            //
            // **フォルダー（`preserve_dir_timestamps`）と違い、ここに設定の分岐は無い。**
            // ネイティブ転送が設定なしで既に更新日時を保持しているため、設定で分けると同じ
            // コピー操作の結果が経路によって割れる。宛先が日時を受け付けるかの判定は
            // `apply_file_modified` の中の 1 本だけを通す——ここで先に引くと同じ規則が
            // 2 か所に載り、片方だけ直る形になる。
            //
            // **完了進捗を報告する前**に済ませる。宛先が Google Drive なら 1 往復の PATCH に
            // なるので、後ろに置くと「完了」を出したまま通信が続く。
            if let Some(modified) = item.last_modified {
                transfer_timestamps::apply_file_modified(ctx.dest_fs, &write_target, modified);
            }
            *processed_items += 1;
            // flush() 完了後（クラウド FS では HTTP アップロード完了後）に進捗を報告する。
            // processed_items == total_items のとき is_complete = true となり throttle をバイパスする。
            (ctx.progress_callback)(crate::domain::file_system::ProgressInfo {
                total_items: ctx.total_items,
                processed_items: *processed_items,
                total_bytes: file_total_bytes,
                processed_bytes: progress_offset + file_processed_bytes,
                current_item_name: item.name.clone(),
                byte_scope: crate::domain::file_system::ByteProgressScope::Item,
            });

            // コピー後の検証の対象に積む（#1387）。ここは書き込みを終えたファイルだけが通る点
            // ——スキップ（上の `continue` / `return`）と失敗（`?`）はここへ来ない。変換して
            // 書き出した項目は、出所のバイト列と比べられないので積まない。
            if let Some(cell) = ctx.verify_pairs
                && export.is_none()
            {
                cell.borrow_mut()
                    .push(crate::application::copy_verify::VerifyPair {
                        src: src_path.clone(),
                        // 書いたノードそのもの（#2763）。MEGA は同名が並びうるので、合成パスの名前で
                        // 引くと別のノードを検証しうる。他の FS では `write_target` と同じ。
                        dest: landed_at.clone(),
                        name: item.name.clone(),
                        dest_name: landed_name.clone(),
                        top_src: top_src.to_path_buf(),
                        rel_dir: rel_dir.clone(),
                    });
            }

            if is_root {
                root_dest = Some(landed_at);
            } else if ctx.record_descendants {
                descendants.push(DescendantLanding {
                    src: src_path.clone(),
                    dest: landed_at,
                    rel_dir: rel_dir.clone(),
                });
            }
        }

        is_root = false;
    }
    stop.failed = None;

    // 配下を全部書き終えた**後**にフォルダーの更新日時を戻す（#1486）。トップレベル項目 1 件の
    // ツリーはここで完結しているので、この位置なら以降の書き込みに日時を上書きされない
    // （次のトップレベル項目は別のフォルダーへ書くため、既に運び終えたこの木には触らない）。
    transfer_timestamps::apply_modified(ctx.dest_fs, &std::mem::take(&mut stop.dir_times));

    // ループを完走したらコピー成功。root_dest は通常必ず設定されている
    // （空入力でない限り最初の 1 件で設定される）。安全側で合成パスへフォールバック。
    let dest = root_dest.unwrap_or_else(|| {
        let name = top_src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        join_child(dest_dir, &name)
    });
    // **運び残しが優先。** 変換した項目と競合スキップが同じ木に混ざったら、それは
    // `CopiedPartial`——「運びきっていない」のほうが強い制約で、Undo の記録からも落とすべき
    // （宛先の木が出所の木と対応していない）。
    //
    // 既存物への着地（#2532）は変換より後ろ。変換は「Move が出所を消さない」を守る印で、着地は
    // 「Undo の記録へ取り消せる項目として載せない」だけ——変換した項目は出所が残るので、Move の
    // 記録はどのみち `move_source_retained` で取り消せないものになる。
    let kind = if skipped_descendant {
        ItemOutcomeKind::CopiedPartial { dest }
    } else if converted {
        ItemOutcomeKind::Converted { dest }
    } else if landed {
        ItemOutcomeKind::Landed { dest }
    } else {
        ItemOutcomeKind::Copied { dest }
    };
    Ok((kind, descendants))
}

/// 書き込みを終えた `written` の、実績に載せる着地（#2763）。
///
/// 境界パスの区間が同一性の FS（[`reports_landed_identity`]）は、書いたノードの境界パスを
/// [`landed_identity`] で引き直す。他の FS は `written` そのまま（挙動不変）。
///
/// 引けなければ合成パスのまま記録する（Undo はこの形でも FS が名前で解く）。書き込みが成功して
/// いれば受け皿にハンドルが入り、引き取りは同じスレッドの次の書き込みより前なので、起きない想定。
/// 起きるとタグ追従は末尾が名前の形の実績を追わない——ただし 8 文字の英数字の名前（`Makefile`）は
/// ハンドルと形で区別できず、実在しないキーへ追従しうる。そのため `log::error!` で残す。
///
/// [`reports_landed_identity`]: crate::domain::file_system::WritableFileSystem::reports_landed_identity
/// [`landed_identity`]: crate::domain::file_system::WritableFileSystem::landed_identity
fn landed_dest(
    w_dest_fs: &dyn crate::domain::file_system::WritableFileSystem,
    written: &std::path::Path,
) -> PathBuf {
    if !w_dest_fs.reports_landed_identity() {
        return written.to_path_buf();
    }
    w_dest_fs.landed_identity(written).unwrap_or_else(|| {
        log::error!(
            "書き込んだ項目の着地を引けない（実績は合成パスのまま）: {}",
            written.display()
        );
        written.to_path_buf()
    })
}

/// 異なる FS 間（またはネイティブ転送非対応）のストリーミングコピー。
///
/// トップレベル項目ごとに結果（`ItemOutcome`）を `Vec` へ記録して返す。途中でエラーが発生した
/// 場合でも、そこまでに成功/スキップした項目の結果は残したまま `Err` を返す（fail-fast）。
/// 呼び出し側（`MoveJob`）はこの結果を使って「コピー成功項目のみ」削除する。
///
/// `preserve_dir_timestamps` は作ったフォルダーの更新日時を出所へ揃えるか（#1486）。設定から
/// 解いた値をジョブが運ぶ。
///
/// `password_source` は暗号化書庫の鍵の調達先（#2187）。出所が書庫（`ArchiveFileSystem`）で
/// 暗号化エントリに当たったときだけ引かれる——`None` を渡した経路（フォルダー同期）は尋ねない。
///
/// `verify_pairs` は書き込みを終えたファイルの `(出所, 着地)` の控え先（#1387）。`Some` のときだけ
/// 積む。スキップ・失敗・変換書き出しの項目は積まない。
///
/// **書き込みバッチ（#1477）。** 宛先 FS の [`begin_write_batch`] と [`commit_write_batch`] で
/// 全体を挟む（キャンセル・失敗の終わり方でも commit する）。書庫のように全体を書き直す形式は、
/// 間の書き込みを仮置きして commit で 1 回に確定するため、commit が失敗したら**宛先は 1 件も
/// 確定していない**——成功扱いだった項目を `Failed { wrote: false }` へ戻し、Move が出所を
/// 消さないようにする。begin が失敗したら何も書かずに返す。
///
/// [`begin_write_batch`]: crate::domain::file_system::WritableFileSystem::begin_write_batch
/// [`commit_write_batch`]: crate::domain::file_system::WritableFileSystem::commit_write_batch
#[allow(clippy::too_many_arguments)]
pub(crate) fn cross_fs_copy_items(
    srcs: Vec<PathBuf>,
    src_names: Option<&[String]>,
    dest_names: Option<&[Option<String>]>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
    progress_callback: &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    conflict: &mut ConflictResolver,
    preserve_dir_timestamps: bool,
    password_source: crate::domain::file_system::PasswordSource<'_>,
    verify_pairs: Option<&std::cell::RefCell<Vec<crate::application::copy_verify::VerifyPair>>>,
) -> (
    Vec<ItemOutcome>,
    Vec<crate::domain::file_system::UnfinishedItem>,
    Result<(), AppError>,
) {
    let Some(w_dest_fs) = dest_fs.as_writable() else {
        return (
            Vec::new(),
            Vec::new(),
            Err(AppError::Io(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "Destination file system does not support writing",
            ))),
        );
    };
    // begin が失敗したら何も書いていない（commit も呼ばない）。
    if let Err(e) = w_dest_fs.begin_write_batch() {
        return (Vec::new(), Vec::new(), Err(e));
    }
    let srcs_for_names = srcs.clone();
    let (mut outcomes, mut unfinished, result) = cross_fs_copy_items_in_batch(
        srcs,
        src_names,
        dest_names,
        src_fs,
        dest_dir,
        dest_fs.clone(),
        progress_callback,
        cancellation_token,
        conflict,
        preserve_dir_timestamps,
        password_source,
        verify_pairs,
    );
    let Err(ce) = w_dest_fs.commit_write_batch() else {
        return (outcomes, unfinished, result);
    };
    // commit が失敗: 仮置きした書き込みは 1 件も確定していない。
    for (index, outcome) in outcomes.iter_mut().enumerate() {
        let was_written = matches!(
            outcome.kind,
            ItemOutcomeKind::Copied { .. }
                | ItemOutcomeKind::CopiedPartial { .. }
                | ItemOutcomeKind::Converted { .. }
                | ItemOutcomeKind::Landed { .. }
        );
        match outcome.kind {
            ItemOutcomeKind::Failed { .. } => {
                outcome.kind = ItemOutcomeKind::Failed { wrote: false };
            }
            _ if was_written => {
                outcome.kind = ItemOutcomeKind::Failed { wrote: false };
                outcome.descendants.clear();
                let top_src = outcome.src.clone();
                unfinished.push(crate::domain::file_system::UnfinishedItem {
                    top_src: top_src.clone(),
                    src: top_src.clone(),
                    name: top_level_name(
                        src_names,
                        index,
                        srcs_for_names.get(index).unwrap_or(&top_src),
                    ),
                    rel_dir: Vec::new(),
                    kind: crate::domain::file_system::UnfinishedKind::Failed {
                        detail: crate::domain::file_system::FailureDetail::of(&ce),
                    },
                    landed_name: None,
                });
            }
            _ => {}
        }
    }
    if let Some(pairs) = verify_pairs {
        pairs.borrow_mut().clear();
    }
    (outcomes, unfinished, Err(ce))
}

#[allow(clippy::too_many_arguments)]
fn cross_fs_copy_items_in_batch(
    srcs: Vec<PathBuf>,
    // トップレベル項目の表示名（`srcs` と同じ並び）。一覧（#1904）の名前欄に使う。
    // **`srcs` から導けない**——フラット id 系では `file_name()` が id を返す。
    // 名前を持たない呼び出し元（フォルダー同期）は `None`。
    src_names: Option<&[String]>,
    // トップレベル項目が**宛先で名乗る名前**（`srcs` と同じ並び。#1479）。`None` は
    // 出所の名前のまま＝従来の配置。集中複写 / 集中移動だけが埋める。
    dest_names: Option<&[Option<String>]>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
    progress_callback: &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    conflict: &mut ConflictResolver,
    preserve_dir_timestamps: bool,
    password_source: crate::domain::file_system::PasswordSource<'_>,
    verify_pairs: Option<&std::cell::RefCell<Vec<crate::application::copy_verify::VerifyPair>>>,
) -> (
    Vec<ItemOutcome>,
    Vec<crate::domain::file_system::UnfinishedItem>,
    Result<(), AppError>,
) {
    let mut outcomes = Vec::with_capacity(srcs.len());

    let Some(w_dest_fs) = dest_fs.as_writable() else {
        return (
            outcomes,
            Vec::new(),
            Err(AppError::Io(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "Destination file system does not support writing",
            ))),
        );
    };

    let ctx = CrossFsCtx {
        src_fs: &src_fs,
        dest_fs: dest_fs.as_ref(),
        w_dest_fs,
        progress_callback,
        cancellation_token,
        total_items: srcs.len(),
        preserve_dir_timestamps,
        password_source,
        unfinished: std::cell::RefCell::new(Vec::new()),
        // 境界パスの区間が同一性の宛先（MEGA、#2763）も控える。子のキーは頂点のキーに名前を
        // 連ねても組めない（子も新しいハンドルになる）。出所がそうした FS でも控える（#2764）——
        // 出所の子のキーの区間はハンドルで、宛先の名前の区間へ接頭辞では差し替えられない。
        record_descendants: w_dest_fs.requires_create_before_write()
            || w_dest_fs.reports_landed_identity()
            || src_fs
                .as_writable()
                .is_some_and(|w| w.requires_create_before_write() || w.reports_landed_identity()),
        verify_pairs,
    };

    let mut processed_items = 0;
    // `copy_one_item` が `Err` で返ったときの、失敗した配下の葉と未試行の配下（#2632）。
    let mut stop = CopyStop::default();
    let mut rest = srcs.into_iter().enumerate();
    while let Some((index, top_src)) = rest.next() {
        let top_dest_name = dest_names
            .and_then(|names| names.get(index))
            .and_then(|name| name.as_deref());
        match copy_one_item(
            &ctx,
            &top_src,
            top_dest_name,
            &dest_dir,
            &mut processed_items,
            conflict,
            &mut stop,
        ) {
            Ok((kind, descendants)) => outcomes.push(ItemOutcome {
                src: top_src,
                kind,
                descendants,
            }),
            Err(e) => {
                // **失敗した項目も一覧へ**（#1904）。理由はこの `e` にしか無い——
                // `ItemOutcomeKind::Failed` は種別しか持たないので、ここで拾わないと
                // 「何が起きたか」が完了通知の 1 本のエラーへ畳まれて項目と結びつかない。
                //
                // 理由は**文字列へ潰さず** `(キー, 引数)` で運ぶ。`AppError` の `Display` は
                // 英語固定の開発者向け文字列で、そのまま出すと ja でも英語が並ぶ（#1652）。
                //
                // **キャンセルは載せない。** 利用者が衝突ダイアログで止めたときも
                // `copy_one_item` は `Err` で返るが、それは「運べなかった項目」ではなく
                // 「利用者が操作を止めた」——一覧に「失敗」として並べると、自分で止めたものを
                // 失敗として見せることになる。
                //
                // 中断ではフォルダーの更新日時も書き戻さない（#2633）——利用者が止めたのだから
                // 宛先（クラウドなら往復）へ手を足さない（`remove_emptied_sources` と同じ規約）。
                // 作った・書いた物が残ることは `wrote` で運ぶ（Redo を捨てる材料）。
                if matches!(e, AppError::OperationCancelled) {
                    outcomes.push(ItemOutcome {
                        src: top_src,
                        kind: ItemOutcomeKind::Failed { wrote: stop.wrote },
                        descendants: Vec::new(),
                    });
                    return (outcomes, ctx.unfinished.into_inner(), Err(e));
                }
                // 失敗するまでに作ったフォルダーの更新日時を書き戻す（#1486 / #2633）。この木への
                // 書き込みはここで終わっている（fail-fast で後続も運ばない）ので、完走したときと
                // 同じ位置づけ。ネイティブ経路も途中で失敗した転送の実績へ書き戻している
                // （`restore_native_dir_times`）。
                //
                // 書き戻しそのものも実変更（PR#2659 レビュー P2）。既存のフォルダーへ結合した直後に
                // 失敗すると、作った物は無い（`wrote` が立たない）のに既存フォルダーの日時は変わる。
                stop.wrote |= transfer_timestamps::apply_modified(ctx.dest_fs, &stop.dir_times);
                // 失敗がトップレベルの配下なら、その葉（フォルダー / ファイル）を名指しする（#2632）。
                // トップレベル自身の失敗は従来どおりトップレベルの行。
                let (src, name, rel_dir) = match stop.failed.take() {
                    Some(leaf) => (leaf.src, leaf.name, leaf.rel_dir),
                    None => (
                        top_src.clone(),
                        top_level_name(src_names, index, &top_src),
                        Vec::new(),
                    ),
                };
                ctx.unfinished
                    .borrow_mut()
                    .push(crate::domain::file_system::UnfinishedItem {
                        // `top_src` は常にトップレベル項目——失敗が配下でも変えない。消費側
                        // （`sources_cleared_by_verify` / 再試行の owner 引き当て）がこれで結ぶ。
                        top_src: top_src.clone(),
                        src,
                        name,
                        rel_dir,
                        kind: crate::domain::file_system::UnfinishedKind::Failed {
                            detail: crate::domain::file_system::FailureDetail::of(&e),
                        },
                        landed_name: None,
                    });
                // 同じトップレベルの中で**まだ試していなかった配下**も載せる（#2632）。葉を
                // 名指しした行の再試行はその葉しか運ばないので、ここで落とすと未試行の兄弟が
                // 一覧からも再試行からも消える。失敗の行と並べて全部選べば、木が揃う。
                ctx.unfinished
                    .borrow_mut()
                    .extend(stop.take_untried().into_iter().map(|leaf| {
                        crate::domain::file_system::UnfinishedItem {
                            top_src: top_src.clone(),
                            src: leaf.src,
                            name: leaf.name,
                            rel_dir: leaf.rel_dir,
                            kind: crate::domain::file_system::UnfinishedKind::NotAttempted,
                            landed_name: None,
                        }
                    }));
                // **後続のトップレベル項目も載せる**（#2638）。fail-fast で止めたので一度も
                // 試されていない——落とすと一覧にも再試行にも現れない。キャンセルは上で
                // 返っているのでここには来ない（#2632 と同じ規約）。
                ctx.unfinished.borrow_mut().extend(rest.map(|(i, path)| {
                    crate::domain::file_system::UnfinishedItem {
                        top_src: path.clone(),
                        name: top_level_name(src_names, i, &path),
                        src: path,
                        rel_dir: Vec::new(),
                        kind: crate::domain::file_system::UnfinishedKind::NotAttempted,
                        landed_name: None,
                    }
                }));
                outcomes.push(ItemOutcome {
                    src: top_src,
                    kind: ItemOutcomeKind::Failed { wrote: stop.wrote },
                    descendants: Vec::new(),
                });
                return (outcomes, ctx.unfinished.into_inner(), Err(e));
            }
        }
    }

    (outcomes, ctx.unfinished.into_inner(), Ok(()))
}

/// トップレベル項目の一覧（#1904）用の表示名。`src_names` があればそれ、無ければパスの末尾。
/// **パスから導くのは最後の手段**——フラット id 系では `file_name()` が id を返す。
fn top_level_name(src_names: Option<&[String]>, index: usize, path: &std::path::Path) -> String {
    src_names
        .and_then(|names| names.get(index).cloned())
        .unwrap_or_else(|| {
            path.file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned()
        })
}

#[cfg(test)]
#[path = "job_manager_test.rs"]
mod tests;
