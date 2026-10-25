use super::FileOperationController;
use super::context::OperationContext;
use super::copy_dir_tree::NoTarget;
use crate::application::batch_rename::{BatchRenameUndo, RenamedEntry};
use crate::application::job_manager::{DirTreeRoot, DuplicateNameResolveRequest, file_op};
use crate::application::tag_follow::TagSourceKeys;
use crate::domain::archive_format::{ArchiveFormat, CompressOptions};
use crate::domain::confirm_policy::ConfirmableOp;
use crate::domain::drop_target::{
    DropEligibility, all_same_filesystem, evaluate_drop, is_redundant_transfer,
};
use crate::domain::file_system::{
    Descend, SubtreeFilter, TransferPlacement, TransferSource, is_same_filesystem,
    is_same_shell_backend,
};
use crate::domain::fs_boundary_path::join_child;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::{
    DragStartPlan, DropDestination, DropEffectKind, DropMenuItems, PendingDrop,
};
use crate::presentation::dialogs::file_operation_dialog::{CompressChoice, TransferVerifyRow};
use crate::presentation::itemviews::clipboard::history::{HistoryPayload, VirtualHistorySource};
use crate::presentation::itemviews::clipboard::path_text::{
    PathFormat, PathFormatter, PathTextKind, SelectedEntry,
};
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::FocusedPane;
use crate::presentation::windows::window_state::OpLabel;
use crate::presentation::windows::window_state::PendingInlineEdit;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::op_label::summarize_targets;
use crate::presentation::windows::window_state::popup_host;
use crate::presentation::windows::window_state::state::{
    FrozenDragSource, PendingEnterCreatedDir, PendingMoveIntoNewDir, PendingPasteMove,
    PinnedDragSource, WindowState,
};
use crate::presentation::windows::window_state::tree_controller::TreeController;
use crate::presentation::windows::window_state::undo_controller::{
    CreateKind, JobHistoryContext, OperationRecord, PendingCreateFile, PendingLink, UndoController,
    tree_node_parent_location,
};
use crate::presentation::windows::window_state::{
    NavigationController, RolesController, StatusUiController, TagController,
};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;

/// FS 操作の**対象**（FS 境界形のパスと表示名）と、その対象を持つ**FS** の組（#1545）。
/// 二つは必ず一組で決める——片方だけを差し替えると本 Issue の不整合が戻る。
type SelectionTarget = (
    Vec<(PathBuf, String)>,
    std::sync::Arc<dyn crate::domain::FileSystem>,
);

/// 圧縮の対象（FS 境界形のパスと表示名の列）・FS・書庫を置く宛先ディレクトリの組（#2106）。
/// [`FileOperationController::compress_target`] / [`FileOperationController::cross_fs_listing_compress_target`]
/// が返す。
type CompressTarget = (
    Vec<(PathBuf, String)>,
    std::sync::Arc<dyn crate::domain::FileSystem>,
    PathBuf,
);

/// 書庫まるごとの展開の対象（FS 境界形の書庫パス）・その書庫を持つ FS・展開先入力欄の既定値の組
/// （#2113）。[`FileOperationController::extract_target`] /
/// [`FileOperationController::cross_fs_listing_extract_target`] が返す。
///
/// FS を対象と一組で持つのは圧縮の [`CompressTarget`] と同じ理由——`ExtractJob` は `src_fs`
/// 1 本で読みも書きも行うので、ペインのカレント FS で代表させると横断集約一覧で読み取り専用の
/// セクション疑似 FS を見ることになる。
type ExtractTarget = (
    PathBuf,
    std::sync::Arc<dyn crate::domain::FileSystem>,
    String,
);

/// 改名の対象（FS 境界形のパスと表示名の列）・FS・改名追従（#1319）の出所キー表の組
/// （#2114）。[`FileOperationController::rename_target`] /
/// [`FileOperationController::cross_fs_listing_rename_target`] が返す。
///
/// キー表は `HashMap<PathBuf, String>`（転送側の `selection_transfer_sources_with_tag_keys` が
/// 返す [`crate::application::tag_follow::TagSourceKeys`] ではない）——対象は必ず単一 FS
/// （横断集約一覧は行の FS が揃わなければ `RenameRefusal::Scattered` で拒否する）なので、
/// FS ごとに表を分ける必要が無い。鍵は FS 境界形のパス（[`TagFollowPlan::BatchRename`] /
/// [`TagFollowPlan::Rename`] が突き合わせに使う形と同じ）。
///
/// [`TagFollowPlan::BatchRename`]: crate::application::tag_follow::TagFollowPlan::BatchRename
/// [`TagFollowPlan::Rename`]: crate::application::tag_follow::TagFollowPlan::Rename
type RenameTarget = (
    Vec<(PathBuf, String)>,
    std::sync::Arc<dyn crate::domain::FileSystem>,
    std::collections::HashMap<PathBuf, String>,
);

/// 選択された 1 項目の `(FS 境界形のパス, 表示名, 一覧が載せた所在, ディレクトリか)`（#1645）。
/// 所在は [`FileItem::relative_dir`](crate::domain::FileItem::relative_dir)（#1303）。
///
/// 4 つめは**ディレクトリか**（#1984）。集中複写 / 集中移動は、マークされたのがフォルダーなら
/// 配下全階層を降りて集めるので、降下の指示（[`TransferSource::descend`]）を載せる
/// 相手をここで見分ける。**一覧が既に持っている値**なので、判定のために FS を引き直さない
/// ——投入は UI スレッドで、`get_item` はクラウドで往復になる（#881）。
pub(super) type SelectionEntry = (
    PathBuf,
    String,
    Option<crate::domain::file_system::RelativeLocation>,
    bool,
);

/// 転送元の解決で、対象をどの条件で絞るか（#2229 / #1451）。
///
/// 呼び分けは [`FileOperationController::selection_sources_inner`] の doc にまとめてある。
#[derive(Debug, Clone, Copy)]
enum SourceScope<'a> {
    /// 絞らない（削除・リンク・クリップボード等、コピー / 移動以外の入口）。
    Unscoped,
    /// 保持フィルター（#1347）が操作に効く設定なら、その照合語で一覧経路のフォルダーを絞る
    /// （#2229）。
    Held,
    /// 利用者がその場で選んだ保存フィルターの条件で絞る（条件付きコピー / 移動, #1451）。
    Explicit(&'a str),
    /// 利用者がその場で打った除外パターンで対象から落とす（除外してコピー / 移動, #1406）。
    Exclude(&'a crate::domain::exclude_patterns::ExcludePatterns),
}

/// [`FileOperationController::transfer_paths_inner`] が対象を絞る材料（#1451 / #1406）。
///
/// [`SourceScope`] と役目が近いが、こちらは「その場で入力された生の絞り込み材料」を運ぶ
/// ——[`SourceScope`] への変換は `transfer_paths_inner` の中でだけ行う。
enum TransferFilter<'a> {
    /// 条件付きコピー / 移動（#1451）。保存フィルターの条件。
    Query(&'a str),
    /// 除外してコピー / 移動（#1406）。その場で打った除外パターン。
    Exclude(&'a crate::domain::exclude_patterns::ExcludePatterns),
}

/// 条件付きコピー / 移動（#1451）が保存フィルターの条件を断る理由。
#[derive(Debug, PartialEq, Eq)]
enum FilteredTransferRefusal {
    /// 既知キーなのに値が読めないトークン（`after:tomorrow` 等、入力の綴りのまま）。
    UnreadableToken(Vec<String>),
    /// 照合から落ちるトークン（`content` / `empty` / `tag`）を含む。
    UnsupportedToken(Vec<&'static str>),
    /// 絞る条件が 1 つも無い。
    NoCondition,
    /// 名前部が読めない正規表現。
    BadPattern(crate::domain::name_matcher::NamePatternError),
}

/// 条件付きコピー / 移動に `query` を使えるかを判定する。使えるなら `None`。
///
/// 理由は [`FileOperationController::handle_transfer_filtered`] の doc。判定の順は
/// 「読めない値 → 落ちるトークン → 条件なし → 読めない名前」——どれも、条件が黙って
/// 消えた理由を名指しして断る（`content:foo` だけの登録も「条件なし」ではなく
/// `content:` を名指しする）。
fn filtered_transfer_refusal(query: &str) -> Option<FilteredTransferRefusal> {
    let unreadable = crate::domain::virtual_path::SearchQuery::unreadable_condition_tokens(query);
    if !unreadable.is_empty() {
        return Some(FilteredTransferRefusal::UnreadableToken(unreadable));
    }
    // メタデータ条件（#2572）は落とさない——ジョブの展開（`SubtreeMask`）が 1 件ずつ読んで
    // 評価する（#2577）。
    let parsed = crate::application::item_condition::ItemCondition::parse_for_listing(query);
    if !parsed.dropped.is_empty() {
        return Some(FilteredTransferRefusal::UnsupportedToken(parsed.dropped));
    }
    if parsed.condition.is_empty() {
        return Some(FilteredTransferRefusal::NoCondition);
    }
    crate::domain::name_matcher::NameMatcher::try_parse(&parsed.query.term)
        .err()
        .map(FilteredTransferRefusal::BadPattern)
}

/// [`filtered_transfer_refusal`] の理由を、利用者へ見せる文言に変える。条件付きコピー / 移動
/// （#1451）と条件付き削除（#2240）が共有する——断る理由も文言も動詞に依らず同じであるため。
pub(super) fn filtered_refusal_message(query: &str) -> Option<String> {
    filtered_transfer_refusal(query).map(|refusal| match refusal {
        FilteredTransferRefusal::UnreadableToken(tokens) => crate::fl!(
            "error-filtered-transfer-unreadable-token",
            tokens = tokens.join(" / ")
        ),
        FilteredTransferRefusal::UnsupportedToken(tokens) => crate::fl!(
            "error-filtered-transfer-unsupported-token",
            tokens = tokens
                .iter()
                .map(|key| format!("{key}:"))
                .collect::<Vec<_>>()
                .join(" / ")
        ),
        FilteredTransferRefusal::NoCondition => {
            crate::fl!("error-filtered-transfer-no-condition")
        }
        FilteredTransferRefusal::BadPattern(e) => {
            crate::presentation::windows::window_state::OmnibarController::name_pattern_error_message(&e)
        }
    })
}

/// 除外パターン（#1406）に一致する行を `entries` から落とす。
///
/// `excludes(name, is_dir)` はファイル・フォルダーの両方に効きうる——落ちるのはツリー起点でも
/// 一覧経路でも、直接選んだ項目そのものが一致したとき（フォルダーの配下は投入後にジョブ層
/// `flatten_descend::expand_excluded` が展開しながら落とす）。
fn retain_not_excluded(
    entries: Vec<SelectionEntry>,
    patterns: &crate::domain::exclude_patterns::ExcludePatterns,
) -> Vec<SelectionEntry> {
    entries
        .into_iter()
        .filter(|(_, name, _, is_dir)| !patterns.excludes(name, *is_dir))
        .collect()
}

/// 新規フォルダー作成ダイアログを開く前（区間 1）に揃えた材料（#1942）。
///
/// `WindowState` を借りたものは 1 つも入らない——ここに入れられるのは、モーダルループを
/// 跨いで持てる値だけ。
struct CreateDirRequest {
    ctx: OperationContext,
    /// 押した時点のアクティブペイン。「作ったフォルダーへ進入する」（#1483）はこのペインで
    /// 起きるべきなので、閉じた後に引き直さず連れていく。
    active_idx: usize,
    /// 作る先（＝そのペインのカレント）。
    current: VirtualPath,
    /// 「選択項目をこのフォルダーへ移動する」を出すか。
    offer_move: bool,
    /// そのチェックボックスの初期値。
    prefer_move: bool,
    /// 「作成後にこのフォルダーを開く」の初期値（前回の選択）。
    entered_last_time: bool,
}

/// 圧縮ダイアログを開く前（区間 0）に確定させた材料（#1942）。
///
/// **対象・宛先の親・FS は押した時点のもの**。ダイアログを開いている間にも列挙や監視は
/// 配送されるので、閉じた後に選択を読み直すと別のものを固めうる。
pub struct CompressRequest {
    /// 固める対象（FS 境界形）。
    paths: Vec<PathBuf>,
    /// 対象の表示名（既定名と個別圧縮の名前解決に使う）。
    selected_names: Vec<String>,
    /// 書庫を置く親フォルダー（FS 境界形。対象と同じ FS 上）。
    dest_dir: PathBuf,
    /// 対象を持つ FS（書庫もこの FS に作る）。
    fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    /// 形式・圧縮レベルの初期選択（前回値）。閉じた後の「変わったか」判定にも使う。
    initial_format: ArchiveFormat,
    initial_level: crate::domain::archive_format::CompressionLevel,
    /// 名前欄の既定値。
    default_name: String,
}

/// 展開ダイアログを開く前（区間 0）に確定させた材料（#1942）。
///
/// 動詞は 1 つでも、対象がどこに在るかで出すダイアログと投入先が変わる
/// （[`FileOperationController::handle_extract_paths`] のコメント）。
pub enum ExtractRequest {
    /// 書庫ファイルを選んでいる（通常のフォルダー）。まるごと [`ExtractJob`] へ出す。
    ///
    /// [`ExtractJob`]: crate::application::job_manager::jobs::ExtractJob
    WholeArchive {
        /// 書庫（FS 境界形）。
        path: PathBuf,
        /// 書庫を持つ FS。`ExtractJob` はこの 1 本で読みも書きも行う。横断集約一覧の行なら
        /// ペインのカレント FS ではなく行の実 FS（#2113）。
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        /// 宛先 FS の解決を行うペイン。
        active_idx: usize,
        /// 展開先の入力欄の既定値（書庫が置かれているフォルダー）。
        initial_dest: String,
        /// 「単一のフォルダーなら階層を作らない」の初期値（前回値）。閉じた後の
        /// 「変わったか」判定にも使う。
        initially_checked: bool,
    },
    /// 書庫の中を開いている（`archive://`）。選んだ項目だけをコピーとして取り出す（#1364）。
    FromOpenArchive {
        sources: Vec<TransferSource>,
        active_idx: usize,
        initial_dest: String,
    },
}

/// 分割ダイアログを開く前（区間 0）に確定させた材料（#868 / #1942）。
pub struct SplitRequest {
    /// 分割する 1 件。名前とサイズを既定値と進捗に使う。
    item: crate::domain::FileItem,
    /// パートを書き出すフォルダー（FS 境界形）。
    dest_dir: PathBuf,
    active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
}

/// 複製の承認の結果（#1924 / #1942）。
///
/// 「承認を出す場所は 1 か所」（[`FileOperationController::confirm_duplicate`]）を保ったまま、
/// **モーダルループを回すダイアログだけを投函へ回す**ための区別。
enum DuplicateApproval {
    /// そのまま投入してよい（複数件で、確認が off）。
    Approved(Vec<crate::application::job_manager::DuplicateItem>),
    /// 複数件で確認が要る。投函して配送先で訊く（#1957）。
    ///
    /// `MessageBoxW` もモーダルの間は投函済みの `AppMessage` を配送するので、
    /// [`AskName`](Self::AskName) と同じ扱いになった。
    AskConfirm(Vec<crate::application::job_manager::DuplicateItem>),
    /// 1 件——名前の入力ダイアログが承認を兼ねる。投函して配送先で訊く。
    AskName(crate::application::job_manager::DuplicateItem),
    /// 対象が無い、または断られた。
    Declined,
}

/// 転送の確認ダイアログを開く前（区間 0）に確定させた材料（#1484 / #1957）。
///
/// `submit_transfer_with_policy` の引数をそのまま連れていく——**門番を通した後の値**なので、
/// 配送先が引き直すものは 1 つも無い。
pub struct TransferConfirmRequest {
    pub(super) is_move: bool,
    pub(super) sources: Vec<TransferSource>,
    pub(super) dest: VirtualPath,
    pub(super) dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    pub(super) undo_src_dir: Option<PathBuf>,
    pub(super) tag_keys: TagSourceKeys,
    pub(super) policy: super::TransferPolicy,
    /// 投入時に立て直す進捗ラベル（「コピー」「移動」）。投函の前に降ろしておく——
    /// `current_op_label` を消費するのは `with_job_manager_history` の `take()` だけなので、
    /// 残したままだと次に投入されたラベルを持たないジョブが「コピー」と名乗る。
    pub(super) op_label: Option<OpLabel>,
    /// 貼り付けの後始末（#873 / #874）。**確認を跨いで連れていく**——投函した時点で `JobId`
    /// はまだ無く、呼び出し元は控えを積めないため（#1957）。
    pub(super) paste_follow_up: PasteFollowUp,
}

/// 外部ドロップの門番を通した結果（#1957）。
enum ExternalDropPlan {
    /// 確認より手前で答えが出た（並べ替え・ショートカット作成・不適格）。値がそのまま
    /// `IDropTarget::Drop` の返す効果になる。
    Handled(bool),
    /// 確認（要るなら）と投入へ進む。
    Transfer(Box<ExternalDropTransfer>),
}

/// 外部ドロップで確定した投入の材料（#1957）。
///
/// 門番を通した後の値なので、**確認を跨いで引き直すものは 1 つも無い**。
struct ExternalDropTransfer {
    is_move: bool,
    sources: Vec<TransferSource>,
    dest: VirtualPath,
    dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    undo_src_dir: Option<PathBuf>,
    policy: super::TransferPolicy,
    /// 操作前の確認（#1484）を出すなら、その `DialogService`。`None` は訊かない設定。
    ///
    /// **`Arc` で連れていくのは借用を閉じてから使うため。** ここが `Some` の間だけ区間 2 が
    /// 走り、その間 `WindowState` の借用は 1 つも生きていない。
    confirm_with: Option<std::sync::Arc<dyn crate::presentation::dialogs::service::DialogService>>,
}

/// 貼り付けの投入に伴う後始末（#873 / #874）。
///
/// どちらも **`JobId` が決まってからでないと控えられない**のに、操作前の確認（#1484）が
/// 要るときは投函して戻る＝呼び出し元は `JobId` を得られない（#1957）。そこで控えを合流点へ
/// 預け、投入できた側で積む／できなければ捨てる。
///
/// 預けずに呼び出し元で `JobId` を見て積む形に戻すと、**確認を on にした利用者の貼り付けだけ**
/// が壊れる——切り取りの完了申告が黙って落ち（`declare_move`）、実体化した一時ディレクトリは
/// 「投入できなかった」と誤判定されて**確認に答える前に消える**（`temp_dir`）。
#[derive(Default)]
pub struct PasteFollowUp {
    /// 切り取り→貼り付けの move 完了申告（#873）。move のときだけ載る。
    pub(super) declare_move: Option<PendingPasteMove>,
    /// 他アプリの仮想ファイルを実体化した一時ディレクトリ（#874）。投入できたらジョブの完了時に
    /// 削除し（`pending_paste_temp`）、できなければその場で消す。
    pub(super) temp_dir: Option<PathBuf>,
}

impl PasteFollowUp {
    /// 投入できたので控える（＝[`Drop`] の後始末を解除する）。
    fn keep(&mut self, state: &mut WindowState, job_id: crate::application::job_manager::JobId) {
        if let Some(pending) = self.declare_move.take() {
            state.ui.pending_paste_move.insert(job_id, pending);
        }
        if let Some(dir) = self.temp_dir.take() {
            state.ui.pending_paste_temp.insert(job_id, dir);
        }
    }
}

/// **投入されなかった控えは落ちるときに片付ける。**
///
/// [`keep`](PasteFollowUp::keep) を通らなかった経路が 1 つでもあると、実体化した一時
/// ディレクトリ（#874。数 GB になりうる）が永久に残る。そして**その経路は数え上げられない**
/// ——投函が `PostMessageW` の失敗で落ちる、配送先が `state_of` を取れずに早期 return する、
/// といった「要求ごと捨てられる」形があるため（PR#1963 レビュー P3）。
///
/// 明示的な `discard()` を各所に置く形にすると、その一覧を保つのは人の仕事になる。所有権が
/// 落ちる場所は必ず 1 つなので、そこへ寄せる。切り取り元アプリの状態は触らない（何も起きて
/// いないので申告することが無い）。
impl Drop for PasteFollowUp {
    fn drop(&mut self) {
        if let Some(dir) = self.temp_dir.take()
            && let Err(e) = std::fs::remove_dir_all(&dir)
        {
            log::warn!("failed to remove paste temp dir {}: {e}", dir.display());
        }
    }
}

/// ピン留めセクション内の並べ替えドロップ（#1899）。
///
/// `slot` は `PinnedFolderManager::get()` の**現在の並び**で数えた挿入位置（`slot` 番目の
/// 手前へ入れる。件数と等しければ末尾）。取り除いてからの index へ直す調整は
/// [`PinnedFolderManager::reorder`](crate::application::pinned_folder_manager::PinnedFolderManager::reorder)
/// が持つ。
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PinnedReorder {
    /// 動かすピンの正規 URL。
    pub source_url: String,
    /// 挿入位置。
    pub slot: usize,
}

/// ドロップの宛先が**何を意味するか**（#1730 の転送 / #1899 の並べ替え / #1770 のタグ付与）。
///
/// [`FileOperationController::resolve_drop_target`] の戻り値。可否カーソルと投入の 4 か所が
/// この 1 つの値を通るので、意味を足しても**網羅マッチをコンパイラが強制する**——
/// 前置ガードを 4 つ並べる形にすると、次に入口が増えたときに片方だけ取り残される。
enum ResolvedDrop {
    /// 転送（コピー / 移動 / ショートカット作成）。宛先のロケーションとその FS。
    Transfer(VirtualPath, std::sync::Arc<dyn crate::domain::FileSystem>),
    /// ピン留めセクション内の並べ替え（#1899）。FS 操作を伴わない config の編集。
    PinnedReorder(PinnedReorder),
    /// ツリーのタグノード（`tag://{id}`）へのドロップ＝落とした項目へそのタグを付与する
    /// （#1770）。FS 操作を伴わない `tags.toml` の編集で、コピーでも移動でもないので修飾キーは
    /// 見ない。可否カーソルは [`DropEffectKind::Link`]（Files と同じくリンクの絵）。
    TagAssign(crate::domain::tag::TagId),
}

/// ホバーしたピンと行の上下半分から、並べ替えの挿入位置を決める（#1899）。
///
/// `order` は現在のピンの並び（正規 URL）。`below` はカーソルが行の下半分にあるか。
/// **ピン行の中央に「そのフォルダーへ転送」のゾーンは作らない**——ピンは登録レコードなので
/// （`Delete` がピン留めの解除である #1755 と同じ語彙）、セクション内では行の上下だけを
/// 意味に使い、実体の移動は一覧ペインから行う。中央を転送にすると、並べ替えのつもりの
/// ドロップが**実フォルダーの移動**へ化ける事故が構造的に残る。
///
/// 動かない位置（自分の手前・自分の直後）でも `Some` を返す。挿入線は出したうえで
/// `PinnedFolderManager::reorder` が `false` を返して後始末ごと省く——Explorer の
/// クイックアクセスと同じ見え方で、そこだけ禁止カーソルになるより素直。
///
/// ソース・ホバー先のどちらかが現在のピン一覧に無ければ `None`（並べ替えではない）。
fn pinned_reorder_from(
    order: &[String],
    source_url: &str,
    hovered_url: &str,
    below: bool,
) -> Option<PinnedReorder> {
    order.iter().position(|p| p == source_url)?;
    let hovered = order.iter().position(|p| p == hovered_url)?;
    Some(PinnedReorder {
        source_url: source_url.to_string(),
        slot: if below { hovered + 1 } else { hovered },
    })
}

/// クリップボード貼り付けの**宛先**（#873 / #1501）。
///
/// [`SelectionTarget`] と同じ理由でロケーションと FS を 1 つの値に束ねる——アクティブペインの
/// カレントへ貼る場合は両方ともペインから来るが、一覧で選んだサブフォルダーへ貼る場合は
/// パスが行由来・FS がルーター由来になる。別々の引数にすると、片方だけ差し替えた組
/// （実パスを疑似 FS へ渡す等, #1545）を作れてしまう。
struct PasteDest {
    /// 貼り付け先のロケーション。FS 境界形は必ずここから導く（`fs_boundary_path`）。
    dest: VirtualPath,
    /// [`dest`](Self::dest) を持つ FS。
    fs: std::sync::Arc<dyn crate::domain::FileSystem>,
}

/// 選択サブフォルダーを貼り付け先にできない理由（#1501）。
///
/// 2 つに分けるのは**案内の文言が違う**ため。「選び直せば通る」のか「その場所では通らない」のか
/// で利用者のとる行動が変わり、片方の文言でまとめると誤った理由の警告になる（#1274 の型）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PasteDestRefusal {
    /// 一覧の対象が 1 件のフォルダーに定まらない（ツリー操作中・複数選択・ファイル・`..`）。
    /// 選び直せば通る。
    NoSingleFolder,
    /// フォルダーは選ばれているが、その行から宛先を導けない。ごみ箱やセクション見出し
    /// （`drives://` 等）のように子のロケーションを組めない場所か、FS の解決に失敗した場合
    /// （サインアウト・接続断）。選び直しても通らない。
    Unresolvable,
}

/// 選択から出所を組めなかった理由（#2115）。
///
/// 理由は性質の違う 2 群に分かれる。
///
/// - **FS を引けない**（[`Self::TreeNode`] / [`Self::CrossListingRows`]）——出所になるはずの FS を
///   特定できなかった（ツリーの選択ノードが無い・サインアウト・接続断など）。選び直すか接続が
///   戻れば通りうる。
/// - **出所にできない場所**（[`Self::RecycleBinItems`] / [`Self::NotFileSystemRows`], #2408）——
///   FS は引ける（ペインの `ShellFileSystem` もローカル FS もある）が、行が複製・移動の出所に
///   してよい実体を指していないので断る。何度やり直しても通らない。
///
/// [`FileOperationController::selection_transfer_sources`] 系（と Shell 一覧・横断集約一覧の
/// 改名・圧縮・展開の対象解決、Shell 一覧の引き上げ）が `Err` で返す。利用者へ伝える出し口は
/// [`FileOperationController::notify_source_resolve_failure`] の 1 か所。
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum SourceResolveFailure {
    /// （FS を引けない）ツリーの選択ノードが無い／ノードの FS を引けない（サインアウト・接続断, #1545）。
    TreeNode,
    /// （FS を引けない）横断集約一覧（`pinned://` / `tag://{id}` / `sync://`）の行で FS を解決できない（#1644）。
    /// `count` は解決できなかった行数、`first_name` はその先頭の表示名。
    CrossListingRows { count: usize, first_name: String },
    /// （出所にできない場所）ごみ箱の文脈（ごみ箱そのもの・ごみ箱を基点にした検索）の選択（#2408）。行の
    /// `C:\$Recycle.Bin\{SID}\$R…` は削除済み項目の内部表現で、ローカル FS で引き直しても
    /// 元の名前では見つからず、複製や移動の出所にしてよい実体でもない。
    ///
    /// 出どころは 2 つ。カレントがごみ箱と判定される一覧の転送（`selection_sources_inner`）と、
    /// ごみ箱と判定されない綴り（正規化を通らずに残った `shell:RecycleBinFolder`, #2416）の
    /// Shell 一覧で行がこの内部表現だったとき（[`FileOperationController::shell_listing_sources`]
    /// が行側で判定）。Shell 一覧の改名・圧縮・展開・引き上げに届くのは後者だけ。
    RecycleBinItems,
    /// （出所にできない場所）Shell 一覧（`shell:Desktop` 等）の行のうち、解析名が実ファイルシステムのパスでない行
    /// （`::{GUID}` のコントロールパネル項目など, #2408）。`count` はその行数、`first_name` は
    /// 先頭の表示名。
    NotFileSystemRows { count: usize, first_name: String },
}

impl SourceResolveFailure {
    /// 利用者へ伝える文言。
    fn message(&self) -> String {
        match self {
            Self::TreeNode => crate::fl!("error-source-fs-unavailable"),
            Self::CrossListingRows { count, first_name } => {
                let count = *count;
                crate::fl!(
                    "error-source-rows-unresolvable",
                    name = first_name.clone(),
                    count = count
                )
            }
            Self::RecycleBinItems => crate::fl!("error-source-recycle-bin-items"),
            Self::NotFileSystemRows { count, first_name } => {
                let count = *count;
                crate::fl!(
                    "error-source-rows-not-filesystem",
                    name = first_name.clone(),
                    count = count
                )
            }
        }
    }
}

/// 圧縮の対象を決められない理由（#2106）。
///
/// [`FileOperationController::compress_target`] が返す。理由ごとにトーストの出し方が違うので
/// （無音で戻る／文言で案内する）、`Option` ではなく列挙にして呼び出し側の網羅 `match` に
/// 案内漏れを検査させる。
#[derive(Clone, PartialEq, Eq, Debug)]
enum CompressRefusal {
    /// 対象が無い（`..` にカーソルがあるだけ等）。無音で戻る既存の挙動を保つ。
    Empty,
    /// 出所を組めない——対象・FS を解決できない（サインアウト・接続断・横断集約一覧の項目の
    /// FS 解決失敗等）か、出所にできない場所（Shell 一覧のごみ箱の行・非ファイルシステム行,
    /// #2408）。内訳は [`SourceResolveFailure`]。
    Unresolvable(SourceResolveFailure),
    /// 対象の FS が圧縮に対応していない。
    Unsupported,
    /// 書庫を置く親フォルダーが無い（ツリーのルート級ノード＝セクション疑似ルート）。
    NoParent,
    /// 横断集約一覧の選択行が複数のフォルダーにまたがっており、宛先を 1 つに決められない。
    Scattered,
}

impl CompressRefusal {
    /// 利用者へ伝える文言。`None` は無音で戻る理由。
    ///
    /// 無音なのは「対象が無い」だけ——フォルダーを開いた直後の常態（`..` にカーソルがある
    /// だけ）で毎回鳴らすものではない。FS を解決できないのは `handle_compress_paths` が先に
    /// [`FileOperationController::notify_source_resolve_failure`] へ倒す（#2115）ので、ここへは
    /// 届かない。それ以外は黙って戻らず理由を伝える——無音の no-op は入口が増えたときに
    /// 「押しても何も起きない」になる。
    fn toast_message(&self) -> Option<String> {
        match self {
            Self::Empty => None,
            Self::Unresolvable(_) => None,
            // 対象の FS が圧縮能力を持たない（クラウド等）。ダイアログを出す前に伝え、ジョブ
            // 実行時の生 I/O エラーを回避する（#468）。
            Self::Unsupported => Some(crate::fl!("toast-compress-unsupported")),
            // ドライブやサービスのルートは書庫を置く親が無い（#656 のセクション疑似ルート）。
            Self::NoParent => Some(crate::fl!("toast-compress-no-parent")),
            // 横断集約一覧の行が別々のフォルダーにあり、書庫を置く場所を 1 つに決められない。
            Self::Scattered => Some(crate::fl!("toast-compress-scattered")),
        }
    }
}

/// 書庫まるごとの展開の対象を決められない理由（#2113）。
///
/// [`FileOperationController::extract_target`] が返す。形は [`CompressRefusal`] と同じで、
/// 無音で戻る理由と文言で案内する理由を列挙にして、呼び出し側の網羅 `match` に案内漏れを
/// 検査させる。宛先は展開ダイアログで訊くので、圧縮の `NoParent` / `Scattered` に当たる理由は無い。
#[derive(Clone, PartialEq, Eq, Debug)]
enum ExtractRefusal {
    /// 対象が 1 件でない（`..` にカーソルがあるだけ・複数選択）。無音で戻る既存の挙動を保つ。
    Empty,
    /// 出所を組めない——横断集約一覧の行の FS を解決できない（サインアウト・接続断等）か、
    /// 出所にできない場所（Shell 一覧のごみ箱の行・非ファイルシステム行, #2408）。内訳は
    /// [`SourceResolveFailure`]。
    Unresolvable(SourceResolveFailure),
    /// 書庫を持つ FS が展開（圧縮能力）に対応していない。
    Unsupported,
}

impl ExtractRefusal {
    /// 利用者へ伝える文言。`None` は無音で戻る理由。
    ///
    /// FS を解決できないのは `handle_extract_paths` が先に
    /// [`FileOperationController::notify_source_resolve_failure`] へ倒す（#2115）ので、ここへは
    /// 届かない。
    fn toast_message(&self) -> Option<String> {
        match self {
            Self::Empty => None,
            Self::Unresolvable(_) => None,
            // 展開は ExtractJob がソース（書庫）側 FS の圧縮能力を要求する。非対応（クラウド等）
            // なら、宛先入力ダイアログを出す前にグレースフルに不可を伝える（#468）。
            Self::Unsupported => Some(crate::fl!("toast-extract-unsupported")),
        }
    }
}

/// 改名の対象を決められない理由（#2114）。
///
/// [`FileOperationController::rename_target`] が返す。形は [`CompressRefusal`] と同じで、
/// 理由ごとにトーストの出し方が違うので、呼び出し側の網羅 `match` に案内漏れを検査させる。
#[derive(Clone, PartialEq, Eq, Debug)]
enum RenameRefusal {
    /// 対象が無い（`..` にカーソルがあるだけ等）。無音で戻る既存の挙動を保つ。
    Empty,
    /// 出所を組めない——対象・FS を解決できない（サインアウト・接続断・横断集約一覧の項目の
    /// FS 解決失敗等）か、出所にできない場所（Shell 一覧のごみ箱の行・非ファイルシステム行,
    /// #2408）。内訳は [`SourceResolveFailure`]。
    Unresolvable(SourceResolveFailure),
    /// `pinned://` の行はピンという登録レコードで、実体を改名する意味が未定義
    /// （ツリーのピン留めノード #1050 と同じく拒否する）。
    PinnedRow,
    /// `sync://` の行は同期クライアントのルートそのもので、ここから改名するとクラウド側まで
    /// 影響する（#2440）。ツリーの同期ノードは [`Self::PseudoTreeNode`] で既に拒否している。
    SyncedRow,
    /// 横断集約一覧の選択行が複数の接続先にまたがっており、1 回の改名にまとめられない。
    Scattered,
    /// ツリーの選択ノードが疑似ノード（セクション見出し・ドライブ・クラウドルート・ピン留め）で、
    /// 改名の対象にならない（#1050 / #2129）。`F2` のその場編集と同じく無音で空振りする。
    PseudoTreeNode,
    /// Shell 一覧（「PC」`::{20D04FE0-…}` 等）の行がドライブなど**根**（パス末尾の無い実パス）で、
    /// 改名の対象にならない（#2414）。ツリーのドライブノード（[`Self::PseudoTreeNode`]）と同じく
    /// 無音で空振りする——通すと `C:\` をローカル FS の改名へ投げ、旧名に表示名
    /// （`ローカル ディスク (C:)`）を載せた戻せない記録が残る。
    RootRow,
}

impl RenameRefusal {
    /// 利用者へ伝える文言。`None` は無音で戻る理由。
    ///
    /// FS を解決できないのは `handle_rename_path` / `handle_batch_rename` が先に
    /// [`FileOperationController::notify_source_resolve_failure`] へ倒す（#2115）ので、ここへは
    /// 届かない。
    fn toast_message(&self) -> Option<String> {
        match self {
            Self::Empty => None,
            Self::Unresolvable(_) => None,
            Self::PinnedRow => Some(crate::fl!("toast-rename-pinned")),
            Self::SyncedRow => Some(crate::fl!("toast-rename-synced-root")),
            Self::Scattered => Some(crate::fl!("toast-rename-scattered")),
            Self::PseudoTreeNode => None,
            Self::RootRow => None,
        }
    }
}

/// インラインリネーム（#899）の開始判断。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum InlineRenameStart {
    /// その場編集を開始した。
    Started,
    /// 改名してよい対象ではないので何もしない（`..`）。ダイアログへも落とさない。
    Ignored,
    /// その場編集はできないので従来のダイアログ経路へ。
    Fallback,
}

impl FileOperationController {
    /// モーダルダイアログを開く要求を投函する（#1942）。
    ///
    /// ファイル操作の入口はどれも `&mut WindowState` を握った文脈（`dispatch_commands!` の腕・
    /// 完了通知のハンドラー）から呼ばれる。そこで直接開くと `run_modal_loop` が配送する
    /// メッセージで `wnd_proc` が再入し、`GWLP_USERDATA` から作られる別の `&mut WindowState`
    /// と排他参照が重なる。入口は**要求を投函するところまで**にして、開くのは配送先に任せる
    /// （`tests/modal_dialog_borrow_test.rs` が場所を名指しせずに縛っている）。
    pub(super) fn post_modal(window: HWND, kind: ModalDialogKind) {
        post_app_message(window, AppMessage::ShowModalDialog(kind));
    }

    pub(super) fn with_job_manager<F>(state: &mut WindowState, f: F)
    where
        F: FnOnce(
            &crate::application::job_manager::JobManager,
        ) -> Option<crate::application::job_manager::JobId>,
    {
        Self::with_job_manager_recorded(state, None, f);
    }

    /// `with_job_manager` に加えて、可逆操作の場合は Undo 履歴へ前向きレコードを登録する版（#541）。
    /// `record` が `Some` のとき、採番された `JobId` に `Forward` 文脈で紐付け、完了成功で
    /// `undo_stack` へ昇格させる。
    ///
    /// 属性/タイムスタンプ一括変更（#939）も同じ Forward 経路で登録するため、`window_state`
    /// 配下の他コントローラー（`FilePropertiesController`）からも呼べるよう可視性を広げている。
    pub(in crate::presentation::windows::window_state) fn with_job_manager_recorded<F>(
        state: &mut WindowState,
        record: Option<OperationRecord>,
        f: F,
    ) where
        F: FnOnce(
            &crate::application::job_manager::JobManager,
        ) -> Option<crate::application::job_manager::JobId>,
    {
        let _ = Self::with_job_manager_history(state, record.map(JobHistoryContext::Forward), f);
    }

    /// `with_job_manager_recorded` の一般化版。前向きレコードを `Forward` 固定ではなく任意の
    /// [`JobHistoryContext`] として pending 登録する（#939 の一括変更は「実際に適用できた
    /// subset だけを記録する」ため専用文脈 `ForwardBulkChange` が要る）。
    ///
    /// 記帳の合流点は [`Self::record_job_submission`]（#2018）。ここが持つのは、そこには
    /// 寄せられない 2 つの登録——ツリーの親リロード（`pending_parent_reloads`）と履歴文脈
    /// （`UndoController::register_pending`）——で、どちらも他の投入経路（サブツリーのビュー
    /// 設定適用・Undo/Redo の巻き戻し）では積まないのが正しい挙動のため、記帳の共通部へは
    /// 移していない。
    pub(in crate::presentation::windows::window_state) fn with_job_manager_history<F>(
        state: &mut WindowState,
        ctx: Option<JobHistoryContext>,
        f: F,
    ) -> Option<crate::application::job_manager::JobId>
    where
        F: FnOnce(
            &crate::application::job_manager::JobManager,
        ) -> Option<crate::application::job_manager::JobId>,
    {
        // 投入直前にセットされた操作ラベルを取り出し、採番された JobId に紐付ける。
        let label = state.ui.current_op_label.take();
        // 操作元は**投入時にしか分からない**（#1306）。ツリーの選択ノードを対象にした操作は
        // そのノード自身を消す/差し替えることがあり、完了後に親を取り直さないとノードが
        // 残る。完了時のフォーカスで判定すると、投入後にユーザーが一覧へフォーカスを移した
        // だけで取りこぼす（逆に一覧の操作を誤ってツリー由来と読むこともある）。
        let tree_parent = TreeController::tree_selected_parent_vpath(state);
        let job_id = state.services.job_manager.as_ref().and_then(f);
        if let Some(id) = job_id {
            // 他の未完了操作の控えを消さない（同時に走るため）。
            if let Some(vpath) = tree_parent {
                state
                    .ui
                    .tree_view_state
                    .pending_parent_reloads
                    .insert(id, vpath);
            }
            if let Some(ctx) = ctx {
                UndoController::register_pending(state, id, ctx);
            }
            Self::record_job_submission(state, id, label);
        }
        job_id
    }

    /// ジョブ投入を UI へ記帳する**唯一の場所**（#2018）。処理中カウント・操作ラベル・
    /// ステータスバー・進捗ダイアログの残り件数表示という、投入経路によらず共通の後始末を
    /// ここへ集める。ここが 1 本であることは `tests/job_bookkeeping_convergence_test.rs` が
    /// 縛る。
    ///
    /// 畳んだ理由は #1306 の再来を避けるため。この 4 行は元々 3 つの投入経路
    /// （[`Self::with_job_manager_history`] / `start_apply_view_props` /
    /// `UndoController::finish_submit`）がそれぞれ独立に書き写しており、後ろ 2 つはジョブ
    /// 一覧（#2019）が読む記帳から漏れていた。各経路に固有の登録（親リロード・履歴文脈・
    /// サブツリー適用の収集先・Undo の pending）はここへは寄せず、呼び出し元にそれぞれ残す。
    pub(in crate::presentation::windows::window_state) fn record_job_submission(
        state: &mut WindowState,
        id: crate::application::job_manager::JobId,
        label: Option<OpLabel>,
    ) {
        state.ui.processing_tasks_count += 1;
        // 内蔵コマンドの列（#1536）は、ステップが投入したジョブの完了を待つ。汎用経路の
        // ジョブはどれもここを通る（processing カウントを +1 する唯一の場所）ので、ここで
        // 控えれば入口ごとに足す必要が無い。
        super::super::CommandSequenceController::on_job_submitted(state, id);
        // 完了時アクション（#1460）の台帳へ、この窓が処理中になったことを書く。
        crate::presentation::windows::finish_action::sync_window(state);
        if let Some(label) = label {
            state.ui.pending_op_labels.insert(id, label);
        }
        StatusUiController::update_status_bar(state);
        // 表示中ダイアログがあれば、増えた残り件数を反映する。
        Self::refresh_progress_dialog_labels(state);
    }

    /// move の Undo の戻し先となる「コピー元ディレクトリ」を、現在の選択経路から決める（#542）。
    /// ListView 選択は現在ディレクトリ、TreeView 選択はノード自身が対象でその親が戻し先になる。
    /// FS 境界形（GD は実フォルダー ID）で返す。メニュー操作・内部 D&D（#587）で使う。
    ///
    /// **合成一覧（`pinned://` / `search://`）では `None`**（#1644）。合成一覧の項目は
    /// それぞれ別の場所の実体を指しているので「戻し先のディレクトリ」が 1 つに定まらない。
    /// カレントをそのまま返すと、`pinned://` という**どこも指さない文字列**が戻し転送の
    /// 宛先になる（ツリー側は疑似ルートを除外していたが、一覧側にその除外が無かった）。
    /// `None` を受けた `submit_transfer` はその move を非可逆として記録する——外部ドロップで
    /// 複数の親が混ざるとき（`common_parent` が `None`）とまったく同じ扱い。
    ///
    /// **Shell 一覧（`shell:Desktop` 等, ごみ箱を除く）では行の物理的な親**（#2408）。カレントの
    /// 解析名（`::{GUID}`）は戻し先にならないので、選択全体の親が全件で一致するときだけ返す。
    /// 親は条件付き・除外してのコピー / 移動で落とす前の選択から求めるので、落とした行だけが
    /// 別の親にあると `None`（戻せない側）へ倒れる——誤った場所へ戻す側には外れない。
    pub(super) fn selection_src_parent(state: &WindowState) -> Option<PathBuf> {
        Self::selection_src_parent_for(state, state.ui.layout_state.last_focused_pane)
    }

    /// [`selection_src_parent`](Self::selection_src_parent) を、**出所の所在を明示して**引く。
    ///
    /// 対象を一覧からしか採らない経路（書庫の中からの取り出し, #1364）は、出所も一覧に固定する。
    /// 運ぶ項目と Undo の戻し先を別々の場所（対象は一覧・戻し先はフォーカスの所在）から引くと、
    /// 両者が別の場所を指す組み合わせが**構造として**残る——`last_focused_pane` が `TreeView`
    /// のまま呼ばれる入口が現れた時点で事故になる。
    ///
    /// なお現状の UI にその入口は無い（#2087）。コマンドパレットは実行の前にパレットを畳んで
    /// 一覧へフォーカスを戻す（[`OmnibarController::execute_selected_command`] →
    /// `deactivate_command` → `restore_path_mode` → `lv.set_focus()`。`SetFocus` は同期に
    /// `ILVN_GOT_FOCUS` を起こし `last_focused_pane = ListView` にしてから
    /// `CommandHandler::handle` が走る）ので、
    /// 「ツリーへフォーカスが移ったままパレットから実行する」状態は作れない（#2079 の実機で
    /// 確認）。ここで明示するのは到達可能な欠陥の修正ではなく、対象と出所を同じ側から引く
    /// という**規約の明示**。
    ///
    /// [`OmnibarController::execute_selected_command`]: crate::presentation::windows::window_state::OmnibarController::execute_selected_command
    pub(super) fn selection_src_parent_for(
        state: &WindowState,
        focused: FocusedPane,
    ) -> Option<PathBuf> {
        let active_index = state.ui.pane_manager.active_pane_index();
        let current_path = state.ui.pane_manager.panes[active_index]
            .get_current_path()
            .clone();
        if focused == FocusedPane::ListView
            && crate::application::navigator::is_synthetic_listing(&current_path)
        {
            return None;
        }
        // Shell 一覧（`shell:Desktop` 等, ごみ箱を除く）の行は実パスで、戻し先は**行の親**
        // （#2408）。カレントの解析名（`::{GUID}`）は戻し転送の宛先にならない。`shell:Desktop`
        // はユーザーとパブリックのデスクトップが混在するので、親が全件で一致するときだけ
        // 返し、割れていれば 1 つに定まらない（`None`＝非可逆の記録）。
        if focused == FocusedPane::ListView && Self::is_shell_listing(&current_path) {
            return shell_listing_common_parent(&Self::pane_selection_entries(state));
        }
        let tree_selected = TreeController::get_tree_selected_vpath(state);
        Some(
            crate::presentation::windows::window_state::undo_controller::source_parent_dir(
                focused,
                &current_path,
                tree_selected.as_ref(),
            ),
        )
    }

    /// 選択項目が並んでいた**一覧のロケーション**（#1319）を、**出所の所在を明示して**引く
    /// （`focused`。理由は [`selection_src_parent_for`](Self::selection_src_parent_for) と同じ、
    /// #1364）。行の値が落ちていない一覧でのキー導出に使う（`source_keys(Some(..))`）。境界形へ
    /// 落とす経路は `TagController::transfer_tag_keys`（#2069）。
    ///
    /// 対象の決め方は [`selection_src_parent`](Self::selection_src_parent) と同じ規則
    /// （`source_parent_location`）だが、**合成一覧を弾かない**。あちらが弾くのは move の
    /// 戻し先を一意に定められないからで、キーの導出には支障が無い——合成一覧の項目は
    /// `item.path` 自身が完全なロケーションなので、`identity_key_of` がそのまま解釈できる。
    ///
    /// 周囲のフォーカスで引く版（`selection_listing`）は #2114 で無くした——単一 / 一括
    /// リネームのキーを投函時に確定させて連れていく形（#2069）へ揃え、唯一の呼び出し元が消えた。
    pub(super) fn selection_listing_for(state: &WindowState, focused: FocusedPane) -> VirtualPath {
        let active_index = state.ui.pane_manager.active_pane_index();
        let current_path = state.ui.pane_manager.panes[active_index]
            .get_current_path()
            .clone();
        let tree_selected = TreeController::get_tree_selected_vpath(state);
        crate::presentation::windows::window_state::undo_controller::source_parent_location(
            focused,
            &current_path,
            tree_selected.as_ref(),
        )
    }

    /// copy/move を投入し、Undo 基盤（#560）へ `ForwardTransfer` 文脈を登録する。
    /// 完了通知の実宛先（`TransferUndoInfo`）と突き合わせて可逆なら Copy/Move を記録する。
    ///
    /// `dest` は宛先の**ロケーション**。FS 境界形はここで 1 回だけ落とす——タグの同一性キー
    /// （#1319）は境界パスからは組めない（接続型 FS の境界形は `/home/alice` で、正規 URL の
    /// `sftp://host/home/alice` と別物）ので、落とす前の値が要る。
    ///
    /// `tag_keys` は境界形へ落とす前に確定した出所キーの表（`TagController::transfer_tag_keys`）。
    /// アプリの一覧を経由しない出所（外部ドロップ・`CF_HDROP`）は `tag_follow::source_keys(None, …)`
    /// でローカルパス自身から組む。
    ///
    /// `undo_src_dir` は move の Undo 戻し先（FS 境界形）。`None` は戻し先を一意に定められない
    /// ことを表し、その move は非可逆（`Opaque`）として記録される。外部ドロップ（#588）で
    /// CF_HDROP が複数の親を含む場合と、合成一覧からの転送（#1644。項目ごとに親が違う）で
    /// `None` を渡す。copy では使われない。
    ///
    /// `sources` が**複数の FS にまたがる**場合、戻し先 FS も 1 つに定まらないので
    /// `PendingTransfer::src_fs` に `None` を載せる（#1644）。代表 1 つを載せると、逆操作が
    /// 別 FS のパスをその FS へ投げることになる（#1545 の事故形）。ジョブ側も複数グループの
    /// 転送を非可逆として記録する（`TransferUndoAccumulator::note_group_count`）ので、
    /// 判定は二重だが**逆操作の材料そのものを持たせない**のがここの役目。
    ///
    /// `paste_follow_up` は貼り付けの後始末（#873 / #874）。**`JobId` を受け取って呼び出し側が
    /// 積む形にできない**——操作前の確認（#1484）が要るときは投函して戻るので、その時点で
    /// `JobId` はまだ無い（#1957）。だから控えを預かり、投入できた側で積む／できなければ
    /// 捨てる。貼り付け以外は [`PasteFollowUp::default`]。
    ///
    /// 採番された `JobId` を返す（投入できなかった、または確認へ回した場合は `None`）。
    /// **`None` は「投入されなかった」であって「断られた」ではない**——確認へ回した時点でも
    /// `None` になるので、可否を見たい呼び出し側はこの戻り値では測れない。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn submit_transfer(
        state: &mut WindowState,
        is_move: bool,
        sources: Vec<TransferSource>,
        dest: VirtualPath,
        dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        window: HWND,
        undo_src_dir: Option<PathBuf>,
        tag_keys: TagSourceKeys,
        paste_follow_up: PasteFollowUp,
    ) -> Option<crate::application::job_manager::JobId> {
        // 設定から解いた方針でそのまま投入する。方針を差し替えるのは再試行（#1904。無人モードを
        // 外す）と宛先入力ダイアログ（#2017。その転送 1 回だけの衝突方針）だけなので、
        // 実体は [`submit_transfer_with_policy`] に置いてある。
        let policy = super::transfer_policy(state);
        Self::submit_transfer_with_policy(
            state,
            is_move,
            sources,
            dest,
            dest_fs,
            window,
            undo_src_dir,
            tag_keys,
            policy,
            paste_follow_up,
        )
    }

    /// [`submit_transfer`] の本体。**方針を引数で受ける**のが違い（#1904）。
    ///
    /// 一覧からの再試行は無人モードを外して投入する——方針どおりスキップされた項目を同じ
    /// 方針で投入しても、同じ理由でまたスキップされるだけだから。宛先入力ダイアログを通る
    /// 転送（#2017）は、そこで選ばれた衝突方針で `unattended` を上書きしてから来る。設定を
    /// 読む場所を増やさないために、読むのは [`submit_transfer`] と
    /// [`super::transfer_policy`] を直に引く上記 2 経路だけにしてある。
    ///
    /// **操作前の確認（#1484）はこの関数が持つ。** 薄い包みの側に置くと、一覧から再試行した
    /// ときだけ確認を迂回する——`before_copy = true` を明示した利用者に、確認なしで転送が
    /// 始まることになる（PR#1915 レビューの 2 つめの P2）。
    ///
    /// **一覧で行を選ぶことは「対象の選択」であって、設定の無効化ではない。** 「一覧 →
    /// 操作前確認 → 上書き確認」と重なるのは確認を自分で有効にした利用者だけで、その人は
    /// まさに「始める前に訊いてほしい」と言っている。#1484 が合流点を 1 つに絞った狙い
    /// （入口を足すたびの取りこぼしを防ぐ。#1672 と同じ型）も、ここに置いて初めて満たされる。
    #[allow(clippy::too_many_arguments)]
    pub(in crate::presentation::windows::window_state) fn submit_transfer_with_policy(
        state: &mut WindowState,
        is_move: bool,
        sources: Vec<TransferSource>,
        dest: VirtualPath,
        dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        window: HWND,
        undo_src_dir: Option<PathBuf>,
        tag_keys: TagSourceKeys,
        policy: super::TransferPolicy,
        paste_follow_up: PasteFollowUp,
    ) -> Option<crate::application::job_manager::JobId> {
        // マスク付き（保持フィルター、#2229）の項目が自分自身・配下フォルダーへ向かう転送は
        // 確認より前に断る。マスクなしならシェル/FS 側が「宛先が出所のサブフォルダー」を
        // 拒否するが、マスク付きはフォルダーを作らずファイルへ分解して運ぶためその保護が
        // 働かず、素通りすると `A\A\…` を黙って作ってしまう（`evaluate_drop` の
        // `IntoSelfOrChild` と同じ判定を共有する）。
        if crate::domain::drop_target::masked_into_self(
            &sources,
            &dest.fs_boundary_path(),
            dest_fs.as_ref(),
        ) {
            // 除外パターン（#1406）でも同じ理由で断るが、「マスク」は利用者が付けたものでは
            // ないので文言を分ける。
            let excluded = sources
                .iter()
                .any(|s| matches!(s.subtree, Some(SubtreeFilter::Exclude(_))));
            let message = if excluded {
                crate::fl!("toast-transfer-excluded-into-self")
            } else {
                crate::fl!("toast-transfer-masked-into-self")
            };
            Self::warn_and_restore(state, message);
            return None;
        }
        // 操作前の確認（#1484）。**利用者が起こすコピー / 移動の合流点はここ**——メニュー /
        // キーのコピー・移動、内部 / 外部 D&D、クリップボードの貼り付け、登録フォルダーへの
        // 転送、選択を新しいフォルダーへ移す（#1412）、そして完了一覧からの再試行（#1904）が
        // 全部ここへ来る。入口ごとに置くと、入口を足すたびに取りこぼしが再発する
        // （#1672 と同じ型）。
        //
        // **ただし「合流点は 1 つ」ではない。** 転送ジョブを直に投入する経路が別に 3 本ある
        // （#1916 で数え直した）。ここに門番を足す人は、その 3 本それぞれで足りているかを
        // 判断すること——足りていないまま増やすと、同じ設定が経路ごとに違う意味を持つ。
        //
        // 1. **Undo / Redo の戻し転送**（`UndoController::submit_reverse` / `submit_forward`）。
        //    この設定で取り消しが止まることはない——#1448 が無人モードを戻し転送に効かせない
        //    のと同じ理由で、取り消しは利用者が既に一度答えた操作の巻き戻しにあたる。
        // 2. **フォルダーの同期**（`FolderSyncController::open_preview`）。実行内容が
        //    `(sources, dest)` に落ちないので寄せられない。**恒久的な例外と決めた**（#1916）。
        // 3. **複製**（`Self::submit_duplicate`）。宛先がカレント固定の別コマンド
        //    で、`(sources, dest)` ではなく「項目ごとの新しい名前」を運ぶので寄せられない。
        //    **操作前の確認だけは投入元へ足した**（#1924）——承認は `Self::confirm_duplicate`
        //    の 1 か所で、1 件は名前入力が兼ね、複数件は `before_copy` を引く。
        //
        // 2 と 3 の投入がどちらも `open_*` / `submit_*` に居るのは、ダイアログを投函して開く
        // ようにしたため（#1942）。判断（承認・門番）は投函の前に残してある。
        //
        // 2 と 3 は投入地点のコメントに理由の全文がある。
        //
        // この一覧は `tests/transfer_convergence_test.rs` が AST で数えて縛る。4 本目が生えたら
        // テストが赤くなるので、**一覧に足すか合流点へ寄せるかを決めてからでないと通らない**。
        //
        // 断られたら `None`。呼び出し側は「投入できなかった」と同じ扱いになる（クリップボード
        // 貼り付け #873 の move 申告も JobId を得られないので何も申告しない）。
        //
        // **確認を出すなら投函する**（#1957）。ここは `&mut WindowState` を握った文脈で、
        // `MessageBoxW` も OS の中で投函済みの `AppMessage` を同じスレッドの `wnd_proc` へ
        // 配送する。確認が要らない設定（既定）ならそのまま投入するので、投函を挟むのは実際に
        // 尋ねるときだけ（削除の確認 #1942 と同じ作法）。
        //
        // **引き上げ（#1439）は設定に関わらず確認する**——移動に空フォルダーの削除が続く
        // 操作で、Files の Flatten と同じく破壊的操作として扱う。`before_move` が on でも
        // 文言は引き上げ専用の 1 回だけ（`transfer_confirm_text` が `lifts_contents` を
        // 先に見る）。
        //
        // **保持フィルターのマスク付き転送（#2229）も、引き上げと同じく設定に関わらず
        // 確認する。** フォルダーの配下から一部だけを黙って運ぶ操作で、利用者がそれを承知
        // してから始めるようにする（気付かないうちに一部だけがコピーされると、データ欠落と
        // 誤認されうる）。
        if Self::transfer_needs_confirm(state, is_move)
            || Self::lifts_contents(&sources)
            || Self::masks_scope(&sources).is_some()
        {
            // **ラベルも降ろす。** `current_op_label` を消費するのは
            // [`with_job_manager_history`](Self::with_job_manager_history) の `take()` だけで、
            // 呼び出し側はどれもここへ来る直前に「コピー」「移動」を立てている。ここは
            // **ラベルを立てたあとに初めて置かれた早期 return** なので、降ろさないと残留し、
            // 次に投入されたラベルを持たないジョブ（新規フォルダー・新規ファイル）の進捗が
            // 「コピー」と名乗る。投入は配送先が続けるので、ラベルは要求に載せて連れていく。
            let op_label = state.ui.current_op_label.take();
            Self::post_modal(
                window,
                ModalDialogKind::TransferConfirm {
                    request: Box::new(TransferConfirmRequest {
                        is_move,
                        sources,
                        dest,
                        dest_fs,
                        undo_src_dir,
                        tag_keys,
                        policy,
                        op_label,
                        paste_follow_up,
                    }),
                },
            );
            return None;
        }
        Self::submit_confirmed_transfer(
            state,
            is_move,
            sources,
            dest,
            dest_fs,
            window,
            undo_src_dir,
            tag_keys,
            policy,
            paste_follow_up,
        )
    }

    /// 承認済みの転送を投入する（#1484 の確認を投函へ倒した #1957 の分割）。
    ///
    /// **門番は 1 つも持たない。** ここへ来るのは「確認が要らない設定」か「確認に答えて
    /// もらった」もののどちらかで、判断は [`Self::submit_transfer_with_policy`] と
    /// [`Self::confirm_transfer_and_submit`] に残してある。
    #[allow(clippy::too_many_arguments)]
    fn submit_confirmed_transfer(
        state: &mut WindowState,
        is_move: bool,
        sources: Vec<TransferSource>,
        dest: VirtualPath,
        dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        window: HWND,
        undo_src_dir: Option<PathBuf>,
        tag_keys: TagSourceKeys,
        policy: super::TransferPolicy,
        mut paste_follow_up: PasteFollowUp,
    ) -> Option<crate::application::job_manager::JobId> {
        // 対象の要約（#2018）。動詞ごとの合流点はここ 1 か所——転送を投入する経路は
        // `submit_transfer_with_policy` の先頭コメントが数える複数本あるが、確認を挟む/
        // 挟まないに関わらずすべてここで合流する。宛先は `address_bar_path()`
        // （[`Self::transfer_confirm_text`] と同じ規約。`fs_boundary_path()` は ID ベースの
        // クラウドで裸の ID になり利用者には読めない）。
        if let Some(label) = state.ui.current_op_label.as_mut() {
            let names: Vec<String> = sources.iter().map(|s| s.name.clone()).collect();
            label.target = Some(summarize_targets(&names, Some(&dest.address_bar_path())));
            // 保持フィルターのマスク付き転送（#2229）は動詞を書き換える。進捗ダイアログは
            // `operation` だけを出す（[`OpLabel`] の doc）ので、マスクが付いていることを
            // 伝える場所はここしか無い。
            if let Some(mask) = Self::masks_scope(&sources) {
                let mask_label = crate::domain::suspicious_name::display_safe(mask).into_owned();
                label.operation = crate::fl!(
                    "progress-operation-masked",
                    operation = label.operation.clone(),
                    mask = mask_label.as_str()
                );
            }
        }
        let target_dir = dest.fs_boundary_path();
        // 完了時の一覧（#1904）で使う素性を控える。**完了通知は「どこへ向かう転送だったか」を
        // 運ばない**ので、再投入に要る材料はここでしか採れない。
        // この転送が実際に使う照合の旗（移動は `verify_move`、コピーは `verify`）。ジョブへ渡す
        // `behavior` と同じ値を、一覧の再試行と Undo の記録（Redo）へ控える（#2621）。
        let verify = if is_move {
            policy.verify_move
        } else {
            policy.verify
        };
        let report_pending =
            crate::presentation::windows::window_state::transfer_report_controller::PendingTransferReport {
                is_move,
                sources: sources.clone(),
                dest: dest.clone(),
                dest_fs: dest_fs.clone(),
                verify,
            };
        // 出所 FS も宛先での配置も、**ジョブへ渡すのと同じ項目列**から導く（#1644 / #1645）。
        let pending =
            crate::presentation::windows::window_state::undo_controller::PendingTransfer::from_sources(
                is_move,
                &sources,
                dest_fs.clone(),
                target_dir.clone(),
                undo_src_dir,
            )
            .with_verify(verify);
        // タグ追従（#1319）も同じ項目列から。出所のキーは境界形へ落とす前に確定した表
        // （`tag_keys`）から（完了通知が返すのは FS 境界パスで、そこから正規 URL は
        // 復元できない, #2069）。
        let follow = Self::transfer_tag_follow(state, is_move, &sources, &dest, &dest_fs, tag_keys);
        // 転送の振る舞い（アクセス権 #1583 / フォルダーの更新日時 #1486 / 無人モード #1448）は
        // 投入の直前に設定から解く。**借用を閉じてから**渡す——`with_job_manager_history` の
        // クロージャの中で config を読み直すと、同じ操作の途中で設定を読む場所が 2 つになる。
        let job_id = Self::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardTransfer(pending)),
            |jm| {
                if is_move {
                    jm.request_move_items(
                        sources,
                        target_dir,
                        dest_fs,
                        Some(window.into()),
                        policy.behavior(policy.move_acl.clone(), true),
                    )
                } else {
                    jm.request_copy_items(
                        sources,
                        target_dir,
                        dest_fs,
                        Some(window.into()),
                        policy.behavior(policy.copy_acl.clone(), false),
                    )
                }
            },
        );
        if let (Some(id), Some(plan)) = (job_id, follow) {
            UndoController::register_tag_follow(state, id, plan);
        }
        if let Some(id) = job_id {
            state.ui.pending_transfer_report.insert(id, report_pending);
        }
        // 貼り付けの後始末（#873 / #874）を `JobId` と結ぶ。投入できなかったときに捨てるのは
        // `PasteFollowUp` の `Drop` の仕事なので、ここは控える側だけを書く。
        if let Some(id) = job_id {
            paste_follow_up.keep(state, id);
        }
        job_id
    }

    /// 転送を始める前に確認し、承認されたら投入する（#1484、投函は
    /// [`ModalDialogKind::TransferConfirm`] の配送先 #1957）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）。門番はすべて
    /// [`Self::submit_transfer_with_policy`] で済んでいて、ここに残っているのは「尋ねて、
    /// 答えを投入につなぐ」ことだけ。**材料は引き直さない**——モーダル中もナビゲーションや
    /// 監視イベントは配送されるので、閉じた後に選択や宛先を取り直すと、答えた内容と違う
    /// 転送になる。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn confirm_transfer_and_submit(
        window: HWND,
        request: TransferConfirmRequest,
    ) {
        let TransferConfirmRequest {
            is_move,
            sources,
            dest,
            dest_fs,
            undo_src_dir,
            tag_keys,
            policy,
            op_label,
            paste_follow_up,
        } = request;
        // --- 1. 開く前 ---
        let Some(dialog_service) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.services.dialog_service.clone())
        else {
            return;
        };
        // --- 2. モーダル中: 借用ゼロ ---
        let (title, message) = Self::transfer_confirm_text(is_move, &sources, &dest);
        let confirmed = dialog_service.show_confirm_dialog(Some(window), &title, &message);
        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if !confirmed {
            // 断られた＝投入されない。実体化物（#874）は `paste_follow_up` が落ちるときに片付く。
            LayoutController::restore_focus(state);
            return;
        }
        // 降ろしておいたラベルを立て直す（`with_job_manager_history` の `take()` が消費する）。
        state.ui.current_op_label = op_label;
        Self::submit_confirmed_transfer(
            state,
            is_move,
            sources,
            dest,
            dest_fs,
            window,
            undo_src_dir,
            tag_keys,
            policy,
            paste_follow_up,
        );
    }

    /// 転送を始める前に確認するか（#1484 の門番の述語）。
    ///
    /// 引くのは 2 か所——合流点（[`Self::submit_transfer_with_policy`]）と、外部ドロップ
    /// （[`Self::handle_external_drop`]）。**述語と文言（[`Self::transfer_confirm_text`]）を
    /// 共有しているので、設定の読み方が経路で分かれることはない**。違うのは訊き方だけで、
    /// 合流点は投函し、外部ドロップは借用を閉じてその場で待つ（#1957。理由は
    /// `handle_external_drop` の doc）。
    pub(super) fn transfer_needs_confirm(state: &WindowState, is_move: bool) -> bool {
        state.confirmation_policy().before_transfer(is_move)
    }

    /// 転送の確認ダイアログの文言。
    ///
    /// 組むのは出すと決まってから——設定を使っていない利用者に、転送のたびに文字列の
    /// 組み立てを負わせない（判定は [`Self::submit_transfer_with_policy`] が持つ）。
    ///
    /// 1 件のときだけ名前を出すのは削除の確認（[`Self::delete_paths_inner`]）と同じ作法。
    /// 「1 件を…へコピーします」では、何を運ぼうとしているのかが分からない。
    ///
    /// 宛先は `address_bar_path()`（人が読む形）。`fs_boundary_path()` は FS へ渡す形で、
    /// ID ベースのクラウドでは裸の ID になり利用者には読めない。
    ///
    /// **引き上げ（#1439）は専用の文言**（`confirm-lift*`）を先に返す——素の移動と同じ文言
    /// では「空になったフォルダーを削除する」ことが伝わらない。
    fn transfer_confirm_text(
        is_move: bool,
        sources: &[TransferSource],
        dest: &VirtualPath,
    ) -> (String, String) {
        // 名前も宛先も双方向制御文字を開いてから差し込む（#1987）。`fl!` は
        // `set_use_isolating(false)` で挿入値を FSI/PDI で囲まないため、名前に残った
        // `U+202E` は**続く宛先パスの並びまで反転させる**——「`photoexe.png` を `…\pmeT\` へ
        // 移動しますか」という、名前も行き先も偽の文で「はい」を押させることになる。
        // 宛先も同じ扱い（PR#2070 レビュー）——Windows のフォルダー名には Bidi 制御文字を
        // 置けるので、カレントの綴りで「削除します」以降の見え方を偽装できる。
        let dest_label =
            crate::domain::suspicious_name::display_safe(&dest.address_bar_path()).into_owned();
        let safe_name =
            |s: &TransferSource| crate::domain::suspicious_name::display_safe(&s.name).into_owned();
        if Self::lifts_contents(sources) {
            return (
                crate::fl!("confirm-lift-title"),
                match sources {
                    [only] => crate::fl!(
                        "confirm-lift-one",
                        name = safe_name(only),
                        dest = dest_label.as_str()
                    ),
                    many => crate::fl!(
                        "confirm-lift",
                        count = many.len().to_string(),
                        dest = dest_label.as_str()
                    ),
                },
            );
        }
        let (title, mut message) = if is_move {
            (
                crate::fl!("confirm-transfer-move-title"),
                match sources {
                    [only] => crate::fl!(
                        "confirm-transfer-move-one",
                        name = safe_name(only),
                        dest = dest_label.as_str()
                    ),
                    many => crate::fl!(
                        "confirm-transfer-move",
                        count = many.len().to_string(),
                        dest = dest_label.as_str()
                    ),
                },
            )
        } else {
            (
                crate::fl!("confirm-transfer-copy-title"),
                match sources {
                    [only] => crate::fl!(
                        "confirm-transfer-copy-one",
                        name = safe_name(only),
                        dest = dest_label.as_str()
                    ),
                    many => crate::fl!(
                        "confirm-transfer-copy",
                        count = many.len().to_string(),
                        dest = dest_label.as_str()
                    ),
                },
            )
        };
        // 保持フィルターのマスク（#2229）が付いているなら、本文の末尾に注記を足す
        // （引き上げは併用しても `mask` を見ないので、上の分岐で先に返っている）。
        if let Some(mask) = Self::masks_scope(sources) {
            let mask_label = crate::domain::suspicious_name::display_safe(mask).into_owned();
            message.push_str("\n\n");
            message.push_str(&crate::fl!(
                "confirm-transfer-mask-note",
                mask = mask_label.as_str()
            ));
        }
        (title, message)
    }

    /// 転送のタグ追従計画（#1319）。タグが 1 件も付いていなければ組まない。
    ///
    /// 出所のキーは**ジョブへ渡すのと同じ項目列**から導く。一覧の `FileItem` を引き直すと、
    /// 同じ材料から 2 度導く形になって片方だけ古くなる（#1645）。
    fn transfer_tag_follow(
        state: &WindowState,
        is_move: bool,
        sources: &[TransferSource],
        dest: &VirtualPath,
        dest_fs: &std::sync::Arc<dyn crate::domain::FileSystem>,
        tag_keys: TagSourceKeys,
    ) -> Option<crate::application::tag_follow::TagFollowPlan> {
        let store = state.ui.tags.store()?;
        // タグを使っていない利用者にはキーの導出コストも掛けない（#1317 の `is_empty` と同じ入口）。
        if store.is_empty() {
            return None;
        }
        Some(
            crate::application::tag_follow::TagFollowPlan::from_transfer_sources(
                is_move,
                sources,
                dest.clone(),
                dest_fs.clone(),
                tag_keys,
            ),
        )
    }

    /// delete を投入し、Undo 基盤（#563）へ `ForwardDelete` 文脈を登録する。完了通知の
    /// ごみ箱内パス（`TransferUndoInfo`）と突き合わせて、捕捉できた削除のみ可逆 Delete を記録する。
    ///
    /// `permanent` が true の恒久削除（#862）はごみ箱内パスが生まれず復元できないため、
    /// `ForwardDelete` 文脈を登録しない。**ただし履歴には載る**——文脈が無いまま完了通知が
    /// 届くと `UndoController::handle_completion` が `Opaque`（Undo 不可）として積む（#1758）。
    /// ここで文脈を登録し直すと、その `Opaque` と二重に積まれる。
    ///
    /// `sources` が**複数の FS にまたがる**場合（横断集約一覧からの削除, #1757）、逆操作の
    /// 戻し先 FS も再削除先 FS も 1 つに定まらないので `PendingDelete::fs` に `None` が載り、
    /// その削除は `Opaque` として記録される（[`PendingDelete::from_sources`]）。
    ///
    /// 恒久削除のタグ追従（#1319）のキーは `tag_keys`（境界形へ落とす前に
    /// `TagController::transfer_tag_keys` で確定した表, #2069）。`permanent = true` で呼ぶ経路を
    /// 足すなら、対象を集めた側でキーも集めて渡すこと。
    ///
    /// `virtual_trash` は、ごみ箱の無い保存先の項目を仮想ごみ箱（#1434）へ退避させるか。真に
    /// するのは利用者が削除として選んだ経路だけ——外部への移動の出所削除
    /// （[`Self::submit_virtual_move_delete`]）は中身を運び終えているので、退避すると転送量が
    /// 倍になり、上限で移動が「コピーだけ」に終わる。
    ///
    /// [`PendingDelete::from_sources`]:
    ///     crate::presentation::windows::window_state::undo_controller::PendingDelete::from_sources
    pub(in crate::presentation::windows::window_state) fn submit_delete(
        state: &mut WindowState,
        sources: Vec<TransferSource>,
        tag_keys: TagSourceKeys,
        window: HWND,
        permanent: bool,
        virtual_trash: bool,
    ) {
        // 対象の要約（#2018）。動詞ごとの合流点はここ 1 か所——恒久削除・ごみ箱送りの
        // どちらも、ツリー由来の仮想 move の出所削除（`submit_virtual_move_delete`）も、
        // ここへ合流する。
        if let Some(label) = state.ui.current_op_label.as_mut() {
            let names: Vec<String> = sources.iter().map(|s| s.name.clone()).collect();
            label.target = Some(summarize_targets(&names, None));
        }
        // 対象 FS も paths/names も、**ジョブへ渡すのと同じ項目列**から導く（#1757）。
        let pending =
            crate::presentation::windows::window_state::undo_controller::PendingDelete::from_sources(
                &sources,
            );
        // 恒久削除（#862）はごみ箱内パスが生まれず復元できないため文脈を登録しない。完了時に
        // `Opaque` として積まれる（#1758）ので、履歴を飛び越えられることは無い。
        let ctx = (!permanent).then(|| JobHistoryContext::ForwardDelete(pending));
        // タグ追従（#1319）は**恒久削除だけ**。ごみ箱送りは「退避」で、Undo でも Explorer から
        // でも復元されうるので、付与を残しておくのが正しい。
        let follow = permanent
            .then(|| Self::permanent_delete_tag_follow(state, &tag_keys))
            .flatten();
        let job_id = Self::with_job_manager_history(state, ctx, |jm| {
            if permanent {
                jm.request_delete_items_permanently(sources, Some(window.into()))
            } else if virtual_trash {
                // 利用者が選んだ削除だけが仮想ごみ箱（#1434）を使う。方針は今の設定。
                jm.request_delete_items_to_virtual_trash(
                    sources,
                    Some(window.into()),
                    jm.virtual_trash(),
                )
            } else {
                jm.request_delete_items(sources, Some(window.into()))
            }
        });
        if let (Some(id), Some(plan)) = (job_id, follow) {
            UndoController::register_tag_follow(state, id, plan);
        }
    }

    /// 恒久削除のタグ追従計画（#1319）。タグが 1 件も付いていなければ組まない。
    ///
    /// 消すのは対象**とその配下**の付与（`TagFollowPlan::Forget` が接頭辞で拾う）。適用は
    /// **実際に消えた項目だけ**——部分失敗で残ったファイルのタグまで落とすと、実体は在るのに
    /// タグだけ黙って消える。
    ///
    /// 突き合わせの材料は [`TransferUndoInfo::deleted_paths`]（#1764）。#1757 の
    /// [`TransferUndoInfo::changed_any`] は「**何かは**消えた」までしか言わないので判定材料に
    /// ならず、以前はジョブ全体の成功を条件にしていた——それだと部分失敗で**消えた側のタグが
    /// 残り**、[掃除](super::super::TagController::handle_sweep_missing)へ回すしかなかった。
    ///
    /// [`TransferUndoInfo::changed_any`]:
    ///     crate::application::job_manager::TransferUndoInfo::changed_any
    /// [`TransferUndoInfo::deleted_paths`]:
    ///     crate::application::job_manager::TransferUndoInfo::deleted_paths
    ///
    /// キーは投入側が境界形へ落とす前に確定した表（`selection_transfer_sources_with_tag_keys`）。
    /// 横断集約一覧（`tag://{id}`）の接続型 FS / フラット ID の行は境界パスから戻せない（#2069）。
    fn permanent_delete_tag_follow(
        state: &WindowState,
        tag_keys: &TagSourceKeys,
    ) -> Option<crate::application::tag_follow::TagFollowPlan> {
        let store = state.ui.tags.store()?;
        if store.is_empty() {
            return None;
        }
        Some(crate::application::tag_follow::TagFollowPlan::Forget {
            sources: tag_keys.clone(),
        })
    }

    pub(super) fn get_selected_paths(state: &WindowState) -> Vec<PathBuf> {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                if let Some(path) = TreeController::get_tree_selected_path(state) {
                    vec![path]
                } else {
                    vec![]
                }
            }
            FocusedPane::ListView => state.ui.pane_manager.panes
                [state.ui.pane_manager.active_pane_index()]
            .get_selected_paths(),
        }
    }

    /// 選択中アイテムの (path, 表示名) ペアを返す。表示名はパス由来ではなく実名
    /// (`FileItem.name` / ツリーノードのテキスト) を保持するため、`gdrive://{id}` のように
    /// パスと表示名が一致しない FS でも確認ダイアログ等に実名を表示できる。
    ///
    /// **ツリー側のパスは表示・ログ用のロッシー形**（接続型では正規 URL、フラット ID の
    /// クラウドでは裸の ID）。FS 操作の対象にするなら [`Self::selection_operation_target`]
    /// を使うこと（#1545。圧縮も #2086 で揃えた）。**この形を `VirtualPath::from_string` で
    /// 復元してはいけない**——往復するのは `Physical` と正規 URL を返す FS だけで、
    /// Google Drive / Box は戻らない
    /// （#1880）。パスとして意味を要するなら
    /// [`TreeController::get_tree_selected_vpath_with_name`] でノードの `VirtualPath` を直に取る。
    pub(super) fn get_selected_items(state: &WindowState) -> Vec<(PathBuf, String)> {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                if let Some(item) = TreeController::get_tree_selected_path_with_name(state) {
                    vec![item]
                } else {
                    vec![]
                }
            }
            FocusedPane::ListView => state.ui.pane_manager.panes
                [state.ui.pane_manager.active_pane_index()]
            .get_selected_items(),
        }
    }

    /// FS 操作の**対象**と、その対象を持つ**FS** を一組で返す（#1545）。
    ///
    /// 対象を決めた側が FS も決める。以前は対象だけが `last_focused_pane` で切り替わり、FS は
    /// 無条件でアクティブペインのカレントだったため、ツリーがアクティブペインと別の場所を
    /// 指していると「ローカルのパスをクラウド FS へ」「クラウドの生 ID をローカル FS へ」と
    /// いう組み合わせで投入されていた。後者はローカルでは**相対パス**になり、削除は
    /// `SHCreateItemFromParsingName` の失敗が握り潰されて無音で何も起きず、転送は
    /// `create_dir_all` がプロセスのカレント配下に実ディレクトリを作る。
    ///
    /// 返すパスは**FS 境界形**。ツリーのノードから FS を引き当てても、渡すパスが
    /// `to_path_buf()`（接続型では正規 URL）のままでは #870 の取り違えに化けるため、
    /// FS とパス形は必ず一緒に決める。
    ///
    /// FS の解決に失敗した（スキームに対応する provider が無い／アーカイブを開けない等）
    /// ときは `None`。`Navigator::resolve_fs` が `&mut` を要するので `&mut WindowState` を取る。
    ///
    /// 横断集約一覧の行は別 FS の実体を指すので、圧縮・改名は呼び出し側で行ごとに解決する
    /// （[`Self::cross_fs_listing_compress_target`] #2106 / [`Self::cross_fs_listing_rename_target`]
    /// #2114）。
    fn selection_operation_target(state: &mut WindowState) -> Option<SelectionTarget> {
        let items = Self::selection_operation_items(state);
        let fs = match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                let vpath = TreeController::get_tree_selected_vpath(state)?;
                Self::resolve_node_fs(state, &vpath)?
            }
            FocusedPane::ListView => state.ui.pane_manager.panes
                [state.ui.pane_manager.active_pane_index()]
            .get_current_fs(),
        };
        Some((items, fs))
    }

    /// FS 操作の**対象**だけを返す（FS 境界形のパスと表示名）。
    ///
    /// [`Self::get_selected_items`] との違いはツリー側のパス形だけで、こちらは FS へ渡せる形
    /// （#1545 / #963）。FS は必ず [`Self::selection_operation_target`] か
    /// [`Self::transfer_source_fs`] と対で決めること——単独で使うと本 Issue の不整合が戻る。
    pub(super) fn selection_operation_items(state: &WindowState) -> Vec<(PathBuf, String)> {
        Self::selection_operation_entries(state)
            .into_iter()
            .map(|(path, name, _, _)| (path, name))
            .collect()
    }

    /// [`Self::selection_operation_items`] に**一覧が載せた所在**を添えて返す（#1645）。
    ///
    /// 3 つめは [`FileItem::relative_dir`](crate::domain::FileItem::relative_dir)——再帰列挙の
    /// 起点から見た、その項目の所在フォルダー（#1303）。階層再現コピーだけが読む。
    ///
    /// **対象の決め方はここ 1 か所**。所在を要る側と要らない側で別々に選択を辿ると、`..` の
    /// 除外やフォーカス行へのフォールバックのような規則が 2 か所に散り、片方を直したときに
    /// もう片方が取り残される（#1753 と同じ型）。
    ///
    /// ツリーのノードには所在が無い（`None`）。ツリーの選択は 1 件でありその場所そのものなので、
    /// 宛先の下に切るサブフォルダーは存在しない。
    fn selection_operation_entries(state: &WindowState) -> Vec<SelectionEntry> {
        match state.ui.layout_state.last_focused_pane {
            // ツリーのノードは常にフォルダー（#1984）。
            FocusedPane::TreeView => TreeController::get_tree_selected_boundary_item(state)
                .into_iter()
                .map(|(path, name)| (path, name, None, true))
                .collect(),
            FocusedPane::ListView => Self::pane_selection_entries(state),
        }
    }

    /// アクティブペインの一覧の選択を項目列にする（フォーカスの所在を見ない）。
    ///
    /// [`Self::selection_operation_entries`] の一覧側の枝を切り出したもの。ツリーを見ない
    /// 経路（書庫の中からの取り出し, #1364）が同じ導出を書き写さずに済むようにしてある——
    /// 2 か所に書くと、一覧が載せる材料が増えたときに片方だけ取り残される。
    fn pane_selection_entries(state: &WindowState) -> Vec<SelectionEntry> {
        state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
            .get_selected_file_items()
            .into_iter()
            .map(|item| {
                // `is_dir()` は `path` / `name` を move する前に評価する（#1984）。
                let is_dir = item.is_dir();
                (item.path, item.name, item.relative_dir, is_dir)
            })
            .collect()
    }

    /// `VirtualPath` から、その場所を持つ FS を解決する（#1545）。**アクティブペイン**で解決する。
    ///
    /// [`Self::commit_inline_rename_tree`]（#1050）が持っていた解決をヘルパーへ出したもの。
    /// ルーターはパスのスキームで FS を選ぶので、アクティブペインがどこを開いていても結果は
    /// 変わらない（アーカイブだけは開いている実体の再利用判定に現在地を使う）。
    ///
    /// 使うのはツリーのノードに限らない——**アクティブペインのカレント FS で代用できない
    /// 場所**を対象にするときは常にこちら。一覧の行を宛先にする貼り付け（#1501）も、
    /// 横断集約一覧（`pinned://` / `tag://{id}`）の行が別 FS の実体を指すため同じ扱いになる。
    ///
    /// 通知元ペインが必ずしもアクティブペインとは限らない呼び出し側（[`Self::commit_inline_rename`]、
    /// #2114）は、こちらではなく [`Self::resolve_fs_in_pane`] を直接使うこと。
    fn resolve_node_fs(
        state: &mut WindowState,
        vpath: &VirtualPath,
    ) -> Option<std::sync::Arc<dyn crate::domain::FileSystem>> {
        let active_idx = state.ui.pane_manager.active_pane_index();
        Self::resolve_fs_in_pane(state, active_idx, vpath)
    }

    /// `VirtualPath` から、その場所を持つ FS を**指定ペインの navigator**で解決する（#1545 / #2114）。
    ///
    /// [`Self::resolve_node_fs`] の本体（元は `active_pane_index()` に固定していた）をここへ
    /// 出したもの。通知元ペイン（`pane_index`）がアクティブペインと限らない
    /// [`Self::commit_inline_rename`] のように、解決に使う navigator を呼び出し側が選べる必要がある。
    fn resolve_fs_in_pane(
        state: &mut WindowState,
        pane_index: usize,
        vpath: &VirtualPath,
    ) -> Option<std::sync::Arc<dyn crate::domain::FileSystem>> {
        match state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .navigator
            .resolve_fs(vpath)
        {
            Ok(fs) => Some(fs),
            Err(e) => {
                log::error!("Failed to resolve filesystem for tree node: {}", e);
                None
            }
        }
    }

    /// 新規フォルダーを作る（`K` / `IDM_DIR_NEW`）。
    ///
    /// ダイアログは投函して開く（#1942）。ここで開くと `run_modal_loop` の中へ
    /// `&mut WindowState` を持ち込むことになる。
    pub fn handle_create_dir(window: HWND) {
        Self::post_modal(window, ModalDialogKind::CreateDir { prefer_move: false });
    }

    /// 新規フォルダーを作り、選択項目をその中へまとめて移動する
    /// （`IDM_DIR_NEW_WITH_SELECTION`, #1412）。
    ///
    /// 開くダイアログは `K` と同じで、「選択項目をこのフォルダーへ移動する」に最初から
    /// チェックが入っている点だけが違う。ダイアログ側の Shift+Enter と結末は同じ——
    /// 修飾キーに隠れない入口をメニューとパレットへ出すためのもの（Dolphin #1340 の提案）。
    pub fn handle_create_dir_with_selection(window: HWND) {
        Self::post_modal(window, ModalDialogKind::CreateDir { prefer_move: true });
    }

    /// 新規フォルダー作成の**開く前**（区間 1）。ダイアログの材料を値で揃える。
    ///
    /// 読み取り専用の場所（アーカイブ等）や検索結果などの合成ビューには作れない
    /// （#1328 / #2256）。メニュー・パレットは `needs_writable_real_dest` でグレーになるが、
    /// `[keybindings]` のキーはそこを通らない。
    fn create_dir_request(state: &mut WindowState, prefer_move: bool) -> Option<CreateDirRequest> {
        let ctx = OperationContext::from_state(state);
        let active_idx = state.ui.pane_manager.active_pane_index();
        if !Self::real_dest_or_warn(state, active_idx, &ctx.active_fs) {
            return None;
        }
        let current = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .clone();
        // チェックボックスを出すかは**安い判定だけ**で決める（#1412）。項目ごとの FS 解決は
        // ルーターを通す（未サインインのクラウドなら確認、アーカイブなら実体を開く）ので、
        // 素の作成のたびに起こしてよいものではない。実際の解決はダイアログの後。
        let offer_move = Self::can_offer_move_into_new_dir(state);
        // 「作成後にこのフォルダーを開く」の初期値は前回の選択（#1483）。設定の読み書きは
        // UI スレッドから行う規約（展開の `last_extract_skip_single_root` と同じ作法）。
        let entered_last_time = state
            .services
            .config_repository
            .as_ref()
            .is_some_and(|repo| repo.load().last_create_dir_enter_created());
        Some(CreateDirRequest {
            ctx,
            active_idx,
            current,
            offer_move,
            prefer_move,
            entered_last_time,
        })
    }

    /// 一括フォルダー作成（#1365）を投入する。`parent` は作成先の**親**の FS 境界パス、
    /// `entries` の各項目は親からのセグメント列（`parse_bulk_dir_input` の結果）。
    ///
    /// 履歴（`ForwardCreateDirs`）と結果の受け皿（`pending_create_dirs`）を同じ `JobId` で
    /// 登録する。結果は完了通知の受信時に `handle_file_op_complete` がトーストへ変える。
    pub(crate) fn submit_create_dirs(
        state: &mut WindowState,
        window: HWND,
        parent: PathBuf,
        entries: Vec<Vec<String>>,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) -> Option<crate::application::job_manager::JobId> {
        let outcome = std::sync::Arc::new(std::sync::Mutex::new(
            crate::application::job_manager::CreateDirsOutcome::default(),
        ));
        let targets: Vec<String> = entries.iter().map(|e| e.join("\\")).collect();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-create-dir"))
                .with_target(summarize_targets(&targets, None)),
        );
        let pending =
            crate::presentation::windows::window_state::undo_controller::PendingCreateDirs {
                fs: active_fs.clone(),
                parent: parent.clone(),
                entries: entries.clone(),
            };
        let outcome_for_job = outcome.clone();
        let job_id = Self::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardCreateDirs(pending)),
            |jm| {
                jm.request_create_dirs(
                    parent,
                    entries,
                    active_fs,
                    Some(window.into()),
                    outcome_for_job,
                )
            },
        );
        if let Some(id) = job_id {
            state.ui.pending_create_dirs.insert(id, outcome);
        }
        job_id
    }

    /// 一括作成の入力（#1365）を解釈できなかった理由をトーストの文言にする。
    fn bulk_dir_input_error_message(e: &crate::domain::bulk_dir_spec::BulkDirInputError) -> String {
        use crate::domain::bulk_dir_spec::BulkDirInputError;
        match e {
            BulkDirInputError::Empty => crate::fl!("toast-create-dirs-empty"),
            BulkDirInputError::AbsolutePath(item) | BulkDirInputError::InvalidSegment(item) => {
                crate::fl!("toast-create-dirs-invalid", item = item.as_str())
            }
        }
    }

    /// 新規フォルダー作成の本体（[`ModalDialogKind::CreateDir`] の配送先, #1942）。
    ///
    /// 借用を「開く前 / モーダル中 / 閉じた後」の 3 区間へ割る（`popup_host` と同じ形）。
    /// **投函に載せるのは `prefer_move` だけ**——作る場所はアクティブペインのカレントで
    /// `WindowState` から取り直せる。移動の材料（選択）はもともと**ダイアログの後**に
    /// 揃える設計（[`Self::plan_move_into_new_dir`] のコメント）なので、押した時点で値に
    /// して連れていく必要も無い。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn open_create_dir(window: HWND, prefer_move: bool) {
        // --- 1. 開く前: 必要な値を取り出して借用を閉じる ---
        let Some(request) = (unsafe { popup_host::state_of(window) })
            .and_then(|state| Self::create_dir_request(state, prefer_move))
        else {
            return;
        };
        let CreateDirRequest {
            ctx,
            active_idx,
            current,
            offer_move,
            prefer_move,
            entered_last_time,
        } = request;
        let OperationContext {
            active_fs,
            history,
            font,
            history_manager,
            dialog_service,
            registered_folder_manager,
        } = ctx;

        // --- 2. モーダル中: `WindowState` の借用はゼロ ---
        let outcome = dialog_service
            .show_create_dir_dialog(
                window,
                &crate::fl!("toolbar-mkdir"),
                history,
                font,
                history_manager,
                registered_folder_manager,
                offer_move,
                prefer_move && offer_move,
                entered_last_time,
            )
            .unwrap_or_else(|e| {
                log::error!("show_create_dir_dialog failed: {}", e);
                None
            });

        // --- 3. 閉じた後: 取り直してから続きをやる ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some((new_name, move_selection, enter_created)) = outcome else {
            LayoutController::restore_focus(state);
            return;
        };

        // 次回の初期値として記憶する（#1483）。変わったときだけ書くのは、`K` を押すたびに
        // 設定ファイルを書き換えないため（展開と同じ）。
        if enter_created != entered_last_time
            && let Some(repo) = state.services.config_repository.as_ref()
        {
            let mut config = repo.load();
            config.last_create_dir_enter_created = Some(enter_created);
            if let Err(e) = repo.save(&config) {
                log::warn!("新規フォルダー作成オプションの保存に失敗: {e}");
            }
        }

        // 一括作成（#1365）の振り分け。区切り（`|`・改行・`\`・`/`）を含まない入力は解釈せず
        // 従来の単一作成へ渡す——作れる名前の判定は FS に任せてきた（クラウドは `?` 等を許す）ので、
        // 区切りの無い名前へ新しい検査を掛けると、作れていた名前を弾く退行になる。
        //
        // 区切りを含む入力は、**階層の無い 1 項目に畳めたとき以外**すべて一括作成のジョブで作る。
        // 1 項目の階層（`a\b\c`）も従来の単一作成へは回さない——`CreateDirJob` は名前を分割せず
        // FS へそのまま渡すので、`\` を名前に許す Google Drive では `a\b` という 1 つのフォルダーが
        // でき、SFTP 等は親が無くて失敗する。一括作成のジョブは段ごとに作る。
        let (new_name, bulk) = if new_name.contains(['|', '\n', '\r', '\\', '/']) {
            let entries = match crate::domain::bulk_dir_spec::parse_bulk_dir_input(&new_name) {
                Ok(entries) => entries,
                Err(e) => {
                    Self::warn_and_restore(state, Self::bulk_dir_input_error_message(&e));
                    return;
                }
            };
            if crate::domain::bulk_dir_spec::is_single_plain(&entries) {
                (entries[0][0].clone(), None)
            } else if entries.len() > 1 && move_selection {
                // 移動先が 1 つに決まらない。何も作らずに断る（作ってから移動だけ落とすと、
                // 利用者がまとめたかった選択が散らばったまま、作成だけが起きる）。
                Self::warn_and_restore(state, crate::fl!("toast-create-dirs-move-needs-single"));
                return;
            } else {
                // 1 項目なら移動・進入の宛先は結果が運ぶ各段の実パス（`CreateDirsOutcome::chain`）。
                // 控えに載せる名前は表示と門番の合成パス用で、階層を `\` でつないだもの。
                (entries[0].join("\\"), Some(entries))
            }
        } else {
            (new_name, None)
        };
        // 複数作成では進入しない（どれへ入るかが決まらない）。設定の記憶は上で済んでいる。
        let enter_created = enter_created && bulk.as_ref().is_none_or(|e| e.len() == 1);

        // 移動の材料はここで揃える。**作成は必ず行う**——材料が揃わなくてもフォルダーを
        // 作らずに戻ると、利用者が打った名前ごと捨てることになる（部分失敗を自動で巻き戻さない
        // 既存方針, #543 / #544 と同じ）。揃わない理由はトーストで知らせる。
        let pending = move_selection
            .then(|| Self::plan_move_into_new_dir(state, &current, &new_name))
            .flatten();

        // FS へ渡すのは「FS 境界のパス」（#778 の `fs_boundary_path`）。`to_path_buf()` は
        // 接続型（sftp/ftp/webdav）で**正規 URL**を返すため、そのまま渡すと
        // `MKCOL /webdav://user@host:port/new` のような不正パスになり 409 で失敗する。
        // URL/ID ベースのクラウドに対しては `fs_boundary_path()` が `to_path_buf()` へ
        // 委譲するので、挙動は変わらない。
        let current_path = current.fs_boundary_path();
        let job_id = match bulk {
            Some(entries) => {
                Self::submit_create_dirs(state, window, current_path, entries, active_fs)
            }
            None => {
                let record = Self::create_dir_record(active_fs.clone(), &current_path, &new_name);
                let (parent, name) = (current_path.clone(), new_name.clone());
                state.ui.current_op_label = Some(
                    OpLabel::new(crate::fl!("progress-operation-create-dir"))
                        .with_target(summarize_targets(std::slice::from_ref(&new_name), None)),
                );
                Self::with_job_manager_history(
                    state,
                    Some(JobHistoryContext::Forward(record)),
                    |fs| fs.request_create_dir(parent, name, active_fs, Some(window.into())),
                )
            }
        };
        if let (Some(job_id), Some(pending)) = (job_id, pending) {
            state.ui.pending_move_into_new_dir.insert(job_id, pending);
        }
        // 進入は移動と違って**材料を揃える必要が無い**（門番も要らない——作ったばかりの
        // フォルダーは必ず開ける）。控えるのは「どのペインの、どこに作ったか」だけで、
        // 実際の遷移先は完了通知が運ぶ実パスから組み立てる（#1483）。
        if let (Some(job_id), true) = (job_id, enter_created) {
            state.ui.pending_enter_created_dir.insert(
                job_id,
                PendingEnterCreatedDir {
                    pane_index: active_idx,
                    parent: current,
                    name: new_name,
                },
            );
        }
        LayoutController::restore_focus(state);
    }

    /// 作成したフォルダーをそのまま開く（#1483）。
    ///
    /// 開くのは**完了通知が運ぶ実際に作られた場所**。合成した `{親}/{名前}` を使わないのは
    /// [`move_into_created_dir`](Self::move_into_created_dir) と同じ理由で、ローカルでは
    /// 正規化前のパス、id ベースのクラウド（Google Drive / Box）では存在しない id になるため。
    ///
    /// **そのペインのアクティブタブが作成先にまだ居るときだけ開く。** 作成はジョブなので、
    /// クラウドでは完了までに数百 ms〜数秒かかる。その間にフォルダーを移ったりタブを切り替えたり
    /// していたら、`K` を押した覚えのないタブを別のフォルダーへ飛ばすことになる。見るのは
    /// **場所であってタブの同一性ではない**ので、同じ場所を開く別のタブへ切り替えていた場合は
    /// そちらが開く。
    pub(super) fn enter_created_dir(
        state: &mut WindowState,
        window: HWND,
        pending: PendingEnterCreatedDir,
        created: Option<Vec<PathBuf>>,
    ) {
        let Some(created) = created.filter(|c| !c.is_empty()) else {
            // 作成は成功したのに実パスが載っていない。合成パスで代用すると id ベースの
            // クラウドで存在しない場所を開きにいくので、進入はしない。
            log::error!("作成は成功したが生成物のパスが完了通知に無い（進入を中止）");
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(pending.pane_index) else {
            return;
        };
        if pane.get_current_path().to_canonical_url() != pending.parent.to_canonical_url() {
            // 作成を投入した後にフォルダーかタブが動いた。黙って留まる——「進入しなかった」
            // ことは画面がそのままであることで伝わるので、トーストは出さない。
            return;
        }
        let target = created_dir_location(&pending.parent, &created, &pending.name);
        NavigationController::navigate_to_path(state, window, pending.pane_index, target, None);
    }

    /// 「選択項目をこのフォルダーへ移動する」を提示してよいか（#1412）。
    ///
    /// **一覧にフォーカスがあり、選択が空でないとき**だけ。ツリーを外すのは、ツリーの選択が
    /// 「その場所そのもの」だから——カレントの直下に作ったフォルダーへ、そのカレント自身
    /// （やその祖先）を入れる形になりうる。1 件の場所を動かしたいなら移動コマンドの仕事で、
    /// 「散らばった選択をまとめる」というこの機能の意味からも外れる。
    ///
    /// ここでは FS を引かない（[`Self::create_dir`] のコメント参照）。
    pub(super) fn can_offer_move_into_new_dir(state: &WindowState) -> bool {
        state.ui.layout_state.last_focused_pane == FocusedPane::ListView
            && !Self::selection_operation_items(state).is_empty()
    }

    /// 作成に続けて投入する move の材料を組む（#1412）。組めなければトーストを出して `None`。
    ///
    /// 門番は [`evaluate_drop`] へ寄せる——自己 / 子孫・冗長・出所や宛先の読み取り専用は
    /// D&D と同じ規則で判定されるべきで、ここで書き直すと 2 か所に割れる（#1753 の型）。
    /// 宛先そのものはまだ存在しないので、**判定にはこれから作る場所の合成パス**を使う。
    /// 実際に転送へ渡す宛先は完了通知が運ぶ実パスから組み直す（[`PendingMoveIntoNewDir`]）。
    ///
    /// **合成パスが実物と一致しない FS では、パスの包含で見る判定（自己 / 子孫・冗長）だけが
    /// 近似になる**——id ベースのクラウド（Google Drive / Box）の `join` は新しい id を知らず
    /// フォルダー名を積むため。近似が外れる向きは「通してしまう」側で、その先はジョブが実 id で
    /// 正しく扱う。読み取り専用の判定は FS そのものを見るのでここでも厳密。
    fn plan_move_into_new_dir(
        state: &mut WindowState,
        parent: &VirtualPath,
        name: &str,
    ) -> Option<PendingMoveIntoNewDir> {
        // ルート（ドライブ / クラウドサービスのルート）は転送元にできない（#1164）。
        if Self::selection_contains_root(state) {
            Self::warn_and_restore(state, crate::fl!("toast-move-into-new-folder-failed"));
            return None;
        }
        // 同期フォルダーのルートは動かせない（#2440）。今の UI からは到達しない防御——提示は一覧
        // フォーカスに限られ（`can_offer_move_into_new_dir`）、`sync://` 一覧ではカレントが読み取り
        // 専用で作成自体が断られる。提示条件や作成先の規則が変わっても同期ルートを動かさないために置く。
        if Self::synced_root_selection(state) {
            Self::warn_and_restore(state, crate::fl!("toast-synced-root-not-movable"));
            return None;
        }
        // 解決失敗（#2115）はここでは合流点を通さない——この入口は専用トースト
        // `toast-move-into-new-folder-failed` を既に持ち、理由を問わず同じ案内でよい。
        let sources =
            Self::selection_transfer_sources_with_tag_keys(state, TransferPlacement::Flat)
                .ok()
                .filter(|(s, _)| !s.is_empty());
        let Some((sources, tag_keys)) = sources else {
            // 出所 FS を引けなかった（サインアウト・接続断 #1545 / 合成一覧 #1644）か、
            // 提示した後に選択が消えた。どちらも同じ案内で正しい。
            Self::warn_and_restore(state, crate::fl!("toast-move-into-new-folder-failed"));
            return None;
        };
        let dest_fs =
            state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()].get_current_fs();
        // 配下を持たない場所（不透明な共有リンク、#1808）には、そもそもフォルダーを作れない
        // ＝宛先の合成パスも組めない。ここで落とさないと `join` の結果が「別の共有 URL」に
        // なり、門番が**まったく別の場所**を見て可否を決めることになる。
        let Some(planned) = parent.join(name) else {
            Self::warn_and_restore(state, crate::fl!("toast-move-into-new-folder-failed"));
            return None;
        };
        if evaluate_drop(
            true,
            &sources,
            &planned.fs_boundary_path(),
            dest_fs.as_ref(),
        ) != DropEligibility::Eligible
        {
            Self::warn_and_restore(state, crate::fl!("toast-move-into-new-folder-failed"));
            return None;
        }
        Some(PendingMoveIntoNewDir {
            sources,
            parent: parent.clone(),
            name: name.to_string(),
            dest_fs,
            undo_src_dir: Self::selection_src_parent(state),
            tag_keys,
        })
    }

    /// 作成が終わったフォルダーへ、控えておいた選択項目を移動する（#1412）。
    ///
    /// `created` は完了通知が運ぶ**実際に作られた場所**（FS 境界形。各段の実パスの列で、末尾が
    /// 作ったフォルダー——[`created_dir_location`] 参照）。合成した
    /// `{親}/{名前}` を使わないのは [`WritableFileSystem::create_dir`] の規約どおり——
    /// ローカルでは正規化後のパス、id ベースのクラウドでは新しく振られた id で、どちらも
    /// 投入時には分からない。
    ///
    /// [`WritableFileSystem::create_dir`]: crate::domain::file_system::WritableFileSystem::create_dir
    pub(super) fn move_into_created_dir(
        state: &mut WindowState,
        window: HWND,
        pending: PendingMoveIntoNewDir,
        created: Option<Vec<PathBuf>>,
    ) {
        let Some(created) = created.filter(|c| !c.is_empty()) else {
            // 作成は成功したのに実パスが載っていない。合成パスで代用すると id ベースの
            // クラウドで別の場所（存在しない id）へ投げるので、移動はしない。
            log::error!("作成は成功したが生成物のパスが完了通知に無い（移動を中止）");
            Self::warn_and_restore(state, crate::fl!("toast-move-into-new-folder-failed"));
            return;
        };
        let dest = created_dir_location(&pending.parent, &created, &pending.name);
        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("progress-operation-move")));
        Self::submit_transfer(
            state,
            true,
            pending.sources,
            dest,
            pending.dest_fs,
            window,
            pending.undo_src_dir,
            pending.tag_keys,
            PasteFollowUp::default(),
        );
    }

    /// 新規フォルダー作成の Undo レコードを組み立てる（#1086）。
    ///
    /// `dir` は FS 境界のディレクトリパス。ここで `dir.join(name)` を使うと、URL / サーバー
    /// 絶対パス / ID チェーンにも Windows の `\` が挿さる（[`join_child`] の規約 #1079）。
    /// 危ういのは **`\` 入りのパスが `OperationRecord::Create.created` として記録され、後続
    /// 操作の入力になる側**で、`graph_api_utils::encode_item_path_for_api` は `/` でしか
    /// 分割しないため `\` を含むセグメントは `%5C` になり、Graph はその名前の項目を
    /// 見つけられない。
    ///
    /// ただし**その後続操作は現状クラウドでは起きない**（#1086 の実機検証）。`created` を使う
    /// のは Undo / Redo だけで、`OperationRecord::Create` の `is_undoable()` は
    /// `fs.as_shell_actionable().is_some()`（ローカル / シェル FS 限定）なので、クラウドでは
    /// 「直前の操作は取り消せません」で止まる。ここを直す理由は実害の除去ではなく、FS 境界の
    /// パス規約（#963 / #970 / #1079）を組み立て側で守り切ること——`\` を吸収しない FS が
    /// 増えたときや、クラウドの Undo を可能にしたときに黙って壊れないようにするため。
    ///
    /// **ジョブへ渡るのはこの合成パスではなく `(親, 名前)` の対**（#1855）。ここが組むのは
    /// あくまで履歴に載る生成物の綴りで、実際に作られた場所は完了通知が運ぶ実パス。
    fn create_dir_record(
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        dir: &std::path::Path,
        name: &str,
    ) -> OperationRecord {
        OperationRecord::Create {
            fs,
            created: join_child(dir, name),
            name: name.to_string(),
            kind: CreateKind::Dir {
                parent: dir.to_path_buf(),
            },
        }
    }

    /// カレントフォルダーへ空ファイル（`New File`）を作る（`N` / `IDM_FILE_NEW`）。
    ///
    /// **一意名の解決はここで行わない**（#1079）。判定は `exists` / `resolve_existing` の
    /// 呼び出しで、クラウド FS では `block_on_async` の同期 HTTP になる。SharePoint は
    /// site/drive 解決込みで 1 回の判定が複数往復し、同名が増えるほどループするため、UI
    /// スレッドで回すとジョブ投入前に数百 ms〜数秒固まっていた。解決はジョブ（ワーカー
    /// スレッド）へ委ね、ここは基底名を渡して投入するだけにする。
    ///
    /// #541 の「Undo が生成物を特定できる」は、`ForwardCreateFile` 文脈を登録しておき、
    /// 完了通知が運ぶ**実際に作られたパス**でレコードを確定することで満たす（copy/move #560・
    /// delete #563・一括リネーム #935 と同じ形）。
    pub fn handle_create_file(state: &mut WindowState, active_idx: usize, window: HWND) {
        use crate::application::unique_name::NEW_FILE_BASE_NAME;

        let pane = &state.ui.pane_manager.panes[active_idx];
        // FS 境界のパスを渡す（接続型で正規 URL になるのを避ける。`handle_create_dir` 参照）。
        let current_path = pane.get_current_path().fs_boundary_path();
        let active_fs = pane.get_current_fs();
        // 読み取り専用の場所や検索結果などの合成ビューには作れない
        // （#1328 / #2256。`handle_create_dir` と同じ理由）。
        if !Self::real_dest_or_warn(state, active_idx, &active_fs) {
            return;
        }
        let pending = PendingCreateFile {
            fs: active_fs.clone(),
            parent: current_path.clone(),
            base_name: NEW_FILE_BASE_NAME.to_string(),
        };
        // 対象名は投入後にジョブが採番する（衝突を避けて `(2)` 等へ送る）ので、ここでは
        // 動詞だけ立てる。
        state.ui.current_op_label =
            Some(OpLabel::new(crate::fl!("progress-operation-create-file")));
        Self::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardCreateFile(pending)),
            |fs| {
                fs.request_create_file(
                    current_path,
                    NEW_FILE_BASE_NAME.to_string(),
                    active_fs,
                    Some(window.into()),
                )
            },
        );
    }

    /// シェルの「新規作成」テンプレートからカレントフォルダーへファイルを作る（#884）。
    ///
    /// `menu_index` は [`shell_new::templates`](crate::infrastructure::shell_new::templates) に
    /// おける位置（サブメニューは同じ並びの先頭 n 件を載せるので、メニュー上の位置と一致する）。
    /// 生成名は Explorer 準拠で、衝突時は `(2)`, `(3)` … と送る（[`Self::unique_template_name`]）。
    ///
    /// テンプレートの実体はローカルのファイルシステムへ直接書くため、カレントがローカルの物理
    /// フォルダーでなければ作れない。非ローカルではメニューにテンプレートを並べないが、メニューを
    /// 開いたあとにペインが変わることもあるのでここでも判定する（`.lnk` 作成 #882 と同じ扱い）。
    pub fn handle_create_from_template(state: &mut WindowState, menu_index: usize) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let active_idx = state.ui.pane_manager.active_pane_index();
        let Some(template) = crate::infrastructure::shell_new::templates()
            .get(menu_index)
            .cloned()
        else {
            return;
        };
        if !Self::local_physical_dest_ok(state, active_idx) {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!("toast-new-local-only")));
            }
            return;
        }

        let pane = &state.ui.pane_manager.panes[active_idx];
        let active_fs = pane.get_current_fs();
        let current_path = pane.get_current_path().fs_boundary_path();
        // 一意名を投入前に確定させる（生成パスを決定的にして Undo が対象を特定できるようにする。
        // #541）。テンプレート作成は直前の `local_physical_dest_ok` でローカル実体フォルダーに
        // 限定済みで、`exists` はローカルの syscall のため UI スレッドで解決してよい
        // （クラウドで同期 HTTP になる新規ファイル作成はジョブ側へ移した。#1079）。
        let name = {
            let fs = active_fs.clone();
            let parent = current_path.clone();
            Self::unique_template_name(&template, move |n| {
                crate::application::unique_name::name_exists(fs.as_ref(), &parent, n)
            })
        };
        let created = current_path.join(&name);
        let record = Self::template_create_record(
            active_fs.clone(),
            &current_path,
            &created,
            &name,
            &template,
        );
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-create-from-template"))
                .with_target(summarize_targets(std::slice::from_ref(&name), None)),
        );
        Self::with_job_manager_recorded(state, Some(record), |jm| {
            jm.request_create_from_template(template, created)
        });
        // 一覧に現れ次第その場編集へ入る（#899 経由）。Explorer の「新規作成」と同じ操作感で、
        // 生成直後に名前を打ち換えられる。
        state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .pending_inline_rename = Some(PendingInlineEdit::by_name(name));
    }

    /// テンプレート作成（#884）の Undo/Redo レコードを組み立てる。
    ///
    /// **`CreateKind::File` にしてはいけない**。あちらの Redo は空ファイルの作成なので、
    /// `.zip`（`Data`）や Office のひな形（`FileName`）が Undo → Redo で 0 バイトに化ける
    /// （PR #1067 レビュー P1）。テンプレートは値なのでそのまま記録に持てる。
    fn template_create_record(
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        parent: &std::path::Path,
        created: &std::path::Path,
        name: &str,
        template: &crate::domain::shell_new::ShellNewTemplate,
    ) -> OperationRecord {
        OperationRecord::Create {
            fs,
            created: created.to_path_buf(),
            name: name.to_string(),
            kind: CreateKind::FromTemplate {
                parent: parent.to_path_buf(),
                template: template.clone(),
            },
        }
    }

    /// テンプレートから作るファイルの一意名を決める（#884）。
    ///
    /// 基底名はレジストリの `ShellNew\ItemName`（`.zip` の「新しい圧縮された (ZIP) フォルダー」等）を
    /// 優先し、無ければ種別名から「新しい&lt;種別名&gt;」を i18n で組み立てる。連番の付け方は
    /// [`Self::unique_name_with_stem`]。
    fn unique_template_name<F>(
        template: &crate::domain::shell_new::ShellNewTemplate,
        exists: F,
    ) -> String
    where
        F: Fn(&str) -> bool,
    {
        Self::unique_name_with_stem(&Self::template_stem(template), &template.extension, exists)
    }

    /// テンプレートから作るファイルの基底名（拡張子なし）。レジストリの `ShellNew\ItemName` を
    /// 優先し、無ければ種別名から「新しい&lt;種別名&gt;」を組み立てる。ファイル一括作成（#2678）の
    /// 前置きの既定も同じ規則で決める。
    pub(crate) fn template_stem(template: &crate::domain::shell_new::ShellNewTemplate) -> String {
        template.item_name.clone().unwrap_or_else(|| {
            crate::fl!("shellnew-item-name", kind = template.display_name.clone())
        })
    }

    /// `<stem><ext>` を基底に、衝突していれば Explorer と同じく「…… (2)」「…… (3)」と
    /// **拡張子の手前**へ連番を入れる（末尾に付けると拡張子が変わって関連付けが外れる）。
    ///
    /// i18n に触れない純関数として切り出してある（[`Self::unique_template_name`] は基底名の
    /// 決め方だけを持つ）。連番規則のテストがグローバルな翻訳ローダーの初期化順に左右されない
    /// ようにするため——`fl!` はローダー未初期化だとキー文字列を返し、単体実行だけ落ちる。
    fn unique_name_with_stem<F>(stem: &str, ext: &str, exists: F) -> String
    where
        F: Fn(&str) -> bool,
    {
        let mut name = format!("{stem}{ext}");
        let mut counter = 2;
        while exists(&name) {
            name = format!("{stem} ({counter}){ext}");
            counter += 1;
        }
        name
    }

    /// 一覧が更新されたとき、保留していた行（新規作成物 #884 / `Tab` の移動先 #1453）が
    /// 現れていればその場編集を開始する。
    ///
    /// 呼ぶのは列挙完了処理（`handle_list_dir_complete`）の**末尾**だけ。一覧が動く経路は他にも
    /// あるが、そのどれで始めても直後に踏み潰されて編集が消える——実機で確認した:
    ///
    /// - ファイル監視の差分（`apply_fs_events`）は最も早く行を挿すが、続く作成ジョブ完了後の
    ///   再列挙が `set_model` でモデルごと作り直す。
    /// - その再列挙の反映直後（`apply_items_to_pane`）も早すぎる。列挙中に保留されていた監視
    ///   イベントが直後に `apply_fs_events` で適用され、差分がモデルを触って編集を畳む。
    ///
    /// 再列挙は作成ジョブの完了時（`refresh_ui_after_op`）に必ず走る。行がまだ無ければ保留値は
    /// 消費せず、次の再列挙に持ち越す（作成の完了と一覧更新の順序は保証されないため）。
    ///
    /// 監視イベントの stat が背景で走っている間も見送る (#1206)。その結果が戻ると差分がモデルを
    /// 触るので、ここで始めても踏み潰される。stat 完了側（`handle_fs_events_statted`）が差分適用の
    /// **後**に呼び直す。
    pub(in crate::presentation::windows::window_state) fn try_begin_pending_inline_rename(
        state: &mut WindowState,
        pane_index: usize,
    ) {
        use crate::presentation::windows::window_state::fs_event_stat::{self, StatKey};
        if fs_event_stat::is_in_flight(&state.ui.fs_event_stat, StatKey::List(pane_index)) {
            return;
        }
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let tab = pane.active_tab();
        let Some(pending) = tab.pending_inline_rename.clone() else {
            return;
        };
        let Some(lv) = tab.list_view.as_ref() else {
            return;
        };
        let mut found: Option<i32> = None;
        lv.for_each_item(&mut |index, _stable_id, item| {
            if found.is_none() && pending.matches(item) {
                found = Some(index as i32);
            }
        });
        let Some(index) = found else {
            return;
        };
        lv.set_selected_item(index);
        lv.ensure_visible(index);
        // カーソルを合わせるだけの保留（スマートペースト #1367）は編集を始めない。
        let started = pending.edit.then(|| {
            let rows_named_by_path = Self::is_shell_listing(pane.get_current_path());
            Self::start_inline_rename_at(lv.as_ref(), index as usize, rows_named_by_path)
        });
        // 行は見つかったので、開始できてもできなくても保留は使い切る。残すと次の再列挙で
        // 何度も編集が始まってしまう。
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            pane.active_tab_mut().pending_inline_rename = None;
        }
        // 新規作成物が一覧の末尾寄りに並ぶと `ensure_visible` の飛距離が大きい。ビューはこの
        // プログラム的スクロールを親へ通知しないため、現れた行のロール解決をここで投入する
        // （#1116）。直前の列挙完了時の seed はスクロール前の可視範囲で投入済み。
        RolesController::update_roles_viewport_for_active_tab(state, pane_index);
        if started.is_some_and(|s| s != InlineRenameStart::Started) {
            log::debug!(
                "{} のその場編集を開始できなかった（選択のみ）",
                pending.name
            );
        }
    }

    pub fn handle_delete_paths(state: &mut WindowState, window: HWND) {
        Self::handle_delete_selection(state, window, false);
    }

    /// ごみ箱を経由しない恒久削除（#862、`Shift+Delete` / `Shift+D`）。恒久削除を保証できない
    /// FS（`supports_permanent_delete` が false）では通常削除として扱う。
    pub fn handle_delete_paths_permanently(state: &mut WindowState, window: HWND) {
        Self::handle_delete_selection(state, window, true);
    }

    /// いまフォーカスのある側の**選択**を対象に削除する。
    ///
    /// 対象と FS は [`Self::selection_transfer_sources`] が**項目ごとに一組で**返す
    /// （#1545 / #1757）。以前は対象だけがフォーカスで切り替わり、FS はアクティブペインの
    /// カレント固定だったため、ツリーのノードを別 FS へ投げていた。対象 FS が常に確定するので、
    /// 読み取り専用ガード（#1328）もフォーカスに関係なく適用できる。
    ///
    /// **収集は転送と同じ 1 か所**。横断集約一覧（`tag://{id}`, #1318）の行はローカルとクラウドが
    /// 同居するので、対象は項目ごとに FS を解決しなければならない——それをここで別に書くと、
    /// `..` の除外やフォーカス行へのフォールバックの規則が 2 か所に散り、片方を直したときに
    /// もう片方が取り残される（#1753 と同じ型）。削除に宛先は無いので配置は常に
    /// [`TransferPlacement::Flat`]。
    fn handle_delete_selection(state: &mut WindowState, window: HWND, permanent: bool) {
        // ごみ箱の項目を消せるのはシェルの `delete` verb だけ（#1600）。`WritableFileSystem` の
        // 経路（下）は `ShellFileSystem` が `as_writable()` を持たないので必ず警告で返る。
        // **通常削除も恒久削除もここへ来る**——既にごみ箱にある項目をごみ箱へ送る意味は無く、
        // Explorer も「削除」1 つだけを出す。
        if Self::is_recycle_bin_list_selection(state) {
            Self::delete_recycle_bin_selection(state, window);
            return;
        }
        // ピンは**登録レコード**で、参照先のフォルダーではない（#1755）。`pinned://` 一覧の行と
        // ツリーのピンノードを消すのは、そのレコードを消すこと——実体には触らない。
        // **通常削除も恒久削除もここへ来る**（レコードに「恒久」という段階は無い）。
        if Self::unpin_selection_if_pin_record(state) {
            LayoutController::restore_focus(state);
            return;
        }
        // 選択が空なら黙って戻る。**ルート判定より前**に置くこと——空の選択に対して
        // 「ルートは削除できません」を出さないため（`handle_transfer_paths` と同じ順）。
        if Self::selection_operation_items(state).is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        // 「同期フォルダー」節直下（ツリーのノード・`sync://` 一覧の行）は同期クライアントの
        // ルートそのもの。消すとクラウド側も全削除になる（#1508 / #2440）。ピン節の
        // 「Delete＝ピン解除」に慣れた利用者が押す想定で、実階層側の同じフォルダーは従来どおり
        // （構造判定なので区別できる）。
        if Self::synced_root_selection(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-synced-root-not-deletable"),
            );
            LayoutController::restore_focus(state);
            return;
        }
        // ルート自体は削除できない（#1759）。ドライブ（`C:\`）に加え、クラウドサービスの
        // ルート（ツリーの「Dropbox」ノード等）とセクション見出しも対象。**転送（#1164）に
        // 入れた同じ門番を削除にも置く**——ここで止めないと FS へ「親のないパス」がそのまま
        // 渡り、生の API エラーになる。
        //
        // 一覧側で露見していなかったのは疑似ルート一覧（`drives://` 等）のカレント FS が
        // 読み取り専用で `writable_or_warn` が止めていたからで、**対象がルートだからでは
        // ない**（＝偶然）。横断集約一覧（`tag://{id}`）の行は項目ごとに実 FS を引くので
        // その偶然が効かず、ルートを指すキーがあれば実 FS の削除 API まで届く。
        if Self::selection_contains_root(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-root-not-deletable"),
            );
            LayoutController::restore_focus(state);
            return;
        }
        let (sources, tag_keys) =
            match Self::selection_transfer_sources_with_tag_keys(state, TransferPlacement::Flat) {
                Ok(sources_and_keys) => sources_and_keys,
                Err(failure) => {
                    Self::notify_source_resolve_failure(state, window, &failure);
                    return;
                }
            };
        Self::delete_paths_inner(state, sources, tag_keys, window, permanent);
    }

    /// 削除の対象が**ごみ箱の一覧の選択**か（#1600）。
    ///
    /// 一覧にフォーカスがあり、かつカレントがごみ箱の文脈のときだけ真。判定は
    /// [`VirtualPath::is_recycle_bin`] の 1 本に乗るので、ごみ箱の一覧とごみ箱を基点にした
    /// 検索結果（#1586）で同じ挙動になる——検索結果の行が持つのは `C:\$Recycle.Bin\…` という
    /// ローカルの物理パスで、**項目側からはごみ箱だと判別できない**（基点を見るしかない）。
    ///
    /// ツリーにフォーカスがあるときは偽にする。そのときの対象はツリーのノード（ごみ箱ノード
    /// そのもの）で、ごみ箱の中の項目ではない。通常経路へ落として実行時ガードに任せる。
    pub(super) fn is_recycle_bin_list_selection(state: &WindowState) -> bool {
        state.ui.layout_state.last_focused_pane == FocusedPane::ListView
            && state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
                .get_current_path()
                .is_recycle_bin()
    }

    /// 削除の対象が「ピンというレコード」なら解除して真を返す（#1755）。
    ///
    /// 真を返したら**実体の削除へは進ませない**。解除できた件数は見ない——既に消えている
    /// ピンを選んでいた（一覧が古い）ときに実フォルダーの削除へ落ちてはいけないので、
    /// 分岐は「対象がレコードか」だけで決める。
    ///
    /// 参照先に触れないので、読み取り専用ガードも確認ダイアログも Undo 履歴も通らない。
    /// 解除は `^`（トグル）と同じくすぐ戻せるもので、Explorer のクイックアクセスもピン外しに
    /// 確認を出さない。
    fn unpin_selection_if_pin_record(state: &mut WindowState) -> bool {
        let Some(paths) = Self::pin_record_selection(state) else {
            return false;
        };
        Self::unpin_paths(state, &paths);
        true
    }

    /// ツリーにフォーカスがあり、選択ノードが**改名できない疑似ノード**か（#2461）。
    ///
    /// 疑似ノード（セクション見出し・ドライブ・クラウドルート・ピン留め・同期フォルダー項目）の
    /// 判定は [`TreeController::renamable_selected_tree_node`] そのもの。改名の合流点
    /// （[`Self::rename_target`]）の拒否と、メニュー・パレットの淡色
    /// （`CommandContext::unrenamable_tree_target`）が共有する 1 本の述語で、規則を 2 か所に
    /// 持たない。構造とパスの形だけを見るので FS は引かない（選択が動くたびに通るホットパス, #1266）。
    /// 選択が無いときも真になるが、そのときは `has_target` が偽で既に淡色。
    pub(crate) fn unrenamable_tree_selection(state: &WindowState) -> bool {
        state.ui.layout_state.last_focused_pane == FocusedPane::TreeView
            && TreeController::renamable_selected_tree_node(state).is_none()
    }

    /// 選択が「同期フォルダー」のルートそのものか（#1508 / #2440）。次の 2 つのどちらか。
    ///
    /// - ツリーにフォーカスがあり、選択ノードが「同期フォルダー」節直下の行
    ///   （`is_pinned_section_node` と同じ構造判定）
    /// - 一覧にフォーカスがあり、アクティブペインのカレントが `sync://`（行は同期クライアントの
    ///   ルート。`is_cross_fs_listing` に入れたので、改名・移動・削除が届いてしまう）
    ///
    /// 削除・条件付き削除・移動・D&D の入口が共有する述語。消す・動かすとクラウド側まで影響する。
    pub(crate) fn synced_root_selection(state: &WindowState) -> bool {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .and_then(|tv| tv.selected_node())
                .is_some_and(|node| TreeController::is_synced_section_node(state, node)),
            FocusedPane::ListView => crate::presentation::utils::is_synced_root(
                state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
                    .get_current_path(),
            ),
        }
    }

    /// 選択が「ピンというレコード」なら、その正規 URL 群を返す（#1755）。
    ///
    /// 対象は 2 つ——`pinned://` 一覧の選択（複数可）と、ツリーの「ピン留め」セクション直下の
    /// ノード。**実階層に現れる同じフォルダーは対象外**で、そちらは従来どおり実体の削除。
    /// ツリー側の判定は右クリックの「ピン留めを解除」と同じ述語を共有する（#1753）。
    ///
    /// 空の `Vec` は「レコードだが対象が無い」（選択なし）で、`None`（レコードではない）とは
    /// 意味が違う。
    ///
    /// 一覧側の判定は `is_pinned_root` で、[`is_cross_fs_listing`] **ではない**。合成一覧を
    /// まとめて扱う述語をここへ持ち込むと、`tag://`（#1318）を足した日に**タグ一覧の削除が
    /// 黙ってタグ外しへ化ける**——あちらの行はファイル実体なので実体の削除が正しく、必要なのは
    /// FS 横断削除の器（#1757）のほう。
    ///
    /// [`is_cross_fs_listing`]: crate::application::navigator::is_cross_fs_listing
    pub(super) fn pin_record_selection(state: &WindowState) -> Option<Vec<String>> {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::ListView => {
                let idx = state.ui.pane_manager.active_pane_index();
                let current = state.ui.pane_manager.panes[idx].get_current_path();
                if !crate::presentation::utils::is_pinned_root(current) {
                    return None;
                }
                // 正規 URL の導出はメニューのラベル判定（`focused_dir_canonical_url`）と同じ
                // [`item_canonical_url`] に乗せる——表示（「ピン留めを解除」と出るか）と動作を
                // 同じソースから決める。
                Some(
                    state.ui.pane_manager.panes[idx]
                        .get_selected_file_items()
                        .iter()
                        .filter_map(|item| {
                            crate::application::navigator::item_canonical_url(current, item)
                        })
                        .collect(),
                )
            }
            FocusedPane::TreeView => {
                let node = state
                    .ui
                    .tree_view_state
                    .view
                    .as_ref()
                    .and_then(|tv| tv.selected_node())?;
                if !TreeController::is_pinned_section_node(state, node) {
                    return None;
                }
                let vpath = state.ui.tree_view_state.item_map.get(&node)?;
                Some(vec![vpath.to_canonical_url()])
            }
        }
    }

    /// ごみ箱の選択項目を恒久削除する（#1600）。
    ///
    /// **確認ダイアログは自前で出さない**。シェルの `delete` verb が件数入りの確認を出すため
    /// （`CMIC_MASK_FLAG_NO_UI` を立てても抑止されない、実測）、重ねると同じ問いが 2 回になる。
    /// [`Self::handle_empty_recycle_bin`] と同じ扱い。
    ///
    /// 同期実行なのは [`Self::handle_restore_items`] と同じ理由——シェルの確認がモーダルで
    /// 出ている間、利用者は他の操作をしない。
    ///
    /// [取り消し](Self::submit_delete)の履歴には**記録だけを積む**（恒久削除なので戻せない。
    /// #1765）。積むのは実体が消えたと確かめられたときだけで、シェルの確認をキャンセルした
    /// ときは積まない——キャンセルでも `InvokeCommand` は `Ok` を返すので、戻り値ではなく
    /// 実績（[`DeleteOutcome::deleted_any`]）で決める。積まないと直後の `Z` が一つ前の
    /// 無関係な操作を取り消し、積みすぎると何もしていない操作で `Z` が塞がれる。
    ///
    /// [`DeleteOutcome::deleted_any`]: crate::domain::file_system::DeleteOutcome::deleted_any
    fn delete_recycle_bin_selection(state: &mut WindowState, window: HWND) {
        let paths = Self::get_selected_paths(state);
        if paths.is_empty() {
            // `..` にカーソルがあるだけの状態がここへ来る（[`Self::handle_restore_items`] と同じ）。
            LayoutController::restore_focus(state);
            return;
        }

        let active_idx = state.ui.pane_manager.active_pane_index();
        let active_fs = state.ui.pane_manager.panes[active_idx].get_current_fs();

        if let Some(shell_fs) = active_fs.as_shell_actionable() {
            let (outcome, result) =
                shell_fs.delete_recycle_bin_items(&paths, Some(window.0 as isize));
            // **記録はエラー通知より先**。通知はモーダルになりうるので、実績を先に確定させる
            // （一部が見つからず `Err` でも、消えた分は履歴へ載せる。#1764 と同じ理由）。
            if outcome.deleted_any {
                UndoController::record_forward_opaque(state, file_op::DELETE_ITEMS);
            }
            if let Err(e) = result {
                let title = crate::fl!("error-title-with-op", opname = "delete-permanent");
                crate::presentation::error_notification::ErrorPresenter::post_notify(
                    window, &title, &e,
                );
            }
        }

        // 同期実行の後始末（完了通知を持たない経路）。[`Self::handle_restore_items`] と同じ。
        Self::refresh_ui_after_op(state, window, None);
    }

    /// 削除する FS を**明示して**削除する。
    ///
    /// [`handle_delete_selection`](Self::handle_delete_selection) は「いまの選択」から対象と FS を
    /// 導くが、対象を集めてから削除するまでに時間が空く経路（重複ファイル検索 #879 の
    /// 走査 → 結果ダイアログ）では、その間にペインが別の場所（別 FS）へ移りうる。集めたときの
    /// FS で消さなければ、別の FS に対して同じパスを消しにいくことになる。
    /// この入口はごみ箱送り（`permanent = false`）でしか呼ばれず `Forget` は組まれない。
    /// 恒久削除で呼ぶなら対象を集めた側でキーも集める（#2069）。
    pub fn handle_delete_paths_with_fs(
        state: &mut WindowState,
        items: Vec<(PathBuf, String)>,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        window: HWND,
        permanent: bool,
    ) {
        let (paths, names) = unzip_items(items);
        Self::delete_paths_inner(
            state,
            TransferSource::all_from(paths, names, &active_fs),
            TagSourceKeys::default(),
            window,
            permanent,
        );
    }

    /// 削除の実体。`sources` は項目ごとに**その項目自身の FS** を持つ（#1757。呼び出し口が
    /// 対象と FS を一組で決める）。
    fn delete_paths_inner(
        state: &mut WindowState,
        sources: Vec<TransferSource>,
        tag_keys: TagSourceKeys,
        window: HWND,
        permanent: bool,
    ) {
        // `..`（`ParentDir`）を落とす。`..` の `FileItem` は **path が親フォルダー自身**なので、
        // 通すとカレントの親フォルダーを削除してしまう。選択経由の対象は
        // [`Pane::get_selected_file_items`] が中央で落とす（#1274）が、この関数は重複ファイル
        // 検索（#879）の結果ダイアログからも呼ばれる——**選択とは別のソース**なので中央の
        // フィルターが効かない。恒久削除（#862）はごみ箱にも残らず取り返しがつかないため、
        // 別ソースの経路にもガードを残す。この層に届くのは `TransferSource`（パス・表示名・
        // 出所 FS）だけで種別の印を持たないため、判定は名前で行う。
        let sources: Vec<TransferSource> = sources.into_iter().filter(|s| s.name != "..").collect();
        if sources.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // 読み取り専用の場所（アーカイブ等）では消せない（#1328）。**確認ダイアログより前**に
        // 弾く——通してしまうと「削除しますか」に答えたあとでジョブが失敗する。
        //
        // 判定は**項目ごとの FS**で、1 つでも書き込み不可なら選択全体を拒否する（#1644 の
        // move と同じ規則, #1757）。「消せる項目だけ消す」にはしない——利用者が選んだ集合と
        // 実際に消えるものがずれる。
        if !Self::sources_writable_or_warn(state, &sources) {
            return;
        }

        // 恒久削除を保証できない FS では通常削除へ倒す（#862）。OneDrive / SharePoint / Box /
        // Dropbox の削除はサーバー側のごみ箱行きで復元できてしまうため、そのまま恒久削除として
        // 扱うと UI が「元に戻せません」と嘘をつき、Undo 文脈も無駄に捨てることになる。
        //
        // **1 つでも保証できない FS が混ざれば選択全体を通常削除へ倒す**（#1757）。利用者が
        // 答える確認は 1 つなので、判定も 1 つに倒す——項目ごとに分けると、「元に戻せません」と
        // 答えたのに一部だけ戻せる（あるいはその逆）ことになる。
        let permanent = permanent
            && sources.iter().all(|s| {
                s.fs.as_writable()
                    .is_some_and(|w| w.supports_permanent_delete())
            });

        // ごみ箱へ送れない項目（異常名。#1706）は、ごみ箱送りの対象から**外す**。
        //
        // 選択全体を恒久削除へ倒すことはしない——「ごみ箱へ移動しますか」に答えた利用者に
        // 対して、戻せない削除を巻き添えでするのは答えた問いと違う。外した分は次の一手
        // （`Shift+Delete`）ごとトーストで知らせる。恒久削除ならこの経路は通らないので、
        // 異常名も含めてそのまま消せる。
        let sources = if permanent {
            sources
        } else {
            match Self::split_off_untrashable(window, sources) {
                Some(remaining) => remaining,
                None => {
                    LayoutController::restore_focus(state);
                    return;
                }
            }
        };

        let names: Vec<String> = sources.iter().map(|s| s.name.clone()).collect();

        // 確認を出すかは設定で決まる（#1484）。**既定は通常削除・恒久削除とも出す＝現行挙動**で、
        // ここは確認を**減らす**側のトグルになる（コピー / 移動は逆で、既定 off から増やす）。
        //
        // 判定は `permanent` を倒したあと——恒久削除を保証できない FS が混ざれば上で通常削除へ
        // 倒れているので、実際に行う削除の種別で引く。倒す前に引くと、通常削除として実行される
        // 操作に恒久削除側のトグルが効いてしまう。
        //
        // **ごみ箱の中の恒久削除（#1600）とごみ箱を空にする（#1326）はこの経路を通らない**。
        // どちらもシェルの `delete` verb / `SHEmptyRecycleBin` が自前の確認を出し、
        // `CMIC_MASK_FLAG_NO_UI` を立てても抑止できない（実測, #1765）ので、設定で消すことも
        // できない。
        let op = if permanent {
            ConfirmableOp::PermanentDelete
        } else {
            ConfirmableOp::Delete
        };
        // 恒久削除は取り消せないため、通常削除とは文言の異なる確認ダイアログを出す（#862）。
        // ダイアログは**投函して開く**（#1942）——ここは `&mut WindowState` を握った文脈で、
        // モーダルループを回すと再入した `wnd_proc` が作る借用と重なる。確認が要らない設定
        // （#1484）ならそのまま投入するので、投函を挟むのは実際に尋ねるときだけ。
        if state.confirmation_policy().before(op) {
            Self::post_modal(
                window,
                ModalDialogKind::DeleteConfirm {
                    sources,
                    names,
                    permanent,
                    tag_keys,
                    summary: None,
                },
            );
            return;
        }
        Self::submit_confirmed_delete(state, sources, tag_keys, window, permanent);
    }

    /// 削除の確認を出し、承認されたら投入する（[`ModalDialogKind::DeleteConfirm`] の配送先,
    /// #1942）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）。門番はすべて
    /// [`Self::delete_paths_inner`] で済んでいて、ここに残っているのは「尋ねて、答えを実行に
    /// つなぐ」ことだけ。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn open_delete_confirm(
        window: HWND,
        sources: Vec<TransferSource>,
        names: Vec<String>,
        permanent: bool,
        tag_keys: TagSourceKeys,
        summary: Option<String>,
    ) {
        // --- 1. 開く前 ---
        let Some((h_font, dialog_service)) =
            (unsafe { popup_host::state_of(window) }).map(|state| {
                (
                    state.ui.theme_state.h_font.unwrap_or_default(),
                    state.services.dialog_service.clone(),
                )
            })
        else {
            return;
        };
        // --- 2. モーダル中: 借用ゼロ ---
        let confirmed = dialog_service.show_delete_confirm_dialog(
            window,
            &names,
            h_font,
            permanent,
            summary.as_deref(),
        );
        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if !confirmed {
            LayoutController::restore_focus(state);
            return;
        }
        Self::submit_confirmed_delete(state, sources, tag_keys, window, permanent);
    }

    /// 承認済みの削除を投入する（確認が要らない設定なら [`Self::delete_paths_inner`] から直接）。
    fn submit_confirmed_delete(
        state: &mut WindowState,
        sources: Vec<TransferSource>,
        tag_keys: TagSourceKeys,
        window: HWND,
        permanent: bool,
    ) {
        state.ui.current_op_label = Some(OpLabel::new(if permanent {
            crate::fl!("progress-operation-delete-permanent")
        } else {
            crate::fl!("progress-operation-delete")
        }));
        // Delete の Undo（#563）。完了時にごみ箱内パスの捕捉結果と突き合わせて Delete レコードを
        // 確定するため、投入時は元 paths/names を `ForwardDelete` 文脈として登録する。
        // 恒久削除（#862）は復元できないため `submit_delete` 側で文脈を登録しないが、完了時に
        // `Opaque` として履歴には積まれる（#1758）。
        Self::submit_delete(state, sources, tag_keys, window, permanent, true);
        LayoutController::restore_focus(state);
    }

    /// ごみ箱へ送れない項目（#1706）を対象から外し、外した分をトーストで知らせる。
    ///
    /// 戻り値はごみ箱へ送る対象。全部外れて何も残らなければ `None`（呼び出し側は削除を
    /// 始めない）。**確認ダイアログより前**に呼ぶこと——「削除しますか」に答えた後で
    /// 対象が減ると、利用者が承認した内容と実際の操作がずれる。
    ///
    /// 判定は**項目ごとの FS**で行う（#1757）。ごみ箱へ送れるかは FS の実装ごとに違うので、
    /// 代表 1 つで判定すると、横断集約一覧の選択で別 FS の項目が誤って外れる／通る。
    /// 書き込み能力を持たない FS の項目はここでは触らない（手前の
    /// [`Self::sources_writable_or_warn`] が既に弾いている）。
    pub(super) fn split_off_untrashable(
        window: HWND,
        sources: Vec<TransferSource>,
    ) -> Option<Vec<TransferSource>> {
        let (trashable, untrashable): (Vec<_>, Vec<_>) = sources.into_iter().partition(|s| {
            s.fs.as_writable()
                .is_none_or(|w| w.can_move_to_trash(&s.path))
        });

        if !untrashable.is_empty() {
            let names =
                crate::domain::error::summarize_names(untrashable.into_iter().map(|s| s.name));
            let title = crate::fl!("error-title-with-op", opname = "delete");
            crate::presentation::error_notification::ErrorPresenter::post_notify(
                window,
                &title,
                &crate::domain::error::AppError::UntrashableName(names),
            );
        }

        (!trashable.is_empty()).then_some(trashable)
    }

    /// 改名の対象・FS・改名追従（#1319）の出所キー表を一組で決める（#1545 / #2069 / #2114）。
    ///
    /// アクティブペインが横断集約一覧（`pinned://` / `tag://{id}`）を開いていて、かつフォーカスが
    /// 一覧のときは [`Self::cross_fs_listing_rename_target`] へ委譲する。フォーカス条件を必ず
    /// 入れるのは [`Self::extract_target`] と同じ理由——横断集約分岐は `pane_selection_entries`
    /// （一覧固定）で対象を採るため、条件なしだとツリーフォーカス時に一覧のカーソル行を対象に
    /// してしまう。
    ///
    /// ツリーにフォーカスがあるとき、疑似ノード（セクション見出し・ドライブ・クラウドルート・
    /// ピン留め）は改名できない（#1050）。特に**ピン留め項目は実フォルダーのパスを持つ**ため、
    /// ここで弾かないと [`TreeController::get_tree_selected_boundary_item`] がピンの参照先の
    /// 実パスを返し、ダイアログ経由で参照先そのものを改名できてしまう。門番は入口
    /// （[`Self::handle_rename_path`] / [`Self::handle_batch_rename`]）ではなくこの合流点に置く
    /// ——入口ごとに書くと `R` にはあって一括リネームには無い、が起きる（#2129）。`F2` の
    /// その場編集（[`Self::handle_inline_rename`]）とも判定を共有し、入口による差を作らない。
    ///
    /// それ以外は [`Self::selection_operation_target`] の規約（対象と FS は一組）どおり。
    fn rename_target(state: &mut WindowState) -> Result<RenameTarget, RenameRefusal> {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::ListView => {
                let active_idx = state.ui.pane_manager.active_pane_index();
                let current = state.ui.pane_manager.panes[active_idx]
                    .get_current_path()
                    .clone();
                if crate::application::navigator::is_cross_fs_listing(&current) {
                    return Self::cross_fs_listing_rename_target(state);
                }
                if Self::is_shell_listing(&current) {
                    return Self::shell_listing_rename_target(state);
                }
            }
            FocusedPane::TreeView => {
                if Self::unrenamable_tree_selection(state) {
                    return Err(RenameRefusal::PseudoTreeNode);
                }
            }
        }

        let (items, fs) = Self::selection_operation_target(state)
            .ok_or(RenameRefusal::Unresolvable(SourceResolveFailure::TreeNode))?;
        // 通常の一覧・ツリーは行の値と改名ジョブへ渡すパスが同じ（横断集約一覧のような
        // 境界形への落とし込みが要らない）。
        let tag_keys = TagController::transfer_tag_keys(
            state,
            items
                .iter()
                .map(|(path, name)| (path.as_path(), name.as_str(), &fs, path.clone())),
        );
        let table = items
            .iter()
            .filter_map(|(path, _)| {
                tag_keys
                    .get(fs.as_ref(), path)
                    .map(|key| (path.clone(), key.clone()))
            })
            .collect();
        Ok((items, fs, table))
    }

    /// Shell 一覧（`shell:Desktop` 等、ごみ箱を除く）からの改名対象を決める（#2414）。
    ///
    /// ペインの FS は `ShellFileSystem`（`as_writable` を持たない）で、そのまま渡すと改名が断られる。
    /// 行の `FileItem.path` は実パスなので、転送（#2408）と同じ [`Self::shell_listing_sources`] で
    /// ローカル FS へ解く。名前は**実名**（パス末尾）——行の表示名は拡張子が落ち、`desktop.ini` の
    /// 別名にもなるので、改名ダイアログの初期値や衝突判定に使えない。全行が同じローカル FS なので
    /// [`Self::cross_fs_listing_rename_target`] にある `Scattered` の判定は要らない。
    fn shell_listing_rename_target(state: &mut WindowState) -> Result<RenameTarget, RenameRefusal> {
        let items = Self::pane_selection_entries(state);
        if items.is_empty() {
            return Err(RenameRefusal::Empty);
        }
        let sources =
            Self::shell_listing_sources(state, &items).map_err(RenameRefusal::Unresolvable)?;
        if sources.iter().any(|s| s.path.file_name().is_none()) {
            return Err(RenameRefusal::RootRow);
        }
        let fs = state.services.file_system.clone();

        // タグの出所キー（#2069）。`items` と `sources` は同順・同数。
        let tag_keys = TagController::transfer_tag_keys(
            state,
            items
                .iter()
                .zip(&sources)
                .map(|((item_path, name, _, _), src)| {
                    (
                        item_path.as_path(),
                        name.as_str(),
                        &src.fs,
                        src.path.clone(),
                    )
                }),
        );
        let table = sources
            .iter()
            .filter_map(|src| {
                tag_keys
                    .get(src.fs.as_ref(), &src.path)
                    .map(|key| (src.path.clone(), key.clone()))
            })
            .collect();

        let items = sources.into_iter().map(|s| (s.path, s.name)).collect();
        Ok((items, fs, table))
    }

    /// 行を改名できない一覧（`pinned://` / `sync://`）のカレントなら、その拒否理由を返す。
    ///
    /// `pinned://` の行は登録レコード（ピン）で実体を改名する意味が未定義、`sync://` の行は
    /// 同期クライアントのルートそのもので改名するとクラウド側まで影響する（#2440）。
    /// 一括（[`Self::cross_fs_listing_rename_target`]）と 1 行（[`Self::cross_fs_listing_row_fs`]）で
    /// 同じ規則を共有する。
    fn record_row_refusal(current: &VirtualPath) -> Option<RenameRefusal> {
        if crate::presentation::utils::is_pinned_root(current) {
            Some(RenameRefusal::PinnedRow)
        } else if crate::presentation::utils::is_synced_root(current) {
            Some(RenameRefusal::SyncedRow)
        } else {
            None
        }
    }

    /// 横断集約一覧（`pinned://` / `sync://` / `tag://{id}`）からの改名対象を決める（#2114）。
    ///
    /// `pinned://` の行は登録レコード（ピン）で、実体を改名する意味が未定義——ツリーの
    /// ピン留めノード（#1050）と同じく拒否する（`sync://` の行も同様, #2440）。それ以外の行は
    /// [`Self::cross_fs_listing_sources`]（#1644）で行ごとに実 FS を引き、全行が同一 FS
    /// （[`is_same_filesystem`]）でなければ拒否する——`request_batch_rename` は FS 1 本を要求し、
    /// Undo も「1 バッチ＝1 操作」（[`Self::submit_batch_rename`]）なので、複数 FS にまたがる
    /// 選択を 1 回の改名にまとめられない。
    ///
    /// 行のパスを `to_string_lossy` → [`VirtualPath::from_string`] で復元しているのは
    /// [`Self::cross_fs_listing_compress_target`]（#2106）と同じ往復で、**ここでは無損失**——
    /// この一覧の行は `pinned_folders`（config）／`tags.toml` のキーという UTF-8 の文字列から
    /// `from_string` で組まれる。
    fn cross_fs_listing_rename_target(
        state: &mut WindowState,
    ) -> Result<RenameTarget, RenameRefusal> {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let current = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .clone();
        let items = Self::pane_selection_entries(state);
        if items.is_empty() {
            return Err(RenameRefusal::Empty);
        }
        // 対象の有無を先に見る——ピン 0 件の `pinned://` で押しても、対象が無いのに
        // 「ピン留めは改名できません」と出さない。
        if let Some(refusal) = Self::record_row_refusal(&current) {
            return Err(refusal);
        }
        let sources =
            Self::cross_fs_listing_sources(state, &items).map_err(RenameRefusal::Unresolvable)?;
        let first_fs = sources[0].fs.clone();
        if sources
            .iter()
            .any(|s| !is_same_filesystem(s.fs.as_ref(), first_fs.as_ref()))
        {
            return Err(RenameRefusal::Scattered);
        }

        // タグの出所キー（#2069）は**境界形へ落とす前**の行の値から組む（`selection_sources_inner`
        // と同じ規約）。`items` と `sources` は同順・同数。
        let tag_keys = TagController::transfer_tag_keys(
            state,
            items
                .iter()
                .zip(&sources)
                .map(|((item_path, name, _, _), src)| {
                    (
                        item_path.as_path(),
                        name.as_str(),
                        &src.fs,
                        src.path.clone(),
                    )
                }),
        );
        let table = sources
            .iter()
            .filter_map(|src| {
                tag_keys
                    .get(src.fs.as_ref(), &src.path)
                    .map(|key| (src.path.clone(), key.clone()))
            })
            .collect();

        let items = sources.into_iter().map(|s| (s.path, s.name)).collect();
        Ok((items, first_fs, table))
    }

    /// 改名の対象を決められなかったことを利用者に伝える（#2114）。
    ///
    /// FS を解決できないのは合流点（[`Self::notify_source_resolve_failure`]、#2115）へ、それ以外
    /// （`Empty` / `PinnedRow` / `Scattered`）は [`RenameRefusal::toast_message`] の文言でトースト
    /// （`None` なら無音）——[`Self::handle_compress_paths`] / [`Self::handle_extract_paths`] と
    /// 同じ形。
    fn refuse_rename(state: &mut WindowState, window: HWND, refusal: RenameRefusal) {
        if let RenameRefusal::Unresolvable(failure) = refusal {
            Self::notify_source_resolve_failure(state, window, &failure);
            return;
        }
        match refusal.toast_message() {
            Some(message) => Self::warn_and_restore(state, message),
            None => LayoutController::restore_focus(state),
        }
    }

    /// 横断集約一覧の 1 行を、実 FS へ解決する（`F2` のその場編集用, #2114）。
    ///
    /// [`Self::cross_fs_listing_sources`] は一覧の**選択全体**を対象にするが、その場編集は
    /// フォーカス行 1 件だけを見る。`pinned://` / `sync://` の行は拒否し（[`Self::record_row_refusal`]）、それ以外は
    /// `pane_index` のペインの navigator（[`Self::resolve_fs_in_pane`]）で行の FS を解決する
    /// ——`ILVN_RENAME_COMMIT` の通知元ペイン（[`Self::commit_inline_rename`]）はアクティブペイン
    /// とは限らないため、アクティブペイン固定の [`Self::resolve_node_fs`] は使えない。
    fn cross_fs_listing_row_fs(
        state: &mut WindowState,
        pane_index: usize,
        name: &str,
        row_path: &Path,
    ) -> Result<(PathBuf, std::sync::Arc<dyn crate::domain::FileSystem>), RenameRefusal> {
        let current = state.ui.pane_manager.panes[pane_index]
            .get_current_path()
            .clone();
        if let Some(refusal) = Self::record_row_refusal(&current) {
            return Err(refusal);
        }
        let vpath = VirtualPath::from_string(&row_path.to_string_lossy());
        let fs = Self::resolve_fs_in_pane(state, pane_index, &vpath).ok_or_else(|| {
            RenameRefusal::Unresolvable(SourceResolveFailure::CrossListingRows {
                count: 1,
                first_name: name.to_string(),
            })
        })?;
        Ok((vpath.fs_boundary_path(), fs))
    }

    /// Shell 一覧の 1 行を、改名できる実パスとして検証する（その場編集用, #2414）。
    ///
    /// [`Self::shell_listing_sources`] に 1 要素を渡し、`::{GUID}` の行・ごみ箱の内部表現の行を
    /// [`RenameRefusal::Unresolvable`] で、ドライブ等の根の行を [`RenameRefusal::RootRow`] で断る
    /// （[`Self::shell_listing_rename_target`] と同じ規則）。返すのは行の実パス。FS はローカル FS
    /// （`state.services.file_system`）で、呼び出し側が添える。
    fn shell_listing_row(
        state: &WindowState,
        item: &crate::domain::FileItem,
    ) -> Result<PathBuf, RenameRefusal> {
        let entry: SelectionEntry = (
            item.path.clone(),
            item.name.clone(),
            None,
            item.file_type == crate::domain::FileType::Directory,
        );
        let mut sources = Self::shell_listing_sources(state, std::slice::from_ref(&entry))
            .map_err(RenameRefusal::Unresolvable)?;
        let path = sources.remove(0).path;
        if path.file_name().is_none() {
            return Err(RenameRefusal::RootRow);
        }
        Ok(path)
    }

    /// インラインリネーム（#899、`F2`）の入口。フォーカスのあるペインの対象でその場編集を
    /// 開始する。
    ///
    /// 開始できるのは「コンテンツペインの List / Grid で、単一選択（またはチェック無しの
    /// フォーカス行）」または「ツリーの実ディレクトリノード（#1050）」のとき。複数選択は一括
    /// リネーム、ビュー不在は従来のダイアログへ [`Self::handle_rename_path`] に委ねて
    /// フォールバックする。確定は `ILVN_RENAME_COMMIT` 経由で
    /// [`Self::commit_inline_rename`] / [`Self::commit_inline_rename_tree`] へ戻ってくる。
    ///
    /// **`..`（親ディレクトリ）とツリーの疑似ノードは空振りさせる**。`..` が指しているのは
    /// カレントの親そのもの、疑似ノード（セクション見出し・ドライブ・クラウドルート・ピン留め）は
    /// 改名できる実体を持たない。どちらもダイアログへ落としても意味が無い（むしろピン留めは
    /// 参照先の実フォルダーを改名できてしまう）ため、フォールバックもしない。
    ///
    /// **横断集約一覧（`pinned://` / `tag://{id}`）はフォーカス行ごとに実 FS を引く**（#2114）。
    /// ペインのカレント FS で書き込み可否を見ると、常に読み取り専用のセクション疑似 FS を見て
    /// 断ることになる。
    ///
    /// **Shell 一覧（`shell:Desktop` 等）は行の実パスをローカル FS で改名する**（#2414）。ペインの
    /// `ShellFileSystem` は書き込み能力を持たず、行の表示名は拡張子が落ちるので、初期テキストは
    /// 実名（パス末尾）にする。
    pub fn handle_inline_rename(state: &mut WindowState, window: HWND) {
        // ツリーにフォーカスがあるときの対象は**ツリーの選択フォルダー**（[`Self::get_selected_items`]
        // と同じ規則）。一覧には常にフォーカス行が残っているため、ここで分けないと「ツリー上の
        // フォルダーを改名しようとして F2 を押したら、無関係な一覧項目のその場編集が始まる」に
        // なる。
        if state.ui.layout_state.last_focused_pane == FocusedPane::TreeView {
            // 疑似ノードは改名対象ではないので何もしない。ダイアログ経路（`R`）も同じ規則で
            // 弾くため、入口が違っても「改名できる対象」は一致する。
            let Some(node) = TreeController::renamable_selected_tree_node(state) else {
                return;
            };
            let started = state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .is_some_and(|tv| tv.begin_inline_rename_node(node));
            if !started {
                // 対象ではあるが（折り畳み等で）その場編集を開始できないときだけダイアログへ。
                Self::handle_rename_path(state, window);
            }
            return;
        }
        // 横断集約一覧（`pinned://` / `tag://{id}`）は行ごとに実 FS が違う（#2114）。ペインの
        // カレント FS（読み取り専用のセクション疑似 FS）で `writable_or_warn` すると常に断る。
        let active_idx = state.ui.pane_manager.active_pane_index();
        let current = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .clone();
        if crate::application::navigator::is_cross_fs_listing(&current) {
            // 複数選択のときは一括リネーム側の判断に従う（インラインは単一の UI）。
            if Self::get_selected_items(state).len() > 1 {
                Self::handle_rename_path(state, window);
                return;
            }
            let focused = state
                .ui
                .pane_manager
                .panes
                .get(active_idx)
                .and_then(|pane| pane.active_tab().list_view.as_ref())
                .and_then(|lv| {
                    lv.get_focused_item_index()
                        .filter(|&i| i >= 0)
                        .and_then(|i| lv.item_at(i as usize).map(|item| (i as usize, item)))
                });
            let Some((index, item)) = focused else {
                // 行が引けない（ビュー不在・フォーカス行なし）ときは通常経路と同じくダイアログへ
                // 落とす——門番は `handle_rename_path` 側の `rename_target` が受け持つ。
                Self::handle_rename_path(state, window);
                return;
            };
            match Self::cross_fs_listing_row_fs(state, active_idx, &item.name, &item.path) {
                Err(refusal) => Self::refuse_rename(state, window, refusal),
                Ok((_, fs)) => {
                    if !Self::writable_or_warn(state, &fs) {
                        return;
                    }
                    let started = state
                        .ui
                        .pane_manager
                        .panes
                        .get(active_idx)
                        .and_then(|pane| pane.active_tab().list_view.as_ref())
                        .is_some_and(|lv| {
                            Self::start_inline_rename_at(lv.as_ref(), index, false)
                                == InlineRenameStart::Started
                        });
                    if !started {
                        Self::handle_rename_path(state, window);
                    }
                }
            }
            return;
        }
        // Shell 一覧（`shell:Desktop` 等、ごみ箱を除く）の行は実パスで、ペインの FS は
        // `ShellFileSystem`（#2414）。`writable_or_warn(active_fs)` は常に断るので手前で分け、
        // 行を実パスのローカル FS として検証し、実名から編集を始める。
        if Self::is_shell_listing(&current) {
            if Self::get_selected_items(state).len() > 1 {
                Self::handle_rename_path(state, window);
                return;
            }
            let focused = state
                .ui
                .pane_manager
                .panes
                .get(active_idx)
                .and_then(|pane| pane.active_tab().list_view.as_ref())
                .and_then(|lv| {
                    lv.get_focused_item_index()
                        .filter(|&i| i >= 0)
                        .and_then(|i| lv.item_at(i as usize).map(|item| (i as usize, item)))
                });
            let Some((index, item)) = focused else {
                Self::handle_rename_path(state, window);
                return;
            };
            if let Err(refusal) = Self::shell_listing_row(state, &item) {
                Self::refuse_rename(state, window, refusal);
                return;
            }
            let outcome = state
                .ui
                .pane_manager
                .panes
                .get(active_idx)
                .and_then(|pane| pane.active_tab().list_view.as_ref())
                .map_or(InlineRenameStart::Fallback, |lv| {
                    Self::start_inline_rename_at(lv.as_ref(), index, true)
                });
            if outcome == InlineRenameStart::Fallback {
                Self::handle_rename_path(state, window);
            }
            return;
        }
        // 読み取り専用の場所（アーカイブ等）では改名できない（#1328）。その場編集を**始める前**に
        // 弾く——始めてしまうと、名前を打ち換えて Enter を押したあとで失敗が返る。ツリー側の対象は
        // ノードの FS 次第でここからは引けないため、確定時の合流点（[`Self::submit_single_rename`]）が
        // 受け持つ。
        let active_fs =
            state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()].get_current_fs();
        if !Self::writable_or_warn(state, &active_fs) {
            return;
        }
        // 複数選択のときは一括リネーム側の判断に従う（インラインは単一の UI）。
        if Self::get_selected_items(state).len() > 1 {
            Self::handle_rename_path(state, window);
            return;
        }
        let active_idx = state.ui.pane_manager.active_pane_index();
        let outcome = match state
            .ui
            .pane_manager
            .panes
            .get(active_idx)
            .and_then(|pane| pane.active_tab().list_view.as_ref())
        {
            Some(lv) => match lv.get_focused_item_index().filter(|&i| i >= 0) {
                Some(index) => Self::start_inline_rename_at(lv.as_ref(), index as usize, false),
                None => InlineRenameStart::Fallback,
            },
            None => InlineRenameStart::Fallback,
        };
        if outcome == InlineRenameStart::Fallback {
            // ツリーフォーカス・ビュー不在など、その場編集できないケース。
            Self::handle_rename_path(state, window);
        }
    }

    /// フォーカス行 `index` でその場編集を開始できるか判断し、可能なら開始する。
    ///
    /// `rows_named_by_path` が真なら、EDIT の初期テキストを行の表示名でなく**パス末尾（実名）**
    /// にする（#2414）。Shell 一覧の行の `name` は拡張子が落ち、`desktop.ini` の別名にもなるので、
    /// そのまま編集させると確定時に拡張子の無い名前へ改名してしまう。
    fn start_inline_rename_at(
        lv: &dyn crate::presentation::components::specs::ListViewOperation,
        index: usize,
        rows_named_by_path: bool,
    ) -> InlineRenameStart {
        // `..` の `FileItem` は **path が親ディレクトリ自身**（`local_filesystem/query.rs` の合成）
        // なので、これを通すと親フォルダーを改名できてしまう。一括リネーム（#935）と同じく入口で落とす。
        if lv
            .item_at(index)
            .is_some_and(|item| item.file_type == crate::domain::FileType::ParentDir)
        {
            return InlineRenameStart::Ignored;
        }
        let initial = if rows_named_by_path {
            // パス末尾の無い行（「PC」のドライブ `C:\`）は改名しない（`RenameRefusal::RootRow`）。
            // 編集を始めると、ビューには「実名で編集する一覧」が伝わらず（`initial` が `None`）、
            // そこからの `Tab` 続行が表示名で開く（PR#2425 レビュー P2）。保留経由
            // （`try_begin_pending_inline_rename`）でもこの行は開かない。
            let Some(name) = lv.item_at(index).and_then(|item| {
                item.path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            }) else {
                return InlineRenameStart::Ignored;
            };
            Some(name)
        } else {
            None
        };
        if lv.begin_inline_rename(index, initial.as_deref()) {
            InlineRenameStart::Started
        } else {
            InlineRenameStart::Fallback
        }
    }

    /// インラインリネーム（#899）の確定。ビューから受け取った新しい名前で改名ジョブを投入する。
    ///
    /// ダイアログ経路（[`Self::handle_rename_path`]）と同じ [`Self::submit_single_rename`] へ
    /// 合流するため、Undo（#541 系）の扱いも同一。
    ///
    /// 対象パスと FS は **通知元ペイン**（`pane_index`）から取る。フォーカス喪失で確定する経路では
    /// ユーザーが既に別ペインを選んでいることがあり、アクティブペインの FS を使うと別 FS へ改名を
    /// 投げてしまう。
    ///
    /// 戻り値は**改名ジョブを実際に投入したか**。空振り（ペイン不在・行が引けない・空/無変更の
    /// 名前）では再列挙が起きないため、それを当てにする後処理——`Tab` の続行（#1453）——を
    /// 呼び出し側が取り止められるようにする。積んだまま空振りすると、無関係な後続の再列挙で
    /// 不意にその場編集が始まる。
    ///
    /// 通知元ペインのカレントが横断集約一覧（`pinned://` / `tag://{id}`）なら、行の実 FS を
    /// [`Self::cross_fs_listing_row_fs`] で解決してから投入する（#2114）——ペインのカレント FS
    /// （読み取り専用のセクション疑似 FS）へ投げると、確定時に無音で失敗する。解決できなければ
    /// [`Self::refuse_rename`] で案内する。
    pub fn commit_inline_rename(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        index: usize,
        new_name: String,
    ) -> bool {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let current = pane.get_current_path().clone();
        let current_fs = pane.get_current_fs();
        let Some(item) = pane
            .active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| lv.item_at(index))
        else {
            return false;
        };
        // 編集開始から確定までの間に一覧が入れ替わった場合に備え、確定時点の行を真とする。
        // 一覧差分（`apply_diff`）はインライン編集を畳むため、ここへ来るのは同一行のまま。
        let old_key =
            crate::application::navigator::identity_key_of(&current, &item.name, &item.path);
        let (path, fs) = if crate::application::navigator::is_cross_fs_listing(&current) {
            let (path, fs) =
                match Self::cross_fs_listing_row_fs(state, pane_index, &item.name, &item.path) {
                    Ok(resolved) => resolved,
                    Err(refusal) => {
                        Self::refuse_rename(state, window, refusal);
                        return false;
                    }
                };
            // 横断集約一覧は行ごとに FS が違うので、`F2` の入口で見た書き込み可否は**この行**の
            // 保証にならない——`Tab` / `Shift+Tab` の続行（#1453）は門番を通らずに隣の行の編集を
            // 始める。通常一覧は全行が同じ FS なので入口の門番で足りる。
            if !Self::writable_or_warn(state, &fs) {
                return false;
            }
            (path, fs)
        } else if Self::is_shell_listing(&current) {
            // Shell 一覧の行は実パス・ローカル FS・**実名**で改名する（#2414）。Tab 続行
            // （#1453）は入口の門番を通らないので、確定時にも行を検証する。キーは
            // `shell_listing_rename_target` と同じ `identity_key_of(current, 行の name, 行の path)`。
            let path = match Self::shell_listing_row(state, &item) {
                Ok(path) => path,
                Err(refusal) => {
                    Self::refuse_rename(state, window, refusal);
                    return false;
                }
            };
            let real_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| item.name.clone());
            return Self::submit_single_rename(
                state,
                window,
                pane_index,
                path,
                real_name,
                new_name,
                state.services.file_system.clone(),
                old_key,
            );
        } else {
            (item.path.clone(), current_fs)
        };
        Self::submit_single_rename(
            state, window, pane_index, path, item.name, new_name, fs, old_key,
        )
    }

    /// ツリーのインラインリネーム（#1050）の確定。ノードハンドルからパス・表示名・FS を解決し、
    /// ダイアログ経路と同じ [`Self::submit_single_rename`] へ合流する（Undo も同一）。
    ///
    /// 対象は**表示 index ではなくノードハンドル**で受け取る。編集中に差分更新や遅延ロードが
    /// 走ると表示順は動くが、ハンドルは展開/折り畳みを跨いで不変のため別ノードを改名しない。
    pub fn commit_inline_rename_tree(
        state: &mut WindowState,
        window: HWND,
        node: usize,
        new_name: String,
    ) {
        let Some(vpath) = state.ui.tree_view_state.item_map.get(&node).cloned() else {
            return;
        };
        let Some(current_name) = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .and_then(|tv| tv.node_text(node))
        else {
            return;
        };
        // FS は **ノードのパス**から解決する。ツリーはアクティブペインと別の場所を指しうるため
        //（ローカルを開いたままクラウドのノードを改名する等）、ペインの FS では別 FS へ投げる。
        let active_idx = state.ui.pane_manager.active_pane_index();
        let Some(fs) = Self::resolve_node_fs(state, &vpath) else {
            return;
        };
        // 読み取り専用のノード（アーカイブ内のフォルダー等）は改名できない（#1328）。
        if !Self::writable_or_warn(state, &fs) {
            return;
        }
        // カーソル追従（#1049）の対象はアクティブペイン。ツリーで改名したフォルダーが一覧にも
        // 見えている場合はその行へ、見えていなければ一覧の元のカーソル位置が保たれる。
        // FS へ渡すのは境界形（#963）。`to_path_buf()` は接続型で正規 URL を返すため、そのまま
        // 渡すと `sftp://user@host/upload/x` をサーバーパスとして送ることになる（#870 と同じ形）。
        // 対象はノードそのもの。一覧の行ではないので、場所から直接キーを導く（#1319）。
        let old_key = crate::application::navigator::location_identity_key(&vpath);
        Self::submit_single_rename(
            state,
            window,
            active_idx,
            vpath.fs_boundary_path(),
            current_name,
            new_name,
            fs,
            old_key,
        );
    }

    /// 選択項目を改名する（`R` / `IDM_FILE_RENAME`、`F2` がその場編集できなかったときの受け皿）。
    ///
    /// ダイアログは投函して開く（#1942）。**対象と FS は押した時点で確定させて連れていく**
    /// ——ダイアログを開いている間にも列挙や監視は配送されるので、閉じた後に選択を読み直すと
    /// 別のものを改名しうる（[`ModalDialogKind`] の規約）。
    pub fn handle_rename_path(state: &mut WindowState, window: HWND) {
        // 対象・FS・タグ追従の出所キーは一組で決める（#1545 / #2069 / #2114）。ツリーに
        // フォーカスがあるときの対象はツリーのノードなので、FS もそのノードから引く——
        // アクティブペインのカレント FS で改名すると別 FS へ投げることになる。横断集約一覧
        // （`pinned://` / `tag://{id}`）はさらに行ごとに実 FS を引く（[`Self::rename_target`]）。
        // ツリーの疑似ノード（ピン留め等, #1050）を弾く門番も `rename_target` にある（#2129）。
        let (items, fs, mut tag_keys) = match Self::rename_target(state) {
            Ok(target) => target,
            Err(refusal) => {
                Self::refuse_rename(state, window, refusal);
                return;
            }
        };
        // 複数選択は一括リネームダイアログへ分岐する（#935）。単一選択はダイアログでの
        // 単一リネーム。`F2` のインラインリネーム（#899）は `handle_inline_rename` が入口で、
        // その場編集できないときだけここへ落ちてくる。
        if items.len() > 1 {
            Self::post_batch_rename(state, items, fs, tag_keys, window);
            return;
        }
        if items.len() != 1 {
            LayoutController::restore_focus(state);
            return;
        }
        let (path, current_name) = items.into_iter().next().unwrap();

        // 読み取り専用の場所では改名できない（#1328）。**ダイアログより前**に弾く。
        if !Self::writable_or_warn(state, &fs) {
            return;
        }
        let old_key = tag_keys.remove(&path);
        Self::post_modal(
            window,
            ModalDialogKind::RenameItem {
                path,
                current_name,
                fs,
                old_key,
            },
        );
    }

    /// 単一改名のダイアログを開く（[`ModalDialogKind::RenameItem`] の配送先, #1942）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）。門番は
    /// [`Self::handle_rename_path`] で済んでいて、ここは尋ねて投入するだけ。
    ///
    /// `old_key` は改名追従（#1319）の出所キー。**投函時（[`Self::handle_rename_path`]）に確定
    /// させたものをそのまま連れてくる**——ここで改めて `identity_key_of` を引き直すと、横断集約
    /// 一覧の行のように「行の値」と「FS へ渡すパス」が別物になる対象でキーを取り違える（#2069 と
    /// 同じ理由でここへも揃えた, #2114）。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn open_rename_dialog(
        window: HWND,
        path: PathBuf,
        current_name: String,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        old_key: Option<String>,
    ) {
        // --- 1. 開く前 ---
        let Some(ctx) = (unsafe { popup_host::state_of(window) })
            .map(|state| OperationContext::from_state(state))
        else {
            return;
        };
        // --- 2. モーダル中: 借用ゼロ ---
        let new_name = ctx
            .dialog_service
            .show_rename_dialog(
                window,
                &current_name,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_rename_dialog failed: {}", e);
                None
            });
        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some(new_name) = new_name {
            let active_idx = state.ui.pane_manager.active_pane_index();
            Self::submit_single_rename(
                state,
                window,
                active_idx,
                path,
                current_name,
                new_name,
                fs,
                old_key,
            );
        }
        LayoutController::restore_focus(state);
    }

    /// 単一項目の改名ジョブを投入し、Undo 履歴（#541 系）へ登録する。ダイアログ経路
    /// （[`Self::handle_rename_path`]）とインライン経路（#899）の共通の合流点。
    ///
    /// `fs` は改名先のファイルシステム。呼び出し側が「その項目を持つペイン」の FS を渡す
    /// （アクティブペインとは限らない。[`Self::commit_inline_rename`] 参照）。`pane_index` も
    /// 同じペイン。改名後の完了 refresh でそのペインのカーソルを新しい名前へ追従させる（#1049）。
    /// 前後空白を落として空・無変更なら何もしない。
    ///
    /// `old_key` は改名対象の**タグ同一性キー**（#1319）。呼び出し側が「その項目を実際に
    /// 特定した材料」から導く——一覧の行なら `identity_key_of`、ツリーのノードなら
    /// `location_identity_key`。ここで `pane_index` から引き直すと、ツリー経路
    /// （対象はアクティブペインの一覧ではない）で別の項目のキーになる。
    #[allow(clippy::too_many_arguments)]
    fn submit_single_rename(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: PathBuf,
        current_name: String,
        new_name: String,
        fs: std::sync::Arc<dyn crate::domain::file_system::FileSystem>,
        old_key: Option<String>,
    ) -> bool {
        let new_name_trimmed = new_name.trim();
        if new_name_trimmed.is_empty() || new_name_trimmed == current_name {
            return false;
        }
        let new_name = new_name_trimmed.to_string();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-rename"))
                .with_target(summarize_targets(std::slice::from_ref(&current_name), None)),
        );
        // #1049: 完了後の再列挙でカーソルを**改名後の名前**へ合わせる。リネームは並び順も変える
        // ため index 復帰では別のファイルを指してしまう。新しい名前を知っているのはこの投入時点
        // だけ（完了時の一覧はまだ旧名を表示している）なので、対象ペインのタブへ持ち越す。
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            pane.active_tab_mut().select_after_op = Some(new_name.clone());
        }
        // 逆操作の宛先（リネーム後パス）。階層パス FS は親配下の new_name、それ以外（GD の
        // ように id を保つ FS）は元パスのまま。Undo は new_path を old_name へ戻す。
        let new_path = match path.parent() {
            Some(parent) => parent.join(&new_name),
            None => path.clone(),
        };
        // `old_name` は呼び出し元の名前（一覧の `item.name` / ツリーの `node_text`）。どちらも
        // 列挙の実名で、表示用の置き換えは描画の直前にしか効かない（#1987）。タグ集約一覧では
        // 行のパス（付与キー）より実体の綴り（`cFileName`）を持つので、`path.file_name()` より
        // 正しい。唯一食い違うのは `String` で表せない名前（未対サロゲートが U+FFFD に落ちる,
        // #1563）で、その記録は `is_undoable` が Undo 不可にする（#2376）。
        let record = OperationRecord::Rename {
            fs: fs.clone(),
            old_path: path.clone(),
            old_name: current_name,
            new_path,
            new_name: new_name.clone(),
        };
        // タグを使っていない利用者には計画を持たせない（転送・削除側の入口と揃える）。
        let follow = old_key
            .filter(|_| state.ui.tags.store().is_some_and(|s| !s.is_empty()))
            .map(
                |key| crate::application::tag_follow::TagFollowPlan::Rename {
                    key,
                    new_name: new_name.clone(),
                },
            );
        let job_id =
            Self::with_job_manager_history(state, Some(JobHistoryContext::Forward(record)), |jm| {
                jm.request_rename(
                    path,
                    new_name,
                    crate::domain::file_system::RenameIntent::NewName,
                    fs,
                    Some(window.into()),
                )
            });
        if let (Some(id), Some(plan)) = (job_id, follow) {
            UndoController::register_tag_follow(state, id, plan);
        }
        true
    }

    /// 一括リネーム（#935、親 #43）の入口。現在の選択を対象にダイアログを開く。
    ///
    /// 選択数で単一/一括を分岐する [`Self::handle_rename_path`]（`F2` / `R`）とは別に、
    /// メニュー・コマンドパレット（`IDM_BATCH_RENAME`）から選択が 1 件でも一括ダイアログを
    /// 開くための明示経路。
    pub fn handle_batch_rename(state: &mut WindowState, window: HWND) {
        // 対象・FS・タグ追従の出所キーは一組で決める（#1545 / #2069 / #2114）。ツリーフォーカス時の
        // 対象はツリーのノード、横断集約一覧は行ごとに実 FS を引く（[`Self::rename_target`]）。
        // ツリーの疑似ノード（ピン留め等）を弾く門番も `rename_target` にある——この入口だけ
        // 門番が無く、メニューバー / `[keybindings]` からピンの参照先を改名できていた（#2129）。
        let (items, fs, tag_keys) = match Self::rename_target(state) {
            Ok(target) => target,
            Err(refusal) => {
                Self::refuse_rename(state, window, refusal);
                return;
            }
        };
        Self::post_batch_rename(state, items, fs, tag_keys, window);
    }

    /// 一括リネームダイアログの門番。通ったら要求を投函する（#1942）。
    ///
    /// ダイアログ側で衝突がある間は実行できないため、戻り値のプランは実行可能な項目のみを
    /// 含む。Undo は **1 バッチ = 1 操作**として、実行対象の逆操作リスト（#934 の
    /// [`BatchRenameUndo`]）を `ForwardBatchRename` 文脈で登録し、完了時に実際に改名できた
    /// 分だけを `undo_stack` へ積む（[`Self::finish_batch_rename`]）。
    ///
    /// `active_fs` は**対象そのものの FS**。呼び出し側が対象と一組で決めて渡す（#1545）。
    /// `tag_keys` は改名追従（#1319）の出所キー表——投函時に確定させて連れていく（#2069 / #2114）。
    fn post_batch_rename(
        state: &mut WindowState,
        items: Vec<(PathBuf, String)>,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        tag_keys: std::collections::HashMap<PathBuf, String>,
        window: HWND,
    ) {
        // 親ディレクトリ（`..`）を対象から外す。`..` の `FileItem` は **path が親ディレクトリ
        // 自身**（`local_filesystem/query.rs` の合成）なので、これを通すとカレントの親フォルダー
        // を改名できてしまう。選択経由の対象は [`Pane::get_selected_file_items`] が中央で落とす
        // （#1274）。この UI の対象は「カレントフォルダー内の選択ファイル」で、`items` を組み立てて
        // 直接呼ぶ経路が増えても不変なので、入口側のガードも残す。
        let items: Vec<(PathBuf, String)> =
            items.into_iter().filter(|(_, name)| name != "..").collect();
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        // 読み取り専用の場所では改名できない（#1328）。ダイアログを開く前に弾く。
        if !Self::writable_or_warn(state, &active_fs) {
            return;
        }
        Self::post_modal(
            window,
            ModalDialogKind::BatchRename {
                items,
                active_fs,
                tag_keys,
            },
        );
    }

    /// 一括リネームダイアログを開き、実行が選ばれたらジョブを投入する
    /// （[`ModalDialogKind::BatchRename`] の配送先, #1942）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn open_batch_rename_dialog(
        window: HWND,
        items: Vec<(PathBuf, String)>,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        tag_keys: std::collections::HashMap<PathBuf, String>,
    ) {
        // --- 1. 開く前 ---
        // 名前付きプリセット（#1452）。設定は毎回読み直す——`WindowState` に写しを持つと、
        // 設定を変えた直後の 1 回が古い値のままになる（圧縮形式 #866 と同じ規約）。
        // メタデータトークン（#2573）の読み取り口。モーダル中は state を借りられないので、
        // ダイアログ自前のワーカーへ共有ハンドルを渡す。
        let Some((ctx, presets, metadata_resolver)) = (unsafe { popup_host::state_of(window) })
            .map(|state| {
                let presets = state
                    .services
                    .config_repository
                    .as_ref()
                    .map(|repo| repo.load().batch_rename_presets.unwrap_or_default())
                    .unwrap_or_default();
                (
                    OperationContext::from_state(state),
                    presets,
                    state.services.metadata_resolver.clone(),
                )
            })
        else {
            return;
        };

        // --- 2. モーダル中: 借用ゼロ ---
        let outcome = ctx.dialog_service.show_batch_rename_dialog(
            window,
            items,
            active_fs.clone(),
            presets,
            ctx.font,
            Some(metadata_resolver),
        );

        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        // プリセットの保存はリネームの実行と独立に効く——保存してからリネーム自体を
        // やめるのは普通の流れで、そこで登録が消えては保存した意味が無い。だから
        // `plan` を見るより先に書き戻す。
        if let Some(presets) = outcome.presets
            && let Some(repo) = state.services.config_repository.as_ref()
        {
            let mut config = repo.load();
            config.batch_rename_presets = Some(presets);
            if let Err(e) = repo.save(&config) {
                log::warn!("一括リネームのプリセットの保存に失敗: {e}");
            }
        }

        let Some(plan) = outcome.plan else {
            LayoutController::restore_focus(state);
            return;
        };
        // 実行対象が無いプランでジョブを起こさない（`request_batch_rename` も同条件で
        // `None` を返すが、Undo レコードを作らないためここで先に弾く）。
        if !plan.has_applicable() {
            LayoutController::restore_focus(state);
            return;
        }

        let undo = BatchRenameUndo {
            entries: plan
                .applicable()
                .map(|e| RenamedEntry {
                    old_path: e.old_path.clone(),
                    old_name: e.old_name.clone(),
                    new_path: e.new_path.clone(),
                    new_name: e.new_name.clone(),
                })
                .collect(),
        };
        // タグ追従（#1319）の出所キーは、押した時点で確定させて連れてきたもの（#2069 / #2114）。
        // 完了時は実績（実際に改名できた対）で絞られるので、ここは投函時の全件で構わない。
        let follow = state
            .ui
            .tags
            .store()
            .is_some_and(|s| !s.is_empty())
            .then(
                || crate::application::tag_follow::TagFollowPlan::BatchRename { sources: tag_keys },
            )
            .filter(|p| !p.is_empty());
        state.ui.current_op_label =
            Some(OpLabel::new(crate::fl!("progress-operation-batch-rename")));
        Self::submit_batch_rename(state, plan, undo, active_fs, follow, window);
        LayoutController::restore_focus(state);
    }

    /// 一括リネームを投入し、Undo 基盤へ `ForwardBatchRename` 文脈を登録する（#935）。
    ///
    /// `undo` は「全件成功すればこうなる」リスト。完了通知の実績（`TransferUndoInfo`）と
    /// 突き合わせて成功分だけを記録するため、途中キャンセル・部分失敗でも半分改名された
    /// 状態がそのまま `Z`（Undo）で戻せる（成功時のみ記録にすると履歴に穴が空き、次の Undo が
    /// 1 つ前の操作を取り消してしまう）。
    pub(super) fn submit_batch_rename(
        state: &mut WindowState,
        plan: crate::application::batch_rename::RenamePlan,
        undo: BatchRenameUndo,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        follow: Option<crate::application::tag_follow::TagFollowPlan>,
        window: HWND,
    ) {
        if let Some(label) = state.ui.current_op_label.as_mut() {
            let names: Vec<String> = undo.entries.iter().map(|e| e.old_name.clone()).collect();
            label.target = Some(summarize_targets(&names, None));
        }
        let pending =
            crate::presentation::windows::window_state::undo_controller::PendingBatchRename {
                fs: active_fs.clone(),
                undo,
            };
        let job_id = Self::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardBatchRename(pending)),
            |jm| {
                jm.request_batch_rename(
                    plan,
                    crate::domain::file_system::RenameIntent::NewName,
                    active_fs,
                    Some(window.into()),
                )
            },
        );
        if let (Some(id), Some(plan)) = (job_id, follow) {
            UndoController::register_tag_follow(state, id, plan);
        }
    }

    /// 転送の対象を「項目ごとの `(境界パス, 表示名, 出所 FS)`」で解決する（#657 レビュー / #1644）。
    ///
    /// ツリーにフォーカスがあるときのソースはツリーのノードなので、FS も**ノードのパス**から
    /// 引く（#1545）。アクティブペインの現在 FS を返すと、ペインとツリーが別の場所を指して
    /// いる組み合わせで別 FS へ転送を投げることになる。
    ///
    /// 通常の一覧は従来どおり全項目にペインの現在 FS を配る。**横断集約一覧（`pinned://`、
    /// 将来の `tag://`）だけ**が項目ごとの解決を要する（`is_cross_fs_listing`）——検索結果は
    /// 合成一覧だが基底 FS が 1 つなので**ここには含めない**（含めると、ごみ箱基点の検索 #1586 や
    /// アーカイブ基点の検索で、項目パスから引いた別の FS へすり替わる）。項目は別々の場所の実体を指しており、
    /// ペインの現在 FS（読み取り専用のセクション疑似 FS）をソースにすると `get_item` /
    /// 再帰列挙が必ず失敗する。以前はローカルピン（全項目が絶対パス）だけを共有ローカル FS へ
    /// 付け替え、クラウドピンが 1 つでも混ざれば選択全体を転送不可にしていた。
    ///
    /// 合成一覧での解決は `VirtualPath::from_string` → [`Navigator::resolve_fs`] →
    /// [`VirtualPath::fs_boundary_path`] の 1 経路に閉じる。項目のパスは**その項目自身の
    /// 完全なロケーション**（ローカルピンは絶対パス、クラウドピンは round-trip 可能な正規 URL）
    /// なので、これで FS とパス形が必ず対で決まる（#1545 / #963）。
    ///
    /// # 戻り値
    ///
    /// - `Ok(空でない列)` … 転送できる
    /// - `Ok(空)` … 選択が空（呼び出し側は黙って戻る）
    /// - `Err`（解決できない行数と先頭の名前, #2115） … 対象の FS を解決できない（ツリーなら
    ///   サインアウト・接続断 #1545、合成一覧ならそのピンのサービスが解決できない）。**1 件でも
    ///   解決できなければ選択全体を拒否する**——解決できた分だけ運ぶと、利用者が選んだうちの
    ///   一部だけが黙って転送される。
    ///
    /// # 宛先での配置（#1645 / #1479）
    ///
    /// [`TransferPlacement::Flat`] 以外のときだけ、一覧が載せた所在
    /// （[`FileItem::relative_dir`](crate::domain::FileItem::relative_dir), #1303）を写す。
    /// 写し先は配置で変わり、[`KeepFolders`] は [`TransferSource::rel_dir`]（宛先の下に切る
    /// サブフォルダーの列）へ、[`Flatten`] は [`TransferSource::dest_name`]（区切りで連結して
    /// 名前の頭へ畳む）へ入る。所在を載せない一覧ではどちらも空のままで、配置は従来と同じ。
    ///
    /// **横断集約一覧（`tag://{id}`）は所在を載せるがどちらの対象にもしない**（#1318）。
    /// あちらの所在は起点相対ではなく絶対なので、再現するとドライブレターがフォルダー名に
    /// なり、畳めば名前にできない綴りになる。判定は下の分岐 1 か所で、`placement` をそこで倒す。
    ///
    /// [`KeepFolders`]: TransferPlacement::KeepFolders
    /// [`Flatten`]: TransferPlacement::Flatten
    ///
    /// **写すのは最後の 1 か所**（[`Self::apply_placement`]）。ソースの組み立ては 3 経路
    /// （ツリー / 通常の一覧 / 合成一覧）に分かれるので、経路ごとに写すと片方を直したときに
    /// もう片方が取り残される（#1753 と同じ型）。どの経路も配置を知らないまま項目列を返し、
    /// 所在を載せるのはここだけにしてある。
    ///
    /// [`Navigator::resolve_fs`]: crate::application::navigator::Navigator::resolve_fs
    fn selection_transfer_sources(
        state: &mut WindowState,
        placement: TransferPlacement,
    ) -> Result<Vec<TransferSource>, SourceResolveFailure> {
        Self::selection_sources_inner(state, placement, false, SourceScope::Unscoped)
            .map(|(sources, _)| sources)
    }

    /// [`Self::selection_transfer_sources`] と同じだが、境界形へ落とす**前**の出所キー表
    /// （`TagController::transfer_tag_keys`）も合わせて返す（#2069）。
    ///
    /// キー表は境界形へ落とす前の `items` から組む。`drop_effect_at` のようにマウス移動ごとに
    /// 呼ぶ側は表が要らないので `with_tag_keys` で切る。
    pub(super) fn selection_transfer_sources_with_tag_keys(
        state: &mut WindowState,
        placement: TransferPlacement,
    ) -> Result<(Vec<TransferSource>, TagSourceKeys), SourceResolveFailure> {
        Self::selection_sources_inner(state, placement, true, SourceScope::Unscoped)
    }

    /// [`Self::selection_transfer_sources_with_tag_keys`] と同じだが、保持フィルター
    /// （#1347）の照合語をフォルダーの項目へ付ける（#2229）。
    ///
    /// **この入口を通してよいのはコピー / 移動の実入口だけ。** 呼び分けは
    /// [`Self::selection_sources_inner`] の doc にまとめてある。
    pub(super) fn selection_transfer_sources_scoped_with_tag_keys(
        state: &mut WindowState,
        placement: TransferPlacement,
    ) -> Result<(Vec<TransferSource>, TagSourceKeys), SourceResolveFailure> {
        Self::selection_sources_inner(state, placement, true, SourceScope::Held)
    }

    /// [`Self::selection_transfer_sources_with_tag_keys`] と同じだが、利用者が選んだ保存フィルター
    /// （#1451）の条件 `query` で対象を絞る——フォルダーの項目には `query` をマスクとして付け、
    /// 一覧で直接選んだファイルは条件に一致するものだけを残す。
    ///
    /// 呼んでよいのは条件付きコピー / 移動（`copy-filtered` / `move-filtered`）の入口だけ。
    /// 保持フィルターのマスク（[`Self::selection_transfer_sources_scoped_with_tag_keys`]）とは
    /// 重ねない——ここで効くのは選んだ条件だけである。
    pub(super) fn selection_transfer_sources_filtered_with_tag_keys(
        state: &mut WindowState,
        placement: TransferPlacement,
        query: &str,
    ) -> Result<(Vec<TransferSource>, TagSourceKeys), SourceResolveFailure> {
        Self::selection_sources_inner(state, placement, true, SourceScope::Explicit(query))
    }

    /// [`Self::selection_transfer_sources_with_tag_keys`] と同じだが、利用者がその場で打った
    /// 除外パターン（#1406）で対象から落とす——フォルダーの項目には除外パターンをマスクとして
    /// 付け、一覧・ツリーで直接選んだ項目のうち一致するものは最初から落とす
    /// （[`retain_not_excluded`]）。
    ///
    /// 呼んでよいのは除外してコピー / 移動（`copy-excluding` / `move-excluding`）の入口だけ。
    /// 保持フィルター・条件付き転送のマスクとは重ねない——ここで効くのは打った除外パターン
    /// だけである。
    pub(super) fn selection_transfer_sources_excluded_with_tag_keys(
        state: &mut WindowState,
        placement: TransferPlacement,
        patterns: &crate::domain::exclude_patterns::ExcludePatterns,
    ) -> Result<(Vec<TransferSource>, TagSourceKeys), SourceResolveFailure> {
        Self::selection_sources_inner(state, placement, true, SourceScope::Exclude(patterns))
    }

    /// [`Self::selection_transfer_sources`] /
    /// [`Self::selection_transfer_sources_with_tag_keys`] /
    /// [`Self::selection_transfer_sources_scoped_with_tag_keys`] の本体。
    ///
    /// `scope` が [`SourceScope::Held`] のときは、保持フィルター（#1347）が張られ設定
    /// `[filter] held_scopes_operations` がオンなら
    /// （[`OmnibarController::held_scope_mask`]）、**一覧の通常経路（ツリーにフォーカスが無く、
    /// かつ横断集約一覧でない）で解決したフォルダーの項目**にだけ
    /// [`TransferSource::with_subtree`] を付ける。
    ///
    /// `scope` が [`SourceScope::Explicit`] のとき（条件付きコピー / 移動, #1451）は、経路を
    /// 問わず**フォルダーの項目すべて**にその条件をマスクとして付け、一覧で直接選んだファイルは
    /// 条件に一致するものだけを残す（[`Self::pane_selection_entries_matching`]）。ツリーの
    /// ノードは常にフォルダーなので落とす行が無い。保持フィルターと違って利用者がその場で
    /// 条件を名指ししているので、「見えているものだけ」という一覧経路の限定は要らない。
    ///
    /// # どの入口が [`SourceScope::Held`] か（#2229）
    ///
    /// 保持フィルターは「今画面に見えているものだけを対象にする」という利用者の意図表明
    /// なので、**利用者がコピー / 移動として選ぶ入口**（メニュー・キー・内部 D&D・登録
    /// フォルダーへの転送）にだけ付ける。他の動詞へは付けない——理由は動詞ごとに違う。
    ///
    /// - **削除**は運ぶ量を絞る操作ではなく、絞ったつもりで消し残すほうが被害が大きい
    ///   （保持フィルターは効かせない。条件で絞る削除は、条件を名指しして毎回確認する
    ///   `delete-filtered` が別に受け持つ, #2240）。
    /// - **リンク作成**はショートカット / シンボリックリンクを 1 つ作るだけで、配下の展開が
    ///   関わらない。
    /// - **新規フォルダーへ移動**（[`Self::plan_move_into_new_dir`]）は「作った直後の空フォル
    ///   ダーへ一式を移す」操作で、マスクで一部だけ移すと空にならない前提が崩れる。
    /// - **引き上げ**（`Descend::Lift`）はフォルダーの配下を列挙する操作ではなく、`mask` は
    ///   `Descend::Lift` と併用しても無視される（[`TransferSource::subtree`] の doc）。
    /// - **クリップボード**は出所タブの素性（保持フィルターの照合語）が OS クリップボードの
    ///   境界を越えて運べない——コピーした瞬間のタブが後で閉じても、貼り付け時点でその文字列を
    ///   引ける保証が無い。
    ///
    /// [`OmnibarController::held_scope_mask`]: crate::presentation::windows::window_state::OmnibarController::held_scope_mask
    fn selection_sources_inner(
        state: &mut WindowState,
        placement: TransferPlacement,
        with_tag_keys: bool,
        scope: SourceScope<'_>,
    ) -> Result<(Vec<TransferSource>, TagSourceKeys), SourceResolveFailure> {
        // 条件付きの転送（#1451）は、一覧で直接選んだファイルを条件で落としてから始める。
        // 以降の組み立て（タグの出所キー・配置）は残った行だけを見るので、落とした行が
        // どこかへ紛れ込む経路が無い。
        let items = match scope {
            SourceScope::Explicit(query)
                if state.ui.layout_state.last_focused_pane != FocusedPane::TreeView =>
            {
                Self::pane_selection_entries_matching(state, query)
            }
            // 除外パターン（#1406）はツリー起点でも一覧経路でも同じ規則で落とす——名前 1 段の
            // 照合なので、条件付き転送（#1451）のように一覧限定の絞り込みにする理由が無い。
            SourceScope::Exclude(patterns) => {
                retain_not_excluded(Self::selection_operation_entries(state), patterns)
            }
            _ => Self::selection_operation_entries(state),
        };
        if items.is_empty() {
            return Ok((Vec::new(), TagSourceKeys::default()));
        }
        let mut placement = placement;
        // 保持フィルターのマスク（#2229）を付けてよいのは、ツリーが起点でなく横断集約一覧でも
        // ない通常の一覧経路だけ。フラグは下の分岐でしか確定しないので、ここで確定させて
        // `apply_placement` の後で読む。
        let mut list_scope = false;
        let sources = if state.ui.layout_state.last_focused_pane == FocusedPane::TreeView {
            let vpath = TreeController::get_tree_selected_vpath(state)
                .ok_or(SourceResolveFailure::TreeNode)?;
            let fs = Self::resolve_node_fs(state, &vpath).ok_or(SourceResolveFailure::TreeNode)?;
            Self::same_fs_sources(&items, &fs)
        } else {
            let active_index = state.ui.pane_manager.active_pane_index();
            let current = state.ui.pane_manager.panes[active_index]
                .get_current_path()
                .clone();
            if crate::application::navigator::is_cross_fs_listing(&current) {
                // 横断集約一覧の所在は**絶対**（#1318）——起点が無いので相対にしようがない。
                // これを階層再現（#1645）へ渡すと、宛先の下に `C:` という名前のフォルダーを
                // 作ろうとして必ず失敗する（`:` は Windows のファイル名に使えない）。集中複写
                // （#1479）でも同じで、畳むと `C:\work_a.txt` という名前にできない綴りになる。
                // 素のコピー / 移動へ倒す。
                placement = TransferPlacement::Flat;
                Self::cross_fs_listing_sources(state, &items)?
            } else if current.is_recycle_bin() {
                // ごみ箱（基点にした検索を含む）の行は `C:\$Recycle.Bin\{SID}\$R…`＝削除済み項目の
                // 内部表現で、ペインの FS（`ShellFileSystem`）は読めず、ローカル FS で引き直しても
                // 元の名前では見つからない。複製・移動の出所にできないので、空の宛先フォルダーを
                // 残す前に入口で断る（#2408。戻すのは「元に戻す」の仕事）。
                return Err(SourceResolveFailure::RecycleBinItems);
            } else if Self::is_shell_listing(&current) {
                // Shell 一覧（`shell:Desktop` 等）の行の `FileItem.path` は
                // `SIGDN_DESKTOPABSOLUTEPARSING`＝実ファイルシステムのパス（#1564）なのに、
                // ペインの FS は読み書きの能力を持たない `ShellFileSystem`。そのまま出所にすると
                // `open_read` が無く「Read operation is not supported」で失敗し、宛先に空の
                // フォルダーだけが残る（#2408）。行ごとに実パスへ引き直し、ローカル FS を出所にする。
                list_scope = true;
                Self::shell_listing_sources(state, &items)?
            } else {
                list_scope = true;
                let fs = state.ui.pane_manager.panes[active_index].get_current_fs();
                Self::same_fs_sources(&items, &fs)
            }
        };
        // タグの出所キー（#2069）は**境界形へ落とす前**の `items` から、`apply_placement` の前に
        // 組む。`items` と `sources` は同順・同数（`apply_placement` が既に前提にしている）。
        let tag_keys = if with_tag_keys {
            TagController::transfer_tag_keys(
                state,
                items
                    .iter()
                    .zip(&sources)
                    .map(|((item_path, name, _, _), src)| {
                        (
                            item_path.as_path(),
                            name.as_str(),
                            &src.fs,
                            src.path.clone(),
                        )
                    }),
            )
        } else {
            TagSourceKeys::default()
        };
        // 区切り文字を設定から引くのは**畳むと決まってから**（#1479）。他の配置では 1 度も
        // 使わない値のために `config_repository.load()` を払わない。
        let separator = match placement {
            TransferPlacement::Flatten => super::flatten_separator(state),
            _ => crate::domain::file_name::DEFAULT_FLATTEN_SEPARATOR,
        };
        let mut sources = Self::apply_placement(sources, &items, placement, separator);
        // 配下を絞る条件（#2229 / #1451 / #1406）は最後に付ける。フォルダーの項目にだけ載せる
        // （トップレベルで直接選んだファイルは `TransferSource::subtree` の doc のとおり
        // 絞らない——条件付き転送・除外してコピー / 移動では上で既に落としてある）。
        //
        // 例外（#2577）: 条件付きの転送・削除の条件がメタデータ条件（`width:` 等）を含むときは、
        // 直接選んだファイルにも載せる。上の `pane_selection_entries_matching` は UI スレッドで
        // 値を読めないので安い条件でしか落とせず、残りの評価はジョブの展開
        // （`flatten_descend::expand_descended`）がファイルに付いたマスクで行う。
        let mask_files_too = matches!(scope, SourceScope::Explicit(query)
            if crate::application::item_condition::ItemCondition::parse_for_listing(query)
                .condition
                .reads_metadata());
        let subtree: Option<SubtreeFilter> = match scope {
            SourceScope::Unscoped => None,
            SourceScope::Held if list_scope => {
                crate::presentation::windows::window_state::OmnibarController::held_scope_mask(
                    state,
                )
                .map(SubtreeFilter::Include)
            }
            SourceScope::Held => None,
            SourceScope::Explicit(query) => Some(SubtreeFilter::Include(query.to_string())),
            SourceScope::Exclude(patterns) => Some(SubtreeFilter::Exclude(patterns.clone())),
        };
        if let Some(subtree) = subtree {
            sources = sources
                .into_iter()
                .zip(&items)
                .map(|(source, (_, _, _, is_dir))| {
                    if *is_dir || mask_files_too {
                        source.with_subtree(Some(subtree.clone()))
                    } else {
                        source
                    }
                })
                .collect();
        }
        Ok((sources, tag_keys))
    }

    /// アクティブペインの一覧の選択のうち、フォルダーと、条件 `query` に一致するファイルだけを
    /// 項目列にする（条件付きコピー / 移動, #1451）。
    ///
    /// 照合はジョブ側の展開（`flatten_descend::expand_masked`）と同じ [`ItemCondition`] で行う
    /// ——一覧で直接選んだファイルとフォルダーの配下で、同じ条件の読み方が食い違わないように。
    /// 条件が 1 つも残らない（`content:` だけ等）ときは入口
    /// （[`Self::handle_transfer_filtered`]）が先に断るので、ここへは来ない。
    ///
    /// メタデータ条件（`width:` 等, #2572）は [`ItemCondition::parse`] が落とすので、ここでは
    /// 名前・サイズ・日付などの安い条件だけで落とす（UI スレッドで値を読まない）。残ったファイルは
    /// `selection_sources_inner` がマスクを付けてジョブの展開に評価させる（#2577）。
    ///
    /// [`ItemCondition`]: crate::application::item_condition::ItemCondition
    /// [`ItemCondition::parse`]: crate::application::item_condition::ItemCondition::parse
    pub(super) fn pane_selection_entries_matching(
        state: &WindowState,
        query: &str,
    ) -> Vec<SelectionEntry> {
        let parsed = crate::application::item_condition::ItemCondition::parse(query);
        let matcher = parsed.condition.matcher();
        state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
            .get_selected_file_items()
            .into_iter()
            .filter(|item| item.is_dir() || matcher.matches(item, &item.name.to_lowercase()))
            .map(|item| {
                let is_dir = item.is_dir();
                (item.path, item.name, item.relative_dir, is_dir)
            })
            .collect()
    }

    /// 全項目が同一 FS の選択を項目列へ組み立てる。配置は [`Self::apply_placement`] が後から載せる。
    fn same_fs_sources(
        items: &[SelectionEntry],
        fs: &std::sync::Arc<dyn crate::domain::FileSystem>,
    ) -> Vec<TransferSource> {
        let (paths, names) = unzip_items(
            items
                .iter()
                .map(|(path, name, _, _)| (path.clone(), name.clone()))
                .collect(),
        );
        TransferSource::all_from(paths, names, fs)
    }

    /// 一覧が載せた所在を `sources` へ写す（#1645 / #1479）。`items` と `sources` は同順・同数。
    ///
    /// 階層再現は所在を**サブフォルダーの列**へ、集中複写 / 集中移動は所在を**名前の頭**へ
    /// 写す。どちらも同じ材料（[`FileItem::relative_dir`]）から決まるので、写す場所を 1 つに
    /// 保つ。`separator` は集中複写のときだけ効く。
    ///
    /// [`FileItem::relative_dir`]: crate::domain::FileItem::relative_dir
    ///
    /// 集中複写 / 集中移動は、**フォルダーには降下の指示も載せる**（#1984）。マークされたのが
    /// フォルダーなら、配下全階層のファイルを 1 件 1 項目へ展開してから運ぶ——展開はジョブ層
    /// （`job_manager::flatten_descend`）が `group_transfer_items` の前で行う。ファイルに載せ
    /// ないのは、`is_redundant_transfer` が降下対象を「決して冗長でない」と扱うため——ファイル
    /// にも載せると、出所の親を宛先にした転送が門番を素通りする。
    pub(super) fn apply_placement(
        sources: Vec<TransferSource>,
        items: &[SelectionEntry],
        placement: TransferPlacement,
        separator: char,
    ) -> Vec<TransferSource> {
        match placement {
            TransferPlacement::Flat => sources,
            TransferPlacement::KeepFolders => sources
                .into_iter()
                .zip(items)
                .map(|(source, (_, _, rel, _))| source.with_rel_dir(rel.as_ref()))
                .collect(),
            TransferPlacement::Flatten => sources
                .into_iter()
                .zip(items)
                .map(|(source, (_, name, rel, is_dir))| {
                    let source = source.with_flattened_name(rel.as_ref(), name, separator);
                    if *is_dir {
                        source.with_descend(Some(crate::domain::file_system::Descend::Flatten {
                            separator,
                        }))
                    } else {
                        source
                    }
                })
                .collect(),
        }
    }

    /// 横断集約一覧の選択を項目ごとに解決する（#1644）。**全行を回して**解決できない行数を数え、
    /// 1 件でもあれば `Err`（解決できない行数と先頭の名前, #2115）。
    fn cross_fs_listing_sources(
        state: &mut WindowState,
        items: &[SelectionEntry],
    ) -> Result<Vec<TransferSource>, SourceResolveFailure> {
        let active_index = state.ui.pane_manager.active_pane_index();
        let mut sources = Vec::with_capacity(items.len());
        let mut unresolved_count = 0usize;
        let mut first_unresolved_name: Option<String> = None;
        for (path, name, _, _) in items {
            let vpath = VirtualPath::from_string(&path.to_string_lossy());
            let fs = match state.ui.pane_manager.panes[active_index]
                .active_tab_mut()
                .navigator
                .resolve_fs(&vpath)
            {
                Ok(fs) => fs,
                Err(e) => {
                    log::error!("合成一覧の項目 {} の FS を解決できない: {}", name, e);
                    unresolved_count += 1;
                    if first_unresolved_name.is_none() {
                        first_unresolved_name = Some(name.clone());
                    }
                    continue;
                }
            };
            sources.push(TransferSource {
                path: vpath.fs_boundary_path(),
                name: name.clone(),
                fs,
                rel_dir: Vec::new(),
                // 配置は `apply_placement` が後から載せる（この経路は必ず `Flat` へ倒れる）。
                dest_name: None,
                descend: None,
                subtree: None,
            });
        }
        if let Some(first_name) = first_unresolved_name {
            return Err(SourceResolveFailure::CrossListingRows {
                count: unresolved_count,
                first_name,
            });
        }
        Ok(sources)
    }

    /// カレントが **Shell 一覧**（`shell:Desktop` 等の [`VirtualPath::Shell`]、ごみ箱を除く）か
    /// （#2408）。行の解析名は実パスで、ペインの `ShellFileSystem` ではなくローカル FS で運ぶ。
    ///
    /// ごみ箱と判定されない綴り（`shell:RecycleBinFolder`。直打ちは遷移の合流点で GUID の解析名へ
    /// 揃う（#2416）が、列挙に失敗したタブの再読込など正規化を通らない経路では別名が残る）は
    /// ここを真で通る。その行は
    /// 内部表現なので、出所の解決（[`Self::shell_listing_sources`]）と `CF_HDROP` の組み立て
    /// （[`Self::drag_source_local_paths`]）が**行側で**断る。
    pub(crate) fn is_shell_listing(current: &VirtualPath) -> bool {
        current.is_shell() && !current.is_recycle_bin()
    }

    /// 一覧の行が、カレントの FS ではなく**行ごとに実 FS を引く**一覧か（#1644 / #2408）。
    /// 横断集約一覧（`pinned://` / `tag://{id}`）と Shell 一覧の 2 つ。
    ///
    /// コマンドの有効判定（`CommandContext::rows_resolve_own_fs`）の材料。転送の出所解決
    /// （[`Self::selection_sources_inner`]）が per-item に解く一覧と**同じ集合**を答える——ずれると、
    /// 移動・削除が「実行すれば成立するのにメニューでは淡色」（またはその逆）になる。
    ///
    /// **`sync://` だけは `is_cross_fs_listing` でも偽にする**（#2440）。行は行ごとに FS を引く
    /// （コピーは通る）が、同期ルートの移動・削除は門番（`synced_root_selection`）が拒否する
    /// ので、メニューでは開かない——押せるのに断られる、を作らない。
    pub(crate) fn rows_resolve_own_fs(current: &VirtualPath) -> bool {
        (crate::application::navigator::is_cross_fs_listing(current)
            && !crate::presentation::utils::is_synced_root(current))
            || Self::is_shell_listing(current)
    }

    /// Shell 一覧（`shell:Desktop` 等）の選択を、実パスの行ごとにローカル FS の出所へ写す（#2408）。
    ///
    /// 行の解析名が実ファイルシステムの絶対パス（ごみ箱の内部表現を除く）なら出所はローカル FS。
    /// そうでない行（`::{GUID}` のコントロールパネル項目等）は**全行を回して**数え、1 件でも
    /// あれば `Err`（行数と先頭の名前）——解決できた分だけ運ぶと、選んだうちの一部が黙って
    /// 転送される（[`Self::cross_fs_listing_sources`] と同じ規則）。
    ///
    /// `TransferSource::path` には**行の `PathBuf` をそのまま**入れる。判定には
    /// `to_string_lossy` を通すが、未対サロゲートを含む名前（#1789）を U+FFFD へ置換した
    /// 別パスを運んではならない。
    ///
    /// `TransferSource::name` は行の表示名でなく**パス末尾（実名）**にする（#2414）。行の `name` は
    /// `SIGDN_PARENTRELATIVEFORUI` で、拡張子の非表示設定で拡張子が落ち、`desktop.ini` の
    /// `LocalizedResourceName` で別名にもなる。`CreateLinksJob` と引き上げの Undo 戻し
    /// （`flatten_descend`）は `name` を宛先名に使うので、表示名のままだと拡張子の無い
    /// 別名のファイルを作ってしまう。取れなければ（ルート等）行の `name`。
    fn shell_listing_sources(
        state: &WindowState,
        items: &[SelectionEntry],
    ) -> Result<Vec<TransferSource>, SourceResolveFailure> {
        let mut sources = Vec::with_capacity(items.len());
        let mut bad_count = 0usize;
        let mut first_bad_name: Option<String> = None;
        for (path, name, _, _) in items {
            let vpath = VirtualPath::from_string(&path.to_string_lossy());
            // ごみ箱の内部表現の行は、カレントがごみ箱と判定されない綴り（正規化（#2416）を通らずに
            // 残った `shell:RecycleBinFolder` は `is_recycle_bin` が偽）でも
            // ごみ箱の行として断る——この形の行を並べるのはごみ箱だけで、案内も同じにする。
            if vpath.is_recycle_bin_internal() {
                return Err(SourceResolveFailure::RecycleBinItems);
            }
            let is_fs_path = matches!(&vpath, VirtualPath::Physical(p) if p.is_absolute());
            if !is_fs_path {
                bad_count += 1;
                if first_bad_name.is_none() {
                    first_bad_name = Some(name.clone());
                }
                continue;
            }
            sources.push(TransferSource {
                path: path.clone(),
                name: path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| name.clone()),
                fs: state.services.file_system.clone(),
                rel_dir: Vec::new(),
                // 配置は `apply_placement` が後から載せる。
                dest_name: None,
                descend: None,
                subtree: None,
            });
        }
        if let Some(first_name) = first_bad_name {
            return Err(SourceResolveFailure::NotFileSystemRows {
                count: bad_count,
                first_name,
            });
        }
        Ok(sources)
    }

    /// 転送元候補を `VirtualPath` として解決する（ルート判定専用, #1164）。
    ///
    /// [`get_selected_items`](Self::get_selected_items) が返す `PathBuf` ではルートを判定できない。
    /// ツリーの `to_path_buf()` は GD / Box で**末尾 ID しか返さず**（`root` / `0`）、
    /// URL 系クラウドの `https://…` は Windows では `is_absolute()` が偽なので、
    /// 「親のない絶対パス」というローカル前提のガードを素通りする（本 Issue の実害）。
    ///
    /// ツリーは `item_map` のフル `VirtualPath` をそのまま使う。一覧は項目パス（FS が返した
    /// 正規形）を `from_string` で復元する——疑似ルート一覧（`cloud://` / `sharepoint-site://`
    /// 等）の項目はルートそのものだが、`from_string` は親チェーンを持たないので
    /// [`VirtualPath::is_root_location`] 側が ID ベースをルート ID 一致で判定している。
    fn selected_source_vpaths(state: &WindowState) -> Vec<VirtualPath> {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => TreeController::get_tree_selected_vpath(state)
                .into_iter()
                .collect(),
            FocusedPane::ListView => state.ui.pane_manager.panes
                [state.ui.pane_manager.active_pane_index()]
            .get_selected_paths()
            .iter()
            .map(|p| VirtualPath::from_string(&p.to_string_lossy()))
            .collect(),
        }
    }

    /// 転送元にルート（ドライブ／クラウドサービスのルート／セクション見出し）が混ざっているか
    /// （#1164）。真なら投入せずに拒否する。
    pub(super) fn selection_contains_root(state: &WindowState) -> bool {
        Self::selected_source_vpaths(state)
            .iter()
            .any(|vp| vp.is_root_location())
    }

    /// 反対ペイン（1 ペインなら入力したパス）へコピー / 移動する。
    ///
    /// `placement` は宛先での配置（#1645）。[`TransferPlacement::KeepFolders`] のときだけ、
    /// 一覧が載せた所在を宛先の下に再現する（階層再現コピー / 移動）。それ以外の入口
    /// （D&D・貼り付け・登録フォルダーへの転送）は従来どおり [`TransferPlacement::Flat`]。
    ///
    /// 宛先の決め方は 3 通りで、分岐は**ここ 1 か所**（#1403）:
    ///
    /// - 2 ペインで設定 `[confirmations] ask_transfer_destination` が**オフ（既定）**なら、
    ///   反対ペインの現在フォルダーへ即投入する（現行挙動）。
    /// - 2 ペインで**オン**なら、反対ペインの現在フォルダーを初期値にした宛先入力ダイアログを
    ///   挟む。そのまま Enter なら上と同じ結果、書き換えれば任意の場所へ運べる。
    /// - 1 ペインなら設定にかかわらず、現在フォルダーを初期値にして尋ねる（元からの挙動）。
    ///
    /// 設定が効くのはこの入口だけ。D&D・貼り付け・登録フォルダーへの転送は宛先が操作そのもので
    /// 決まっているので、尋ねる意味が無い。
    pub fn handle_transfer_paths(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
        placement: TransferPlacement,
    ) {
        Self::transfer_paths_inner(state, window, is_move, placement, false, None);
    }

    /// 条件付きコピー / 移動（#1451）。`copy-filtered` / `move-filtered` のポップアップで
    /// 選んだ保存フィルターの条件 `query` で対象を絞り、反対ペインへ運ぶ。
    ///
    /// 絞り方は [`Self::selection_transfer_sources_filtered_with_tag_keys`]——フォルダーの配下は
    /// 条件に一致するファイルだけを階層を保って運び（#2229 と同じ展開）、直接選んだファイルは
    /// 一致するものだけを運ぶ。宛先の決め方・門番は [`Self::handle_transfer_paths`] と同じ。
    ///
    /// 条件として使えない登録は**投入せずに断る**:
    ///
    /// - 既知キーなのに値が読めないトークン（`after:tomorrow` / `size:big` 等）。即時フィルター
    ///   は入力途中に優しくするため黙って条件なしへ倒すが、運ぶ入口でそれを許すと、日付や
    ///   サイズで外すつもりだったものまで運ぶ。
    /// - 照合から落ちるトークン（`content:` / `empty:` / `tag:`——一覧の表示と同じく
    ///   [`ItemCondition::parse`] が落とす）を**1 つでも**含む。他の条件と混ざっていても断る
    ///   ——`*.log content:ERROR` を黙って `*.log` として運ぶと、確認の本文には元の文字列が
    ///   出るので内容の条件まで効いたと誤読させる（「絞ったつもりで余分に運ぶ」）。
    /// - 条件が 1 つも残らない（空の登録）。そのまま運ぶと「絞ったつもりで全部運ぶ」になる。
    /// - 名前部が読めない正規表現（`m/…` の閉じ忘れ）。部分一致へ倒すと利用者の意図と違う
    ///   ものが運ばれる。
    pub fn handle_transfer_filtered(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
        query: &str,
    ) {
        // 選択が空なら黙って戻る（`transfer_paths_inner` と同じ規則）。条件の検査より前に
        // 置く——何も選んでいないのに登録の不備を咎めない。
        if Self::selection_operation_items(state).is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        let message = filtered_refusal_message(query);
        if let Some(message) = message.as_deref() {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                message,
            );
            LayoutController::restore_focus(state);
            return;
        }
        Self::transfer_paths_inner(
            state,
            window,
            is_move,
            TransferPlacement::Flat,
            false,
            Some(TransferFilter::Query(query)),
        );
    }

    /// 除外してコピー / 移動（#1406）。`copy-excluding` / `move-excluding` の入口。
    ///
    /// 選択が空なら黙って戻る（`handle_transfer_filtered` と同じ規則）。**ダイアログを開くのは
    /// 投函してから**（[`Self::open_transfer_excluding`]）——`&mut WindowState` を握ったままでは
    /// モーダルを開けない（[`Self::confirm_transfer_and_submit`] / `ArchivePasswordController::open_entry`
    /// と同じ作法、#1725 / #1942）。
    pub fn handle_transfer_excluding(state: &mut WindowState, window: HWND, is_move: bool) {
        if Self::selection_operation_items(state).is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        Self::post_modal(window, ModalDialogKind::ExcludeTransfer { is_move });
    }

    /// 除外してコピー / 移動の本体（[`ModalDialogKind::ExcludeTransfer`] の配送先, #1942）。
    ///
    /// 借用を「開く前 / モーダル中 / 閉じた後」の 3 区間へ割る（`open_create_dir` と同じ形）。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn open_transfer_excluding(window: HWND, is_move: bool) {
        // --- 1. 開く前 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let dialog_service = state.services.dialog_service.clone();
        let font = state.ui.theme_state.ui_font.unwrap_or_default();
        // 履歴は `HistoryManager` が持ち、終了時の `save_config` が `[history]` ごと書き出す
        // （入力履歴と同じ経路。設定ファイルを直接書くと、終了時の丸ごと差し替えで消える）。
        let history = state
            .services
            .history_manager
            .get_exclude_patterns()
            .unwrap_or_default();
        let initial = history.first().cloned().unwrap_or_default();

        // --- 2. モーダル中: `WindowState` の借用はゼロ ---
        let input =
            dialog_service.show_exclude_pattern_dialog(window, is_move, &initial, &history, font);

        // --- 3. 閉じた後: 取り直してから続きをやる ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        Self::finish_transfer_excluding(state, window, is_move, input);
    }

    /// 除外パターンのダイアログを閉じた後（[`Self::open_transfer_excluding`] の 3 区間目）。
    ///
    /// `input` が `None`（キャンセル）または空欄（`;` だけ等）なら何も転送しない——空欄の確定は
    /// キャンセルと同じ扱い（「除外なしのコピー」は通常のコピーの入口がある）。読めない
    /// パターンは理由を知らせて転送しない。読めたら履歴へ積み、除外付きで転送へ進む。
    pub(super) fn finish_transfer_excluding(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
        input: Option<String>,
    ) {
        use crate::domain::exclude_patterns::{ExcludePatternError, ExcludePatterns};

        let Some(input) = input else {
            LayoutController::restore_focus(state);
            return;
        };
        let patterns = match ExcludePatterns::parse(&input) {
            Ok(Some(patterns)) => patterns,
            Ok(None) => {
                LayoutController::restore_focus(state);
                return;
            }
            Err(ExcludePatternError::PathSeparator(pattern)) => {
                crate::presentation::error_notification::ErrorPresenter::post_message(
                    window,
                    &crate::fl!("error-title-default"),
                    &crate::fl!("error-exclude-pattern-path", pattern = pattern),
                );
                LayoutController::restore_focus(state);
                return;
            }
        };

        // 読めた入力は履歴へ積む（#1406）。原文（`patterns.source()`）を先頭へ、重複は除去。
        if let Err(e) = state
            .services
            .history_manager
            .add_exclude_pattern(patterns.source())
        {
            log::warn!("除外パターン履歴の更新に失敗: {e}");
        }

        Self::transfer_paths_inner(
            state,
            window,
            is_move,
            TransferPlacement::Flat,
            false,
            Some(TransferFilter::Exclude(&patterns)),
        );
    }

    /// 別名でコピー / 移動（#1473 第 1 段階）。`copy-as` / `move-as` の入口。
    ///
    /// 対象は**1 件だけ**。2 件以上なら断って知らせる（複数件のワイルドカード変換は第 2 段階で、
    /// この入口は受け付けない）。宛先入力ダイアログを**ペイン数や `ask_transfer_destination` に
    /// 依らず**開き、宛先の下に「名前」の行（初期値＝出所の項目名）を出す。それ以外の門番
    /// （ルート・出所 FS・読み取り専用）と投入の経路は [`Self::handle_transfer_paths`] と同じ。
    pub fn handle_transfer_as(state: &mut WindowState, window: HWND, is_move: bool) {
        Self::transfer_paths_inner(state, window, is_move, TransferPlacement::Flat, true, None);
    }

    /// フォルダーの中身を引き上げ（#1439）。一覧で選んだフォルダー（複数可）の直下の子を
    /// カレントへ move し、空になった器を消す。展開は投入後にジョブ層が行う
    /// （`job_manager::flatten_descend`、[`Descend::Lift`]）。
    ///
    /// 対象は**一覧の選択だけ**（[`Self::pane_selection_entries`]。書庫の中からの取り出し
    /// #1364 と同型）——ツリーのノードは対象にしない。宛先は常にアクティブペインのカレント
    /// なので、`is_redundant_transfer`（出所の親 == 宛先で早期終了する判定）は**通さない**。
    /// 引き上げは定義上「出所の親 == 宛先」であり、`descend` を見ずに判定すれば必ず冗長と
    /// 出て何も投入されなくなる——冗長判定そのものが意味を持たない操作である。
    ///
    /// 確認は**設定に関わらず常に出す**（[`Self::submit_transfer_with_policy`] の門番。
    /// Files の Flatten と同じ、破壊的操作の扱い）。
    pub fn handle_lift_contents(state: &mut WindowState, window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let current = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .clone();

        let items = Self::pane_selection_entries(state);
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // 宛先はカレントそのものなので実体が要る（検索結果やタグ集約のような合成ビュー、
        // 横断集約一覧は不可）。
        if current.is_synthetic_view()
            || crate::application::navigator::is_cross_fs_listing(&current)
        {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-transfer-into-view"),
            );
            LayoutController::restore_focus(state);
            return;
        }

        if Self::selection_contains_root(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-root-not-transferable"),
            );
            LayoutController::restore_focus(state);
            return;
        }

        if items.iter().any(|(_, _, _, is_dir)| !is_dir) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-lift-folders-only"),
            );
            LayoutController::restore_focus(state);
            return;
        }

        // Shell 一覧（`shell:Desktop` 等、ごみ箱を除く）の行は実パスで、ペインの FS は
        // `ShellFileSystem`（#2414）。出所は転送（#2408）と同じくローカル FS へ解き、宛先は
        // カレント（`::{GUID}`）でなく**行の親**。親が割れる（ユーザーとパブリックの
        // デスクトップ）なら 1 つに定まらないので断る。
        let (sources, fs, dest, shell_tag_keys) = if Self::is_shell_listing(&current) {
            let sources = match Self::shell_listing_sources(state, &items) {
                Ok(sources) => sources,
                Err(failure) => {
                    Self::notify_source_resolve_failure(state, window, &failure);
                    return;
                }
            };
            let Some(parent) = shell_listing_common_parent(&items) else {
                crate::presentation::error_notification::ErrorPresenter::post_message(
                    window,
                    &crate::fl!("error-title-default"),
                    &crate::fl!("error-lift-scattered"),
                );
                LayoutController::restore_focus(state);
                return;
            };
            let tag_keys = TagController::transfer_tag_keys(
                state,
                items
                    .iter()
                    .zip(&sources)
                    .map(|((item_path, name, _, _), src)| {
                        (
                            item_path.as_path(),
                            name.as_str(),
                            &src.fs,
                            src.path.clone(),
                        )
                    }),
            );
            (
                sources,
                state.services.file_system.clone(),
                VirtualPath::from_physical(parent),
                Some(tag_keys),
            )
        } else {
            let fs = state.ui.pane_manager.panes[active_idx].get_current_fs();
            (Self::same_fs_sources(&items, &fs), fs, current, None)
        };
        let sources: Vec<TransferSource> = sources
            .into_iter()
            .map(|s| s.with_descend(Some(Descend::Lift)))
            .collect();

        if !Self::sources_writable_or_warn(state, &sources) {
            return;
        }

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("progress-operation-lift")));
        let undo_src_dir = Self::selection_src_parent_for(state, FocusedPane::ListView);
        // タグの出所キー（#2069）は一覧固定の経路と同じく listing から組む（一覧の行は書庫内部
        // パスで落ちていない）。この表に直接載るのは選択フォルダー（親）だけだが、引き上げで
        // 展開された子は `DescendedPlacement::top_src` から親のキーへ結び付けて追従する
        // （`tag_follow::descended_source_key`）。ここで親のキーを落とすと子も追従しなくなる。
        // 表の鍵は `(出所 FS, 境界パス)`（#2073）なので、ジョブへ渡す項目列の FS をそのまま添える。
        let tag_keys = shell_tag_keys.unwrap_or_else(|| {
            let src_listing = Self::selection_listing_for(state, FocusedPane::ListView);
            crate::application::tag_follow::source_keys_of(
                Some(&src_listing),
                sources
                    .iter()
                    .map(|s| (&s.fs, s.path.as_path(), s.name.as_str())),
            )
        });
        let policy = super::transfer_policy(state);
        Self::submit_transfer_with_policy(
            state,
            true,
            sources,
            dest,
            fs,
            window,
            undo_src_dir,
            tag_keys,
            policy,
            PasteFollowUp::default(),
        );
        LayoutController::restore_focus(state);
    }

    /// `sources` のいずれかが引き上げ（#1439）の展開指示を載せているか。
    ///
    /// [`Self::submit_transfer_with_policy`] が確認の要否に使う——引き上げは設定に関わらず
    /// 常に確認する（[`Self::handle_lift_contents`] の doc）。
    pub(super) fn lifts_contents(sources: &[TransferSource]) -> bool {
        sources.iter().any(|s| s.descend == Some(Descend::Lift))
    }

    /// 保持フィルターのマスク（#2229）が付いた項目が 1 件でもあれば、その照合語を返す。
    ///
    /// 複数件でマスクが食い違うことは無い——付けるのは
    /// [`Self::selection_sources_inner`] が同じ 1 回の呼び出しで全項目に同じ値を配るだけ
    /// なので、最初に見つかった 1 件を返せば足りる。
    ///
    /// **除外パターン（#1406）はここに載せない**——強制確認・確認の注記・進捗の動詞の書き換えは
    /// 「画面に見えている保持フィルターが、利用者の意識の外で転送を絞る」ことへの手当てで、
    /// 除外は利用者が直前のダイアログで打ち込んで確定した条件なので、同じ知らせを重ねない
    /// （確認の要否は通常のコピー / 移動の設定に従う）。
    pub(super) fn masks_scope(sources: &[TransferSource]) -> Option<&str> {
        sources.iter().find_map(|s| s.include_mask())
    }

    /// コピー / 移動の入口の本体。`rename` が真なら別名でコピー / 移動（#1473）。
    fn transfer_paths_inner(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
        placement: TransferPlacement,
        rename: bool,
        filter: Option<TransferFilter<'_>>,
    ) {
        let active_index = state.ui.pane_manager.active_pane_index();
        // 選択が空なら黙って戻る。**ルート判定より前**に置くこと——空の選択に対して
        // 「ルートは転送できません」を出さないため。
        let item_count = Self::selection_operation_items(state).len();
        if item_count == 0 {
            LayoutController::restore_focus(state);
            return;
        }
        // 別名でコピー / 移動は 1 件だけ（#1473）。名前は 1 つしか訊けないので、複数件に
        // 配る手段が無い——複製が複数件で名前を訊かない（#1427）のと同じ形。空の選択より後・
        // ルート判定より前に置くのは、空なら黙って戻る規則を保ちつつ、断る理由を 1 つに
        // するため（2 件のうち 1 件がルートでも、先に言うべきは「1 件だけ」）。
        if rename && item_count > 1 {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-transfer-as-single-only"),
            );
            LayoutController::restore_focus(state);
            return;
        }
        // ルート自体はコピー/移動できない（Explorer 準拠, #656 / #1164）。ドライブ（`C:\`）に
        // 加え、クラウドサービスのルート（ツリーの「Dropbox」ノード等）とセクション見出しも
        // 対象。ここで止めないと FS へ「親のないパス」がそのまま渡り、生の API エラーになる
        // （Dropbox なら `from_path:""` で copy_v2 が HTTP 400）。判断の置き場所は #1102
        // （Graph のドライブルートを入口で弾く）に揃えている。
        if Self::selection_contains_root(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-root-not-transferable"),
            );
            LayoutController::restore_focus(state);
            return;
        }
        // 同期フォルダーのルートは動かせない（#2440）。動かすとクラウド側まで影響する。コピーは
        // 通す。ルート判定の直後に置く——空の選択に言わず、ルートの拒否文言を優先する。
        if is_move && Self::synced_root_selection(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-synced-root-not-movable"),
            );
            LayoutController::restore_focus(state);
            return;
        }
        // 対象と出所 FS は項目ごとに一組で決める（#1545 / #1644）。合成一覧ではローカルと
        // クラウドが混在しうるので、ここで per-item に解決しておく。**ルート判定の後**に置く
        // ——解決はルーターを通す（未サインインのクラウドなら確認、アーカイブなら実体を開く）
        // ので、どのみち弾く対象のためにそれを起こさない。
        // 対象の FS を引けなかった（ツリーならサインアウト・接続断 #1545、合成一覧ならそのピンの
        // サービスを解決できない #1644）ときは合流点（#2115）へ倒す。
        let resolved = match filter {
            Some(TransferFilter::Query(query)) => {
                Self::selection_transfer_sources_filtered_with_tag_keys(state, placement, query)
            }
            Some(TransferFilter::Exclude(patterns)) => {
                Self::selection_transfer_sources_excluded_with_tag_keys(state, placement, patterns)
            }
            None => Self::selection_transfer_sources_scoped_with_tag_keys(state, placement),
        };
        let (sources, tag_keys) = match resolved {
            Ok(sources_and_keys) => sources_and_keys,
            Err(failure) => {
                Self::notify_source_resolve_failure(state, window, &failure);
                return;
            }
        };
        // 条件付きの転送（#1451）/ 除外してコピー・移動（#1406）で、対象が全部条件から外れた
        // （または除外パターンに一致した）。選択は空でないので黙って戻ると「押しても何も
        // 起きない」になる——理由を知らせる。断り文言はどちらで絞ったかで変える。
        if sources.is_empty()
            && let Some(filter) = &filter
        {
            let message = match filter {
                TransferFilter::Query(_) => crate::fl!("error-filtered-transfer-no-match"),
                TransferFilter::Exclude(_) => crate::fl!("error-excluded-transfer-all-excluded"),
            };
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &message,
            );
            LayoutController::restore_focus(state);
            return;
        }
        // 移動は出所の削除を伴うので、読み取り専用の場所（アーカイブ等）からは行えない（#1328）。
        // コピーは同じ状況でも正当（書庫の中身を外へ取り出す）ため、`is_move` のときだけ見る。
        // **1 つでも**書き込み不可があれば止める——消せない項目が混ざった選択は、選択全体
        // としては move が成立しない（`evaluate_drop` の `SrcReadOnly` と同じ規則, #1644）。
        // 宛先側の可否は転送経路（`evaluate_drop` の `DestReadOnly`）が持つ。
        if is_move && !Self::sources_writable_or_warn(state, &sources) {
            return;
        }

        let dual = state.ui.pane_manager.panes.len() > 1;
        let target_index = if !dual {
            active_index
        } else if active_index == 0 {
            1
        } else {
            0
        };

        // 2 ペインで宛先の確認を求められていなければ、反対ペインへ即投入する（現行挙動）。
        // 設定を解くのは 2 ペインのときだけ——1 ペインは元から尋ねるので読む必要が無い。
        // 別名でコピー / 移動（#1473）は名前を訊くのが目的なので、この分岐を通らず常に尋ねる。
        if dual && !rename && !state.confirmation_policy().asks_transfer_destination() {
            let vp = state.ui.pane_manager.panes[target_index]
                .get_current_path()
                .clone();
            // 実体を持たない合成ビュー（検索 #482 / タグ集約 #1318）は宛先にできない。
            // 事前に拒否する（尋ねる側は入力を受けてから同じ判定をする）。
            if vp.is_synthetic_view() {
                crate::presentation::error_notification::ErrorPresenter::post_message(
                    window,
                    &crate::fl!("error-title-default"),
                    &crate::fl!("error-transfer-into-view"),
                );
                LayoutController::restore_focus(state);
                return;
            }
            let dest_fs = state.ui.pane_manager.panes[target_index].get_current_fs();
            // 方針は設定のまま（#2017 の「この転送だけ」を選ぶ場は宛先入力ダイアログなので、
            // 尋ねない経路には選ぶ場が無い）。
            let policy = super::transfer_policy(state);
            Self::submit_resolved_transfer(
                state, window, is_move, sources, vp, dest_fs, policy, tag_keys,
            );
            return;
        }

        // 宛先をダイアログで尋ねる（1 ペイン、または 2 ペインで宛先の確認がオン #1403）。
        // 宛先 FS の解決は `dest_pane_index` のペインのナビゲーターで行う——2 ペインなら
        // 反対ペインで、未編集のまま Enter を押したときに即投入と同じ FS（書庫なら同じ書庫 FS
        // の再利用）へ落ちるようにするため。
        //
        // **初期値は押した時点で確定させる**（PR #2059 レビュー）。投函から配送までの間に
        // 別のキー（`2` の 1 ペイン化やタブ切替）が先に処理されうるので、配送時にペインを読み
        // 直すと「押したときに見ていた反対ペイン」と別の場所が初期値に座る。添字も同じ理由で
        // 失効しうるため、配送側は `get` で引き直して無ければ中止する。
        let initial = state.ui.pane_manager.panes[target_index]
            .get_current_path()
            .to_input_default();
        // 名前欄の初期値は出所の項目名（#1473）。`sources` は 1 件と上で確かめてある。
        // `TransferSource::name` は一覧の項目名そのもの（`same_fs_sources` が `SelectionEntry`
        // から写す）で、フラット ID の FS でも実名と一致する。
        let rename_from = rename.then(|| sources[0].name.clone());
        // **投函して開く**（#1942）——ここは `&mut WindowState` を握った文脈で、モーダルループを
        // 回すと再入した `wnd_proc` が作る借用と重なる。門番を通した `sources` はそのまま
        // 連れていく。
        Self::post_modal(
            window,
            ModalDialogKind::TransferDestination {
                is_move,
                dest_pane_index: target_index,
                initial,
                sources,
                rename_from,
                tag_keys,
            },
        );
    }

    /// 転送先を尋ねる（[`ModalDialogKind::TransferDestination`] の配送先, #1942）。
    ///
    /// 1 ペインのコピー / 移動と、2 ペインで宛先の確認（#1403）をオンにしたときの両方が
    /// ここへ来る。違いは `dest_pane_index` だけ——入力の解決に使うナビゲーターをそのペインから
    /// 引く。初期値 `initial` は投函側が押した時点で確定させたもの（理由は
    /// [`Self::handle_transfer_paths`] の投函箇所）。
    ///
    /// `dest_pane_index` は投函から配送までの間に失効しうる（先に処理された `2` で 1 ペインへ
    /// 戻っていれば添字 1 のペインは無い）。**開く前と閉じた後の両方で `get` で引き直し、無ければ
    /// 何もせず戻る**——押したときの文脈がもう無いので、別のペインで代用して投入しない。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）。門番は [`Self::handle_transfer_paths`] で
    /// 済んでいて、ここは宛先を尋ねて解決し、投入するだけ。
    ///
    /// ダイアログには**その転送 1 回だけの同名衝突の方針**（「衝突時」コンボ, #2017）が並ぶ。
    /// 初期値は設定 `[file_operations] unattended` で、開く前（区間 1）に解いた
    /// [`TransferPolicy`](super::TransferPolicy) をモーダル越しに持ち越し、確定値で
    /// `unattended` だけを上書きして投入する——設定を読むのは即投入の経路と同じ 1 回で、
    /// 初期値と投入される方針が同じ世代から来る。選択は設定へ書き戻さない（1 回きり）。
    ///
    /// 別名でコピー / 移動（#1473）なら `rename_from` に出所の項目名が載り、ダイアログに
    /// 「名前」の行が加わる。確定した名前の扱いは [`Self::renamed_sources`] の規則で、
    /// 名前にできない綴りなら**投入せずに断る**——利用者が名指しした名前を黙って元の名前へ
    /// 倒すと、頼んでいない名前で運ばれる。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn open_transfer_destination(
        window: HWND,
        is_move: bool,
        dest_pane_index: usize,
        initial: String,
        sources: Vec<TransferSource>,
        rename_from: Option<String>,
        tag_keys: TagSourceKeys,
    ) {
        // --- 1. 開く前 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if state.ui.pane_manager.panes.get(dest_pane_index).is_none() {
            log::warn!(
                "宛先ペイン {} は投函後に無くなったので宛先入力を開かない",
                dest_pane_index
            );
            LayoutController::restore_focus(state);
            return;
        }
        let ctx = OperationContext::from_state(state);
        let current_path = initial;
        let title = match (is_move, rename_from.is_some()) {
            (true, true) => crate::fl!("cmd-edit-move-as"),
            (false, true) => crate::fl!("cmd-edit-copy-as"),
            (true, false) => crate::fl!("toolbar-move"),
            (false, false) => crate::fl!("toolbar-copy"),
        };
        let dialog_service = ctx.dialog_service.clone();
        // 転送の振る舞いは設定から 1 回だけ解く。値だけの構造体なので、モーダル越しに
        // 持っていても借用は残らない。
        let mut policy = super::transfer_policy(state);

        // --- 2. モーダル中: 借用ゼロ ---
        let answer = dialog_service
            .show_transfer_dest_dialog(
                window,
                &title,
                &current_path,
                policy.unattended,
                rename_from.as_deref(),
                // 検証の行はコピーにも移動にも出す。初期値は設定から解いた方針（#1387 / #2621）。
                Some(if is_move {
                    TransferVerifyRow::Move(policy.verify_move)
                } else {
                    TransferVerifyRow::Copy(policy.verify)
                }),
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_transfer_dest_dialog failed: {}", e);
                None
            });

        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(crate::presentation::dialogs::file_operation_dialog::TransferDestChoice {
            dest: dest_path_str,
            policy: chosen_policy,
            new_name,
            verify: chosen_verify,
        }) = answer
        else {
            LayoutController::restore_focus(state);
            return;
        };
        // ダイアログで選ばれた方針をこの転送にだけ効かせる（#2017）。
        policy.unattended = chosen_policy;
        // 検証も同様にこの転送だけ（行が無いときは `None` で、方針のまま）。
        if let Some(verify) = chosen_verify {
            if is_move {
                policy.verify_move = verify;
            } else {
                policy.verify = verify;
            }
        }
        // 名前欄の答えを項目列へ写す（#1473）。名前にできない綴りなら投入しない。
        let typed_name = new_name.clone().unwrap_or_default();
        let Some(sources) = Self::renamed_sources(sources, rename_from.as_deref(), new_name) else {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-invalid-file-name", name = typed_name),
            );
            LayoutController::restore_focus(state);
            return;
        };
        // エイリアスの展開と合成ビューの拒否は宛先ダイアログ共通（#2706）。
        let Some(vp) = Self::dest_location_or_warn(state, window, &dest_path_str) else {
            LayoutController::restore_focus(state);
            return;
        };
        let Some(dest_pane) = state.ui.pane_manager.panes.get_mut(dest_pane_index) else {
            log::warn!(
                "宛先ペイン {} は宛先入力の間に無くなったので転送を投入しない",
                dest_pane_index
            );
            LayoutController::restore_focus(state);
            return;
        };
        let dest_fs_result = dest_pane.active_tab_mut().navigator.resolve_fs(&vp);
        match dest_fs_result {
            Ok(dest_fs) => Self::submit_resolved_transfer(
                state, window, is_move, sources, vp, dest_fs, policy, tag_keys,
            ),
            Err(e) => {
                log::error!("Failed to resolve destination filesystem: {}", e);
                LayoutController::restore_focus(state);
            }
        }
    }

    /// 名前欄の答えを項目列へ写す（#1473 別名でコピー / 移動）。
    ///
    /// 規則は 3 つ:
    ///
    /// - 名前の行が無かった（`rename_from` が `None`＝素の `C` / `M`）か、空のまま・出所と同じ
    ///   名前で確定した → **素のコピー / 移動**（`dest_name` は載せない）。複製（#1427）が
    ///   「同じ名前なら何もしない」のとは違い、宛先を変えて名前はそのままという使い方は
    ///   別名でコピーとして正当なので、投入はする。
    /// - 名前にできる綴り（[`TransferSource::with_new_name`]）→ 1 件目に載せる。
    /// - 名前にできない綴り → `None`。呼び出し側が断って知らせる。
    ///
    /// 空を「出所の名前のまま」に倒すのは、名前欄を消してしまった打鍵を「名前なし」として
    /// 断るより、頼んだとおりの場所へ元の名前で運ぶほうが利用者の意図に近いため（宛先の
    /// 入力欄が空のときと同じ向き）。
    fn renamed_sources(
        mut sources: Vec<TransferSource>,
        rename_from: Option<&str>,
        new_name: Option<String>,
    ) -> Option<Vec<TransferSource>> {
        let Some(rename_from) = rename_from else {
            return Some(sources);
        };
        let Some(new_name) = new_name.filter(|n| !n.is_empty() && n != rename_from) else {
            return Some(sources);
        };
        // `rename_from` が載るのは 1 件のときだけ（投函側の門番）。空なら写す先が無い。
        let first = sources.pop()?;
        let renamed = first.with_new_name(&new_name)?;
        sources.push(renamed);
        Some(sources)
    }

    /// 宛先が決まった転送を投入する（2 ペインなら即、1 ペインならダイアログの後）。
    ///
    /// `policy` は呼び出し側が設定から解いた転送の振る舞い。宛先入力ダイアログを通った
    /// 経路は `unattended` をその場の選択で上書きしてから渡す（#2017）ので、ここは
    /// [`submit_transfer`](Self::submit_transfer)（設定を読み直す薄い包み）ではなく
    /// [`submit_transfer_with_policy`](Self::submit_transfer_with_policy) へ渡す。
    #[allow(clippy::too_many_arguments)]
    fn submit_resolved_transfer(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
        sources: Vec<TransferSource>,
        dest: VirtualPath,
        dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        policy: super::TransferPolicy,
        tag_keys: TagSourceKeys,
    ) {
        // 宛先ディレクトリは FS 境界形（SharePoint=生 URL / Archive=internal_path /
        // ID ベース=末尾 file_id / その他=正規 URL）へ落とす（#778 で一本化）。
        let target_dir = dest.fs_boundary_path();
        // 全ての選択ファイルの親ディレクトリが宛先ディレクトリと一致し、ファイルシステムも同じ場合、早期終了
        if is_redundant_transfer(&sources, &target_dir, dest_fs.as_ref()) {
            LayoutController::restore_focus(state);
            return;
        }
        // 書き込めない宛先（ネストした書庫・ZIP 以外の書庫など）は投入前に断る（#1477）。
        // 素通しにすると、ジョブ層の `cross_fs_copy_items` が英語の内部文言のエラーモーダルで
        // 返していた（実機検証で発見。2 ペインの即時投入と宛先入力ダイアログの両方がここを通る）。
        if !Self::writable_or_warn(state, &dest_fs) {
            return;
        }

        state.ui.current_op_label = Some(OpLabel::new(if is_move {
            crate::fl!("progress-operation-move")
        } else {
            crate::fl!("progress-operation-copy")
        }));
        // 降下集約（#1984）でも戻し先を落とさない（#2030）。降りた転送を可逆にできるかは
        // 「項目ごとの戻し先を `items` から導けるか」で決まり、それが分かるのは実際に運んだ
        // 結果を持つ記録側（`build_transfer_record`）だけ——投入時にはまだ展開されていない。
        let undo_src_dir = Self::selection_src_parent(state);
        Self::submit_transfer_with_policy(
            state,
            is_move,
            sources,
            dest,
            dest_fs,
            window,
            undo_src_dir,
            tag_keys,
            policy,
            PasteFollowUp::default(),
        );
        LayoutController::restore_focus(state);
    }

    /// 内部 D&D（#587）のドロップを処理する。ソース選択（アクティブペイン/ツリー）を解決し、
    /// 宛先ビュー上の座標からターゲットディレクトリを求め、修飾キーで copy/move を確定して
    /// `submit_transfer` へ合流する。可否は [`evaluate_drop`] で門番する。
    ///
    /// 戻り値は投入・適用したか（並べ替え・タグ付与の適用、ショートカットまたは転送の投入。
    /// 転送は確認ダイアログへ回したものも含む）。
    /// 手動 D&D のマークの控え（#2463）と、仮想ドラッグの内部ドロップがドラッグ元へ返す効果に使う。
    pub fn handle_internal_drop(state: &mut WindowState, window: HWND, drop: PendingDrop) -> bool {
        // ソースは「いまフォーカス中の選択」（メニュー copy/move と同じ get_selected_items）。
        // ただしスプリング遷移（#902）が起きていれば、遷移前に凍結したソースを使う——遷移で
        // このペインの一覧・選択が作り直されているため、いま読むと別のファイルを転送する。
        let frozen = state.ui.frozen_drag_source.take();

        // **宛先の解決が先。** ピン留めセクション内の並べ替え（#1899）は FS 操作ではないので、
        // 選択の転送ソース（ピンの参照先＝実フォルダー）を組む必要も門番へ通す必要も無い。
        // ソースを先に要求すると、参照先の FS が解決できないピン（切断中のクラウド等）が
        // 並べ替えられなくなる。
        let (dest, dest_fs) = match Self::resolve_drop_target(state, drop.target) {
            Some(ResolvedDrop::PinnedReorder(reorder)) => {
                Self::apply_pinned_reorder(state, reorder);
                LayoutController::restore_focus(state);
                return true;
            }
            // タグノードへのドロップ（#1770）。転送ではないので門番も修飾キーも通さず、
            // 凍結ソース（`frozen` はここで消費済み）と同じ材料からキーを引く。
            Some(ResolvedDrop::TagAssign(tag)) => {
                let keys = Self::drag_tag_keys(state, frozen.as_ref());
                TagController::assign_dropped(state, &tag, &keys);
                LayoutController::restore_focus(state);
                return true;
            }
            Some(ResolvedDrop::Transfer(dest, fs)) => (dest, fs),
            None => return false,
        };

        // 合成一覧では項目ごとに出所 FS が違いうる（#1644）。解決できない項目が混ざる選択は
        // ソースにできないため黙って無視（Eligible 以外を黙殺する本ハンドラーのポリシーに合わせる）。
        // 可否カーソル（`drop_effect_at`）も同じ導出を使う（#1252）。凍結が無いときだけ
        // タグの出所キー（#2069）も一緒に採る——凍結済みなら `freeze_drag_source` が確定済み。
        // D&D は解決失敗を伝えない——可否はカーソル（`drop_effect_at`）が示し、投入側は
        // Eligible 以外を黙殺する方針（合流点 #2115 の対象外）。
        let (sources, live_tag_keys) = match &frozen {
            Some(f) => (f.sources.clone(), TagSourceKeys::default()),
            None => {
                match Self::selection_transfer_sources_scoped_with_tag_keys(
                    state,
                    TransferPlacement::Flat,
                )
                .ok()
                {
                    Some((s, k)) => (Some(s), k),
                    None => (None, TagSourceKeys::default()),
                }
            }
        };
        let Some(sources) = sources.filter(|s| !s.is_empty()) else {
            LayoutController::restore_focus(state);
            return false;
        };

        let target_dir = dest.fs_boundary_path();

        // Ctrl+Shift ＝ ショートカット作成（#590）。copy/move とは別経路。
        if drop.effect == DropEffectKind::Link {
            let submitted = Self::link_sources_eligible(state, &sources, dest_fs.as_ref()) && {
                let (paths, names) = unzip_sources(&sources);
                Self::handle_shortcut_drop(state, paths, names, target_dir, dest_fs)
            };
            LayoutController::restore_focus(state);
            return submitted;
        }

        // ルート（ドライブ／クラウドサービスのルート／セクション見出し）は copy/move の転送元に
        // できない（#1164）。**Link 分岐の後**に置くこと——`.lnk` はルートを指せる（`C:\` の
        // ショートカットは Explorer でも作れる）ので、手前で弾くと `drop_effect_at` が Link を
        // 許可しているのに何も起きない。`handle_transfer_paths` と同じ門番だが、本ハンドラーは
        // Eligible 以外を黙殺する方針なのでダイアログは出さない（可否はカーソルが提示済み）。
        if frozen
            .as_ref()
            .map_or_else(|| Self::selection_contains_root(state), |f| f.contains_root)
        {
            LayoutController::restore_focus(state);
            return false;
        }

        // 同期フォルダーのルートは動かせない（#2440）。移動の効果は黙殺し（カーソルが
        // `drop_effect_at` で不可を提示済み）、既定の効果はコピーにする。
        let synced = frozen
            .as_ref()
            .map_or_else(|| Self::synced_root_selection(state), |f| f.synced_roots);
        if synced && drop.effect == DropEffectKind::Move {
            LayoutController::restore_focus(state);
            return false;
        }
        let same_fs = all_same_filesystem(&sources, dest_fs.as_ref());
        let is_move = match drop.effect {
            DropEffectKind::Copy => false,
            DropEffectKind::Move => true,
            DropEffectKind::Link => return false, // 上で分岐済み。
            DropEffectKind::Default if synced => false,
            // 既定: 同一ボリューム（ドライブ）なら移動・別ボリュームならコピー（Explorer 準拠）。
            DropEffectKind::Default => default_is_move(
                same_fs,
                sources.iter().map(|s| s.path.as_path()),
                &target_dir,
            ),
        };

        // Eligible のみ投入。Redundant / DestReadOnly / IntoSelfOrChild は黙って無視
        // （ハイライトで既に可否を提示している）。
        let mut submitted = false;
        if evaluate_drop(is_move, &sources, &target_dir, dest_fs.as_ref())
            == DropEligibility::Eligible
        {
            state.ui.current_op_label = Some(OpLabel::new(if is_move {
                crate::fl!("progress-operation-move")
            } else {
                crate::fl!("progress-operation-copy")
            }));
            let (undo_src_dir, tag_keys) = match &frozen {
                Some(f) => (f.src_parent.clone(), f.transfer_tag_keys.clone()),
                None => (Self::selection_src_parent(state), live_tag_keys),
            };
            // **`submit_transfer` の `None` は「受理しなかった」ではない。** 操作前の確認
            // （#1484）・引き上げ・マスク付きの転送は確認ダイアログを投函して `None` で戻り、
            // 承認されれば後から投入される。ここで偽を返すと、仮想ドラッグのドラッグ元には
            // `NONE`（受理しなかった）と伝わったのに転送が走り、マークの控えも取り消される。
            // 投入へ進んだ時点で受理とする。過大申告になるのは、確認ダイアログで利用者が
            // 取り消した場合（仕様どおり控えは更新され、仮想ドラッグの元には COPY が返る——
            // 元は内部ドロップで出所を消さないので害は無い）と、マスクが自分自身へ向かう拒否
            // （トーストで知らせ済み）で、どちらも控えが残るだけにとどまる。
            let _ = Self::submit_transfer(
                state,
                is_move,
                sources,
                dest,
                dest_fs,
                window,
                undo_src_dir,
                tag_keys,
                PasteFollowUp::default(),
            );
            submitted = true;
        }
        LayoutController::restore_focus(state);
        submitted
    }

    /// ショートカット（`.lnk`）作成ドロップ（#590）。各リンク先に対し宛先ディレクトリ内の一意な
    /// `.lnk` パスを決め、`request_create_shortcuts` を投入して Undo（生成物削除）も記録する。
    fn handle_shortcut_drop(
        state: &mut WindowState,
        paths: Vec<PathBuf>,
        names: Vec<String>,
        target_dir: PathBuf,
        dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) -> bool {
        let targets: Vec<(PathBuf, String)> = paths.into_iter().zip(names).collect();
        let items = Self::plan_shortcuts(dest_fs.as_ref(), &target_dir, &targets);
        Self::submit_shortcuts(state, items, dest_fs)
    }

    /// 生成計画 `items`（`(リンク先, .lnk フルパス)`）をジョブへ投入し、Undo（生成物削除）も
    /// 記録する（#590, #882）。空なら何もしない。ドロップ（#590）とコマンド（#882）の共通後段。
    /// 戻り値は投入したか（`items` 非空＝真。ジョブ投入の成否までは見ない）。
    fn submit_shortcuts(
        state: &mut WindowState,
        items: Vec<(PathBuf, PathBuf)>,
        dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) -> bool {
        if items.is_empty() {
            return false;
        }
        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("progress-operation-shortcut")));
        let record = OperationRecord::Shortcut {
            fs: dest_fs,
            items: items.clone(),
        };
        Self::with_job_manager_recorded(state, Some(record), |jm| {
            jm.request_create_shortcuts(items)
        });
        true
    }

    /// 選択項目 `targets`（`(リンク先, 表示名)`）から、`dir` 直下へ作る `.lnk` の生成計画
    /// `(リンク先, .lnk フルパス)` を組む（#590, #882）。
    ///
    /// 生成パスは**投入前に**一意化して確定させる（Undo が生成物を特定できるようにする,
    /// #541 と同方針）。`..` はカレントの親そのものなので作成対象にしない。リンク先にできるのは
    /// ローカルの実体パス（絶対パス）だけで、クラウドの合成パス（`gdrive://{id}` 等）は落とす
    /// （`IShellLinkW::SetPath` はローカル物理パスしか受け付けない）。
    fn plan_shortcuts(
        fs: &dyn crate::domain::FileSystem,
        dir: &std::path::Path,
        targets: &[(PathBuf, String)],
    ) -> Vec<(PathBuf, PathBuf)> {
        let mut items: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(targets.len());
        let mut taken: Vec<PathBuf> = Vec::new();
        for (src, name) in targets.iter().filter(|(p, n)| n != ".." && p.is_absolute()) {
            let lnk = Self::unique_shortcut_path(fs, dir, name, &taken);
            taken.push(lnk.clone());
            items.push((src.clone(), lnk));
        }
        items
    }

    /// `pane_index` のカレントが「ローカル実体フォルダーへの書き込み」の宛先になれるか
    /// （#882 のショートカット生成、#884 のテンプレート作成）。
    ///
    /// `VirtualPath::Physical` だけでは足りない。疑似ルート（`drives://` / `pinned://` /
    /// `onedrive-root://` 等）も `Physical` で表されるため、**FS がローカル実体 FS そのものか**
    /// まで見る。ごみ箱（`VirtualPath::Shell`）はローカル FS を共有するのでパス種別の方で外れる。
    ///
    /// コマンドの有効条件（`CommandContext::local_dest`）・コンテキストメニューへの掲載・実行時の
    /// 最終判定がこの 1 か所を共有する。分かれていると「メニューには出るが押すと警告」がずれて出る。
    pub(crate) fn local_physical_dest_ok(state: &WindowState, pane_index: usize) -> bool {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        is_local_physical_dest(
            pane.get_current_path(),
            &pane.get_current_fs(),
            state.services.file_system.as_ref(),
        )
    }

    /// `pane_index` に**並んでいる項目**が、外部プロセスへ渡せる OS のパスを持つか
    /// （#1278、`V` の登録ビューアー起動）。
    ///
    /// [`local_physical_dest_ok`](Self::local_physical_dest_ok) と**対にして選ぶ**。
    /// あちらは「カレントが書き込み先になれるか」で、対象がカレントフォルダー自身の
    /// コマンド（#877 ターミナル / #882 `.lnk` 作成 / #884 テンプレート作成）用。
    /// こちらは「一覧の項目をそのまま外部へ渡せるか」で、対象がフォーカス行のコマンド用。
    ///
    /// 取り違えると検索結果（`search://`）で食い違う。カレントは実体を持たない検索
    /// ロケーションなので宛先にはなれないが、項目は実ローカルファイルなので渡せる。
    /// 判定は [`is_same_shell_backend`] へ委ね、委譲する FS（検索）を通しつつ
    /// ごみ箱・クラウド・アーカイブ・疑似 FS は落とす。
    pub(crate) fn local_physical_source_ok(state: &WindowState, pane_index: usize) -> bool {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        is_same_shell_backend(
            pane.get_current_fs().as_ref(),
            state.services.file_system.as_ref(),
        )
    }

    /// 選択項目へのショートカット（`.lnk`）をカレントフォルダーへ作成する（#882）。
    ///
    /// 生成先はアクティブペインのカレントで、Ctrl+Shift ドロップ（#590）と同じジョブ・同じ
    /// 命名規則（`<元名> - ショートカット.lnk`、衝突時は連番）へ合流する。したがって Undo /
    /// Redo もドロップ版とまったく同じに効く。
    ///
    /// カレントがローカルの物理フォルダーでなければ作れない（`.lnk` はローカルパスを指す
    /// シェルの仕組み）。コマンドはレジストリの `local_dest` で既にグレーアウトしているが、
    /// メニューを開いたあとにペインが変わることもあるため、ここでも判定してトーストで返す。
    pub fn handle_create_shortcuts(state: &mut WindowState) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let active_idx = state.ui.pane_manager.active_pane_index();
        let dest_fs = state.ui.pane_manager.panes[active_idx].get_current_fs();
        let dest_dir = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .fs_boundary_path();

        // 対象が空なら「ローカル限定」の警告へ落とさず no-op で戻る（#1274）。`..` にカーソルが
        // あるだけの状態は中央フィルターで対象が空になる常態で、そのまま流すとローカルフォルダー
        // にいるのに「ここでは作れない」という誤った理由を通知することになる。
        let targets = Self::get_selected_items(state);
        if targets.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // 対象が非ローカル（クラウド／アーカイブ／疑似 FS）なら `plan_shortcuts` が空を返す。
        // 宛先不可と合わせて、同じ「ローカル限定」の警告で返す。
        let items = if Self::local_physical_dest_ok(state, active_idx) {
            Self::plan_shortcuts(dest_fs.as_ref(), &dest_dir, &targets)
        } else {
            Vec::new()
        };
        if items.is_empty() {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-shortcut-local-only"
                )));
            }
            return;
        }

        // 完了後の再列挙ではカーソルは元の項目に留まる（#1049 の復帰は実体パスが第一候補で、
        // リンク先は消えていないため）。作成物へ移す仕掛け（`select_after_op`）は入れない
        // ——「コピー元は選択されたまま」で Explorer とも揃う。
        Self::submit_shortcuts(state, items, dest_fs);
    }

    /// リンク（シンボリックリンク / ハードリンク / ジャンクション）作成の入口（#1342）。
    ///
    /// コピー（[`Self::handle_transfer_paths`]）の変種として組む——対象は同じ選択の取り方
    /// （`..` の除外は `Pane::get_selected_file_items` の 1 か所）、宛先の初期値は反対ペイン
    /// （1 ペインなら自分）。違いは 2 つ:
    ///
    /// - **宛先入力ダイアログを常に出す**。種類（シンボリック／ハード or ジャンクション）と
    ///   相対パスかを訊く必要があるので、`ask_transfer_destination` には従わない。
    /// - **出所はローカルの実体だけ**。リンクは OS のパスを指す仕組みなので、クラウド／書庫／
    ///   疑似 FS の項目を出所にはできない。ここで弾いてトーストで返す——ダイアログを開いてから
    ///   断るより、押した直後に理由が分かるほうがよい。宛先側のローカル判定は入力を受けてから
    ///   （[`Self::open_create_links`]）。
    ///
    /// ショートカット（[`Self::handle_create_shortcuts`], #882）と別の入口なのは、あちらが
    /// 「カレント直下に `.lnk`、名前は自動一意化」で宛先を訊かないため。リンクは出所と同じ
    /// 名前で置くので、カレントに作ると必ず衝突する。
    pub fn handle_create_links(state: &mut WindowState, window: HWND) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let active_index = state.ui.pane_manager.active_pane_index();
        // 選択が空なら黙って戻る（`..` にカーソルがあるだけの常態を警告にしない, #1274）。
        if Self::selection_operation_items(state).is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        // ルートはリンク先にできる（ドライブへのジャンクションは Explorer でも作れる）が、
        // 名前を持たないので「出所と同じ名前で置く」が成立しない。転送と同じ門番で断る。
        if Self::selection_contains_root(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-root-not-transferable"),
            );
            LayoutController::restore_focus(state);
            return;
        }
        let sources = match Self::selection_transfer_sources(state, TransferPlacement::Flat) {
            Ok(sources) => sources,
            Err(failure) => {
                Self::notify_source_resolve_failure(state, window, &failure);
                return;
            }
        };
        // 出所が全件ローカルの実体パスであること。判定はアプリのローカル FS との同一性
        // （委譲する検索 FS も通る）と絶対パスの形の両方で見る——`is_absolute()` だけでは
        // 疑似ルートの `Physical` を通し、FS の同一性だけではごみ箱のシェルパスを通す。
        let all_local = sources.iter().all(|src| {
            src.path.is_absolute()
                && is_same_filesystem(src.fs.as_ref(), state.services.file_system.as_ref())
        });
        if !all_local {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!("toast-link-local-only")));
            }
            LayoutController::restore_focus(state);
            return;
        }

        let dual = state.ui.pane_manager.panes.len() > 1;
        let target_index = if !dual {
            active_index
        } else if active_index == 0 {
            1
        } else {
            0
        };
        // 初期値は押した時点で確定させる（投函から配送までに別のキーが先に処理されうる。
        // 理由は `handle_transfer_paths` の投函箇所と同じ）。
        let initial = state.ui.pane_manager.panes[target_index]
            .get_current_path()
            .to_input_default();
        // **投函して開く**（#1942）——ここは `&mut WindowState` を握った文脈。
        Self::post_modal(
            window,
            ModalDialogKind::CreateLinks {
                dest_pane_index: target_index,
                initial,
                sources,
            },
        );
    }

    /// リンク作成の宛先を尋ねて投入する（[`ModalDialogKind::CreateLinks`] の配送先, #1342）。
    ///
    /// 借用は 3 区間（[`Self::open_transfer_destination`] と同じ形）。門番の大半は
    /// [`Self::handle_create_links`] で済んでいて、ここで残っているのは**宛先**の判定だけ——
    /// 合成ビューでないこと、宛先 FS がリンクを作れること（`supports_link_creation`）、出所と
    /// 同じ FS であること。外れていれば入口と同じ「ローカル限定」のトーストで返す。
    ///
    /// 衝突の方針（無人モード・許容差）は転送と同じ [`TransferPolicy`](super::TransferPolicy)
    /// を 1 回だけ解いて渡す。ダイアログに衝突時コンボは出していない（種類の 2 行で足りる）
    /// ので、設定の値がそのまま効く。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn open_create_links(
        window: HWND,
        dest_pane_index: usize,
        initial: String,
        sources: Vec<TransferSource>,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;

        // --- 1. 開く前 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if state.ui.pane_manager.panes.get(dest_pane_index).is_none() {
            log::warn!(
                "宛先ペイン {} は投函後に無くなったのでリンク作成の宛先入力を開かない",
                dest_pane_index
            );
            LayoutController::restore_focus(state);
            return;
        }
        let ctx = OperationContext::from_state(state);
        let title = crate::fl!("cmd-create-link");
        let dialog_service = ctx.dialog_service.clone();
        let policy = super::transfer_policy(state);

        // --- 2. モーダル中: 借用ゼロ ---
        let answer = dialog_service
            .show_create_link_dialog(
                window,
                &title,
                &initial,
                crate::domain::link::LinkMode::Symbolic { relative: false },
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_create_link_dialog failed: {}", e);
                None
            });

        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(crate::presentation::dialogs::file_operation_dialog::CreateLinkChoice {
            dest: dest_path_str,
            mode,
        }) = answer
        else {
            LayoutController::restore_focus(state);
            return;
        };
        // エイリアスの展開と合成ビューの拒否は宛先ダイアログ共通（#2706）。
        let Some(vp) = Self::dest_location_or_warn(state, window, &dest_path_str) else {
            LayoutController::restore_focus(state);
            return;
        };
        let Some(dest_pane) = state.ui.pane_manager.panes.get_mut(dest_pane_index) else {
            log::warn!(
                "宛先ペイン {} は宛先入力の間に無くなったのでリンク作成を投入しない",
                dest_pane_index
            );
            LayoutController::restore_focus(state);
            return;
        };
        let dest_fs = match dest_pane.active_tab_mut().navigator.resolve_fs(&vp) {
            Ok(fs) => fs,
            Err(e) => {
                log::error!("Failed to resolve link destination filesystem: {}", e);
                crate::presentation::error_notification::ErrorPresenter::post_message(
                    window,
                    &crate::fl!("error-title-default"),
                    &crate::fl!("error-source-fs-unavailable"),
                );
                LayoutController::restore_focus(state);
                return;
            }
        };
        // 宛先がリンクを作れる FS で、出所と同じ FS であること（ハードリンクは同一ボリューム、
        // シンボリック / ジャンクションも OS のパスどうしでしか結べない）。
        let dest_ok = dest_fs
            .as_writable()
            .is_some_and(|w| w.supports_link_creation())
            && sources
                .iter()
                .all(|src| is_same_filesystem(src.fs.as_ref(), dest_fs.as_ref()));
        if !dest_ok {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!("toast-link-local-only")));
            }
            LayoutController::restore_focus(state);
            return;
        }
        let dest_dir = vp.fs_boundary_path();
        let names: Vec<String> = sources.iter().map(|s| s.name.clone()).collect();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-link"))
                .with_target(summarize_targets(&names, Some(&vp.address_bar_path()))),
        );
        // Undo レコードは完了通知の実績（作れたリンクの実パス）で確定する（`ForwardLink`）。
        let pending = PendingLink {
            fs: dest_fs.clone(),
            dest_dir: dest_dir.clone(),
            mode,
        };
        Self::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardLink(pending)),
            |jm| {
                jm.request_create_links(
                    sources,
                    dest_dir,
                    dest_fs,
                    mode,
                    policy.unattended,
                    policy.timestamp_tolerance,
                )
            },
        );
        LayoutController::restore_focus(state);
    }

    /// 宛先ディレクトリ内で衝突しないショートカット `.lnk` のフルパスを決める。基底は Explorer 準拠で
    /// 「`<元名> - ショートカット.lnk`」（元の拡張子を名前に残す）。既存または同一操作内で衝突
    /// する場合は「 (2)」「 (3)」… を付す。`taken` は同一操作で既に確定した分。
    fn unique_shortcut_path(
        fs: &dyn crate::domain::FileSystem,
        dir: &std::path::Path,
        name: &str,
        taken: &[PathBuf],
    ) -> PathBuf {
        let suffix = crate::fl!("shortcut-name-suffix");
        let base = format!("{name}{suffix}");
        let mut candidate = dir.join(format!("{base}.lnk"));
        let mut n = 2;
        while taken.contains(&candidate) || fs.exists(&candidate) {
            candidate = dir.join(format!("{base} ({n}).lnk"));
            n += 1;
        }
        candidate
    }

    /// 右ボタンドラッグのドロップ時メニュー（#590）。コピー/移動/ショートカット作成/キャンセルを
    /// `(screen_x, screen_y)` に表示し、選択された効果を返す（キャンセル／閉じたら `None`）。
    /// `items` で選べない項目（ドラッグ元が許さない効果・ショートカット不適格, #2447）は無効表示にする。
    pub fn show_drop_menu(
        window: HWND,
        screen_x: i32,
        screen_y: i32,
        items: DropMenuItems,
        style: Option<crate::presentation::components::popup_menu::MenuPopupStyle>,
    ) -> Option<DropEffectKind> {
        use crate::presentation::components::menu_builder::MenuBuilder;
        const ID_COPY: usize = 1;
        const ID_MOVE: usize = 2;
        const ID_LINK: usize = 3;
        const ID_CANCEL: usize = 4;

        let mut builder = MenuBuilder::new_popup().ok()?;
        // テーマを取れなかったときは標準メニューのまま出す（`WindowState` が既に無い＝
        // 破棄途中のドロップ）。見た目が OS 標準へ落ちるだけで選択肢と動作は変わらない。
        if let Some(style) = style {
            builder = builder.with_style(style);
        }
        for (id, enabled, label) in [
            (ID_COPY, items.copy, crate::fl!("drag-menu-copy")),
            (ID_MOVE, items.move_, crate::fl!("drag-menu-move")),
            (ID_LINK, items.link, crate::fl!("drag-menu-shortcut")),
        ] {
            builder = if enabled {
                builder.add_item(id, &label)
            } else {
                builder.add_disabled_item(id, &label)
            };
        }
        let builder = builder
            .add_separator()
            .add_item(ID_CANCEL, &crate::fl!("drag-menu-cancel"));

        // ポップアップはモーダルループなので、開くのは `popup_host` へ通す（#1725）。この関数は
        // `WindowState` を引数に取らず、呼び出し元（`external_drop_target`）も `with_state` の
        // クロージャを閉じてから呼ぶ——借用は 1 つも生きていない。
        let cmd = unsafe {
            crate::presentation::windows::window_state::popup_host::open(
                builder,
                window,
                (screen_x, screen_y),
            )
        };
        match cmd {
            ID_COPY => Some(DropEffectKind::Copy),
            ID_MOVE => Some(DropEffectKind::Move),
            ID_LINK => Some(DropEffectKind::Link),
            _ => None,
        }
    }

    /// スプリング遷移（#902）の直前にドラッグソースを凍結する。既に凍結済みなら何もしない
    /// （連続スプリングで**遷移後の**選択に上書きしてしまわないため——凍結は 1 ドラッグにつき 1 回）。
    ///
    /// 凍結するのは `drop_effect_at` / `handle_internal_drop` が選択から導いている材料一式で、
    /// 各値は凍結が無いときとまったく同じ式で評価する。`CF_HDROP` 由来のドラッグ（ローカル・外部）は
    /// これらを読まないため、凍結しても影響しない。
    pub fn freeze_drag_source(state: &mut WindowState) {
        if state.ui.frozen_drag_source.is_some() {
            return;
        }
        // D&D は解決失敗を伝えない——可否はカーソル（`drop_effect_at`）が示す方針（合流点
        // #2115 の対象外）。
        let sources_and_keys =
            Self::selection_transfer_sources_scoped_with_tag_keys(state, TransferPlacement::Flat)
                .ok();
        // 選択が空なら凍結しない（凍結しないときと同じく、ドロップ側が選択を読んで空振りする）。
        if sources_and_keys.as_ref().is_some_and(|(s, _)| s.is_empty()) {
            return;
        }
        let (sources, transfer_tag_keys) = match sources_and_keys {
            Some((s, k)) => (Some(s), k),
            None => (None, TagSourceKeys::default()),
        };
        state.ui.frozen_drag_source = Some(FrozenDragSource {
            sources,
            contains_root: Self::selection_contains_root(state),
            synced_roots: Self::synced_root_selection(state),
            src_parent: Self::selection_src_parent(state),
            transfer_tag_keys,
            tag_keys: TagController::drag_source_keys(state),
        });
    }

    /// 凍結したドラッグソース（#902）を捨てる。**ドラッグ開始時に必ず呼ぶ**——これが凍結が
    /// ドラッグ境界を跨がないことを保証する唯一の規約で、ドロップに至らず終わったドラッグ
    /// （Esc・キャプチャ喪失・ビュー外での解放）の取りこぼしもここで吸収する。
    pub fn clear_drag_source(state: &mut WindowState) {
        state.ui.frozen_drag_source = None;
    }

    /// 内部 D&D（#587）のカーソル可否連動用。対象ビュー上の座標とソース選択から、実際に投入される
    /// ドロップ効果を判定する（投入はしない）。`evaluate_drop` が許可するなら `Some(Copy/Move)`、
    /// 不可（対象解決不可・読取専用宛先・自己/子への move・冗長 no-op）なら `None` を返す。
    pub fn drop_effect_at(
        state: &mut WindowState,
        target: DropDestination,
        ctrl: bool,
        shift: bool,
    ) -> Option<DropEffectKind> {
        // **宛先の解決が先**（`handle_internal_drop` と同じ順）。ピン留めセクション内の
        // 並べ替え（#1899）は転送ではないので、ソースの導出も門番も通さずカーソルは move。
        // タグノード（#1770）も転送ではなく、キーを 1 つでも導けるなら Link（リンクの絵）。
        // 修飾キーは見ない——コピーでも移動でもないものに Ctrl / Shift の意味は無い。
        let (dest, dest_fs) = match Self::resolve_drop_target(state, target)? {
            ResolvedDrop::PinnedReorder(_) => return Some(DropEffectKind::Move),
            ResolvedDrop::TagAssign(_) => {
                let frozen = state.ui.frozen_drag_source.clone();
                return (!Self::drag_tag_keys(state, frozen.as_ref()).is_empty())
                    .then_some(DropEffectKind::Link);
            }
            ResolvedDrop::Transfer(dest, fs) => (dest, fs),
        };

        // スプリング遷移（#902）後は凍結したソースで判定する（`handle_internal_drop` と同じ理由・
        // 同じ材料。ここで生の選択を読むと、カーソルの可否表示と実際に投入されるものが食い違う）。
        let frozen = state.ui.frozen_drag_source.clone();
        // ソースは**投入（`handle_internal_drop`）とまったく同じ導出**を使う（#1252）。
        // ここでアクティブペインの現在 FS を直に読むと、合成一覧（`pinned://`）で読み取り専用の
        // セクション疑似 FS を見てしまい（`selection_transfer_sources` は項目ごとの実 FS を引く）、
        // カーソルは move を不可にするのに投入は通る、という食い違いになる。解決できない選択は
        // 投入側も弾くので不可。**Link 分岐より手前**に置くのも投入側と揃えるため。
        // D&D はカーソルが可否を示すだけで、解決失敗は伝えない（合流点 #2115 の対象外）。
        let sources = match &frozen {
            Some(f) => f.sources.clone(),
            None => Self::selection_transfer_sources(state, TransferPlacement::Flat).ok(),
        };
        let sources = sources.filter(|s| !s.is_empty())?;

        let target_dir = dest.fs_boundary_path();

        // Ctrl+Shift ＝ ショートカット作成（#590）。リンク先・宛先がともにローカルで宛先が書き込み可の
        // ときだけ Link、不可なら None（コピー/移動へはフォールバックしない）。
        if ctrl && shift {
            return Self::link_sources_eligible(state, &sources, dest_fs.as_ref())
                .then_some(DropEffectKind::Link);
        }

        // ルートは copy/move の転送元にできない（#1164）。`handle_internal_drop` が投入直前に
        // 弾くので、カーソルの可否も同じ条件で不可にしないと「許可カーソルの後に無反応」になる。
        // Link（上の分岐）は対象外——`.lnk` はルートを指せる。
        if frozen
            .as_ref()
            .map_or_else(|| Self::selection_contains_root(state), |f| f.contains_root)
        {
            return None;
        }

        // 同期フォルダーのルートは動かせない（#2440）。Shift（移動）は不可、既定はコピー。
        // `handle_internal_drop` も同じ規則で、カーソルの可否と投入が食い違わない。
        let synced = frozen
            .as_ref()
            .map_or_else(|| Self::synced_root_selection(state), |f| f.synced_roots);
        let same_fs = all_same_filesystem(&sources, dest_fs.as_ref());
        let is_move = if ctrl {
            false
        } else if shift {
            if synced {
                return None;
            }
            true
        } else if synced {
            false
        } else {
            default_is_move(
                same_fs,
                sources.iter().map(|s| s.path.as_path()),
                &target_dir,
            )
        };

        match evaluate_drop(is_move, &sources, &target_dir, dest_fs.as_ref()) {
            DropEligibility::Eligible => Some(if is_move {
                DropEffectKind::Move
            } else {
                DropEffectKind::Copy
            }),
            _ => None,
        }
    }

    /// ショートカット作成（Link, #590）が可能か。リンク先（`src_fs`）と宛先（`dest_fs`）がともに
    /// ローカル（共有ローカル FS）で、宛先が書き込み可能なときだけ。`.lnk` は物理パス専用のため。
    fn link_eligible(
        state: &WindowState,
        src_fs: &dyn crate::domain::FileSystem,
        dest_fs: &dyn crate::domain::FileSystem,
    ) -> bool {
        let local = state.services.file_system.as_ref();
        is_same_filesystem(src_fs, local)
            && is_same_filesystem(dest_fs, local)
            && dest_fs.as_writable().is_some()
    }

    /// 項目ごとに出所 FS を持つ選択に対する [`Self::link_eligible`]（#1644）。
    ///
    /// `.lnk` はローカル物理パスしか指せないので、**全項目**がローカルでなければ作れない。
    /// 合成一覧ではローカルピンとクラウドピンが混ざりうるため、代表 1 つでは答えられない。
    fn link_sources_eligible(
        state: &WindowState,
        sources: &[TransferSource],
        dest_fs: &dyn crate::domain::FileSystem,
    ) -> bool {
        !sources.is_empty()
            && sources
                .iter()
                .all(|s| Self::link_eligible(state, s.fs.as_ref(), dest_fs))
    }

    /// 外部（Explorer 等）→ NextFiler ドロップ（#588）のカーソル可否連動用。`paths` は
    /// `CF_HDROP` から得たローカルパス群。投入される効果を判定する（投入はしない）。
    /// ソース FS は共有ローカル FS（`state.services.file_system`）。宛先がローカルなら同一 FS
    /// となりボリューム比較、宛先がクラウド等なら別 FS のクロスコピーになる。
    pub fn external_drop_effect_at(
        state: &mut WindowState,
        target: DropDestination,
        ctrl: bool,
        shift: bool,
        paths: &[PathBuf],
    ) -> Option<DropEffectKind> {
        if paths.is_empty() {
            return None;
        }
        // ローカルピンのドラッグは `CF_HDROP` なのでこちらへ来る（#1899）。並べ替えかどうかは
        // ドラッグ開始点の武装で決まっており、`paths` の中身では決まらない。
        // タグノード（#1770）は `paths` の全部がローカル物理パス＝キーを導けるので Link。
        // 自インスタンス発のローカルファイルのドラッグも OLE なのでこちらへ来る。
        let (dest, dest_fs) = match Self::resolve_drop_target(state, target)? {
            ResolvedDrop::PinnedReorder(_) => return Some(DropEffectKind::Move),
            ResolvedDrop::TagAssign(_) => {
                return (!Self::external_tag_keys(paths).is_empty())
                    .then_some(DropEffectKind::Link);
            }
            ResolvedDrop::Transfer(dest, fs) => (dest, fs),
        };
        let target_dir = dest.fs_boundary_path();
        let src_fs = state.services.file_system.clone();

        // Ctrl+Shift ＝ ショートカット作成（#590）。外部ソースは常にローカル（CF_HDROP）なので、
        // 宛先がローカル書き込み可なら Link。
        if ctrl && shift {
            return Self::link_eligible(state, src_fs.as_ref(), dest_fs.as_ref())
                .then_some(DropEffectKind::Link);
        }

        // 外部ソースは全項目がローカル（`CF_HDROP`）なので、同一 FS の項目列として組む。
        let sources = TransferSource::all_from(paths.to_vec(), Vec::new(), &src_fs);
        let same_fs = is_same_filesystem(src_fs.as_ref(), dest_fs.as_ref());
        let is_move = if ctrl {
            false
        } else if shift {
            true
        } else {
            default_is_move(same_fs, paths.iter().map(|p| p.as_path()), &target_dir)
        };

        match evaluate_drop(is_move, &sources, &target_dir, dest_fs.as_ref()) {
            DropEligibility::Eligible => Some(if is_move {
                DropEffectKind::Move
            } else {
                DropEffectKind::Copy
            }),
            _ => None,
        }
    }

    /// 外部（Explorer 等）→ NextFiler ドロップ（#588）を処理する。`paths` は `CF_HDROP` の
    /// ローカルパス群。宛先ビュー上の座標からターゲットディレクトリを解決し、修飾キーで
    /// copy/move を確定して投入する。投入したら `true` を返す。
    ///
    /// move でも NextFiler 側のジョブが copy+delete を非同期に行うため、ドロップ元の削除は
    /// こちらが受け持つ。呼び出し側（IDropTarget::Drop）はソースに `DROPEFFECT_COPY` を返して
    /// 二重削除（ソースアプリ側の削除と本ジョブの削除の競合）を防ぐ。
    ///
    /// # ここだけ確認を投函しない（#1957）
    ///
    /// 操作前の確認（#1484）は他の経路では [`ModalDialogKind::TransferConfirm`] を投函して開く
    /// が、**この経路だけは同期で待つ**。`IDropTarget::Drop` は戻り値がそのままドラッグ元へ返す
    /// `DROPEFFECT` になるので、投函して戻ると「受理しなかった」と答えた操作を後から実行する
    /// ことになる——ドラッグ元が拒否を見て一時データを片付けたり、利用者が消えたと思って
    /// 引き直したりすると、出所の消失や二重投入になる。
    ///
    /// 同期で待てるのは、**この関数が `wnd_proc` の借用の内側に居ないから**。`Drop` は COM の
    /// 呼び出しで、`&mut WindowState` は呼び出し側の `with_state` がその場で作る。だから借用を
    /// 3 区間へ割れば、`MessageBoxW` の間に再入した `wnd_proc` と重ならない（`popup_host` と
    /// 同じ形。この関数が `state` ではなく `window` を取るのはそのため）。
    ///
    /// **自インスタンス発のドラッグもここへ来る。** 選択が全部ローカル物理パスなら
    /// `item_list_view::dnd::run_external_drag` が `CF_HDROP` でシェル製の `IDataObject` を
    /// 起こすので、逆ペインやツリーへ落としても受けるのは `ExternalDropTarget::Drop` ——つまり
    /// 「外部」は出所ではなく**運び方（OLE）**を指す。その場合も借用は生きていない：ドラッグを
    /// 起こす側（一覧の `wnd_proc`）は `with_window_state` で借用を閉じてから `SHDoDragDrop` を
    /// 呼ぶ。投函経路（`handle_internal_drop`）へ行くのは、手動フォールバックの内部 D&D と
    /// 自前仮想ドラッグ（クラウド / アーカイブ）だけ。
    ///
    /// 門番の述語と文言は合流点と共有する（[`Self::transfer_needs_confirm`] /
    /// [`Self::transfer_confirm_text`]）ので、設定の読み方が経路で分かれることはない。
    ///
    /// [`ModalDialogKind::TransferConfirm`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::TransferConfirm
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub unsafe fn handle_external_drop(
        window: HWND,
        paths: Vec<PathBuf>,
        target: DropDestination,
        ctrl: bool,
        shift: bool,
    ) -> bool {
        // --- 1. 開く前: 借用ありで門番を通し、投入の材料を確定する ---
        let plan = match unsafe { popup_host::state_of(window) } {
            Some(state) => Self::plan_external_drop(state, window, paths, target, ctrl, shift),
            None => return false,
        };
        let plan = match plan {
            ExternalDropPlan::Handled(accepted) => return accepted,
            ExternalDropPlan::Transfer(plan) => plan,
        };
        // --- 2. モーダル中: 借用ゼロ ---
        if let Some(dialog_service) = &plan.confirm_with {
            let (title, message) =
                Self::transfer_confirm_text(plan.is_move, &plan.sources, &plan.dest);
            if !dialog_service.show_confirm_dialog(Some(window), &title, &message) {
                return false;
            }
        }
        // --- 3. 閉じた後: 取り直して投入する ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return false;
        };
        state.ui.current_op_label = Some(OpLabel::new(if plan.is_move {
            crate::fl!("progress-operation-move")
        } else {
            crate::fl!("progress-operation-copy")
        }));
        // **投入できたかを返す。** 戻り値は `IDropTarget::Drop` がドラッグ元へ返す効果になる
        // （真なら `DROPEFFECT_COPY` ＝受理成功、偽なら `DROPEFFECT_NONE`）。ジョブが 1 件も
        // 投入されていないのに `true` を返すと、ドラッグ元には「コピーが成立した」と伝わる。
        // 外部ソースは全項目がローカル物理パス（`CF_HDROP`）。一覧を経由しないので、
        // 項目パス自身をロケーションとして読ませる。**`plan.sources` を move する前に組む。**
        let tag_keys = crate::application::tag_follow::source_keys_of(
            None,
            plan.sources
                .iter()
                .map(|s| (&s.fs, s.path.as_path(), s.name.as_str())),
        );
        let submitted = Self::submit_confirmed_transfer(
            state,
            plan.is_move,
            plan.sources,
            plan.dest,
            plan.dest_fs,
            window,
            plan.undo_src_dir,
            tag_keys,
            plan.policy,
            PasteFollowUp::default(),
        )
        .is_some();
        LayoutController::restore_focus(state);
        submitted
    }

    /// 外部ドロップの門番を通し、投入の材料を確定する（[`Self::handle_external_drop`] の区間 1）。
    ///
    /// **確認より手前で終わるものはここで終わらせる**（並べ替え・ショートカット作成・不適格）。
    /// 残ったものだけが確認と投入へ進む。
    fn plan_external_drop(
        state: &mut WindowState,
        window: HWND,
        paths: Vec<PathBuf>,
        target: DropDestination,
        ctrl: bool,
        shift: bool,
    ) -> ExternalDropPlan {
        if paths.is_empty() {
            return ExternalDropPlan::Handled(false);
        }
        // ローカルピンのドラッグ（`CF_HDROP`）がピン留めセクション内で離されたら並べ替え
        // （#1899）。`true` を返すのは「このドロップを引き受けた」の意味で、呼び出し側は
        // ソースへ `DROPEFFECT_COPY` を返す＝元フォルダーは消えない。
        let (dest, dest_fs) = match Self::resolve_drop_target(state, target) {
            Some(ResolvedDrop::PinnedReorder(reorder)) => {
                Self::apply_pinned_reorder(state, reorder);
                // 転送を投入する各分岐と同じくフォーカスを戻す。ここだけ省くと、OLE の
                // モーダルから抜けた後のフォーカスが並べ替えのときだけ戻らない。
                LayoutController::restore_focus(state);
                return ExternalDropPlan::Handled(true);
            }
            // タグノードへのドロップ（#1770）。`true`（＝ `DROPEFFECT_COPY`）を返すので
            // ドラッグ元のファイルは消えない。付与の成否（既に付いていた等）は問わない
            // ——「引き受けた」の意味で、並べ替えが動かない位置でも `true` なのと同じ。
            Some(ResolvedDrop::TagAssign(tag)) => {
                let keys = Self::external_tag_keys(&paths);
                if keys.is_empty() {
                    return ExternalDropPlan::Handled(false);
                }
                TagController::assign_dropped(state, &tag, &keys);
                LayoutController::restore_focus(state);
                return ExternalDropPlan::Handled(true);
            }
            Some(ResolvedDrop::Transfer(dest, fs)) => (dest, fs),
            None => return ExternalDropPlan::Handled(false),
        };
        let target_dir = dest.fs_boundary_path();
        let src_fs = state.services.file_system.clone();

        // Ctrl+Shift ＝ ショートカット作成（#590）。外部ソースは CF_HDROP（ローカル）。
        if ctrl && shift {
            if !Self::link_eligible(state, src_fs.as_ref(), dest_fs.as_ref()) {
                return ExternalDropPlan::Handled(false);
            }
            let names: Vec<String> = paths
                .iter()
                .map(|p| {
                    p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                })
                .collect();
            Self::handle_shortcut_drop(state, paths, names, target_dir, dest_fs);
            LayoutController::restore_focus(state);
            return ExternalDropPlan::Handled(true);
        }

        let same_fs = is_same_filesystem(src_fs.as_ref(), dest_fs.as_ref());
        let is_move = if ctrl {
            false
        } else if shift {
            true
        } else {
            default_is_move(same_fs, paths.iter().map(|p| p.as_path()), &target_dir)
        };

        // move の Undo 戻し先は外部ソースの親（Explorer は通常単一フォルダー由来）。全 source の親が
        // 同一のときだけ確定し、複数親（例: C:\a\x と C:\b\y を同時 move）のときは None。None の move は
        // 単一 src_parent へ戻す Move Undo が一部を誤った親へ復元するため、非可逆として記録される。
        let undo_src_dir = common_parent(&paths);
        // 外部ソースは全項目がローカル（`CF_HDROP`）。表示名はパス由来でよい。
        let sources = TransferSource::all_from(paths, Vec::new(), &src_fs);

        if evaluate_drop(is_move, &sources, &target_dir, dest_fs.as_ref())
            != DropEligibility::Eligible
        {
            return ExternalDropPlan::Handled(false);
        }

        // 訊くと決まったときだけ `DialogService` を持ち出す。**借用を閉じてから使うため**に
        // `Arc` で連れていく（区間 2 は借用ゼロ）。
        let confirm_with = Self::transfer_needs_confirm(state, is_move)
            .then(|| state.services.dialog_service.clone());
        // 方針は投入の直前ではなくここで解く。区間 2 を跨いで設定を読み直すと、確認に
        // 答えている間の変更が同じ操作の中で効いてしまう。
        let policy = super::transfer_policy(state);
        let _ = window;
        ExternalDropPlan::Transfer(Box::new(ExternalDropTransfer {
            is_move,
            sources,
            dest,
            dest_fs,
            undo_src_dir,
            policy,
            confirm_with,
        }))
    }

    /// 一覧からドラッグを始めるときの運び方（#2447）。
    ///
    /// 同期フォルダーのルート（`sync://` 一覧の行・ツリーの同期ノード, #2440）は動かせないので、
    /// OLE ドラッグはコピーとリンクだけを許して始める——ドロップ先（Explorer も自前の
    /// `ExternalDropTarget` も）はこの許可で効果を絞る。ローカルパスで運べない同期ルートは
    /// 仮想ドラッグにも回さない（`sync://` では `drag_source_virtual_entries` がセクション疑似 FS を
    /// 出所にして壊れる）ので手動の内部 D&D（門番は `drop_effect_at` / `handle_internal_drop`）。
    pub fn drag_start_plan(state: &WindowState) -> DragStartPlan {
        let synced = Self::synced_root_selection(state);
        match Self::drag_source_local_paths(state) {
            Some(paths) => DragStartPlan::Local {
                paths,
                ok_effects: crate::presentation::itemviews::drag_source::file_drag_ok_effects(
                    !synced,
                ),
            },
            None if synced => DragStartPlan::Manual,
            None => DragStartPlan::Virtual,
        }
    }

    /// NextFiler → 外部ドラッグ（#589）のソース。現在の選択が **全てローカル物理パス**のときだけ
    /// パス群を返す。`CF_HDROP` は物理パス前提のため、クラウド／アーカイブ等の非ローカル FS や
    /// URL 形パス（`gdrive://…`）は `None`（呼び出し側は手動内部 D&D へフォールバックする）。
    pub fn drag_source_local_paths(state: &WindowState) -> Option<Vec<PathBuf>> {
        let active_index = state.ui.pane_manager.active_pane_index();
        let src_fs = state.ui.pane_manager.panes[active_index].get_current_fs();
        // pinned:// 一覧のローカルピンは実体の絶対パスを持つため、現在 FS（読み取り専用の
        // 疑似 FS）ではなくローカル物理パスのソースとして扱う（#657 レビュー。クラウドピンは
        // 下の絶対パス判定で弾かれ、手動内部 D&D 側でも transfer_source_fs が黙殺する）。
        let is_pinned_listing = crate::presentation::utils::is_pinned_root(
            state.ui.pane_manager.panes[active_index].get_current_path(),
        );
        // Shell 一覧（ごみ箱を除く）の行も実パス（#2408）。現在 FS は `ShellFileSystem` なので
        // 同じ理由で通す。ごみ箱の行は `$Recycle.Bin` の内部表現なので載せない（下の行側の判定）。
        let is_shell_listing =
            Self::is_shell_listing(state.ui.pane_manager.panes[active_index].get_current_path());
        // sync:// 一覧の行も絶対ローカルパス（同期クライアントのルート, #2440）。同じ理由で通す。
        // 移動の拒否は呼び出し側の門番（`handle_clipboard_transfer` の切り取り・D&D）が持つ。
        let is_synced_listing = crate::presentation::utils::is_synced_root(
            state.ui.pane_manager.panes[active_index].get_current_path(),
        );
        if !is_pinned_listing
            && !is_shell_listing
            && !is_synced_listing
            && !is_same_filesystem(src_fs.as_ref(), state.services.file_system.as_ref())
        {
            return None;
        }
        let items = Self::get_selected_items(state);
        if items.is_empty() || !items.iter().all(|(p, _)| p.is_absolute()) {
            return None;
        }
        // ごみ箱の内部表現（`C:\$Recycle.Bin\{SID}\$R…`）の行が 1 件でもあれば載せない（#2408）。
        // カレントの綴りでは判定しきれない——正規化（#2416）を通らずに残った
        // `shell:RecycleBinFolder` は `is_recycle_bin` が偽で上の Shell 一覧の扱いを通る。載せると外部へ難読名のまま運ばれ、
        // 移動なら `$I` の記録を残したまま実体だけが消える。判定は転送の出所（`shell_listing_sources`）
        // と同じ行側の述語。
        if items
            .iter()
            .any(|(p, _)| crate::domain::virtual_path::is_recycle_bin_internal_path(p))
        {
            return None;
        }
        Some(items.into_iter().map(|(p, _)| p).collect())
    }

    /// 選択項目を Windows クリップボードへコピー / 切り取りする（#872, #874）。
    ///
    /// ローカル選択（[`drag_source_local_paths`](Self::drag_source_local_paths)）はシェル製
    /// `IDataObject`（実体を持つ `CF_HDROP`）で載せ、`cut` のとき
    /// `CFSTR_PREFERREDDROPEFFECT = DROPEFFECT_MOVE` を付与して切り取った項目を薄表示にする
    /// （Explorer の `LVIS_CUT` 相当）。
    ///
    /// 非ローカル選択（クラウド／アーカイブ,
    /// [`drag_source_virtual_entries`](Self::drag_source_virtual_entries)）は遅延レンダリングの
    /// 独自 `IDataObject`（#597 と同じ実装）で載せる（#874）。こちらは**コピーのみ**で、切り取りは
    /// 警告トーストを出して no-op（遅延レンダリングでは貼り付けの回数も時点も確定しないため、
    /// 元削除の契機を定義できない）。
    ///
    /// どちらのソースにもならない選択（疑似 FS・選択なし）は警告トーストで no-op。
    /// 既存のペイン間転送（`IDM_EDIT_COPY` / `IDM_EDIT_CUT`）とは別動作で、クリップボードにだけ載せる。
    ///
    /// 非ローカル選択でフォルダーを含む場合、配下の列挙は背景で走る（#1521）。**コピー操作は
    /// 列挙を待たずに完了する**ので、ここで列挙の失敗は分からない（失敗したら
    /// [`handle_virtual_entries_failed`](Self::handle_virtual_entries_failed) が後から警告する）。
    pub fn handle_clipboard_transfer(state: &mut WindowState, window: HWND, cut: bool) {
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::itemviews::clipboard;

        // 対象が空なら capability 判定へ落とさず no-op で戻る（#1274）。`..` にカーソルがある
        // だけの状態は中央フィルターで対象が空になる**常態**なので、そのまま下へ流すと
        // `drag_source_local_paths` / `drag_source_virtual_entries` が「載せられない」と同じ
        // `None` を返し、**ローカルフォルダーにいるのに**「ローカル限定」「コピー非対応」という
        // 誤った理由で警告してしまう。空はここで分ける。
        if Self::get_selected_items(state).is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // 同期フォルダーのルートは切り取れない（#2440）。切り取りは貼り付け先で移動になり、
        // 同期ルートが動く。OS クリップボードへ載せる前に止める（コピーは通る）。
        if cut && Self::synced_root_selection(state) {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-synced-root-not-movable"
                )));
            }
            LayoutController::restore_focus(state);
            return;
        }

        if let Some(paths) = Self::drag_source_local_paths(state) {
            Self::place_on_clipboard(state, window, HistoryPayload::Local { paths, cut });
            return;
        }

        if cut {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-clipboard-cut-local-only"
                )));
            }
            return;
        }

        let Some((src_fs, top)) = Self::selected_virtual_source(state) else {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-clipboard-copy-unsupported"
                )));
            }
            return;
        };

        let items: Vec<(PathBuf, String)> = top
            .iter()
            .map(|e| (e.path.clone(), e.name.clone()))
            .collect();
        // 自インスタンス内で貼り付けたときに遅延レンダリングを経由せず既存のクロス FS 転送へ
        // 合流できるよう、投入時点のソース（FS と top-level 項目）を記録する。タグ追従
        // （#1319）の出所キーは境界パスからは組めないので、**コピーした時点で**確定させた
        // キー表を一緒に写す（貼り付けは選択やペインが変わった後にも起きる。ツリーの GD/Box
        // ノードは `to_path_buf()` が末尾 ID なので listing からは導けない, #2069）。
        let tag_keys = TagController::transfer_tag_keys(
            state,
            items
                .iter()
                .map(|(p, n)| (p.as_path(), n.as_str(), &src_fs, p.clone())),
        );
        Self::place_on_clipboard(
            state,
            window,
            HistoryPayload::Virtual(VirtualHistorySource {
                source: clipboard::VirtualClipboardSource {
                    fs: src_fs,
                    items,
                    tag_keys,
                },
                top,
            }),
        );
    }

    /// 自前の中身を OS クリップボードへ載せる合流点（#872 / #874 / #1433）。成功で `true`。
    ///
    /// 「クリップボードへコピー / 切り取り」と「クリップボード履歴から貼り付け」の載せ直しの
    /// 両方がここを通る。載せる・投入の記録（`mark_*`）・薄表示の付け外し・履歴への記録を
    /// 1 か所にまとめてあるので、どちらから載せても終了時の flush・貼り付けの経路選び・
    /// 履歴の並びが同じになる。
    ///
    /// 仮想データの記述子集合（`EntrySet`）は毎回ここで上位項目から作る。履歴から載せ直すとき、
    /// 前回の集合はクリップボードが置き換わった時点で収集を打ち切られている。
    fn place_on_clipboard(state: &mut WindowState, window: HWND, payload: HistoryPayload) -> bool {
        use crate::presentation::itemviews::clipboard;

        // 直前のカット表示は必ず解除する（別の集合をコピー / 切り取りするため）。解除で表示が
        // 変わったかを覚えておき、コピー時でも再描画が要るなら描き直す。
        let had_prev_cut = state.ui.clipboard.clear_cut();
        let placed = match &payload {
            HistoryPayload::Local { paths, cut } => clipboard::set_clipboard_paths(paths, *cut),
            HistoryPayload::Virtual(v) => {
                let entries = Self::entry_set_for(&v.source.fs, v.top.clone(), window);
                clipboard::set_clipboard_virtual(v.source.fs.clone(), entries)
            }
        };
        if !placed {
            Self::warn_clipboard_set_failed(state, had_prev_cut);
            return false;
        }

        // OleSetClipboard 成功直後にシーケンス番号を記録する（自分の投入後の値）。終了時の
        // フラッシュ可否（`flush_if_owned`）と薄表示の解除判定の両方がこの番号を見る。
        match &payload {
            HistoryPayload::Local { paths, cut: true } => {
                state.ui.clipboard.mark_cut(paths);
                Self::invalidate_all_list_views(state);
            }
            HistoryPayload::Local { cut: false, .. } => {
                state.ui.clipboard.mark_copy();
            }
            HistoryPayload::Virtual(v) => {
                let source = v.source.clone();
                state
                    .ui
                    .clipboard
                    .mark_virtual_copy(source.fs, source.items, source.tag_keys);
            }
        }
        if had_prev_cut && !payload.is_cut() {
            // コピーでも、以前のカット表示は解除したので描き直す。
            Self::invalidate_all_list_views(state);
        }

        let limit = super::clipboard_history_size(state);
        state
            .ui
            .clipboard
            .history_mut()
            .push(payload, chrono::Local::now(), limit);
        true
    }

    /// クリップボード投入に失敗したときの警告トーストと、解除済みカット表示の描き直し（#872）。
    fn warn_clipboard_set_failed(state: &mut WindowState, had_prev_cut: bool) {
        use crate::presentation::components::toast_notification::ToastOptions;

        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(crate::fl!("toast-clipboard-failed")));
        }
        if had_prev_cut {
            Self::invalidate_all_list_views(state);
        }
    }

    /// 選択項目のパス / 名前をテキストとしてクリップボードへコピーする（#863）。
    ///
    /// ファイルの実体を載せる [`handle_clipboard_transfer`](Self::handle_clipboard_transfer) と違い
    /// `CF_UNICODETEXT` に文字列だけを載せるため、ローカル FS 限定の制約は無い。クラウド / アーカイブ
    /// など仮想パスの表現は [`path_text`] が FS ごとに決める（ブラウザーで開ける URL か、NextFiler の
    /// アドレスバーへ貼り戻せる正規 URL か）。
    ///
    /// 綴りは `formatter` が決める（#1413）。書式違いの入口は
    /// [`handle_copy_path_format`](Self::handle_copy_path_format)。
    ///
    /// [`path_text`]: crate::presentation::itemviews::clipboard::path_text
    pub fn handle_copy_path_text(
        state: &mut WindowState,
        window: HWND,
        kind: PathTextKind,
        formatter: &PathFormatter,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::itemviews::clipboard;

        let entries = Self::selected_path_entries(state);
        // 選択が無い、または対象がすべてルート（親が無い）で 1 行も作れない場合は何もしない。
        let Some(copied) = clipboard::path_text::build_text(&entries, kind, formatter) else {
            return;
        };

        if !clipboard::set_clipboard_text(window, &copied.text) {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!("toast-clipboard-failed")));
            }
            return;
        }
        if let Some(toast) = &mut state.ui.toast_manager {
            // 8.3 を頼まれて引けなかった項目があるときは別の文言で知らせる。成功のまま黙ると、
            // 利用者は 8.3 のつもりの文字列を 8.3 でしか通らない場所へ貼る。
            toast.show(if copied.short_name_missing > 0 {
                ToastOptions::warning(crate::fl!(
                    "toast-path-copied-short-fallback",
                    count = copied.count,
                    fallback = copied.short_name_missing
                ))
            } else {
                ToastOptions::success(crate::fl!("toast-path-copied", count = copied.count))
            });
        }
    }

    /// 選択項目のフルパスを、指定した書式でクリップボードへコピーする（#1413）。
    ///
    /// 対象の決め方・トースト・失敗時の扱いは
    /// [`handle_copy_path_text`](Self::handle_copy_path_text) と完全に同じで、違うのは綴りだけ。
    /// **8.3 の解決関数を production へ結び付けるのはここ 1 か所**——書式ごとに配ると、
    /// 新しい書式を足したときに片方だけスタブのまま残っても誰も気付かない。
    pub fn handle_copy_path_format(state: &mut WindowState, window: HWND, format: PathFormat) {
        Self::handle_copy_path_text(
            state,
            window,
            PathTextKind::Full,
            &PathFormatter::new(format, crate::infrastructure::win32_path::short_path),
        );
    }

    /// 配下のフォルダーだけを相対パスの複数行テキストにしてクリップボードへ載せる
    /// （`IDM_COPY_DIR_TREE`, #1365）。別の場所の［新規フォルダー作成］へ貼り付けると階層ごと
    /// 作られる（フォルダー構成のテンプレート複製）。
    ///
    /// 起点の決め方は [`dir_tree_roots`](Self::dir_tree_roots)。列挙はバックグラウンドの
    /// ジョブ（UI スレッドで再帰しない）で、クリップボードへの設定とトーストは完了通知
    /// （`handle_file_op_complete`）が行う。
    pub fn handle_copy_dir_tree(state: &mut WindowState) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let Ok(roots) = Self::dir_tree_roots(state) else {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::info(crate::fl!("toast-dir-tree-empty")));
            }
            return;
        };
        let outcome = std::sync::Arc::new(std::sync::Mutex::new(
            crate::application::job_manager::CopyDirTreeOutcome::default(),
        ));
        state.ui.current_op_label =
            Some(OpLabel::new(crate::fl!("progress-operation-copy-dir-tree")));
        let outcome_for_job = outcome.clone();
        // Undo 文脈は登録しない（何も変えない読み取りジョブ）。
        let job_id = Self::with_job_manager_history(state, None, |jm| {
            Some(jm.request_copy_dir_tree(roots, outcome_for_job))
        });
        if let Some(id) = job_id {
            state.ui.pending_copy_dir_tree.insert(id, outcome);
        }
    }

    /// フォルダー構造のコピー（#1365）の起点を決める。**走査の FS と起点パスは必ず一組で決める**
    /// （`selection_operation_target` と同じ理由）。
    ///
    /// - ツリーフォーカス: 選択ノードが起点（行はノード名から始まる）。
    /// - 一覧フォーカス: [`dir_tree_targets`](super::copy_dir_tree::dir_tree_targets) の規則。
    ///   選択フォルダー、または選択が無ければカレントの配下全体（カレント自身は出さない）。
    ///   「カレント全体」は通常の一覧でしか意味を持たない——検索結果・横断集約一覧・
    ///   セクション見出しの一覧には「配下」が無いので対象なしにする。選択フォルダーの降り方は
    ///   一覧エクスポートと同じ `list_export_controller::build_targets`
    ///   の規則で、降りる手段の無い行（検索結果など）は自身の行だけを出す。
    fn dir_tree_roots(state: &mut WindowState) -> Result<Vec<DirTreeRoot>, NoTarget> {
        use super::copy_dir_tree::{DirTreeTargets, dir_tree_targets};
        use crate::presentation::windows::window_state::list_export_controller::{
            DescentMode, build_targets,
        };

        if state.ui.layout_state.last_focused_pane == FocusedPane::TreeView {
            let (items, fs) = Self::selection_operation_target(state).ok_or(NoTarget)?;
            // ツリーのノード名は表示名で、実名と違うことがある——ドライブのルートは
            // `ローカル ディスク (C:)`（`:` を含み一括作成へ貼れない）、既知のフォルダーは
            // 地域化された名前。行は貼り付け先で**作る名前**なので、ローカルでは実名（パスの
            // 末尾）を使い、末尾の無いルートは自身の行を出さない（配下だけを出す）。
            let local = fs.as_shell_actionable().is_some();
            return Ok(items
                .into_iter()
                .map(|(path, name)| {
                    let leaf = path.file_name().map(|n| n.to_string_lossy().into_owned());
                    DirTreeRoot {
                        emit_self: leaf.is_some(),
                        name: match leaf {
                            Some(leaf) if local => leaf,
                            _ => name,
                        },
                        fs: fs.clone(),
                        path,
                        descend: true,
                    }
                })
                .collect());
        }

        let active_idx = state.ui.pane_manager.active_pane_index();
        let pane = &mut state.ui.pane_manager.panes[active_idx];
        let scope = dir_tree_targets(pane.get_selected_file_items())?;
        let current = pane.get_current_path().clone();
        let pane_fs = pane.get_current_fs();
        let mode = DescentMode::of(&current, pane_fs.clone());
        match scope {
            DirTreeTargets::CurrentWhole => match mode {
                DescentMode::PaneFs(fs) => Ok(vec![DirTreeRoot {
                    name: String::new(),
                    fs,
                    path: current.fs_boundary_path(),
                    emit_self: false,
                    descend: true,
                }]),
                DescentMode::PerItem | DescentMode::Search => Err(NoTarget),
            },
            DirTreeTargets::Folders(dirs) => {
                let navigator = &mut pane.active_tab_mut().navigator;
                let (targets, _) =
                    build_targets(dirs, mode, &current, |vpath| navigator.resolve_fs(vpath));
                Ok(targets
                    .into_iter()
                    .map(|t| {
                        let descend = !t.item.is_reparse_point();
                        match t.source {
                            Some((fs, path)) => DirTreeRoot {
                                name: t.item.name,
                                fs,
                                path,
                                emit_self: true,
                                descend,
                            },
                            None => DirTreeRoot {
                                name: t.item.name,
                                fs: pane_fs.clone(),
                                path: t.item.path,
                                emit_self: true,
                                descend: false,
                            },
                        }
                    })
                    .collect())
            }
        }
    }

    /// クリップボードへのパステキスト化（#863）に必要な選択エントリを集める。
    ///
    /// [`get_selected_items`](Self::get_selected_items) と同じ対象規則（フォーカスがツリーなら
    /// 選択ノード、リストならチェック集合／フォーカス行）だが、URL の綴りを決める種別を
    /// 併せて返す。Box の Web URL が `/file/{id}` / `/folder/{id}` / `/web_link/{id}` と
    /// 経路ごとに厳密なため必要になる（#1873）。
    ///
    /// 一覧側の射影は [`SelectedEntry::from_file_item`] に持たせてある——ここで組み立て直すと
    /// `FileItem` が運んできた種別を落としても誰も気付かない。ツリーのノードは常にフォルダーで、
    /// 細分種別を持ち得ない（ツリーの子は `FileType::is_dir()` で絞られる）。
    ///
    /// **ツリー側はノードの `VirtualPath` をそのまま使う**（#1880）。以前は
    /// [`get_selected_items`](Self::get_selected_items) のロッシー形（`to_path_buf()`）を
    /// `VirtualPath::from_string` で復元していたが、この往復が成立するのは `Physical` と
    /// 正規 URL を返す FS（SFTP / FTP / WebDAV / S3 / OneDrive / SharePoint / Dropbox /
    /// 検索 / タグ）だけ。フラット ID の Google Drive / Box は末尾セグメントの ID だけに
    /// 潰れるため `Physical("394572347602")` に化け、URL ではなく裸の ID が貼られていた
    /// （実測 2026-08-27・実アプリのツリーで再現）。往復をやめれば形を落とす箇所自体が無くなる。
    fn selected_path_entries(state: &WindowState) -> Vec<SelectedEntry> {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => TreeController::get_tree_selected_vpath_with_name(state)
                .map(|(vpath, name)| SelectedEntry {
                    path: vpath.clone(),
                    name,
                    is_dir: true,
                    subkind: None,
                })
                .into_iter()
                .collect(),
            FocusedPane::ListView => {
                let pane = &state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()];
                // 行の `path` は FS 境界パス。所在はカレントから組む（#2434）。
                let current = pane.get_current_path();
                pane.get_selected_file_items()
                    .into_iter()
                    .map(|item| SelectedEntry::from_file_item(item, current))
                    .collect()
            }
        }
    }

    /// Windows クリップボードのファイルをアクティブペインのカレントへ貼り付ける（#873）。
    ///
    /// **宛先を決めるだけ**で、そこから先は [`paste_to`](Self::paste_to) が持つ（貼り付けの
    /// 仕組み——3 経路の振り分け・可否判定・move の完了申告——の説明もそちら）。宛先違いの
    /// [`handle_paste_into_folder`](Self::handle_paste_into_folder)（#1501）と同じ実装を通す。
    pub fn handle_clipboard_paste(state: &mut WindowState, window: HWND) {
        let dest = Self::current_paste_dest(state);
        Self::paste_to(state, window, dest);
    }

    /// アクティブペインのカレント（貼り付けの既定の宛先）。
    fn current_paste_dest(state: &WindowState) -> PasteDest {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let pane = &state.ui.pane_manager.panes[active_idx];
        PasteDest {
            dest: pane.get_current_path().clone(),
            fs: pane.get_current_fs(),
        }
    }

    /// クリップボード履歴（#1433）の世代 `id` をクリップボードへ載せ直し、アクティブペインの
    /// カレントへ貼り付ける。
    ///
    /// 載せ直しは「クリップボードへコピー / 切り取り」と同じ合流点
    /// （[`place_on_clipboard`](Self::place_on_clipboard)）、貼り付けは
    /// [`handle_clipboard_paste`](Self::handle_clipboard_paste) と同じ [`paste_to`](Self::paste_to)
    /// を通る。だから切り取りの世代は move になって完了を申告し、仮想データの世代は自前の効率経路に
    /// 入り、選んだ世代は履歴の先頭へ移る。選んだ世代はクリップボードの中身として残る（Explorer
    /// へも貼れる）。
    ///
    /// 宛先が書き込めないなら**載せ直す前に**断る——貼れない場所で選んだだけでクリップボードの
    /// 中身が入れ替わるのは、利用者が頼んでいない副作用になる。世代が既に無い（ポップアップを
    /// 開いている間に追い出された・切り取りが消費された）ときは何もしない。
    pub fn paste_from_history(state: &mut WindowState, window: HWND, id: u64) {
        let Some((payload, dest)) = Self::history_paste_plan(state, id) else {
            return;
        };
        if !Self::place_on_clipboard(state, window, payload) {
            return;
        }
        Self::paste_to(state, window, dest);
    }

    /// 履歴から貼る世代と宛先を決める（[`paste_from_history`](Self::paste_from_history) の前段）。
    /// **クリップボードには触れない**——ここで `None` なら載せ直さずに終わる。
    ///
    /// 合成ビュー（検索結果・タグ集約）を書き込み可否より先に見る（`real_dest_or_warn`）。検索結果
    /// の FS は `as_writable()` が基底 FS へ委譲して真を返すので、書き込み可否だけでは載せ直した
    /// 後の最後の砦（`submit_clipboard_paste`）まで素通りし、断る前にクリップボードが入れ替わる。
    fn history_paste_plan(state: &mut WindowState, id: u64) -> Option<(HistoryPayload, PasteDest)> {
        let Some(payload) = state
            .ui
            .clipboard
            .history()
            .get(id)
            .map(|e| e.payload.clone())
        else {
            log::info!(
                "クリップボード履歴: 選んだ世代（id {id}）が既に無いので貼り付けを取りやめた"
            );
            return None;
        };
        let dest = Self::current_paste_dest(state);
        let active_idx = state.ui.pane_manager.active_pane_index();
        if !Self::real_dest_or_warn(state, active_idx, &dest.fs) {
            return None;
        }
        Some((payload, dest))
    }

    /// Windows クリップボードのファイルを、一覧で選んでいる**サブフォルダーの中へ**貼り付ける
    /// （`IDM_PASTE_INTO_FOLDER`, #1501）。
    ///
    /// [`handle_clipboard_paste`](Self::handle_clipboard_paste) との違いは宛先の決め方だけで、
    /// そこから先（3 経路の振り分け・可否判定・転送・move の完了申告）は同じ実装を通る。
    /// フォルダーを開いてから貼る手数を省くためのもので、シングルペイン運用で効く。
    ///
    /// 対象は**一覧の選択がちょうど 1 件のフォルダー**のときだけ。ツリーにフォーカスがある
    /// ときは何もしない——利用者の対象はツリーのノードなのに、一覧の選択で実行すると別の場所へ
    /// 貼ることになる（#1412 で「選択項目をまとめて新しいフォルダーへ」を一覧限定にしたのと
    /// 同じ理由）。メニュー・パレットは `needs_paste_into_folder` で先に絞られるが、
    /// `[keybindings]` のキーはそこを通らないのでここでも見る。
    pub fn handle_paste_into_folder(state: &mut WindowState, window: HWND) {
        match Self::selected_folder_paste_dest(state) {
            Ok(dest) => Self::paste_to(state, window, dest),
            // 理由ごとに案内を変える。「選び直せば通る」と「その場所では通らない」を同じ文言に
            // すると、フォルダーを選んでいるのに「フォルダーを選べ」と言う誤った理由の警告になる。
            Err(PasteDestRefusal::NoSingleFolder) => {
                Self::warn_and_restore(state, crate::fl!("toast-paste-into-folder-unavailable"));
            }
            Err(PasteDestRefusal::Unresolvable) => {
                Self::warn_and_restore(state, crate::fl!("toast-clipboard-paste-failed"));
            }
        }
    }

    /// 一覧で選んでいるサブフォルダーを貼り付け先として解決する（#1501）。
    ///
    /// **パスと FS は必ず一組で決める**（#1545）。宛先パスは
    /// [`child_location_of`](crate::application::navigator::child_location_of)——D&D の
    /// フォルダー行ドロップ（`resolve_drop_target`）と同じ 1 か所で、接続型 FS の境界パスを
    /// `Physical` と読んでスキームを落とす罠も、フラット ID のクラウド（Google Drive / Box）で
    /// 表示名を ID の位置へ積む罠も、そこが吸収している。
    ///
    /// FS は**アクティブペインのカレント FS ではなく**、解決した宛先パスから
    /// [`Navigator::resolve_fs`](crate::application::navigator::Navigator::resolve_fs) で引く。
    /// 横断集約一覧（`pinned://` / `tag://{id}`）の行は別の場所の実体を指すので、ペインの疑似 FS
    /// を組み合わせると「実パスを別 FS へ渡す」取り違えになる。検索結果（`search://`）でも、
    /// 行が指すのは基底 FS の実体なので、こちらのほうが正しい FS に着く。
    fn selected_folder_paste_dest(state: &mut WindowState) -> Result<PasteDest, PasteDestRefusal> {
        if state.ui.layout_state.last_focused_pane != FocusedPane::ListView {
            return Err(PasteDestRefusal::NoSingleFolder);
        }
        let active_idx = state.ui.pane_manager.active_pane_index();
        let pane = &state.ui.pane_manager.panes[active_idx];
        let item = pane
            .single_selected_folder()
            .ok_or(PasteDestRefusal::NoSingleFolder)?;
        let dest = crate::application::navigator::child_location_of(
            pane.get_current_path(),
            &item.name,
            &item.path,
        )
        .ok_or(PasteDestRefusal::Unresolvable)?;
        let fs = Self::resolve_node_fs(state, &dest).ok_or(PasteDestRefusal::Unresolvable)?;
        Ok(PasteDest { dest, fs })
    }

    /// 宛先を決めたあとのクリップボード貼り付け（#873 / #1501）。
    ///
    /// 入口が座標ではなくクリップボードというだけで、以降は外部ドロップ（#588,
    /// [`handle_external_drop`](Self::handle_external_drop)）と同じ
    /// `evaluate_drop` → `submit_transfer` の経路に乗る。copy / move は修飾キーではなく
    /// `CFSTR_PREFERREDDROPEFFECT`（＝切り取り元アプリの指定）で決まる。
    ///
    /// 宛先は書き込み可能な FS であればクラウドでもよい（外部ドロップと同条件。読み取り専用の
    /// アーカイブ／疑似 FS は `evaluate_drop` が `DestReadOnly` で弾く）。ソースは `CF_HDROP`
    /// ＝ローカル物理パスに限られるため `src_fs` はローカル FS 固定。
    ///
    /// move の完了申告（`CFSTR_PERFORMEDDROPEFFECT`）はここでは行わない。`submit_transfer` は
    /// 非同期ジョブをキューへ入れるだけなので、この時点で申告すると後で転送が失敗・キャンセル
    /// されても切り取り元アプリには「移動完了」と伝わったままになる。データオブジェクトを
    /// `JobId` と紐付けて預け、完了通知（[`finish_paste_move`](Self::finish_paste_move)）で
    /// 成功が確定してから申告する。
    ///
    /// クリップボードの中身により 4 経路に分かれる（#874 で 2・3 を、#1367 で 4 を追加）。
    ///
    /// 1. **自前の仮想データ**（クラウド／アーカイブを自分で載せたもの）: 遅延レンダリングを
    ///    経由せず、投入時に記録したソース（[`VirtualClipboardSource`]）から直接クロス FS 転送する。
    /// 2. `CF_HDROP`: 上記のとおりローカル物理パスをソースとする従来経路。
    /// 3. **`CFSTR_FILEDESCRIPTORW`**（Outlook 添付・他アプリの仮想ファイル）: 一時ディレクトリへ
    ///    実体化してからローカルソースとして同じ転送経路に乗せる（
    ///    [`paste_file_group`](Self::paste_file_group)）。
    /// 4. **ファイルが無く、テキストか画像がある**（スマートペースト, #1367）: その中身から
    ///    `.txt` / `.png` を宛先へ新規作成する（[`paste_clipboard_content`](Self::paste_clipboard_content)）。
    ///    ファイル形式が 1 つでもあればそちらが勝つ——Explorer のコピーも名前のテキストを
    ///    並べて載せるので、テキストを先に見ると「ファイルを貼ったのに名前の .txt ができる」になる。
    ///
    /// [`VirtualClipboardSource`]: crate::presentation::itemviews::clipboard::VirtualClipboardSource
    fn paste_to(state: &mut WindowState, window: HWND, dest: PasteDest) {
        use crate::presentation::itemviews::clipboard;

        // 読み取り専用（アーカイブ等）ならどの経路も書けないので、分岐より前に 1 か所で弾く
        // （#1328）。メニューは有効条件でグレーになるが、`[keybindings]` のキーはそこを通らない。
        if !Self::writable_or_warn(state, &dest.fs) {
            return;
        }

        // 自前の仮想データ（#874）。アプリ側の記録とクリップボード実体のマーカーが揃うときだけ、
        // IStream 実体化を経由しない効率経路に入る（別アプリのコピーで差し替わっていれば通常経路）。
        if state.ui.clipboard.own_virtual_source().is_some()
            && clipboard::clipboard_is_own_virtual()
        {
            Self::paste_own_virtual(state, window, dest);
            return;
        }

        if let Some(paste) = clipboard::get_clipboard_transfer() {
            Self::paste_hdrop(state, window, dest, paste);
            return;
        }

        if clipboard::file_group::clipboard_has_file_group() {
            Self::paste_file_group(state, window, dest);
            return;
        }

        // ファイル形式（`CF_HDROP`）が**載っているのに取り出せなかった**とき（他アプリが握って
        // いる・中身が空）は、スマートペーストへ進まない。ファイルとテキストを並べて載せる
        // アプリのコピーで、ファイルを貼ったつもりが名前の `.txt` ができてしまう。
        if clipboard::clipboard_has_files() {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(
                    crate::presentation::components::toast_notification::ToastOptions::warning(
                        crate::fl!("toast-clipboard-paste-fetch-failed"),
                    ),
                );
            }
            return;
        }

        Self::paste_clipboard_content(state, window, dest);
    }

    /// クリップボードのテキスト/画像を、宛先へ新しいファイルとして作る（スマートペースト, #1367）。
    ///
    /// 作り方は「新規作成」テンプレート（#884）の `Data` そのもの——中身のバイト列を
    /// [`ShellNewTemplate`](crate::domain::shell_new::ShellNewTemplate) に詰め、
    /// `request_create_from_template` で排他的に作る。記録も同じ `CreateKind::FromTemplate` なので、
    /// Undo はごみ箱へ送り、Redo は**同じバイト列で**作り直す（`CreateKind::File` にすると Redo が
    /// 0 バイトになる。[`template_create_record`](Self::template_create_record) の注意と同じ）。
    ///
    /// - テキストを画像より優先する。Excel のセルのコピーは両方を載せ、欲しいのは表のテキストの側。
    /// - テキストは UTF-8（BOM なし・改行はそのまま）で `.txt`。
    /// - 画像は登録形式 `"PNG"` があればそのまま、無ければ `CF_DIB` を PNG へ変換して `.png`。
    /// - 名前は `[file_operations] paste_name_format`（strftime）から組み、衝突は `(2)` から送る。
    ///
    /// 宛先はローカルの物理フォルダーに限る（テンプレートの書き込みが `std::fs` 直書きのため）。
    /// 有効条件（`needs_paste`）もカレントで同じ判定をするが、選択フォルダーへの貼り付け（#1501）は
    /// 宛先がカレントと別なので、ここが判定の本体になる。宛先の一意名の判定はローカルの syscall
    /// なので UI スレッドで解いてよい（`handle_create_from_template` と同じ）。
    fn paste_clipboard_content(state: &mut WindowState, window: HWND, dest: PasteDest) {
        use crate::application::smart_paste;
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::itemviews::clipboard::{self, ClipboardImage};

        let warn = |state: &mut WindowState, msg: String| {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(msg));
            }
        };

        // 中身を先に取る。何も無ければ（貼り付けられる形式が 1 つも無い）従来どおり黙って返す。
        let content = if let Some(bytes) =
            clipboard::get_clipboard_text(window).and_then(|t| smart_paste::text_bytes(&t))
        {
            Some((bytes, ".txt"))
        } else {
            match clipboard::get_clipboard_image(window) {
                Some(ClipboardImage::Png(bytes)) => match smart_paste::trim_png(bytes) {
                    Some(png) => Some((png, ".png")),
                    None => {
                        warn(state, crate::fl!("toast-smart-paste-unsupported-image"));
                        return;
                    }
                },
                Some(ClipboardImage::Dib(dib)) => match smart_paste::dib_to_rgba(&dib) {
                    Ok(image) => Some((smart_paste::encode_png(&image), ".png")),
                    Err(e) => {
                        log::warn!("smart paste: CF_DIB を解釈できない: {e:?}");
                        warn(state, crate::fl!("toast-smart-paste-unsupported-image"));
                        return;
                    }
                },
                None => None,
            }
        };
        let Some((bytes, extension)) = content else {
            // 形式はあるのに中身が取れなかった（空のテキスト・送り手が既に居ない）。黙ると
            // 「押したのに何も起きない」になる。形式が 1 つも無い（キー割当から空のクリップボードで
            // 呼んだ）ときは従来どおり黙る。
            if clipboard::clipboard_has_pastable_content() {
                warn(state, crate::fl!("toast-clipboard-paste-fetch-failed"));
            }
            return;
        };

        if !is_local_physical_dest(&dest.dest, &dest.fs, state.services.file_system.as_ref()) {
            warn(state, crate::fl!("toast-smart-paste-local-only"));
            return;
        }

        let stem = smart_paste::paste_file_stem(
            super::paste_name_format(state).as_deref(),
            &chrono::Local::now(),
        );
        let template = Self::clipboard_content_template(stem, extension, bytes);
        let parent = dest.dest.fs_boundary_path();
        let name = {
            let fs = dest.fs.clone();
            let parent = parent.clone();
            Self::unique_template_name(&template, move |n| {
                crate::application::unique_name::name_exists(fs.as_ref(), &parent, n)
            })
        };
        let created = parent.join(&name);
        let record =
            Self::template_create_record(dest.fs.clone(), &parent, &created, &name, &template);
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-paste-as-file"))
                .with_target(summarize_targets(std::slice::from_ref(&name), None)),
        );
        Self::with_job_manager_recorded(state, Some(record), |jm| {
            jm.request_create_from_template(template, created)
        });
        // 宛先を表示しているなら、作った行が一覧に現れ次第カーソルを合わせる（テンプレート作成の
        // その場編集と同じ保留を、編集なしで積む）。`select_after_op` は実体パスが第一候補なので、
        // 元のフォーカス行が残る作成ではカーソルが動かない。選択フォルダーへの貼り付け（#1501）は
        // 宛先が見えていないので合わせない。
        let active_idx = state.ui.pane_manager.active_pane_index();
        let pane = &mut state.ui.pane_manager.panes[active_idx];
        if pane.get_current_path().fs_boundary_path() == parent {
            pane.active_tab_mut().pending_inline_rename =
                Some(PendingInlineEdit::focus_by_name(name));
        }
        LayoutController::restore_focus(state);
    }

    /// `CF_HDROP`（ローカル物理パス）のクリップボード貼り付け（#873）。
    fn paste_hdrop(
        state: &mut WindowState,
        window: HWND,
        dest: PasteDest,
        paste: crate::presentation::itemviews::clipboard::ClipboardPaste,
    ) {
        use crate::presentation::itemviews::clipboard;

        let clipboard::ClipboardPaste {
            paths,
            is_move,
            data,
        } = paste;

        let names: Vec<String> = paths
            .iter()
            .map(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
            .collect();
        // move の Undo 戻し先は元の親。複数親を含むときは一意に定まらないため `None`
        // （外部ドロップと同じ扱いで、その move は非可逆として記録される）。
        let undo_src_dir = common_parent(&paths);
        // 完了申告の判定に使うトップレベル項目と、その数（`paths` はこの後 submit へ移動する）。
        // 項目は完了時に同じ集合の切り取り世代を履歴から消すのに使う（#1433）。
        let top_level = paths.len();
        let moved_paths = if is_move { paths.clone() } else { Vec::new() };
        let src_fs = state.services.file_system.clone();
        // `CF_HDROP` はローカル物理パス。一覧を経由しないので項目パス自身がロケーション。
        // 出所は単一 FS（#2073）。**`paths` / `names` を move する前に組む。**
        let tag_keys = crate::application::tag_follow::TagSourceKeys::single_fs(
            src_fs.clone(),
            crate::application::tag_follow::source_keys(
                None,
                paths
                    .iter()
                    .map(|p| p.as_path())
                    .zip(names.iter().map(|n| n.as_str())),
            ),
        );

        // 完了申告の控えは**合流点へ預ける**（#1957）。操作前の確認（#1484）が要るときは
        // 投函して戻るので、ここで `JobId` を受け取って積む形にすると、確認を on にした
        // 利用者の切り取り→貼り付けだけ申告が黙って落ちる。投入できた move だけが対象、
        // という規約は預けた先（`submit_confirmed_transfer`）が守る。
        Self::submit_clipboard_paste(
            state,
            window,
            dest,
            is_move,
            src_fs,
            paths,
            names,
            undo_src_dir,
            tag_keys,
            PasteFollowUp {
                declare_move: is_move.then_some(PendingPasteMove {
                    data,
                    top_level,
                    paths: moved_paths,
                }),
                temp_dir: None,
            },
        );
        LayoutController::restore_focus(state);
    }

    /// 自前で載せた仮想データ（クラウド／アーカイブ, #874）の貼り付け。
    ///
    /// クリップボード上の `IDataObject` からは引かず、投入時に記録した `(FS, top-level 項目)` を
    /// そのまま既存のクロス FS 転送へ渡す。遅延レンダリング経由（記述子 → `IStream` →
    /// 一時ファイル → 転送）に比べて往復が減り、宛先がクラウドでもストリーム中継で完結する。
    /// D&D の内部ドロップを `handle_internal_drop` へ合流させるのと同じ判断（#597）。
    ///
    /// クリップボードのコピーは常に copy（[`set_clipboard_virtual`] がカットを扱わない）なので
    /// move 経路も完了申告も無い。
    ///
    /// [`set_clipboard_virtual`]: crate::presentation::itemviews::clipboard::set_clipboard_virtual
    fn paste_own_virtual(state: &mut WindowState, window: HWND, dest: PasteDest) {
        let Some(source) = state.ui.clipboard.own_virtual_source().cloned() else {
            return;
        };
        let paths: Vec<PathBuf> = source.items.iter().map(|(p, _)| p.clone()).collect();
        let names: Vec<String> = source.items.iter().map(|(_, n)| n.clone()).collect();

        // copy なので Undo の戻し先（move 用）は不要。
        Self::submit_clipboard_paste(
            state,
            window,
            dest,
            false,
            source.fs,
            paths,
            names,
            None,
            // コピー時点で確定させたキー表。接続型 FS の項目パスは境界形なので、これが無いと
            // 出所の付与（`sftp://host/…`）を引けない（#1319 / #2069）。
            source.tag_keys,
            PasteFollowUp::default(),
        );
        LayoutController::restore_focus(state);
    }

    /// 他アプリの仮想ファイル（`CFSTR_FILEDESCRIPTORW` + `CFSTR_FILECONTENTS`）の貼り付け（#874）。
    ///
    /// Outlook の添付など実体パスを持たないデータを一時ディレクトリへ実体化し、以降はローカル
    /// ファイルの貼り付けと同じ経路（宛先がクラウドでもよい）に乗せる。一時ディレクトリは転送
    /// ジョブの完了時に削除する（`pending_paste_temp`）。投入できなかったときはこの場で消す。
    ///
    /// 呼ぶのは `FileGroupDescriptor` が載っているときだけ（[`paste_to`](Self::paste_to) が先に見る）。
    fn paste_file_group(state: &mut WindowState, window: HWND, dest: PasteDest) {
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::itemviews::clipboard::file_group;

        if !file_group::clipboard_has_file_group() {
            return;
        }
        let Some(group) = file_group::materialize_clipboard_file_group() else {
            // 形式はあるのに引けなかった（送り手が既に居ない・媒体が非対応）。黙ると
            // 「押したのに何も起きない」になるので明示する。
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-clipboard-paste-fetch-failed"
                )));
            }
            return;
        };

        let names: Vec<String> = group
            .paths
            .iter()
            .map(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
            .collect();
        let src_fs = state.services.file_system.clone();
        // 実体化済みの一時ファイル＝ローカル物理パス。一覧を経由しない。出所は単一 FS（#2073）。
        // **`group.paths` / `names` を move する前に組む。**
        let tag_keys = crate::application::tag_follow::TagSourceKeys::single_fs(
            src_fs.clone(),
            crate::application::tag_follow::source_keys(
                None,
                group
                    .paths
                    .iter()
                    .map(|p| p.as_path())
                    .zip(names.iter().map(|n| n.as_str())),
            ),
        );
        // 実体化物のコピー。元は一時ディレクトリなので move にはせず（元削除は temp 掃除が担う）、
        // Undo の戻し先（move 用）も持たない。
        // 一時ディレクトリの始末は**合流点へ預ける**（#1957）。ここで `JobId` を見て分ける形だと、
        // 操作前の確認（#1484）へ回したときも `None` が返るので「投入できなかった」と誤判定し、
        // **利用者が答える前に実体化物を消してしまう**（承諾した転送が出所を失う）。
        Self::submit_clipboard_paste(
            state,
            window,
            dest,
            false,
            src_fs,
            group.paths,
            names,
            None,
            tag_keys,
            PasteFollowUp {
                declare_move: None,
                temp_dir: Some(group.temp_dir),
            },
        );
        LayoutController::restore_focus(state);
    }

    /// スマートペースト（#1367）の中身を「新規作成」テンプレートの値にする。名前の基底は
    /// `item_name`（[`template_stem`](Self::template_stem) が種別名より優先する）に置く。
    fn clipboard_content_template(
        stem: String,
        extension: &str,
        bytes: Vec<u8>,
    ) -> crate::domain::shell_new::ShellNewTemplate {
        crate::domain::shell_new::ShellNewTemplate {
            extension: extension.to_string(),
            display_name: String::new(),
            item_name: Some(stem),
            content: crate::domain::shell_new::ShellNewContent::Data(bytes),
        }
    }

    /// 解決済みの貼り付け先へ、可否を判定してから転送を投入する（#873 / #1501）。
    ///
    /// 3 経路（`CF_HDROP` / 自前の仮想データ / FileGroupDescriptor）で共通の後半部分。宛先は
    /// 書き込み可能な FS であればクラウドでもよい（外部ドロップと同条件。読み取り専用のアーカイブ（ネストした書庫・ZIP 以外）／
    /// 疑似 FS は `evaluate_drop` が `DestReadOnly` で弾く）。投入できたら `JobId` を返す。
    /// `tag_keys` は貼り付け元の出所キーの表（タグ追従 #1319 のキー導出用, #2069）。
    /// `CF_HDROP` / FileGroupDescriptor はローカル物理パスなので `source_keys(None, …)`、
    /// 自前の仮想データはコピー時に確定した `VirtualClipboardSource::tag_keys` を渡す。
    #[allow(clippy::too_many_arguments)]
    fn submit_clipboard_paste(
        state: &mut WindowState,
        window: HWND,
        dest: PasteDest,
        is_move: bool,
        src_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        paths: Vec<PathBuf>,
        names: Vec<String>,
        undo_src_dir: Option<PathBuf>,
        tag_keys: TagSourceKeys,
        paste_follow_up: PasteFollowUp,
    ) -> Option<crate::application::job_manager::JobId> {
        use crate::presentation::components::toast_notification::ToastOptions;

        let PasteDest { dest, fs: dest_fs } = dest;
        // 実体を持たない合成ビュー（検索 #482 / タグ集約 #1318）は貼り付け先にできない
        // （`resolve_drop_target` の余白ドロップ拒否と同じ理由）。メニュー側でも同条件で
        // 無効化してあり（`CommandContext::has_real_dest`）、ここは最後の砦。
        //
        // **見るのは宛先そのもの**で、アクティブペインのカレントではない（#1501）。選択
        // フォルダーへの貼り付けでは、カレントが合成ビュー（`search://`）でも宛先の行は基底 FS
        // の実体を指すため、カレントで判定すると押せば実る操作を拒否することになる。
        let is_synthetic_listing = dest.is_synthetic_view();
        let target_dir = dest.fs_boundary_path();

        // 貼り付け元は 3 経路とも単一 FS（`CF_HDROP` はローカル、自前の仮想データは切り取り元の FS）。
        let sources = TransferSource::all_from(paths, names, &src_fs);
        let eligible = if is_synthetic_listing {
            DropEligibility::DestReadOnly
        } else {
            evaluate_drop(is_move, &sources, &target_dir, dest_fs.as_ref())
        };
        match eligible {
            DropEligibility::Eligible => {}
            // 同じフォルダーへの貼り付けは実質何も起きない。D&D と同じく黙って諦める。
            DropEligibility::Redundant => return None,
            _ => {
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::warning(crate::fl!(
                        "toast-clipboard-paste-failed"
                    )));
                }
                return None;
            }
        }

        state.ui.current_op_label = Some(OpLabel::new(if is_move {
            crate::fl!("progress-operation-move")
        } else {
            crate::fl!("progress-operation-copy")
        }));
        Self::submit_transfer(
            state,
            is_move,
            sources,
            dest,
            dest_fs,
            window,
            undo_src_dir,
            tag_keys,
            paste_follow_up,
        )
    }

    /// 貼り付け（#873）で投入した move ジョブの完了処理。**全トップレベル項目の move が確認
    /// できたときだけ**呼ぶこと（判定は [`paste_move_completed`]）。
    ///
    /// `CFSTR_PERFORMEDDROPEFFECT = DROPEFFECT_MOVE` を切り取り元アプリへ書き戻し、
    /// 「移動は元の削除まで含めて貼り付け側で完了した」と申告する。元アプリは自分では削除せず
    /// 切り取り表示だけを解除するため、二重削除にならない。自前の切り取り（#872）だった場合の
    /// 薄表示もここで解除する（Explorer と同じ挙動）。
    ///
    /// 書き戻しは失敗し得るが、その戻り値は見ない。`SetData` が通るのは切り取り元アプリの
    /// データオブジェクトが**生きている**ときで（実測: Explorer と同型のシェル製データ
    /// オブジェクトに対しては成功）、`OleFlushClipboard` 済みの静的データが載っている場合は
    /// 失敗する。後者は元アプリが既に居らず伝える相手が存在しないケースなので、失敗しても
    /// 実害はない（薄表示の解除だけを行う）。
    ///
    /// 移動し終えた集合（`paths`）の切り取り世代はクリップボード履歴から消す（#1433）。元の
    /// 場所はもう無いので、残すと選んでも「見つからない」で失敗するだけの行になる。
    pub(in crate::presentation::windows::window_state) fn finish_paste_move(
        state: &mut WindowState,
        data: &windows::Win32::System::Com::IDataObject,
        paths: &[PathBuf],
    ) {
        crate::presentation::itemviews::clipboard::set_performed_drop_effect(
            data,
            windows::Win32::System::Ole::DROPEFFECT_MOVE,
        );
        state.ui.clipboard.history_mut().consume_cut(paths);
        if state.ui.clipboard.clear_cut() {
            Self::invalidate_all_list_views(state);
        }
    }

    /// 全コンテンツペインのリストビューを再描画させる（#872）。カット表示の付与 / 解除で
    /// 薄表示を反映するために使う。左ツリーは独自装飾を持たないため対象外。
    pub fn invalidate_all_list_views(state: &WindowState) {
        for pane in &state.ui.pane_manager.panes {
            if let Some(lv) = pane.active_tab().list_view.as_ref() {
                lv.invalidate();
            }
        }
    }

    /// 非ローカル（クラウド／アーカイブ）→ 外部ドラッグ（#597）／クリップボードコピー（#874）の
    /// ソース。選択が非ローカル FS のときだけ、遅延レンダリング用エントリ群（FS・エントリ列の
    /// ハンドル・元削除対象の top-level）を返す。ローカルは `CF_HDROP` 経路
    /// （`drag_source_local_paths`）が担うため対象外（`None`）。
    ///
    /// **ここでは FS へ問い合わせない（#1521）。** 種別とサイズは一覧ビューのモデルが既に持って
    /// いるので、選択項目ごとの `get_item` は撃たない。フォルダーを含む選択だけが配下の再帰列挙を
    /// 必要とし、それは [`EntrySet::spawn`] が背景スレッドで行う——`GetData` を呼んだ側のスレッドが
    /// 待ち合わせる形になり、UI スレッドは止まらない。フォルダーを含まなければ往復は 1 回も無い
    /// （[`EntrySet::ready`]）。
    ///
    /// 平坦化の形（ディレクトリ記述子＋相対パス付きファイル記述子）は
    /// [`collect_entries`](crate::presentation::itemviews::virtual_data_object::collect::collect_entries)
    /// にある。列挙が失敗したときは記述子の要求が失敗する（従来はここで `None` を返して手動内部
    /// D&D へフォールバックしていたが、収集の成否は開始時点では分からない）。
    ///
    /// `main_hwnd` は収集失敗の通知先（[`handle_virtual_entries_failed`](Self::handle_virtual_entries_failed)）。
    #[allow(clippy::type_complexity)]
    pub fn drag_source_virtual_entries(
        state: &WindowState,
        main_hwnd: HWND,
    ) -> Option<(
        std::sync::Arc<dyn crate::domain::FileSystem>,
        std::sync::Arc<crate::presentation::itemviews::virtual_data_object::collect::EntrySet>,
        Vec<(PathBuf, String)>,
    )> {
        let (src_fs, top) = Self::selected_virtual_source(state)?;
        // 外部 move 完了時の元削除対象（top-level）として呼び出し側へ返す。
        let items = top
            .iter()
            .map(|e| (e.path.clone(), e.name.clone()))
            .collect();
        let entries = Self::entry_set_for(&src_fs, top, main_hwnd);
        Some((src_fs, entries, items))
    }

    /// 非ローカル（クラウド／アーカイブ）の選択を、遅延レンダリングの上位項目として返す
    /// （[`drag_source_virtual_entries`](Self::drag_source_virtual_entries) の前半）。選択が
    /// ローカル・Shell 一覧・ごみ箱・空なら `None`。FS へは問い合わせない（#1521）。
    fn selected_virtual_source(
        state: &WindowState,
    ) -> Option<(
        std::sync::Arc<dyn crate::domain::FileSystem>,
        Vec<crate::presentation::itemviews::virtual_data_object::collect::SourceItem>,
    )> {
        let active_index = state.ui.pane_manager.active_pane_index();
        let src_fs = state.ui.pane_manager.panes[active_index].get_current_fs();
        if is_same_filesystem(src_fs.as_ref(), state.services.file_system.as_ref()) {
            return None;
        }
        // Shell 一覧・ごみ箱から仮想ストリームは作らない（#2408）。`ShellFileSystem` には
        // `open_read` が無く、行は実パス（`drag_source_local_paths` が受ける）か内部表現。
        let current_path = state.ui.pane_manager.panes[active_index].get_current_path();
        if current_path.is_shell() || current_path.is_recycle_bin() {
            return None;
        }
        let top = Self::selected_virtual_sources(state);
        if top.is_empty() {
            return None;
        }
        Some((src_fs, top))
    }

    /// 上位項目から遅延レンダリングの記述子集合を作る（#1521）。
    fn entry_set_for(
        src_fs: &std::sync::Arc<dyn crate::domain::FileSystem>,
        top: Vec<crate::presentation::itemviews::virtual_data_object::collect::SourceItem>,
        main_hwnd: HWND,
    ) -> std::sync::Arc<crate::presentation::itemviews::virtual_data_object::collect::EntrySet>
    {
        use crate::domain::FileType;
        use crate::presentation::itemviews::virtual_data_object::collect::EntrySet;

        // 種別が確定しているファイルだけの選択なら、収集は要らない（往復ゼロでその場で確定する）。
        // 1 件でもフォルダー／曖昧な種別が混ざれば背景スレッドへ出す。
        let files_only = top
            .iter()
            .all(|e| matches!(e.file_type, FileType::File | FileType::Archive));
        if files_only {
            // 記述子の組み立ては**収集経路と同じ 1 本**を通す（`into_entry`）。ここで
            // フィールドを直に埋めると、変換して書き出す項目（#1874）の名前とサイズの扱いが
            // 片方の経路にだけ入る——ファイルだけの選択（この腕）とフォルダー混じりの選択とで
            // 同じ Google ドキュメントが違う名前で落ちることになる。
            EntrySet::ready(
                top.into_iter()
                    .map(|e| e.into_entry(src_fs.as_ref(), false))
                    .collect(),
            )
        } else {
            EntrySet::spawn(src_fs.clone(), top, Some(main_hwnd.0 as isize))
        }
    }

    /// 選択項目を収集の入力（相対名＝表示名）へ変換する。
    ///
    /// 対象規則は [`get_selected_items`](Self::get_selected_items) と同じ（フォーカスがツリーなら
    /// 選択ノード、リストならチェック集合／フォーカス行）。違いは種別とサイズを一緒に持つことで、
    /// これは一覧モデルが列挙時に受け取った値そのもの＝FS への追加の問い合わせが要らない（#1521）。
    /// ツリーのノードは常にフォルダー（サイズは記述子に載らない）。
    fn selected_virtual_sources(
        state: &WindowState,
    ) -> Vec<crate::presentation::itemviews::virtual_data_object::collect::SourceItem> {
        use crate::presentation::itemviews::virtual_data_object::collect::SourceItem;

        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => TreeController::get_tree_selected_path_with_name(state)
                .map(|(path, name)| {
                    vec![SourceItem {
                        path,
                        rel_dir: String::new(),
                        name,
                        size: 0,
                        file_type: crate::domain::FileType::Directory,
                        // ツリーのノードは常にフォルダー＝変換の対象になり得ない（#1874）。
                        subkind: None,
                    }]
                })
                .unwrap_or_default(),
            FocusedPane::ListView => state.ui.pane_manager.panes
                [state.ui.pane_manager.active_pane_index()]
            .get_selected_file_items()
            .into_iter()
            .map(|item| SourceItem::new(item, String::new()))
            .collect(),
        }
    }

    /// 非ローカル（クラウド）→ 外部アプリへの move 完了後の元削除（#597 Phase 4）。書き込み可能
    /// FS のときだけ、標準の delete ジョブ（FS-aware・非同期・Undo 連携）へ投入する。読み取り専用
    /// （アーカイブ）は何もしない（コピー固定）。`items` はドラッグ起動時に確定した top-level。
    ///
    /// 同期フォールバック経路（`run_virtual_file_drag` が true）と、非同期転送完了の
    /// `AppMessage::VirtualMoveDelete` 経路の両方から呼ばれる。
    pub fn submit_virtual_move_delete(
        state: &mut WindowState,
        window: HWND,
        src_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        items: Vec<(PathBuf, String)>,
    ) {
        if src_fs.as_writable().is_none() || items.is_empty() {
            return;
        }
        let (paths, names) = unzip_items(items);
        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("progress-operation-move")));
        Self::submit_delete(
            state,
            TransferSource::all_from(paths, names, &src_fs),
            TagSourceKeys::default(),
            window,
            false,
            // 出所の中身は移動先へ運び終えている（#1434。理由は `submit_delete`）。
            false,
        );
    }

    /// `AppMessage::VirtualEntriesFailed`（仮想エントリの収集失敗, #1521）のハンドラー。
    ///
    /// 収集は背景スレッドで走るので、ドラッグ開始／クリップボード投入の時点では成否が分からない。
    /// 失敗したことだけをここで伝える（ドロップ／貼り付けは相手側でも失敗する）。
    pub fn handle_virtual_entries_failed(state: &mut WindowState) {
        use crate::presentation::components::toast_notification::ToastOptions;

        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(crate::fl!(
                "toast-virtual-entries-failed"
            )));
        }
    }

    /// `AppMessage::VirtualMoveDelete`（非同期転送完了からの元削除要求）のハンドラー。
    pub fn handle_virtual_move_delete(
        state: &mut WindowState,
        window: HWND,
        payload: crate::presentation::itemviews::virtual_data_object::VirtualMoveDeletePayload,
    ) {
        Self::submit_virtual_move_delete(state, window, payload.fs, payload.items);
    }

    /// 外部 move 完了後の元ファイル除去（#589）。ユーザー設定どおり **完全削除**（ごみ箱を介さない）
    /// で、move されてソースに残った原本を消す。ソースはローカル限定（`drag_source_local_paths`
    /// で保証）のため `std::fs` で直接削除する。失敗はログのみ（表示は監視による自動 refresh に委ねる）。
    pub fn remove_moved_out_sources(paths: &[PathBuf]) {
        for path in paths {
            let result = if path.is_dir() {
                std::fs::remove_dir_all(path)
            } else {
                std::fs::remove_file(path)
            };
            if let Err(e) = result {
                log::warn!("外部 move 後の元削除に失敗: {} ({e})", path.display());
            }
        }
    }

    /// ドロップの宛先から、ターゲットディレクトリと宛先 FS を解決する。
    ///
    /// ビュー上の点（[`DropDestination::View`]）— ツリー: カーソル下のノード。リスト:
    /// フォルダー行ならそのフォルダー、ファイル/余白なら現在ディレクトリ。
    /// タブ（[`DropDestination::Tab`], #1730）— そのタブが開いている場所。
    ///
    /// **可否カーソルも投入もこの 1 か所を通る。** 別々に宛先を導くと、禁止カーソルのまま
    /// 転送が走る／許可を出した後に無反応、のどちらかになる。
    ///
    /// ピン留めセクション内でピンを掴んだドロップだけは転送ではなく**並べ替え**を意味する
    /// （[`ResolvedDrop::PinnedReorder`], #1899）。ここで返し分けるのは、判定の材料
    /// （掴んだのはピンか・落ちた先はどのピンの上下どちらか）が宛先の解決とまったく同じで、
    /// 4 か所に同じ前置ガードを配ると入口が増えたときに取り残されるため。
    ///
    /// ツリーのタグノード（`tag://{id}`）へのドロップも転送ではなく**タグの付与**
    /// （[`ResolvedDrop::TagAssign`], #1770）。同じ理由で同じ場所が返し分ける。
    fn resolve_drop_target(
        state: &mut WindowState,
        target: DropDestination,
    ) -> Option<ResolvedDrop> {
        let (target, x, y) = match target {
            DropDestination::View { view, x, y } => (view, x, y),
            DropDestination::Tab {
                pane_index,
                tab_index,
            } => {
                return Self::resolve_tab_drop_target(state, pane_index, tab_index)
                    .map(|(dest, fs)| ResolvedDrop::Transfer(dest, fs));
            }
            DropDestination::RegisteredFolder { index, generation } => {
                return Self::resolve_registered_folder_drop_target(state, index, generation)
                    .map(|(dest, fs)| ResolvedDrop::Transfer(dest, fs));
            }
        };

        // ツリーが対象か。
        if let Some(tv) = state.ui.tree_view_state.view.as_ref()
            && tv.get_handle() == target
        {
            // ピンを掴んだドラッグがピン行の上にあるなら、これは転送ではなく並べ替え（#1899）。
            if let Some(reorder) = Self::pinned_reorder_at(state, target, x, y) {
                return Some(ResolvedDrop::PinnedReorder(reorder));
            }
            let node = tv.node_at(x, y)?;
            // ピンを掴んだドラッグが、セクションの中のピン行**以外**（見出し・展開したピンの
            // 子＝実フォルダー）にあるなら、どこへも落とさせない（#1899）。ここを素通しすると、
            // 展開済みのピンを跨いで上下へ運ぶ途中で指を離しただけで、**掴んだピンの参照先が
            // その子フォルダーへ移動する**——セクション内では並べ替えしか起きないという規約が、
            // 展開しているときだけ破れる。カーソルは禁止になり、離しても何も起きない。
            //
            // 武装していないドラッグ（外部からのファイル）には掛からないので、ピンの子フォルダー
            // への転送は従来どおりできる。
            if state.ui.pinned_drag_source.as_ref().is_some_and(|s| {
                s.view == target && TreeController::is_within_pinned_section(state, node)
            }) {
                return None;
            }
            let vpath = state.ui.tree_view_state.item_map.get(&node)?.clone();
            // 「タグ」セクションのタグノード（`tag://{id}`, #1318）は実体の宛先を持たず、
            // ドロップは**そのタグの付与**を意味する（#1770）。見出し（`tag://`）は
            // どのタグに付けるか決まらないので宛先にしない——読み取り専用の疑似 FS として
            // `evaluate_drop` が弾く形にも落ちるが、判定を 2 系統に分けないためここで止める。
            if let VirtualPath::TagQuery { id } = &vpath {
                return Some(ResolvedDrop::TagAssign(crate::domain::tag::TagId::new(
                    id.clone(),
                )));
            }
            if crate::presentation::utils::is_tag_root(&vpath) {
                return None;
            }
            let active_idx = state.ui.pane_manager.active_pane_index();
            let dest_fs = state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .navigator
                .resolve_fs(&vpath)
                .ok()?;
            return Some(ResolvedDrop::Transfer(vpath, dest_fs));
        }

        // リストペインが対象か。
        let pane_count = state.ui.pane_manager.panes.len();
        for idx in 0..pane_count {
            let handle = state.ui.pane_manager.panes[idx]
                .active_tab()
                .list_view
                .as_ref()
                .map(|lv| lv.get_handle());
            if handle != Some(target) {
                continue;
            }
            let folder_idx = state.ui.pane_manager.panes[idx]
                .active_tab()
                .list_view
                .as_ref()
                .and_then(|lv| lv.folder_index_at(x, y));
            let dest_fs = state.ui.pane_manager.panes[idx].get_current_fs();
            let pane = &state.ui.pane_manager.panes[idx];
            let dest = match folder_idx {
                Some(i) => {
                    let item = pane.active_tab().list_view.as_ref()?.item_at(i)?;
                    // フォルダー行の宛先は**カレントと行から**組む（`child_location_of`）。
                    // `item.path` を `from_string` するだけでは、接続型 FS の項目パス
                    // （`/home/alice/sub`）が `Physical` に化けて出所のスキームを失う——
                    // 境界形は同じなので転送は成功し、タグの追従（#1319）だけが
                    // `file:///home/…` という誰も指さないキーへ流れる。フラット ID の
                    // クラウド（GD の `gdrive://{id}`）の規約も同じ関数が持っている。
                    crate::application::navigator::child_location_of(
                        pane.get_current_path(),
                        &item.name,
                        &item.path,
                    )?
                }
                None => {
                    // 実体を持たない合成ビュー（検索 #482 / タグ集約 #1318）への余白ドロップは
                    // 拒否（フォルダー行への直接ドロップは実体パスなので許可される）
                    if pane.get_current_path().is_synthetic_view() {
                        return None;
                    }
                    pane.get_current_path().clone()
                }
            };
            return Some(ResolvedDrop::Transfer(dest, dest_fs));
        }
        None
    }

    /// ドロップ説明（カーソル脇の「dstA へ移動」, #2745）に出す宛先ラベル。宛先が無ければ `None`。
    ///
    /// 種類分けは可否カーソル・投入と同じ [`resolve_drop_target`](Self::resolve_drop_target)
    /// を通す。別々に導くと「移動」と出したのにタグ付与になる、のような食い違いが起きる。
    /// 名前の取り出しだけを宛先の形（ツリー / 一覧 / タブ / フォルダーバー）で分ける。
    ///
    /// **FS には問い合わせない。** DragOver のたびに呼ばれるので、`Tab::get_name` /
    /// `navigator.get_display_name` のような表示名の問い合わせを挟むと、NAS で UI が固まる。
    /// タブは帯が今表示している見出し、見出しが取れないときはパスだけから作る。
    pub fn drop_label_at(
        state: &mut WindowState,
        target: DropDestination,
    ) -> Option<crate::presentation::components::specs::DropLabel> {
        use crate::presentation::components::specs::DropLabel;

        let safe = |s: String| crate::domain::suspicious_name::display_safe(&s).into_owned();
        // ツリー上の点が指すノードの表示テキスト。
        let tree_node_name = |state: &WindowState, x: i32, y: i32| -> Option<String> {
            let tv = state.ui.tree_view_state.view.as_ref()?;
            tv.node_text(tv.node_at(x, y)?)
        };

        match Self::resolve_drop_target(state, target)? {
            ResolvedDrop::PinnedReorder(_) => Some(DropLabel::Reorder),
            ResolvedDrop::TagAssign(_) => {
                let DropDestination::View { x, y, .. } = target else {
                    return None;
                };
                tree_node_name(state, x, y).map(|n| DropLabel::AssignTag(safe(n)))
            }
            ResolvedDrop::Transfer(dest, _) => {
                let name = match target {
                    DropDestination::View { view, x, y } => {
                        if state
                            .ui
                            .tree_view_state
                            .view
                            .as_ref()
                            .is_some_and(|tv| tv.get_handle() == view)
                        {
                            tree_node_name(state, x, y)?
                        } else {
                            let pane_index = state.ui.pane_manager.panes.iter().position(|p| {
                                p.active_tab()
                                    .list_view
                                    .as_ref()
                                    .is_some_and(|lv| lv.get_handle() == view)
                            })?;
                            let pane = &state.ui.pane_manager.panes[pane_index];
                            let row = pane.active_tab().list_view.as_ref().and_then(|lv| {
                                lv.folder_index_at(x, y).and_then(|i| lv.item_at(i))
                            });
                            match row {
                                Some(item) => item.name,
                                None => Self::tab_caption_or_path(
                                    state,
                                    pane_index,
                                    pane.active_tab_index(),
                                    &dest,
                                ),
                            }
                        }
                    }
                    DropDestination::Tab {
                        pane_index,
                        tab_index,
                    } => Self::tab_caption_or_path(state, pane_index, tab_index, &dest),
                    DropDestination::RegisteredFolder { index, generation } => {
                        crate::presentation::windows::window_state::FolderBarController::label(
                            state, index, generation,
                        )
                        .unwrap_or_else(|| Self::path_label(&dest))
                    }
                };
                Some(DropLabel::Into(safe(name)))
            }
        }
    }

    /// ペイン `pane_index` のタブ `tab_index` の帯の見出し。取れなければ `path` だけから作る。
    ///
    /// **列挙中のタブは帯の見出しを使わない。** 見出しは列挙完了まで更新されないのに、現在地
    /// （＝宛先）は最初のバッチで新しいフォルダーへ進むため、旧フォルダー名を出すと転送先と
    /// 食い違う。列挙中はカスタム名（#1437）→ パス由来の名前の順で引く。
    fn tab_caption_or_path(
        state: &WindowState,
        pane_index: usize,
        tab_index: usize,
        path: &VirtualPath,
    ) -> String {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return Self::path_label(path);
        };
        let listing = pane
            .tabs
            .get(tab_index)
            .is_some_and(|t| t.in_flight_listing.is_some());
        if listing {
            return pane
                .custom_caption(path)
                .unwrap_or_else(|| Self::path_label(path));
        }
        pane.tab_control
            .as_ref()
            .and_then(|tc| tc.caption(tab_index))
            .unwrap_or_else(|| Self::path_label(path))
    }

    /// パスだけから作る表示名（FS に問い合わせない）。セクション見出し → 末尾名 → アドレスバー表記。
    fn path_label(path: &VirtualPath) -> String {
        crate::presentation::utils::section_display_name(path)
            .or_else(|| path.file_name().filter(|n| !n.is_empty()))
            .unwrap_or_else(|| path.address_bar_path())
    }

    /// 内部 D&D（選択由来のソース）でタグを付ける先の**同一性キー**（#1770）。
    ///
    /// 凍結ソース（#902）があればそこに保持したキー、無ければフォーカス中の選択から
    /// [`TagController::drag_source_keys`]。**転送の項目列（FS 境界形）からは導かない**
    /// ——理由はそちらの doc。可否カーソルと投入が同じ関数を通る（#1252 と同じ規約）。
    ///
    /// `frozen` は呼び出し側が持つ凍結ソース。投入側は `take()` で既に取り出しているので、
    /// ここで `state` から読み直すと凍結が無かったことになる。
    fn drag_tag_keys(state: &WindowState, frozen: Option<&FrozenDragSource>) -> Vec<String> {
        match frozen {
            Some(f) => f.tag_keys.clone(),
            None => TagController::drag_source_keys(state),
        }
    }

    /// `CF_HDROP` のローカルパス群（外部ドロップ・自インスタンス発の OLE ドラッグ）が
    /// タグを付ける先の同一性キー（#1770）。一覧を経由しないので、項目パス自身を
    /// ロケーションとして読む（転送追従の外部ドロップと同じ `source_keys(None, …)`）。
    fn external_tag_keys(paths: &[PathBuf]) -> Vec<String> {
        crate::application::tag_follow::source_keys(
            None,
            paths.iter().map(|p| {
                (
                    p.as_path(),
                    p.file_name().and_then(|n| n.to_str()).unwrap_or_default(),
                )
            }),
        )
        .into_values()
        .collect()
    }

    /// その宛先へのドロップが**タグの付与**か（#1770）。
    ///
    /// 右ボタンドラッグのドロップ時メニュー（コピー / 移動 / ショートカット）を出す前に
    /// `external_drop_target` が引く。付与にはその 3 択が無い——どれを選んでも付与になる
    /// メニューを見せるより、出さずにそのまま付与するほうが素直。判定は投入と同じ
    /// [`resolve_drop_target`](Self::resolve_drop_target) を通す。
    pub fn drop_assigns_tag(state: &mut WindowState, target: DropDestination) -> bool {
        matches!(
            Self::resolve_drop_target(state, target),
            Some(ResolvedDrop::TagAssign(_))
        )
    }

    /// ドラッグ開始点で、掴んだノードがツリーのピンなら記録する（#1899）。ピンでなければ
    /// `None` を書き込む——ドラッグを 1 つ始めるたびにここで決め直すので、前のドラッグの
    /// 武装が残ることはない。記録できたら `true`。
    ///
    /// 掴んだノードは呼び出し側が既に単独選択している（`WM_LBUTTONDOWN` の `DragDetect` 分岐）
    /// ので、ここではビューの選択ノードを読む。
    pub fn arm_pinned_drag(state: &mut WindowState, view: HWND) -> bool {
        state.ui.pinned_drag_source = Self::pinned_drag_source_of(state, view);
        state.ui.pinned_drag_source.is_some()
    }

    /// ドラッグの終端で武装を畳む（#1899）。畳み損ねると「ピンを選んだまま Explorer から
    /// ドラッグ」が並べ替えに化ける（`CF_HDROP` のドラッグは出所を名乗らない）。
    pub fn disarm_pinned_drag(state: &mut WindowState) {
        state.ui.pinned_drag_source = None;
    }

    /// `view` がツリーで、その選択ノードがピン留めセクション直下のピンか（#1899）。
    ///
    /// 武装（[`Self::arm_pinned_drag`]）と**同じ導出**。ドラッグ開始点は、掴んだ行が
    /// 転送元にできない種類（ドライブルート・合成コンテナ）でもピン行なら掴ませる必要が
    /// あるので、武装より前にこれを引く。
    pub fn is_pinned_row_selected(state: &WindowState, view: HWND) -> bool {
        Self::pinned_drag_source_of(state, view).is_some()
    }

    /// `view` がツリーで、その選択ノードがピン留めセクション直下なら [`PinnedDragSource`]。
    fn pinned_drag_source_of(state: &WindowState, view: HWND) -> Option<PinnedDragSource> {
        let tv = state.ui.tree_view_state.view.as_ref()?;
        if tv.get_handle() != view {
            return None;
        }
        let node = tv.selected_node()?;
        if !TreeController::is_pinned_section_node(state, node) {
            return None;
        }
        let url = state
            .ui
            .tree_view_state
            .item_map
            .get(&node)?
            .to_canonical_url();
        Some(PinnedDragSource { view, url })
    }

    /// 進行中のドラッグがピン留めセクション内の並べ替えなら、`(挿入線を描く行, 下辺か, 挿入位置)`
    /// （#1899）。
    ///
    /// 成立するのは 3 つが揃ったときだけ: (1) ドラッグ開始点でピンを掴んだと記録されている、
    /// (2) 落ちた先が**その**ツリー、(3) カーソル下がピン留めセクション直下のピン行。
    ///
    /// **ピンを展開した中の子（実フォルダーのノード）は含まない**——「レコード」なのはセクション
    /// 直下の行だけ。ただし、そこは転送の宛先にもしない: ピンを掴んでいる間はセクションの部分木
    /// 全体を [`Self::resolve_drop_target`] が拒否する（そうしないと、展開済みのピンを跨いで
    /// 運ぶ途中で離しただけで実フォルダーが動く）。武装していないドラッグには掛からない。
    ///
    /// 描画（挿入線）と可否・投入が**この 1 か所**を通る。別々に導くと、線が出ている位置と
    /// 実際に入る位置が食い違う。
    fn pinned_drop_slot_at(
        state: &WindowState,
        view: HWND,
        x: i32,
        y: i32,
    ) -> Option<(usize, bool, PinnedReorder)> {
        let armed = state.ui.pinned_drag_source.as_ref()?;
        if armed.view != view {
            return None;
        }
        let tv = state.ui.tree_view_state.view.as_ref()?;
        let (row, node, below) = tv.node_half_at(x, y)?;
        if !TreeController::is_pinned_section_node(state, node) {
            return None;
        }
        let hovered = state
            .ui
            .tree_view_state
            .item_map
            .get(&node)?
            .to_canonical_url();
        let order = state.services.cloud_fs.pinned_folder_manager()?.get();
        let reorder = pinned_reorder_from(&order, &armed.url, &hovered, below)?;
        Some((row, below, reorder))
    }

    /// [`Self::pinned_drop_slot_at`] の挿入位置だけ（宛先の解決から引く）。
    fn pinned_reorder_at(state: &WindowState, view: HWND, x: i32, y: i32) -> Option<PinnedReorder> {
        Self::pinned_drop_slot_at(state, view, x, y).map(|(_, _, reorder)| reorder)
    }

    /// [`Self::pinned_drop_slot_at`] の描画位置だけ（挿入線を出すビューから引く, #1899）。
    ///
    /// ビューは「掴んだのがピンか」を知らない（`WindowState` にしかない）ので、行の枠か
    /// 挿入線かの判断はここへ問い合わせる。
    pub fn pinned_insertion_row(
        state: &WindowState,
        view: HWND,
        x: i32,
        y: i32,
    ) -> Option<(usize, bool)> {
        Self::pinned_drop_slot_at(state, view, x, y).map(|(row, below, _)| (row, below))
    }

    /// 並べ替えを適用する（#1899）。config 保存・ジャンプリスト・ツリー・`pinned://` 一覧と
    /// ホームの追従はピンの増減（`pin.rs`）とまったく同じ後始末を共有する。
    fn apply_pinned_reorder(state: &mut WindowState, reorder: PinnedReorder) {
        Self::reorder_pin(state, &reorder.source_url, reorder.slot);
    }

    /// フォルダーバーのボタン（[`DropDestination::RegisteredFolder`], #1431）の宛先。
    ///
    /// 登録の index は数えたときの世代と組で届き、ドラッグ中に一覧が変わっていれば
    /// （同じ index が別のフォルダーを指しうるので）拒否する。FS は登録フォルダーへの転送
    /// （`finish_registered_transfer`）・ツリーのノードと同じく、アクティブペインの
    /// ナビゲーターで解決する。合成ビュー（検索結果・タグの一覧）を登録していても宛先にしない。
    fn resolve_registered_folder_drop_target(
        state: &mut WindowState,
        index: usize,
        generation: u64,
    ) -> Option<(VirtualPath, std::sync::Arc<dyn crate::domain::FileSystem>)> {
        let path = crate::presentation::windows::window_state::FolderBarController::resolve(
            state, index, generation,
        )?;
        if path.is_synthetic_view() {
            return None;
        }
        let active_idx = state.ui.pane_manager.active_pane_index();
        let fs = state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .navigator
            .resolve_fs(&path)
            .ok()?;
        Some((path, fs))
    }

    /// タブへの直接ドロップ（#1730）の宛先。**そのタブの** navigator から現在地と FS を引く。
    ///
    /// アクティブタブの FS（`Pane::get_current_fs`）では代用できない——背面タブは別の FS を
    /// 開いていることがあり、パスだけ背面タブ・FS はアクティブタブ、という組で転送すると
    /// まったく別の場所へ書く。
    ///
    /// 弾くのは検索結果（#482）だけで足りる。読み取り専用の宛先（ネストした書庫・ZIP 以外の書庫）と疑似ルートの
    /// 合成リスティング（`drives://` / `cloud://` / `pinned://` / `onedrive-root://` /
    /// `home://` …）は、いずれも FS が `as_writable()` を持たないので `evaluate_drop` が
    /// `DestReadOnly` で弾く＝既存の門番に委ねられる。検索結果だけは
    /// [`SearchFileSystem`](crate::infrastructure::search_filesystem) が `as_writable()` を
    /// **基底 FS へ委譲する**ので「書き込み可」と答えてしまい、宛先パスは実体を持たない
    /// `search://…` になる（一覧の余白ドロップを拒否しているのと同じ理由）。
    fn resolve_tab_drop_target(
        state: &WindowState,
        pane_index: usize,
        tab_index: usize,
    ) -> Option<(VirtualPath, std::sync::Arc<dyn crate::domain::FileSystem>)> {
        let tab = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)?
            .tabs
            .get(tab_index)?;
        let path = tab.navigator.get_current_path();
        if path.is_synthetic_view() {
            return None;
        }
        Some((path.clone(), tab.navigator.get_current_fs()))
    }

    /// 選択項目を登録フォルダーのどれかへ転送する（`IDM_*_TO_REGISTERED_FOLDER`）。
    ///
    /// ダイアログは投函して開く（#1942）。**対象は押した時点の選択で確定させて連れていく**
    /// ——一覧を開いている間にも列挙や監視は配送されるので、閉じた後に選択を読み直すと別の
    /// ものを転送しうる（[`ModalDialogKind`] の規約）。
    ///
    /// 対象と出所 FS は [`Self::selection_transfer_sources_with_tag_keys`] で**項目ごとに一組**で
    /// 決める（#1545 / #1644 / #2079）——コピー / 移動（[`Self::handle_transfer_paths`]）と同じ
    /// 経路。以前はこの入口だけが対象を `get_selected_items`（ツリーならロッシー形のノード
    /// パス）で、FS を無条件にアクティブペインのカレントで取っていて、ツリーで Google Drive /
    /// SFTP のノードを選びペインがローカルのままだと裸の ID / 正規 URL がローカル FS へ、
    /// 横断集約一覧（`tag://{id}`）の行は読み取り専用のセクション疑似 FS へ投入されていた。
    ///
    /// **実害が出るのは横断集約一覧の行だけ。** ツリー分岐へ届く入口は現状の UI に無い——
    /// キー束縛の `Shift+C` / `Shift+M` は `Scope::List` 固定（ツリーでは `C` / `M` へ倒れる）で、
    /// コマンドパレットは実行の前にパレットを畳んで一覧へフォーカスを戻す
    /// （`OmnibarController::execute_selected_command` → `restore_path_mode` → `lv.set_focus()`
    /// が同期に `ILVN_GOT_FOCUS` を起こす）ので、ディスパッチ時点で `last_focused_pane` は
    /// 必ず `ListView`（#2079 の実機で確認。ツリーにフォーカスを置いてパレットから実行しても
    /// 一覧のカーソル行が対象になる）。ツリー分岐を #1545 の規約に揃えておくのは、入口が
    /// 増えたときに旧形へ戻さないため。
    ///
    /// 揃えたのは**対象と FS の解決だけ**で、出所側の門番はコピー / 移動の入口と揃っていない。
    /// 共通部 [`registered_transfer_sources`](Self::registered_transfer_sources) で効くのは、
    /// 同期フォルダーのルートの移動拒否（#2440, コピーは通す）と、出所の解決が断るごみ箱の行・
    /// Shell 一覧の非ファイルシステム行（#2408）。コピー / 移動が入口で通すルートの拒否（#1164）と move の読み取り専用出所の
    /// 拒否（#1328）は、この入口には元から無く、今も足していない（宛先を登録フォルダーから
    /// 選ぶだけの入口で門番を増やすかは別途の判断）。宛先側の拒否（合成ビュー, #2256）は
    /// 宛先が決まった後の [`finish_registered_transfer`](Self::finish_registered_transfer) にある。
    pub fn handle_transfer_to_registered_folder(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
    ) {
        let Some((active_index, sources, tag_keys)) =
            Self::registered_transfer_sources(state, window, is_move)
        else {
            return;
        };
        Self::post_modal(
            window,
            ModalDialogKind::TransferToRegisteredFolder {
                is_move,
                active_index,
                sources,
                tag_keys,
            },
        );
    }

    /// 選択項目を、登録フォルダーの階層メニュー（カスケード宛先メニュー, #1359）で選んだ
    /// フォルダーへ転送する（`copy-to-folder-menu` / `move-to-folder-menu`）。
    ///
    /// 対象の確定と出所側の門番は [`handle_transfer_to_registered_folder`](Self::handle_transfer_to_registered_folder)
    /// と同じ 1 か所（[`registered_transfer_sources`](Self::registered_transfer_sources)）から、
    /// 宛先側の拒否と投入は同じ [`finish_registered_transfer`](Self::finish_registered_transfer)
    /// から引く——どちらの門番がありどれが無い（#1164 / #1328）かは一覧ダイアログ側の doc の
    /// とおりで、この入口に固有の門番は無い。違うのは宛先の選び方（一覧ダイアログか階層
    /// ポップアップか）だけ。ポップアップは
    /// モーダルループを回すので、ダイアログと同じく投函してから開く（#1942）。
    pub fn handle_transfer_to_cascade_menu(state: &mut WindowState, window: HWND, is_move: bool) {
        let Some((active_index, sources, tag_keys)) =
            Self::registered_transfer_sources(state, window, is_move)
        else {
            return;
        };
        Self::post_modal(
            window,
            ModalDialogKind::TransferCascadeMenu {
                is_move,
                active_index,
                sources,
                tag_keys,
            },
        );
    }

    /// 登録フォルダーへの転送（一覧ダイアログ・カスケード宛先メニュー, #1359）の対象を確定する。
    /// 転送しない（対象が無い・移動で同期ルートを含む・登録 0 件・出所を組めない）ときは
    /// 知らせて `None`。出所を組めないのは、対象の FS を引けない（サインアウト・接続断 #1545、
    /// 合成一覧の行のサービスを解決できない #1644）か、出所にできない場所（ごみ箱の行・Shell
    /// 一覧の非ファイルシステム行, #2408）かのどちらか（[`SourceResolveFailure`]）。
    fn registered_transfer_sources(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
    ) -> Option<(
        usize,
        Vec<crate::domain::file_system::TransferSource>,
        TagSourceKeys,
    )> {
        // 選択が空なら黙って戻る（`..` にカーソルがあるだけの状態を含む, #1274）。登録フォルダー
        // の有無より前に置くのは、対象が無いのに「登録フォルダーがありません」と言わないため。
        if Self::selection_operation_items(state).is_empty() {
            LayoutController::restore_focus(state);
            return None;
        }
        // 同期フォルダーのルートは動かせない（#2440）。コピーは通す。
        if is_move && Self::synced_root_selection(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-synced-root-not-movable"),
            );
            LayoutController::restore_focus(state);
            return None;
        }
        if state.services.registered_folder_manager.get().is_empty() {
            use crate::presentation::components::toast_notification::ToastOptions;
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-no-registered-folders"
                )));
            }
            LayoutController::restore_focus(state);
            return None;
        }
        // 対象と出所 FS を項目ごとに一組で解決する。宛先は登録フォルダーから選ぶだけなので
        // 配置は常に `Flat`（階層再現・集中複写はこの入口に無い）。
        // 出所を組めなかった——対象の FS を引けない（ツリーならサインアウト・接続断 #1545、
        // 合成一覧ならその行のサービスを解決できない #1644）か、出所にできない場所（ごみ箱の行・
        // Shell 一覧の非ファイルシステム行, #2408）——ときは合流点（#2115）へ倒す。
        let (sources, tag_keys) = match Self::selection_transfer_sources_scoped_with_tag_keys(
            state,
            TransferPlacement::Flat,
        ) {
            Ok(sources_and_keys) => sources_and_keys,
            Err(failure) => {
                Self::notify_source_resolve_failure(state, window, &failure);
                return None;
            }
        };
        Some((state.ui.pane_manager.active_pane_index(), sources, tag_keys))
    }

    /// 登録フォルダーの一覧を転送先として開く
    /// （[`ModalDialogKind::TransferToRegisteredFolder`] の配送先, #1942）。
    ///
    /// 借用を「開く前 / モーダル中 / 閉じた後」の 3 区間へ割る（`popup_host` と同じ形）。
    ///
    /// `sources` は投函側が項目ごとの出所 FS と境界形パスまで解決した項目列（#2079）。ここで
    /// FS を引き直さない——閉じた後のペインのカレントを使うと、投函時に決めた対象と別の FS へ
    /// 投げる（#1545 の事故形）。宛先 FS だけを `active_index` のペインのナビゲーターで解く。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn open_transfer_to_registered_folder(
        window: HWND,
        is_move: bool,
        active_index: usize,
        sources: Vec<TransferSource>,
        tag_keys: TagSourceKeys,
    ) {
        // --- 1. 開く前: 必要な値を取り出して借用を閉じる ---
        let Some((h_font, manager, dialog_service)) = (unsafe { popup_host::state_of(window) })
            .map(|state| {
                (
                    state.ui.theme_state.h_font.unwrap_or_default(),
                    state.services.registered_folder_manager.clone(),
                    state.services.dialog_service.clone(),
                )
            })
        else {
            return;
        };
        let action_label = Some(if is_move {
            crate::fl!("dialog-registered-folders-btn-move")
        } else {
            crate::fl!("dialog-registered-folders-btn-copy")
        });

        // --- 2. モーダル中: `WindowState` の借用はゼロ ---
        let (selected_path, _changed) =
            dialog_service.show_registered_folder_dialog(window, manager, h_font, action_label);

        // --- 3. 閉じた後: 取り直してから続きをやる ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        use crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick;
        let dest = match selected_path {
            Some(RegisteredFolderPick::Path(path)) => {
                Some(crate::domain::virtual_path::VirtualPath::from_string(&path))
            }
            // ［階層から選ぶ…］（#1359）。同じ対象のまま、宛先の選び方だけを階層ポップアップへ
            // 替える。ここで直に開かず投函するのは、ダイアログのモーダルループを抜けてから
            // ポップアップのモーダルループへ入るため（入れ子にしない）。
            Some(RegisteredFolderPick::Cascade) => {
                Self::post_modal(
                    window,
                    ModalDialogKind::TransferCascadeMenu {
                        is_move,
                        active_index,
                        sources,
                        tag_keys,
                    },
                );
                return;
            }
            None => None,
        };
        Self::finish_registered_transfer(
            state,
            window,
            is_move,
            active_index,
            sources,
            tag_keys,
            dest,
        );
    }

    /// 登録フォルダーへの転送（一覧ダイアログ・カスケード宛先メニュー, #1359）の宛先が決まった
    /// 後の共通部。`dest` が `None`（選ばずに閉じた）ならフォーカスを戻すだけ。
    ///
    /// 宛先 FS は `active_index` のペインのナビゲーターで解く（出所 FS は投函側で確定済み,
    /// #2079）。合成ビューの拒否・冗長判定・投入はどちらの入口でもここ 1 か所。
    pub(crate) fn finish_registered_transfer(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
        active_index: usize,
        sources: Vec<TransferSource>,
        tag_keys: TagSourceKeys,
        dest: Option<crate::domain::virtual_path::VirtualPath>,
    ) {
        let Some(vp) = dest else {
            LayoutController::restore_focus(state);
            return;
        };
        // 実体を持たない合成ビュー（検索 #482 / タグ集約 #1318）は宛先にできない。判定は
        // `handle_transfer_paths` / 部分展開（`open_partial_extract`）と同じ 1 か所から引く
        // （#2256）。
        if vp.is_synthetic_view() {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-transfer-into-view"),
            );
            LayoutController::restore_focus(state);
            return;
        }
        let dest_fs_result = state.ui.pane_manager.panes[active_index]
            .active_tab_mut()
            .navigator
            .resolve_fs(&vp);

        match dest_fs_result {
            Ok(dest_fs) => {
                // 宛先を FS 境界形へ落とす（GD/Box は末尾 file_id、SharePoint は生 URL 等）。#778 で一本化。
                let target_dir = vp.fs_boundary_path();

                if is_redundant_transfer(&sources, &target_dir, dest_fs.as_ref()) {
                    LayoutController::restore_focus(state);
                    return;
                }

                state.ui.current_op_label = Some(OpLabel::new(if is_move {
                    crate::fl!("progress-operation-move")
                } else {
                    crate::fl!("progress-operation-copy")
                }));
                let undo_src_dir = Self::selection_src_parent(state);
                Self::submit_transfer(
                    state,
                    is_move,
                    sources,
                    vp,
                    dest_fs,
                    window,
                    undo_src_dir,
                    tag_keys,
                    PasteFollowUp::default(),
                );
            }
            Err(e) => {
                log::error!("Failed to resolve destination filesystem: {}", e);
            }
        }

        LayoutController::restore_focus(state);
    }

    /// 選択項目（無ければカーソル行）の複製を始める（`B` / `IDM_FILE_DUPLICATE`）。
    ///
    /// **一意名の解決はここで行わない**（#1087）。判定は `exists` / `resolve_existing` の
    /// 呼び出しで、クラウド FS では `block_on_async` の同期 HTTP になる。しかも探索は既存の
    /// `foo~1`, `foo~2` … を 1 つずつ潰していくので、**同じ項目を繰り返し複製するほど往復が
    /// 増える**。UI スレッドで回すと入力ダイアログが出るまでウィンドウが固まり、応答しない
    /// サーバーではタイムアウトまで戻らない。
    ///
    /// 解決は Concurrent レーンの [`DuplicateNameResolveJob`] へ出し、完了通知
    /// （`AppMessage::DuplicateNameResolved`）を受けてから入力ダイアログを開く
    /// （[`Self::handle_duplicate_name_resolved`]）。`.lnk` の参照先解決（#1054）と同じ形。
    ///
    /// 新規ファイル作成（#1079）のように解決ごとジョブへ委ねられないのは、複製名が**入力
    /// ダイアログの初期値**だから（対象が 1 件のとき）。
    ///
    /// `JobManager` が無い場合（テスト・ヘッドレス）は解決を投入できないので何もしない。
    ///
    /// **対象は選択（チェック）項目、無ければカーソル行 1 件**（#1427）。以前はチェックを見ず
    /// 常にカーソル行だったため、複数チェックしていても 1 件しか複製されなかった。規則は
    /// [`Pane::get_selected_file_items`] が持つものをそのまま使う——削除・圧縮・一括リネーム等と
    /// 同じ 1 か所で、`..`（`ParentDir`）の除外もそこに含まれる（#1274）。`..` を通すと
    /// 親フォルダーそのものを複製する操作になり、しかも複製先はカレントではなく**祖父
    /// フォルダー**になる（ローカル FS の [`duplicate_item`] は `dest_dir` を使わず
    /// `src.parent()` から複製先を導出するため）。自己包含にならないのでエラーもトーストも
    /// 出ずに完走し、複製物はカレントの一覧に現れない（#1103）。
    ///
    /// **検索結果（`search://`）では複製先が項目ごとに違う**（#2261）。カレント
    /// （どこも指さない合成ロケーション）ではなく、各項目の元の親フォルダー
    /// （[`search_hit_parent`]）へ複製する。1 件でも親を決められなければ何も投入しない。
    /// タグの横断集約（`tag://{id}`）は従来どおり弾く（#2256）。
    ///
    /// [`Pane::get_selected_file_items`]: crate::presentation::components::pane::Pane::get_selected_file_items
    /// [`DuplicateNameResolveJob`]: crate::application::job_manager::DuplicateNameResolveJob
    /// [`duplicate_item`]: crate::domain::WritableFileSystem::duplicate_item
    /// [`search_hit_parent`]: crate::application::navigator::search_hit_parent
    pub fn handle_duplicate_file(state: &mut WindowState, active_idx: usize) {
        // 直前の解決が未完了なら破棄する（どのペインの分でも。待ちは 1 個しか持たないので、
        // 残しても受信側で捨てられる）。連打で入力ダイアログが後から次々開くのを防ぐ。
        //
        // **対象を採るより先に行う**（#1103 レビュー）。空振りする経路——`..`・対象なし・ペイン
        // 不在——でも打鍵は起きているので、古い待ちを残してはいけない。残すと、遅いクラウド FS で
        // 通常項目の名前を解決している最中にカーソルを `..` へ移して複製を押した場合、
        // `in_flight_duplicate_name` も `view_id` も変わらないまま古い結果が
        // [`Self::handle_duplicate_name_resolved`] の陳腐化判定 2 段を通り、「`..` ではダイアログ
        // も開かない」という契約を破って前の項目の複製ダイアログが後から開く。
        if let Some((_, old)) = state.ui.in_flight_duplicate_name.take()
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(old);
        }
        let Some(pane) = state.ui.pane_manager.panes.get(active_idx) else {
            LayoutController::restore_focus(state);
            return;
        };
        // 対象は**このペインの**選択（無ければカーソル行）。フォーカス側で分岐する
        // `Self::get_selected_items` は使わない——ツリーにフォーカスがあるときの対象は
        // ツリーのノードで、それを下の `pane.get_current_fs()` と組ませると #1545 の
        // 「対象と FS の取り違え」を作ることになる（複製はもともとペイン固定）。
        //
        // 検索結果（`search://`）では宛先を項目ごとに組む必要があるため（#2261）、
        // `FileItem` のまま（`relative_dir` を保ったまま）採る。
        let current = pane.get_current_path().clone();
        let file_items = pane.get_selected_file_items();
        if file_items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        let (view_id, fs) = (pane.active_tab().view_id, pane.get_current_fs());
        // 複製先は「いま開いているフォルダー」。GD のフラット ID パス (`gdrive://{id}`) では
        // `src.parent()` が複製先を導けないため、現在ディレクトリを明示的に渡す。項目ごとに
        // 持つのは、検索結果からの複製が項目ごとに親フォルダーを違えるため（#2261）——通常
        // ビューでは全項目が同じ値になる。
        let items: Vec<(PathBuf, String, VirtualPath)> =
            if matches!(current, VirtualPath::Search { .. }) {
                // 検索結果ビュー: 複製先は各項目の親フォルダー（#2261）。1 件でも決められなければ
                // 何も投入せず中止する——一部だけ違うフォルダーへ黙って複製すると、選んだ集合と
                // 実際に複製されたものがずれる（`sources_writable_or_warn` と同じ「全部か無しか」）。
                //
                // 読み取り専用（アーカイブ基点の検索等, #1328）の判定を**先に**行う。書庫直下の
                // 項目は境界パスに親が無く宛先を決められないので、順を逆にすると本当の理由
                // （読み取り専用）より先に「親を特定できない」が出る。`real_dest_or_warn` では
                // なくこちらを直接使うのは、あちらが合成ビュー（`is_synthetic_view()`）を先に
                // 弾くため——検索結果は常にそこで止まってしまう。
                if !Self::writable_or_warn(state, &fs) {
                    return;
                }
                let Some(items) = Self::search_duplicate_targets(&current, file_items) else {
                    Self::warn_and_restore(state, crate::fl!("toast-duplicate-parent-unknown"));
                    return;
                };
                items
            } else {
                // 複製先が読み取り専用（アーカイブ等）なら作れない（#1328）。一意名の解決ジョブを
                // 投げる**前**に弾く——通すと名前を訊くダイアログまで開いてから失敗する。
                //
                // タグの横断集約（`tag://{id}`）などの合成ビューも同じく弾く（#2256）。
                if !Self::real_dest_or_warn(state, active_idx, &fs) {
                    return;
                }
                file_items
                    .into_iter()
                    .map(|item| (item.path, item.name, current.clone()))
                    .collect()
            };
        let Some(jm) = state.services.job_manager.as_ref() else {
            LayoutController::restore_focus(state);
            return;
        };
        let job_id = jm.request_resolve_duplicate_name(DuplicateNameResolveRequest {
            pane_index: active_idx,
            view_id,
            items,
            fs,
            series: None,
        });
        state.ui.in_flight_duplicate_name = Some((active_idx, job_id));
    }

    /// 検索結果ビューでの複製先を、選択項目ごとに組む（#2261）。宛先の導出そのものは
    /// [`search_hit_parent`](crate::application::navigator::search_hit_parent) に任せ、
    /// ここでは**1 件でも決められなければ全体を諦める**（`None`）規則だけを持つ——単体テスト
    /// で宛先組み立てを直接検証できるよう、`handle_duplicate_file` から切り出した純関数。
    fn search_duplicate_targets(
        current: &VirtualPath,
        items: Vec<crate::domain::FileItem>,
    ) -> Option<Vec<(PathBuf, String, VirtualPath)>> {
        items
            .into_iter()
            .map(|item| {
                crate::application::navigator::search_hit_parent(current, &item)
                    .map(|dest| (item.path, item.name, dest))
            })
            .collect()
    }

    /// 背景ジョブが解決した複製の一意名を受け取り、複製を投入する（#1087 / #1427）。
    ///
    /// **名前を訊くのは対象が 1 件のときだけ。** 複数のときはダイアログを出さず、解決した名前
    /// （`foo~1.txt`）でそのまま作る。件数ぶん問いを重ねるのは操作として成り立たず、まとめて
    /// 1 つの名前を訊いても複数の生成物には配れないため——リネームが複数選択で一括リネームへ
    /// 切り替わる（#43）のと同じ形で、対象の数がモードを決める。
    ///
    /// 陳腐化した結果は捨てる。判定は `.lnk` の参照先解決（#1054）と同じ 2 段:
    ///
    /// 1. 投入時に保持した `JobId` と一致すること（一致しなければ**より新しい**要求が走って
    ///    いるので、その待ちを壊さないよう何も触らずに戻る）。
    /// 2. 投入元のタブが今もそのペインの active tab であること。タブ切替は `refresh_pane()`
    ///    ＝`NavKind::Replace` なのでナビゲーション側のキャンセル対象外で、これが無いと解決の
    ///    完了前に切り替えた／閉じた場合に、別のタブを見ているユーザーの前にダイアログが開く。
    ///
    /// 複製先の FS とフォルダーはペイロードが運ぶものを使い、受信時のアクティブペインから
    /// 引き直さない。完了までにアクティブペインが別へ移っていても、**投入元の場所へ**複製する。
    ///
    /// **連番の解決結果（承認済み, #2677）はこの判定にかけない。** 利用者はダイアログで名前と
    /// 複製数を確定し終えていて、解決を待つ間にタブを切り替えたり別の項目を複製し始めたり
    /// できる。そこで捨てると、承認した複製が何の知らせも無く消える（解決ジョブは進捗に出ない）。
    /// 複製先・FS・出所キーを組む一覧はペイロードが運ぶので、受信時のペインの状態は要らない。
    pub fn handle_duplicate_name_resolved(
        state: &mut WindowState,
        window: HWND,
        mut payload: crate::application::job_manager::DuplicateNameResolvedPayload,
    ) {
        // 連番の解決結果（#2677）。名前と複製数を訊いたダイアログが承認を兼ねたので、ここでは
        // 承認を取り直さない——`confirm_duplicate` へ通すと件数が複数なので `before_copy` の確認が
        // 重なり、1 件の複製で「名前入力が承認を兼ねる」規約（#1924）が複製数によって変わる。
        // 待ち（`in_flight_duplicate_name`）にも載せていないので、そちらには触らない。
        if let Some(listing) = payload.approved_listing.take() {
            if !payload.items.is_empty() {
                Self::submit_duplicate(
                    state,
                    window,
                    payload.items,
                    payload.fs,
                    payload.pane_index,
                    Some(listing),
                );
            }
            return;
        }
        if state.ui.in_flight_duplicate_name.map(|(_, id)| id) != Some(payload.job_id) {
            return;
        }
        let current_view = state
            .ui
            .pane_manager
            .panes
            .get(payload.pane_index)
            .map(|pane| pane.active_tab().view_id);
        state.ui.in_flight_duplicate_name = None;
        if current_view != Some(payload.view_id) {
            return;
        }

        match Self::confirm_duplicate(state, payload.items) {
            DuplicateApproval::Approved(items) => {
                Self::submit_duplicate(state, window, items, payload.fs, payload.pane_index, None)
            }
            // 複数件の確認（#1924）。`MessageBoxW` も OS の中で `AppMessage` を配送するので、
            // 名前入力と同じく投函する（#1957）。
            DuplicateApproval::AskConfirm(items) => Self::post_modal(
                window,
                ModalDialogKind::DuplicateConfirm {
                    items,
                    fs: payload.fs,
                    pane_index: payload.pane_index,
                },
            ),
            // 名前入力が承認を兼ねる 1 件（#1924）。そのダイアログは自前のモーダルループを
            // 回すので、ここでは開かず投函する（#1942）。
            DuplicateApproval::AskName(item) => Self::post_modal(
                window,
                ModalDialogKind::DuplicateName {
                    item: Box::new(item),
                    fs: payload.fs,
                    pane_index: payload.pane_index,
                },
            ),
            DuplicateApproval::Declined => LayoutController::restore_focus(state),
        }
    }

    /// 複製のタグ追従計画（#1319）。通常ビューでは複製元と複製先は同じフォルダー（投入元
    /// ペインの現在地）だが、宛先は**項目ごと**に持つ（#2261）——検索結果からの複製は項目ごとに
    /// 親フォルダーが違うため。
    ///
    /// `fs` は**ジョブへ渡すのと同じ** FS（#2073）。実績（`TransferUndoInfo::item_src_fs`）は
    /// `DuplicateJob::fs` で返るので、表の鍵もそれと同じ値から組む——ペインから引き直すと、
    /// 同じ材料から 2 度導く形になる。
    ///
    /// 出所キーを組む一覧は `listing` が渡ればそれ、無ければ投入元ペインの現在地。渡すのは連番
    /// （#2677）だけで、承認から投入までにペインが別の場所を見ていることがあるため。
    fn duplicate_tag_follow(
        state: &WindowState,
        pane_index: usize,
        listing: Option<&VirtualPath>,
        fs: &std::sync::Arc<dyn crate::domain::FileSystem>,
        items: &[crate::application::job_manager::DuplicateItem],
    ) -> Option<crate::application::tag_follow::TagFollowPlan> {
        let store = state.ui.tags.store()?;
        if store.is_empty() {
            return None;
        }
        let listing = match listing {
            Some(listing) => listing,
            None => state
                .ui
                .pane_manager
                .panes
                .get(pane_index)?
                .get_current_path(),
        };
        Some(crate::application::tag_follow::TagFollowPlan::Duplicate {
            sources: crate::application::tag_follow::TagSourceKeys::single_fs(
                fs.clone(),
                crate::application::tag_follow::source_keys(
                    Some(listing),
                    items
                        .iter()
                        .map(|i| (i.source.as_path(), i.display_name.as_str())),
                ),
            ),
            dest_dirs: items
                .iter()
                .map(|i| (i.source.clone(), i.dest_dir.clone()))
                .collect(),
        })
    }

    /// 複製の**承認を取り、名前を確定する**（#1427 / #1924）。
    ///
    /// **承認を出す場所はこの 1 か所**。複製は転送の合流点
    /// （[`Self::submit_transfer_with_policy`]）を通らないので、操作前の確認（#1484）もここが
    /// 受け持つ。件数で形が変わって見えるが、決めているのは件数ではなく**承認を兼ねる
    /// ダイアログが出るかどうか**である。
    ///
    /// - **1 件**: 入力ダイアログで名前を訊く。これが承認を兼ねるので `before_copy` の確認は
    ///   重ねない——展開 / 圧縮に専用トグルを置かないのと同じ理由で、重ねると同じ問いが 2 回に
    ///   なる（`configuration.md` 1.19）。**そのダイアログは自前のモーダルループを回すので、
    ///   ここでは開かず [`DuplicateApproval::AskName`] を返して投函させる**（#1942）。閉じた
    ///   （キャンセル）・空にした・元の名前のまま確定した場合に投入しないという判断は、
    ///   配送先（[`Self::open_duplicate_name`]）が同じ規則で行う——最後の 1 つが「複製先の
    ///   ファイル名が複製元と同じ場合、何もしない」という既存の契約である。
    /// - **複数件**: 名前は訊かず解決済みの名前（`foo~1.txt`）をそのまま使うので、承認を兼ねる
    ///   ダイアログが 1 つも無い。`before_copy` が on のときだけ「N 件を複製します」と訊く
    ///   （#1924。それまでは**件数が多い側だけ無確認**で始まっていた）。こちらは `MessageBoxW`
    ///   だが、**OS の中で投函済みの `AppMessage` を同じスレッドの `wnd_proc` へ配送する**ので
    ///   `run_modal_loop` と同じ扱いになった（#1957）——[`DuplicateApproval::AskConfirm`] を
    ///   返して投函させる。引くトグルをコピーのものにするのは、複製が内部でもコピーとして
    ///   扱われているため——進捗ラベル（`progress-operation-copy`）・`copy_acl`・タグ追従の
    ///   `is_move: false` が全部そうなっている。**既定は off ＝現行挙動**なので、設定を触って
    ///   いない利用者の複製は変わらない。
    fn confirm_duplicate(
        state: &WindowState,
        items: Vec<crate::application::job_manager::DuplicateItem>,
    ) -> DuplicateApproval {
        let [single] = items.as_slice() else {
            if items.is_empty() {
                return DuplicateApproval::Declined;
            }
            if !state.confirmation_policy().before(ConfirmableOp::Copy) {
                return DuplicateApproval::Approved(items);
            }
            return DuplicateApproval::AskConfirm(items);
        };
        DuplicateApproval::AskName(single.clone())
    }

    /// 複数件の複製を確認し、承認されたら投入する
    /// （[`ModalDialogKind::DuplicateConfirm`] の配送先, #1957）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）。承認の判断は
    /// [`Self::confirm_duplicate`] の 1 か所に残っていて、ここは訊いて投入するだけ。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn confirm_duplicate_and_submit(
        window: HWND,
        items: Vec<crate::application::job_manager::DuplicateItem>,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        pane_index: usize,
    ) {
        // --- 1. 開く前 ---
        let Some(dialog_service) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.services.dialog_service.clone())
        else {
            return;
        };
        // --- 2. モーダル中: 借用ゼロ ---
        // 文言を組むのは出すと決まってから（[`Self::transfer_confirm_text`] と同じ作法）。
        // 宛先は書かない——複製先は常に対象と同じフォルダーで、書いても選べる情報ではない。
        let title = crate::fl!("confirm-duplicate-title");
        let message = crate::fl!("confirm-duplicate", count = items.len().to_string());
        let confirmed = dialog_service.show_confirm_dialog(Some(window), &title, &message);
        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if !confirmed {
            LayoutController::restore_focus(state);
            return;
        }
        Self::submit_duplicate(state, window, items, fs, pane_index, None);
    }

    /// 複製名の入力ダイアログを開く（[`ModalDialogKind::DuplicateName`] の配送先, #1942）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）。**投入しない条件は
    /// [`Self::confirm_duplicate`] の規約どおり**——閉じた・空にした・元の名前のまま確定した。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn open_duplicate_name(
        window: HWND,
        item: crate::application::job_manager::DuplicateItem,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        pane_index: usize,
    ) {
        // --- 1. 開く前 ---
        let Some(ctx) = (unsafe { popup_host::state_of(window) })
            .map(|state| OperationContext::from_state(state))
        else {
            return;
        };
        // --- 2. モーダル中: 借用ゼロ ---
        let answer = ctx
            .dialog_service
            .show_duplicate_name_dialog(
                window,
                crate::fl!("op-duplicate-title").as_str(),
                &item.new_name,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_duplicate_name_dialog failed: {}", e);
                None
            })
            .filter(|(name, _)| name != &item.display_name && !name.is_empty());
        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some((new_name, count_text)) = answer else {
            LayoutController::restore_focus(state);
            return;
        };
        // 読めない複製数はジョブを起こさずここで返す（分割サイズと同じ扱い）。
        let Some(count) = crate::application::unique_name::parse_duplicate_count(&count_text)
        else {
            Self::warn_and_restore(
                state,
                crate::fl!(
                    "toast-duplicate-invalid-count",
                    count = count_text,
                    max = crate::application::unique_name::MAX_DUPLICATE_COUNT.to_string()
                ),
            );
            return;
        };
        if count > 1 {
            Self::request_duplicate_series(state, item, new_name, count, fs, pane_index);
            return;
        }
        let items = vec![crate::application::job_manager::DuplicateItem { new_name, ..item }];
        Self::submit_duplicate(state, window, items, fs, pane_index, None);
    }

    /// 複製数が 2 以上のとき、2 個目以降の名前を解決するジョブを出す（#2677）。
    ///
    /// 2 個目以降は `first_name` から `~N` で採番するが、空きの判定はクラウド FS で同期 HTTP に
    /// なるので UI スレッドでは決めない（#1087 と同じ理由）。最初の解決と同じ
    /// [`DuplicateNameResolveJob`] を**連番モード**で出し、結果（承認済みの印付き）を
    /// [`Self::handle_duplicate_name_resolved`] で受けて投入する。
    ///
    /// **待ち（`in_flight_duplicate_name`）には載せない。** あちらは「ダイアログをまだ開いて
    /// いない解決」の待ちで、連打・ペインの移動・タブ切替で捨てる。連番はダイアログで承認を
    /// 済ませた後の解決なので、解決を待つ間の操作（ダイアログは閉じていて、利用者は他のことが
    /// できる）で捨てると、承認した複製が黙って消える。その代わり、出所キーを組む一覧
    /// （ペインの現在地）を**ここで**控えてペイロードに運ばせる——受信時のペインはもう別の場所を
    /// 見ているかもしれない。ここではダイアログを閉じた直後なので、開いたときと同じ場所である。
    ///
    /// [`DuplicateNameResolveJob`]: crate::application::job_manager::DuplicateNameResolveJob
    fn request_duplicate_series(
        state: &mut WindowState,
        item: crate::application::job_manager::DuplicateItem,
        first_name: String,
        count: usize,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        pane_index: usize,
    ) {
        let Some((view_id, listing)) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| (pane.active_tab().view_id, pane.get_current_path().clone()))
        else {
            LayoutController::restore_focus(state);
            return;
        };
        let Some(jm) = state.services.job_manager.as_ref() else {
            LayoutController::restore_focus(state);
            return;
        };
        jm.request_resolve_duplicate_name(DuplicateNameResolveRequest {
            pane_index,
            view_id,
            items: vec![(item.source, item.display_name, item.dest_dir)],
            fs,
            series: Some(crate::application::job_manager::DuplicateSeries {
                first_name,
                count,
                listing,
            }),
        });
        // 内蔵コマンドの列（#1536）へ、名前入力のモーダルに続きがあることを知らせる。この解決は
        // 汎用経路の記帳を通らないので、知らせないと確定がキャンセルとして数えられ、後続の
        // ステップが止まる（PR #2693 レビュー P2）。
        super::super::CommandSequenceController::on_continuation_submitted(state);
        LayoutController::restore_focus(state);
    }

    /// 承認済みの複製を投入する（#1427）。`listing` はタグ追従の出所キーを組む一覧で、連番
    /// （#2677）だけが承認時点の値を渡す（[`Self::duplicate_tag_follow`]）。
    fn submit_duplicate(
        state: &mut WindowState,
        window: HWND,
        items: Vec<crate::application::job_manager::DuplicateItem>,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        pane_index: usize,
        listing: Option<VirtualPath>,
    ) {
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-copy")).with_target(summarize_targets(
                &items
                    .iter()
                    .map(|i| i.display_name.clone())
                    .collect::<Vec<_>>(),
                None,
            )),
        );
        // 生成物のパスはジョブが `join_child(dest_dir, new_name)` で組み、実績として完了通知に
        // 載せる（`Duplicate` レコードはそれを見て確定する）。ここで先に合成して記録しないのは、
        // 複数選択では 1 件ずつ独立に成否が決まり、投入時点では何が作られるか決まらないため。
        let pending =
            crate::presentation::windows::window_state::undo_controller::PendingDuplicate {
                fs: fs.clone(),
                items: items.clone(),
            };
        // 複製はコピーなので、生成物にも出所のタグを付ける（#1319）。
        //
        // 宛先は項目ごとの `dest_dir`（#2261）。出所キーを組む一覧はペインの**現在地**を読んで
        // よい。`view_id` はタブごとの id でナビゲーションでは変わらないが、投入元ペインが移動した時点で `NavigationController` が
        // `in_flight_duplicate_name` を捨てて解決ジョブをキャンセルするので、冒頭の `job_id`
        // 照合を通った時点で「投入時と同じ場所」が確定している。連番（#2677）はその照合を
        // 通らないので、承認時点の一覧を `listing` で受け取る。
        let follow = Self::duplicate_tag_follow(state, pane_index, listing.as_ref(), &fs, &items);
        // 複製はコピーなので、アクセス権の調整もコピー側の設定に従う（#1583）。フォルダーの
        // 更新日時（#1486）は複製には効かない——複製は `duplicate_item` という別経路で、
        // Issue のスコープも「コピー / 移動」。
        //
        // **同じ理由でここは転送の合流点（`submit_transfer_with_policy`）も通らない**。
        // 操作前の確認（#1484）は合流点に頼らず、[`Self::confirm_duplicate`] が受け持つ
        // （#1924）——1 件は名前入力が承認を兼ね、複数件は `before_copy` を引いて訊く。門番を
        // ここへ足すのではなく承認の関数へ入れたのは、「承認を出す場所は 1 か所」を保つため。
        // なおタグ追従（#1319）は動詞ごとの合流点に置く決まりなので、この経路には別に手当てが
        // ある（数行下の `register_tag_follow`）。合流点を通らない経路の一覧は
        // `submit_transfer_with_policy` 本体先頭のコメントにあり、
        // `tests/transfer_convergence_test.rs` が縛っている。
        let copy_acl = super::transfer_policy(state).copy_acl;
        let job_id = Self::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardDuplicate(pending)),
            |jm| jm.request_duplicate_items(items, fs, Some(window.into()), copy_acl),
        );
        if let (Some(id), Some(plan)) = (job_id, follow) {
            UndoController::register_tag_follow(state, id, plan);
        }
        LayoutController::restore_focus(state);
    }

    /// 圧縮の対象・FS・宛先ディレクトリを一組で決める（#1545 / #2086 / #2106）。
    ///
    /// アクティブペインが横断集約一覧（`pinned://` / `tag://{id}`）を開いているときは
    /// [`Self::cross_fs_listing_compress_target`] へ委譲する。一覧の行はそれぞれ別 FS の
    /// 実体を指すので、`selection_operation_target` のようにペインのカレント FS を対象の FS
    /// として代表させると、常に読み取り専用のセクション疑似 FS を見て断ることになる。
    ///
    /// それ以外は [`Self::selection_operation_target`] の規約（対象と FS は一組）どおりで、
    /// 宛先は一覧選択ならペインのカレント、ツリー選択ならノードの親（#2086）。
    fn compress_target(state: &mut WindowState) -> Result<CompressTarget, CompressRefusal> {
        if state.ui.layout_state.last_focused_pane == FocusedPane::ListView {
            let active_idx = state.ui.pane_manager.active_pane_index();
            let current = state.ui.pane_manager.panes[active_idx]
                .get_current_path()
                .clone();
            if crate::application::navigator::is_cross_fs_listing(&current) {
                return Self::cross_fs_listing_compress_target(state);
            }
            if Self::is_shell_listing(&current) {
                return Self::shell_listing_compress_target(state);
            }
        }

        let (items, fs) = Self::selection_operation_target(state).ok_or(
            CompressRefusal::Unresolvable(SourceResolveFailure::TreeNode),
        )?;
        if items.is_empty() {
            // `..` にカーソルがあるだけの状態がここへ来る（#1274）。
            return Err(CompressRefusal::Empty);
        }

        // 対象の FS が圧縮能力を持たない（クラウド等）場合は、アーカイブ名入力ダイアログを
        // 出す前にグレースフルに不可を伝える（#468）。ジョブ実行時の生 I/O エラー
        // （"File system does not support compression operations"）を回避する。
        if fs.as_compressible().is_none() {
            return Err(CompressRefusal::Unsupported);
        }

        // 作成・複製系と同じく FS 境界のパスを渡す（`handle_create_dir` 参照）。書庫は対象と
        // 同じ FS に作るので、宛先ディレクトリはアクティブペインのカレントではなく対象の親——
        // 一覧選択ならペインのカレント、ツリー選択ならノードの親（#2086）。
        let dest_dir = match state.ui.layout_state.last_focused_pane {
            FocusedPane::ListView => {
                let active_idx = state.ui.pane_manager.active_pane_index();
                state.ui.pane_manager.panes[active_idx]
                    .get_current_path()
                    .fs_boundary_path()
            }
            FocusedPane::TreeView => {
                let vpath = TreeController::get_tree_selected_vpath(state).ok_or(
                    CompressRefusal::Unresolvable(SourceResolveFailure::TreeNode),
                )?;
                let parent = tree_node_parent_location(&vpath).ok_or(CompressRefusal::NoParent)?;
                parent.fs_boundary_path()
            }
        };

        Ok((items, fs, dest_dir))
    }

    /// Shell 一覧（`shell:Desktop` 等、ごみ箱を除く）からの圧縮対象を決める（#2414）。
    ///
    /// ペインの FS は `ShellFileSystem`（圧縮能力なし）なので、行を転送（#2408）と同じ
    /// [`Self::shell_listing_sources`] でローカル FS へ解き、そのローカル FS で圧縮する。
    /// `shell:Desktop` はユーザーとパブリックのデスクトップが混在し、カレントは書庫を置く場所に
    /// ならない（`::{GUID}`）ので、宛先は**行の親**——全行の親が揃わなければ
    /// [`CompressRefusal::Scattered`]（[`Self::cross_fs_listing_compress_target`] と同じ規則）。
    /// 名前は実名（[`Self::shell_listing_sources`] の doc 参照）。
    fn shell_listing_compress_target(
        state: &mut WindowState,
    ) -> Result<CompressTarget, CompressRefusal> {
        let items = Self::pane_selection_entries(state);
        if items.is_empty() {
            return Err(CompressRefusal::Empty);
        }
        let sources =
            Self::shell_listing_sources(state, &items).map_err(CompressRefusal::Unresolvable)?;
        let fs = state.services.file_system.clone();
        if fs.as_compressible().is_none() {
            return Err(CompressRefusal::Unsupported);
        }

        let first_parent = sources[0]
            .path
            .parent()
            .ok_or(CompressRefusal::NoParent)?
            .to_path_buf();
        for src in &sources {
            match src.path.parent() {
                None => return Err(CompressRefusal::NoParent),
                Some(parent) if parent != first_parent => return Err(CompressRefusal::Scattered),
                Some(_) => {}
            }
        }

        let items = sources.into_iter().map(|s| (s.path, s.name)).collect();
        Ok((items, fs, first_parent))
    }

    /// 横断集約一覧（`pinned://` / `tag://{id}`）からの圧縮対象を決める（#2106）。
    ///
    /// 書庫は `CompressJob` が `src_fs` 1 本で読みも書きも行う（`request_compress_items` は
    /// 宛先 FS を捨てる）ため、全行が同一 FS 上になければ投入できない。そして横断集約一覧の
    /// 行はそれぞれ別々の場所の実体なので、通常の一覧選択のような「カレント」に相当する宛先が
    /// 無い——全行の親フォルダーが 1 つに揃うときだけ、そこを宛先にして圧縮できる。
    ///
    /// 行のパスを `to_string_lossy` → [`VirtualPath::from_string`] で復元しているのは
    /// [`Self::cross_fs_listing_sources`]（#1644）と同じ往復で、**ここでは無損失**。この 2 つの
    /// 一覧の行は `pinned_folders`（config）／`tags.toml` のキーという **UTF-8 の文字列**から
    /// `from_string` で組まれる（`build_pinned_children` / `TagAggregateFileSystem::item_for_key`）
    /// ので、lone surrogate のような文字列に落とせない名前は最初から載っていない。
    fn cross_fs_listing_compress_target(
        state: &mut WindowState,
    ) -> Result<CompressTarget, CompressRefusal> {
        let items = Self::pane_selection_entries(state);
        if items.is_empty() {
            return Err(CompressRefusal::Empty);
        }
        let sources =
            Self::cross_fs_listing_sources(state, &items).map_err(CompressRefusal::Unresolvable)?;
        if sources.iter().any(|s| s.fs.as_compressible().is_none()) {
            return Err(CompressRefusal::Unsupported);
        }

        let mut parents = Vec::with_capacity(items.len());
        for (path, _, _, _) in &items {
            let vpath = VirtualPath::from_string(&path.to_string_lossy());
            parents.push(tree_node_parent_location(&vpath).ok_or(CompressRefusal::NoParent)?);
        }

        let first_parent = parents[0].clone();
        let first_fs = sources[0].fs.clone();
        let scattered = parents.iter().any(|p| *p != first_parent)
            || sources
                .iter()
                .any(|s| !is_same_filesystem(s.fs.as_ref(), first_fs.as_ref()));
        if scattered {
            return Err(CompressRefusal::Scattered);
        }

        let dest_dir = first_parent.fs_boundary_path();
        let items = sources.into_iter().map(|s| (s.path, s.name)).collect();
        Ok((items, first_fs, dest_dir))
    }

    /// 圧縮（#866 / #1454 / #1478 / #1650 / #2086 / #2106）の入口。門番を通したら要求を投函する
    /// （#1942）。
    ///
    /// 対象・FS・宛先は [`Self::compress_target`] が一組で決める（#1545 の規約）。横断集約一覧
    /// （`pinned://` / `tag://{id}`）の行は行ごとの実 FS を引き、全行の親が 1 つに揃うときだけ
    /// そこを宛先にする（#2106）。それ以外は書庫を対象と同じ FS 上に作る（`submit_compress` の
    /// `request_compress_items` は宛先 FS も対象の FS を使う）ため、ツリー選択時の宛先
    /// ディレクトリは**ノードの親**——アクティブペインのカレントではない（別 FS でありうる）。
    ///
    /// `IDM_FILE_COMPRESS` は `Scope::List` 固定のキーとコマンドパレットだけが入口で、パレットは
    /// 実行前に一覧へフォーカスを戻すため、現状ツリー分岐へ届く入口は無い（#2079 と同じ理由）。
    /// それでも規約へ揃えておくのは、入口が増えたときの再発防止のため。
    pub fn handle_compress_paths(state: &mut WindowState, window: HWND) {
        let (items, fs, dest_dir) = match Self::compress_target(state) {
            Ok(target) => target,
            // 解決失敗は合流点（#2115）——他の理由と違い、案内の文言は
            // `SourceResolveFailure::message` から出す。
            Err(CompressRefusal::Unresolvable(failure)) => {
                Self::notify_source_resolve_failure(state, window, &failure);
                return;
            }
            Err(refusal) => {
                // 断る理由があるものはトーストで伝える（[`CompressRefusal::toast_message`]）。
                // 無音で戻る理由（`..` にカーソルがあるだけ等）でもフォーカスは一覧へ戻す——
                // フォルダーを開いた直後の常態がここへ来るので、メニューから来たときに戻さないと
                // 「メニューを閉じただけで操作不能」に見える（#1274）。
                if let Some(message) = refusal.toast_message() {
                    use crate::presentation::components::toast_notification::ToastOptions;
                    if let Some(toast) = &mut state.ui.toast_manager {
                        toast.show(ToastOptions::warning(message));
                    }
                }
                LayoutController::restore_focus(state);
                return;
            }
        };

        // 形式の初期選択は前回選んだもの（#866）。設定は毎回読み直す——`WindowState` に写しを
        // 持つと、設定を変えた直後の 1 回が古い値のままになる（`new_tab_location` と同じ規約）。
        // レベル（#1454）も同じ 1 回の読み込みから取る。形式と別々に読むと、その間に
        // 設定が書き換わったときだけ食い違う組み合わせを見ることになる。
        let (initial_format, initial_level) = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| {
                let config = repo.load();
                (config.last_compress_format(), config.last_compress_level())
            })
            .unwrap_or_default();

        // 既定名は先頭選択ファイルの実名 (`FileItem.name`) を基底にする。パス由来の
        // `file_name()` は GD では file_id になるため避ける。拡張子は除いて
        // `<stem>.<選択形式の拡張子>` とする。選択項目と同名になる場合は
        // `default_archive_name` が `~1` を挟んで避ける（宛先＝入力になると入力が消えるため）。
        let base_name = std::path::Path::new(&items[0].1)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| items[0].1.clone());
        let selected_names: Vec<String> = items.iter().map(|(_, name)| name.clone()).collect();
        let default_name = crate::domain::archive_format::default_archive_name(
            &base_name,
            initial_format,
            &selected_names,
            fs.name_equivalence(),
        );

        Self::post_modal(
            window,
            ModalDialogKind::Compress {
                request: Box::new(CompressRequest {
                    paths: items.into_iter().map(|(path, _)| path).collect(),
                    selected_names,
                    dest_dir,
                    fs,
                    initial_format,
                    initial_level,
                    default_name,
                }),
            },
        );
    }

    /// 圧縮ダイアログを開き、確定したらジョブを投入する
    /// （[`ModalDialogKind::Compress`] の配送先, #1942）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）。対象・宛先の親・FS は押した時点で確定させて
    /// 連れてきているので、閉じた後に選択を読み直さない。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn open_compress_dialog(window: HWND, request: CompressRequest) {
        // --- 1. 開く前 ---
        let Some(ctx) = (unsafe { popup_host::state_of(window) })
            .map(|state| OperationContext::from_state(state))
        else {
            return;
        };
        // --- 2. モーダル中: 借用ゼロ ---
        let choice = ctx
            .dialog_service
            .show_compress_dialog(
                window,
                crate::fl!("op-compress-title").as_str(),
                &request.default_name,
                request.initial_format,
                request.initial_level,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_compress_dialog failed: {}", e);
                None
            })
            // 個別圧縮のときだけ空の名前を許す。名前欄の**名前部分は使われない**ので
            // 「使わないもの」と解して消す経路が残るが、そこを弾くと黙って何も起きない。
            // （拡張子のほうは空でも形式コンボへ倒れるだけなので困らない。）
            .filter(|choice| choice.separate || !choice.name.is_empty());
        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some(choice) = choice {
            Self::submit_compress(state, request, choice);
        }
        LayoutController::restore_focus(state);
    }

    /// 確定した圧縮の内容をジョブへ落とす。宛先と鍵の検査もここで行う。
    fn submit_compress(state: &mut WindowState, request: CompressRequest, choice: CompressChoice) {
        let CompressRequest {
            paths,
            selected_names,
            dest_dir,
            fs,
            initial_format,
            initial_level,
            default_name: _,
        } = request;
        let name_case = fs.name_equivalence();
        let CompressChoice {
            name: archive_name,
            format: chosen_format,
            level,
            password,
            separate,
        } = choice;
        // 手入力の拡張子はコンボの選択より優先する（`resolve_for_name` の規約）。
        // **個別圧縮でも同じ**——名前欄の名前部分は使わなくなるが、そこへ打った拡張子は
        // 形式の指定として効き続ける（規約をモードで分けると 2 つになる）。
        let format = ArchiveFormat::resolve_for_name(&archive_name, chosen_format);

        // **投入するジョブの一覧を先に組む**。単一モードは 1 本、個別圧縮（#1478）は
        // 項目の数だけ。この先の宛先検査も鍵の検査も投入もこの 1 本の列に対して行うので、
        // モードごとに別の規則ができない。
        //
        // 各要素は `(出所, 宛先, 出所の表示名)`。表示名を持たせるのは操作ラベルの対象要約
        // （#2018）のため——個別圧縮では**ジョブごとに対象が違う**ので、ここで対にしておかないと
        // 後から `paths` と `selected_names` を索引で突き合わせ直すことになる。
        let plans: Vec<(Vec<PathBuf>, PathBuf, Vec<String>)> = if separate {
            let names = crate::domain::archive_format::separate_archive_names(
                &selected_names,
                format,
                name_case,
            );
            paths
                .iter()
                .cloned()
                .zip(selected_names.iter().cloned())
                .zip(names)
                .map(|((src, src_name), name)| (vec![src], dest_dir.join(name), vec![src_name]))
                .collect()
        } else {
            vec![(
                paths.clone(),
                dest_dir.join(&archive_name),
                selected_names.clone(),
            )]
        };

        // **宛先が入力そのものなら投入しない。** 書き出し側は走査より先に
        // `File::create(dest)`（7z は `ArchiveWriter::create`）で宛先を truncate するため、
        // 宛先＝入力だと空になってから読まれて中身が消える。既定値の衝突は
        // `default_archive_name` が避けるが、手入力でその名前を打つ経路が残るのでここで塞ぐ。
        // 比較は FS の名前規則（`NameEquivalence`）に従う——Windows ローカルで
        // `BACKUP.ZIP` と `backup.zip` を別物と見ると、大小違いで素通りする。
        //
        // 個別圧縮の宛先は `separate_archive_names` が選択項目と重ならないよう選んでいるので
        // ここで弾かれないが、**検査は両モードで同じ 1 本を通す**——名前の決め方を
        // 後で変えたときに、ここを通らない経路ができていないことを保証するためである。
        if plans.iter().any(|(_, dest, _)| {
            paths
                .iter()
                .any(|src| name_case.key(src) == name_case.key(dest))
        }) {
            use crate::presentation::components::toast_notification::ToastOptions;
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-compress-dest-is-source"
                )));
            }
            return;
        }

        // **鍵と形式が噛み合わないなら投入しない**（#1650）。パスワード欄は形式コンボに
        // 追随して無効化されるが、名前欄へ直接打った拡張子は形式の選択より優先されるので、
        // 鍵を入れたまま `backup.tar` と打つ経路が残る。ここで黙って平文の書庫を書くのは、
        // 利用者が暗号化したつもりでいる以上、実害のある失敗になる。
        let options = match CompressOptions::new(format, Some(password), level) {
            Ok(options) => options,
            Err(_) => {
                use crate::presentation::components::toast_notification::ToastOptions;
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::warning(crate::fl!(
                        "toast-compress-password-unsupported",
                        format = format.label()
                    )));
                }
                return;
            }
        };

        // 次回の初期選択として記憶する。config の読み書きは UI スレッドから行う規約。
        // **記憶するのは形式と圧縮レベルだけ**——鍵を設定ファイルへ書かないのは #1397
        // からの規約。
        //
        // レベルを覚えるのは**その形式が実際に選ばせたとき**に限る（#1454）。TAR は
        // 圧縮を持たず欄が無効なので、そこで確定したレベルは利用者が選んだものではない。
        // 覚えると、次に ZIP を開いたときの初期選択が「TAR を作る前に選んでいた値」から
        // 勝手に動く。
        let level_to_remember = format.offers_level(level).then_some(level);
        let format_changed = format != initial_format;
        let level_changed = level_to_remember.is_some_and(|l| l != initial_level);
        if (format_changed || level_changed)
            && let Some(repo) = state.services.config_repository.as_ref()
        {
            let mut config = repo.load();
            config.last_compress_format = Some(format.config_key().to_string());
            if let Some(level) = level_to_remember {
                config.last_compress_level = Some(level.config_key().to_string());
            }
            if let Err(e) = repo.save(&config) {
                log::warn!("圧縮形式・圧縮レベルの保存に失敗: {e}");
            }
        }

        for (srcs, dest, src_names) in plans {
            // 対象の要約（#2018）は**ジョブごとにここで立てる**。ループの外で 1 度だけ立てると、
            // `with_job_manager_history` の `take()` が最初のジョブで消費してしまい、個別圧縮
            // （#1478）の 2 件目以降が無ラベルになる。上の 2 つの早期 return（宛先＝入力 /
            // 鍵と形式の不一致）より後に置いてあるのも同じ理由で、検査より前に立てると
            // 弾かれたときにラベルが残り、次に投入されたラベルを持たないジョブが「圧縮」を
            // 名乗る（`submit_transfer_with_policy` が確認ダイアログの前で降ろすのと同じ罠）。
            let archive_name = dest
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            state.ui.current_op_label = Some(
                OpLabel::new(crate::fl!("progress-operation-compress"))
                    .with_target(summarize_targets(&src_names, Some(&archive_name))),
            );
            let (src_fs, dest_fs, options) = (fs.clone(), fs.clone(), options.clone());
            Self::with_job_manager(state, move |jm| {
                jm.request_compress_items(srcs, src_fs, dest, dest_fs, options)
            });
        }
    }

    /// 展開（#1275 / #1364）。**動詞の合流点はこの 1 つ**で、対象がどこに在るかで 2 つに分かれる。
    ///
    /// - 書庫ファイルを選んでいる（通常のフォルダー） … 書庫まるごとを [`ExtractJob`] で展開する。
    /// - **書庫の中を開いている**（`archive://`） … 選んだ項目だけを取り出す（#1364）。展開先を
    ///   尋ねてから既存のコピー処理へ委譲するので、**複数選択でもフォルダーでも通る**。
    ///
    /// 入口を増やさず分岐にしてあるのは、`U`・コマンドパレット・コンテキストメニューの 3 つが
    /// どれも同じ動詞を指しているため（#1672 と同じ形）。別コマンドにすると、片方だけ直したときに
    /// もう片方が取り残される。
    ///
    /// 書庫まるごとの側の対象・FS・既定の展開先は [`Self::extract_target`] が一組で決める。
    /// 横断集約一覧（`tag://{id}`）の書庫の行は行の実 FS を引く（#2113）——ペインのカレント FS
    /// で代表させると、読み取り専用のセクション疑似 FS を見て「対応していません」で断っていた。
    ///
    /// [`ExtractJob`]: crate::application::job_manager::jobs::ExtractJob
    pub fn handle_extract_paths(state: &mut WindowState, window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let current = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .clone();
        // **書庫の中から取り出す経路を先に見る**（#1364）。アーカイブ FS は圧縮能力を持たない
        // ので、下の `as_compressible()` まで進むと「対応していません」で終わってしまう。
        if current.is_in_archive() {
            Self::extract_from_open_archive(state, window, &current);
            return;
        }

        let (path, active_fs, initial_dest) = match Self::extract_target(state) {
            Ok(target) => target,
            // 解決失敗は合流点（#2115）——他の理由と違い、案内の文言は
            // `SourceResolveFailure::message` から出す。
            Err(ExtractRefusal::Unresolvable(failure)) => {
                Self::notify_source_resolve_failure(state, window, &failure);
                return;
            }
            Err(refusal) => {
                // 断る理由があるものはトーストで伝える（[`ExtractRefusal::toast_message`]）。
                // 無音で戻る理由（対象が 1 件でない）でもフォーカスは一覧へ戻す（#1274 と同じ）。
                if let Some(message) = refusal.toast_message() {
                    use crate::presentation::components::toast_notification::ToastOptions;
                    if let Some(toast) = &mut state.ui.toast_manager {
                        toast.show(ToastOptions::warning(message));
                    }
                }
                LayoutController::restore_focus(state);
                return;
            }
        };

        // チェックの初期値は前回の選択（#1364）。設定の読み書きは UI スレッドから行う規約。
        let initially_checked = state
            .services
            .config_repository
            .as_ref()
            .is_some_and(|repo| repo.load().last_extract_skip_single_root());

        Self::post_modal(
            window,
            ModalDialogKind::Extract {
                request: Box::new(ExtractRequest::WholeArchive {
                    path,
                    active_fs,
                    active_idx,
                    initial_dest,
                    initially_checked,
                }),
            },
        );
    }

    /// 書庫まるごとの展開の対象・FS・既定の展開先を一組で決める（#2113）。
    ///
    /// フォーカスが一覧にあり、アクティブペインが横断集約一覧（`pinned://` / `tag://{id}`）を
    /// 開いているときは [`Self::cross_fs_listing_extract_target`] へ委譲する。それ以外は従来
    /// どおり、選択 1 件とペインのカレント FS、既定の展開先はカレント（＝書庫の置かれている
    /// フォルダー）。
    ///
    /// フォーカスの条件を付けるのは [`Self::compress_target`] と同じ理由——横断分岐は一覧の
    /// 選択から対象を採るので、ツリーにフォーカスがあるときまで入れると、未マークの門番
    /// （`MarkTarget::ListOnlyInArchive` は書庫の外を「フォーカス追随」と分類する）が
    /// 素通りした状態で一覧のカーソル行を展開することになる。
    ///
    /// `as_compressible()` の門番は両経路の合流後の 1 か所——`ExtractJob` がソース（書庫）側 FS
    /// の圧縮能力を要求するので、どちらの経路でも**書庫を持つ FS**で見る。
    fn extract_target(state: &mut WindowState) -> Result<ExtractTarget, ExtractRefusal> {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let current = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .clone();
        let list_focused = state.ui.layout_state.last_focused_pane == FocusedPane::ListView;
        let (path, fs, initial_dest) =
            if list_focused && crate::application::navigator::is_cross_fs_listing(&current) {
                Self::cross_fs_listing_extract_target(state)?
            } else if list_focused && Self::is_shell_listing(&current) {
                Self::shell_listing_extract_target(state)?
            } else {
                let paths = Self::get_selected_paths(state);
                if paths.len() != 1 {
                    return Err(ExtractRefusal::Empty);
                }
                let fs = state.ui.pane_manager.panes[active_idx].get_current_fs();
                (paths[0].clone(), fs, current.to_input_default())
            };

        if fs.as_compressible().is_none() {
            return Err(ExtractRefusal::Unsupported);
        }
        Ok((path, fs, initial_dest))
    }

    /// Shell 一覧（`shell:Desktop` 等、ごみ箱を除く）の書庫の行を展開の対象にする（#2414）。
    ///
    /// ペインの FS は `ShellFileSystem`（圧縮能力なし）なので、行を転送（#2408）と同じ
    /// [`Self::shell_listing_sources`] でローカル FS へ解く。既定の展開先は**書庫の親**——
    /// カレントは `::{GUID}` で展開先の初期値にならない（[`Self::cross_fs_listing_extract_target`]
    /// と同じ規約）。
    fn shell_listing_extract_target(
        state: &mut WindowState,
    ) -> Result<ExtractTarget, ExtractRefusal> {
        let items = Self::pane_selection_entries(state);
        if items.len() != 1 {
            return Err(ExtractRefusal::Empty);
        }
        let mut sources =
            Self::shell_listing_sources(state, &items).map_err(ExtractRefusal::Unresolvable)?;
        let source = sources.remove(0);
        let initial_dest = source
            .path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok((source.path, source.fs, initial_dest))
    }

    /// 横断集約一覧（`pinned://` / `tag://{id}`）の書庫の行を展開の対象にする（#2113）。
    ///
    /// 行はそれぞれ別の場所の実体なので、FS は行ごとに [`Self::cross_fs_listing_sources`] で
    /// 引く（解決できなければ `Unresolvable`）。既定の展開先は**書庫が置かれているフォルダー**
    /// ——書庫の中からの取り出し（[`Self::extract_from_open_archive`]）と同じ規約で、カレント
    /// （`tag://t1`）は書き込めない場所なので初期値にできない。`ExtractJob` は `src_fs` で書く
    /// ので、この既定値は書庫と同じ FS 上にある。
    ///
    /// 書庫の行が載るのは `tag://{id}` だけ（`pinned://` はフォルダーしか載らない）が、分岐は
    /// [`is_cross_fs_listing`](crate::application::navigator::is_cross_fs_listing) の 1 か所で
    /// 判定し、一覧の種類でさらに分けない。
    fn cross_fs_listing_extract_target(
        state: &mut WindowState,
    ) -> Result<ExtractTarget, ExtractRefusal> {
        let items = Self::pane_selection_entries(state);
        if items.len() != 1 {
            return Err(ExtractRefusal::Empty);
        }
        let mut sources =
            Self::cross_fs_listing_sources(state, &items).map_err(ExtractRefusal::Unresolvable)?;
        let source = sources.remove(0);

        // 行のパスは TOML 文字列由来なので `to_string_lossy` → `from_string` の往復は無損失
        // （`cross_fs_listing_compress_target` の doc 参照）。
        let vpath = VirtualPath::from_string(&items[0].0.to_string_lossy());
        let initial_dest = tree_node_parent_location(&vpath)
            .map(|p| p.to_input_default())
            .unwrap_or_default();

        Ok((source.path, source.fs, initial_dest))
    }

    /// 開いている書庫の中から、選んだ項目だけを取り出す（#1364）。
    ///
    /// 展開先を尋ねてから**既存のコピー処理へ委譲する**。書庫まるごとの展開（[`ExtractJob`]）を
    /// 部分展開へ広げないのは、形式ごとのクレートが「書庫を 1 回開いて先頭から逐次」でしか
    /// 流せず（#1275）、選んだものだけを書き出す入口を持たないため。コピーなら閲覧側の
    /// provider がそのまま使え、進捗・Undo・上書き確認・タグ追随も既存の経路に乗る。
    ///
    /// # 反対ペインではなく必ず尋ねる
    ///
    /// コピー（`IDM_EDIT_COPY`）は 2 ペインなら反対側のカレントへ黙って運ぶが、こちらは
    /// **展開先を必ず尋ねる**。「展開」は取り出し先を決める操作として始まるので、押した先が
    /// 反対ペインの中身次第で変わると、どこへ出るのかが操作の前に分からない。
    ///
    /// # 単一ルートは剥がさない
    ///
    /// 書庫まるごとの展開が持つ「中身が単一のフォルダーならその階層を作らない」（#1364）は
    /// ここには無い。利用者が項目を名指ししている以上、選んだフォルダーを黙って剥がすのは
    /// 意図に反する——外したい階層があるなら、その中へ入って選び直せばよい。
    ///
    /// [`ExtractJob`]: crate::application::job_manager::jobs::ExtractJob
    fn extract_from_open_archive(state: &mut WindowState, window: HWND, current: &VirtualPath) {
        // 対象は**一覧の選択だけ**（書庫まるごとの展開と同じ規約）。ツリーは書庫の外の
        // フォルダーを指しうるので、ここから引くと「展開」が別の場所のコピーに化ける。
        let items = Self::pane_selection_entries(state);
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        let active_idx = state.ui.pane_manager.active_pane_index();
        let src_fs = state.ui.pane_manager.panes[active_idx].get_current_fs();
        let sources = Self::same_fs_sources(&items, &src_fs);

        // 既定の展開先は**書庫ファイルが置かれているフォルダー**。カレント（書庫の中）は
        // 初期値にできない（ZIP 以外・ネストした書庫は読み取り専用、ZIP でも展開先の既定ではない）。入れ子の書庫でも実体のある一番外側まで戻る。
        let initial_dest = current
            .outermost_physical_path()
            .and_then(|p| p.parent())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();

        Self::post_modal(
            window,
            ModalDialogKind::Extract {
                request: Box::new(ExtractRequest::FromOpenArchive {
                    sources,
                    active_idx,
                    initial_dest,
                }),
            },
        );
    }

    /// 展開先を尋ねて実行する（[`ModalDialogKind::Extract`] の配送先, #1942）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）。書庫まるごとと書庫の中からの取り出しで
    /// 出すダイアログが違うだけで、区間の割り方は同じ。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn open_extract_dialog(window: HWND, request: ExtractRequest) {
        match request {
            ExtractRequest::WholeArchive {
                path,
                active_fs,
                active_idx,
                initial_dest,
                initially_checked,
            } => unsafe {
                Self::open_whole_archive_extract(
                    window,
                    path,
                    active_fs,
                    active_idx,
                    &initial_dest,
                    initially_checked,
                )
            },
            ExtractRequest::FromOpenArchive {
                sources,
                active_idx,
                initial_dest,
            } => unsafe { Self::open_partial_extract(window, sources, active_idx, &initial_dest) },
        }
    }

    /// 書庫まるごとの展開先を尋ね、[`ExtractJob`] を投入する。
    ///
    /// [`ExtractJob`]: crate::application::job_manager::jobs::ExtractJob
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    unsafe fn open_whole_archive_extract(
        window: HWND,
        path: PathBuf,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        active_idx: usize,
        initial_dest: &str,
        initially_checked: bool,
    ) {
        // --- 1. 開く前 ---
        let Some(ctx) = (unsafe { popup_host::state_of(window) })
            .map(|state| OperationContext::from_state(state))
        else {
            return;
        };
        // --- 2. モーダル中: 借用ゼロ ---
        let chosen = ctx
            .dialog_service
            .show_extract_dialog(
                window,
                crate::fl!("toolbar-unpack").as_str(),
                initial_dest,
                initially_checked,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_extract_dialog failed: {}", e);
                None
            })
            .filter(|(p, _)| !p.is_empty());
        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some((dest_path_str, skip_single_root)) = chosen {
            // 次回の初期値として記憶する（圧縮の `last_compress_format` と同じ作法）。
            // 変わったときだけ書くのは、押すたびに設定ファイルを書き換えないため。
            if skip_single_root != initially_checked
                && let Some(repo) = state.services.config_repository.as_ref()
            {
                let mut config = repo.load();
                config.last_extract_skip_single_root = Some(skip_single_root);
                if let Err(e) = repo.save(&config) {
                    log::warn!("展開オプションの保存に失敗: {e}");
                }
            }
            let options = crate::domain::archive_format::ExtractOptions { skip_single_root };
            // エイリアスの展開と合成ビュー（#2256）の拒否は宛先ダイアログ共通（#2706）。
            let Some(vp) = Self::dest_location_or_warn(state, window, &dest_path_str) else {
                LayoutController::restore_focus(state);
                return;
            };
            let dest_fs_result = state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .navigator
                .resolve_fs(&vp);

            match dest_fs_result {
                Ok(dest_fs) => {
                    // 宛先を FS 境界形へ落とす（GD/Box は末尾 file_id、SharePoint は生 URL 等）。#778 で一本化。
                    let dest_path = vp.fs_boundary_path();
                    let archive_name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    state.ui.current_op_label = Some(
                        OpLabel::new(crate::fl!("progress-operation-extract")).with_target(
                            summarize_targets(&[archive_name], Some(&vp.address_bar_path())),
                        ),
                    );
                    Self::with_job_manager(state, |fs| {
                        fs.request_extract_items(path, active_fs, dest_path, dest_fs, options)
                    });
                }
                Err(e) => {
                    log::error!("Failed to resolve destination filesystem: {}", e);
                }
            }
        }
        LayoutController::restore_focus(state);
    }

    /// 開いている書庫から取り出す先を尋ね、コピーとして投入する（#1364）。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    unsafe fn open_partial_extract(
        window: HWND,
        sources: Vec<TransferSource>,
        active_idx: usize,
        initial_dest: &str,
    ) {
        // --- 1. 開く前 ---
        let Some(ctx) = (unsafe { popup_host::state_of(window) })
            .map(|state| OperationContext::from_state(state))
        else {
            return;
        };
        let dialog_service = ctx.dialog_service.clone();
        // --- 2. モーダル中: 借用ゼロ ---
        // 展開先はフォルダーの場所なので補完付きの入口で開く（#2317。書庫全体の展開先と同じ）。
        let dest_path_str = dialog_service
            .show_folder_input_dialog(
                window,
                crate::fl!("toolbar-unpack").as_str(),
                initial_dest,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_folder_input_dialog failed: {}", e);
                None::<String>
            })
            .filter(|p| !p.is_empty());
        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(dest_path_str) = dest_path_str else {
            LayoutController::restore_focus(state);
            return;
        };

        // エイリアスの展開と合成ビューの拒否は宛先ダイアログ共通（#2706）。
        let Some(dest) = Self::dest_location_or_warn(state, window, &dest_path_str) else {
            LayoutController::restore_focus(state);
            return;
        };

        let dest_fs = match state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .navigator
            .resolve_fs(&dest)
        {
            Ok(fs) => fs,
            Err(e) => {
                log::error!("Failed to resolve destination filesystem: {}", e);
                LayoutController::restore_focus(state);
                return;
            }
        };

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("op-extract-title")));
        // Undo の出所は書庫の中で、そこへは戻せない。**コピーなので戻す必要も無い**
        // （取り消しは宛先に出来たものを消す側で成立する）。
        //
        // **出所は一覧に固定して引く。** 対象を一覧からしか採らないので、出所だけをフォーカスの
        // 所在から引く形を残さない（届く入口は現状無い——`selection_src_parent_for` の doc, #2087）。
        let undo_src_dir = Self::selection_src_parent_for(state, FocusedPane::ListView);
        // 一覧の行は書庫内部パスで落ちていないので listing から組める。
        let src_listing = Self::selection_listing_for(state, FocusedPane::ListView);
        let tag_keys = crate::application::tag_follow::source_keys_of(
            Some(&src_listing),
            sources
                .iter()
                .map(|s| (&s.fs, s.path.as_path(), s.name.as_str())),
        );
        Self::submit_transfer(
            state,
            false,
            sources,
            dest,
            dest_fs,
            window,
            undo_src_dir,
            tag_keys,
            PasteFollowUp::default(),
        );
        LayoutController::restore_focus(state);
    }

    /// 宛先ダイアログ（コピー / 移動・リンク作成・書庫まるごとの展開・部分展開）の入力を
    /// 宛先の場所へ解く（#2706）。4 入口の確定はここを通る。
    ///
    /// 順に、フォルダーエイリアス（#1461）の展開 → [`VirtualPath`] への解析 → 合成ビュー
    /// （検索 #482 / タグ集約 #1318）の拒否。だめなら知らせて `None` を返す（フォーカスの
    /// 戻しは呼び出し側）。規則は [`Self::expand_dest_input`]。
    fn dest_location_or_warn(state: &WindowState, window: HWND, raw: &str) -> Option<VirtualPath> {
        let sources = crate::presentation::location_alias_sources::AppAliasSources::new(
            state.services.registered_folder_manager.get(),
        );
        let dest = match Self::expand_dest_input(raw, &sources) {
            Ok(dest) => dest,
            Err(e) => {
                crate::presentation::error_notification::ErrorPresenter::post_notify(
                    window,
                    &crate::fl!("error-title-default"),
                    &e,
                );
                return None;
            }
        };
        let vp = VirtualPath::from_string(&dest);
        if vp.is_synthetic_view() {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-transfer-into-view"),
            );
            return None;
        }
        Some(vp)
    }

    /// 宛先ダイアログの入力のフォルダーエイリアスを展開する（#2706）。
    ///
    /// - **空白**: 宛先の欄は前後の空白を落とさない契約のまま（名前は空白を持てる）。落とした
    ///   値はエイリアスの判定と展開にだけ使い、エイリアスでなければ**入力をそのまま**返す
    ///   （#1894 と同じく、整形で下流の分岐を広げない）。
    /// - **一致しないエイリアスの形**（`/nosuch`、ホームを解けない `~`）は
    ///   [`AppError::LocationAliasNotFound`](crate::domain::error::AppError::LocationAliasNotFound)
    ///   で止める。移動先（Goto）はルート相対へ落とすが、宛先は書き込みを伴い、転送・展開の
    ///   ジョブは無い宛先を親ごと作る——`/nosuch` がプロセスのカレントドライブのルートに、
    ///   `~` が cwd の下に黙って作られる。ルート相対で書くなら `\` で始める。
    fn expand_dest_input(
        raw: &str,
        sources: &impl crate::application::location_alias::AliasSources,
    ) -> Result<String, crate::domain::error::AppError> {
        use crate::application::location_alias::{AliasOutcome, alias_form_name, expand};
        let trimmed = raw.trim();
        match expand(trimmed, sources)? {
            AliasOutcome::Expanded(path) => Ok(path),
            AliasOutcome::NotAlias => match alias_form_name(trimmed) {
                // `/$` 単独はラベルの書き忘れ。名前「$」のエイリアスとして知らせても伝わらない。
                Some("$") => Err(crate::domain::error::AppError::VolumeLabelNotFound(
                    String::new(),
                )),
                Some(name) => Err(crate::domain::error::AppError::LocationAliasNotFound(
                    name.to_string(),
                )),
                None => Ok(raw.to_string()),
            },
        }
    }

    /// 分割・結合の対象を 1 件だけ取り出す（#868）。
    ///
    /// どちらも**単一ファイル**が対象で、ディレクトリと `..` は落とす（`..` の除外自体は
    /// [`Pane::get_selected_file_items`](crate::presentation::components::pane::Pane::get_selected_file_items)
    /// が中央で行う。#1274）。ツリー選択を見ないのは、対象のサイズと実名が要るため——
    /// ツリーはフォルダーしか指さない。
    fn single_selected_file(state: &WindowState) -> Option<crate::domain::FileItem> {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let mut items = state.ui.pane_manager.panes[active_idx]
            .get_selected_file_items()
            .into_iter()
            .filter(|item| !item.is_dir());
        let first = items.next()?;
        // 2 件以上は対象を決められないので何もしない（展開 #1275 と同じ規約）。
        items.next().is_none().then_some(first)
    }

    /// 分割・結合の出力先として、アクティブペインのカレントを使えるか（#868）。
    ///
    /// **`as_writable()` だけでは足りない。** 検索結果ロケーション（`search://`）の
    /// `SearchFileSystem::as_writable()` は基底 FS へ委譲するので真を返すが、そこは複数の
    /// 実フォルダーの寄せ集めで書き込み先になる実体を持たない（#873 の `has_real_dest` と
    /// 同じ判断）。通せば `search://…/<名前>.001` という無効なパスへ書きに行く。
    ///
    /// 圧縮（#866）が同じ穴に落ちないのは `SearchFileSystem` が `as_compressible()` を
    /// **委譲していない**からで、汎用の読み書きしか使わない分割・結合は自前で見る必要がある。
    ///
    /// メニュー側も `command_registry` の `needs_real_dest_target` でグレーにするが、
    /// `[keybindings]` で割り当てたキーは `WM_COMMAND` を直接投げるため、ここが最後の砦になる。
    fn can_write_to_current(
        state: &WindowState,
        fs: &std::sync::Arc<dyn crate::domain::FileSystem>,
    ) -> bool {
        let active_idx = state.ui.pane_manager.active_pane_index();
        fs.as_writable().is_some()
            && !state.ui.pane_manager.panes[active_idx]
                .get_current_path()
                .is_synthetic_view()
    }

    /// 書き込み系操作の「最後の砦」。`fs` が書き込みに対応していなければ警告トーストを出して
    /// 偽を返す（#1328）。
    ///
    /// 呼ぶのは**確認ダイアログ・入力ダイアログを出すより前**。アーカイブ（読み取り専用）を
    /// 開いた状態の削除・名前の変更は、ここが無いとダイアログまで通常どおり進み、ジョブ層の
    /// `unsupported_write_err` まで行ってから I/O エラーで落ちていた。
    ///
    /// メニュー・コマンドバー・パレットは `command_registry` の `needs_writable_target` /
    /// `needs_writable_real_dest` で先にグレーにするが、`[keybindings]` で割り当てたキーは
    /// `WM_COMMAND` を直接投げるためそこを通らない（分割・結合の [`Self::can_write_to_current`]
    /// と同じ関係）。
    ///
    /// 判定は `as_writable()` の有無だけで、「アーカイブかどうか」は**見ない**。#1477 で ZIP
    /// （物理書庫）が書き込み可能になり（`ArchiveFileSystem::as_writable()` が `Some`）、ここは
    /// 何も変えずに自動で開いた。ネストした書庫と ZIP 以外は従来どおり弾かれる。
    pub(in crate::presentation::windows::window_state) fn writable_or_warn(
        state: &mut WindowState,
        fs: &std::sync::Arc<dyn crate::domain::FileSystem>,
    ) -> bool {
        if fs.as_writable().is_some() {
            return true;
        }
        Self::warn_and_restore(state, crate::fl!("toast-readonly-location"));
        false
    }

    /// 新規作成の「最後の砦」。`pane_index` のペインのカレントが合成ビュー（検索結果・タグ
    /// 集約など、`VirtualPath::is_synthetic_view()`）なら警告トーストを出して偽を返す。合成
    /// ビューでなければ [`Self::writable_or_warn`] で読み取り専用（アーカイブ等）かを見る
    /// （#2256）。
    ///
    /// **合成ビューの判定を先にする。** タグ集約（`tag://{id}`）の `as_writable()` は `None`
    /// を返すため、`writable_or_warn` を先に呼ぶと「読み取り専用です」が出てしまい、合成
    /// ビュー向けの文言（`toast-synthetic-view-not-writable`）が出ない。検索結果
    /// （`search://`）の `SearchFileSystem::as_writable()` は基底 FS へ委譲して真を返す——
    /// そこは複数の実フォルダーの寄せ集めで書き込み先になる実体を持たない——ので、こちらも
    /// `writable_or_warn` だけでは足りない。通せば `search://…/<名前>` / `tag://…` という
    /// 無効な正規 URL がそのまま基底 FS へ渡る。判断は [`Self::can_write_to_current`]
    /// （分割・結合向け）と同じ。
    ///
    /// **`pane_index` は呼び出し元が対象にするペインを渡す。** アクティブペインを内部で
    /// 引き直すと、`handle_create_file` のように呼び出し元が `active_idx` 引数で対象ペインを
    /// 受け取っている入口で、判定対象がずれる。
    ///
    /// **複製（`handle_duplicate_file`）はこれを使わない**（#2261）。検索結果では複製先が
    /// 項目ごとの親フォルダーに決まり、カレントが合成ビューであること自体は複製を禁じる理由
    /// にならないため——`writable_or_warn` だけを直接呼ぶ。合成ビューを常に弾くのは新規作成
    /// （宛先がカレントそのもの）だけの規則。
    ///
    /// メニュー側も `command_registry` の `needs_writable_real_dest` / `needs_duplicatable_target`
    /// でグレーにするが、`[keybindings]` のキーは `WM_COMMAND` を直接投げるためそこを通らない。
    fn real_dest_or_warn(
        state: &mut WindowState,
        pane_index: usize,
        fs: &std::sync::Arc<dyn crate::domain::FileSystem>,
    ) -> bool {
        if state.ui.pane_manager.panes[pane_index]
            .get_current_path()
            .is_synthetic_view()
        {
            Self::warn_and_restore(state, crate::fl!("toast-synthetic-view-not-writable"));
            return false;
        }
        Self::writable_or_warn(state, fs)
    }

    /// 項目ごとに出所 FS を持つ選択に対する [`Self::writable_or_warn`]（#1644）。
    ///
    /// **1 つでも**書き込み不可があれば警告して偽を返す。move は出所の削除を伴うので、消せない
    /// 項目が 1 件混ざっていればその選択の move は成立しない（`evaluate_drop` の `SrcReadOnly`
    /// と同じ規則）。「書き込み可の項目だけ動かす」にはしない——利用者が選んだ集合と実際に
    /// 動くものがずれる。
    pub(super) fn sources_writable_or_warn(
        state: &mut WindowState,
        sources: &[TransferSource],
    ) -> bool {
        if sources.iter().all(|s| s.fs.as_writable().is_some()) {
            return true;
        }
        Self::warn_and_restore(state, crate::fl!("toast-readonly-location"));
        false
    }

    /// 警告トーストを出してフォーカスを一覧へ戻す（書き込み系ガード・分割・結合の早期 return 用）。
    pub(super) fn warn_and_restore(state: &mut WindowState, message: String) {
        use crate::presentation::components::toast_notification::ToastOptions;
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
        LayoutController::restore_focus(state);
    }

    /// 出所を組めなかったこと（FS を引けない・出所にできない場所, [`SourceResolveFailure`]）を
    /// 利用者に伝え、フォーカスを一覧へ戻す（#2115）。
    ///
    /// 転送・リンク作成・登録フォルダーへの転送・削除・圧縮・展開・改名・引き上げの**唯一の出し口**。入口ごとに
    /// 文言を持つと、入口が増えたときに無音の no-op が戻る（削除と圧縮が実際にそうなっていた）。
    /// モーダルにしているのは転送（#1545）が元から使っている見せ方で、単体テストからも
    /// `with_modal_pump` 越しに観測できるため。D&D は対象外——可否はカーソル（`drop_effect_at`）
    /// が示し、投入側は Eligible 以外を黙殺する方針。
    pub(super) fn notify_source_resolve_failure(
        state: &mut WindowState,
        window: HWND,
        failure: &SourceResolveFailure,
    ) {
        crate::presentation::error_notification::ErrorPresenter::post_message(
            window,
            &crate::fl!("error-title-default"),
            &failure.message(),
        );
        LayoutController::restore_focus(state);
    }

    /// 選択ファイルを指定サイズのパートへ分割する（#868）。
    ///
    /// パートは**カレントフォルダー**へ `<名前>.001`, `.002`, … として作られ、元ファイルは
    /// そのまま残る。ダイアログは投函して開く（#1942）。
    pub fn handle_split_file(state: &mut WindowState, window: HWND) {
        let Some(item) = Self::single_selected_file(state) else {
            Self::warn_and_restore(state, crate::fl!("toast-split-needs-single-file"));
            return;
        };

        let active_idx = state.ui.pane_manager.active_pane_index();
        // FS 境界のパスを渡す（圧縮 #866 と同じ規約）。
        let dest_dir = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .fs_boundary_path();
        let active_fs = state.ui.pane_manager.panes[active_idx].get_current_fs();

        // 書き込めない場所（アーカイブ内・検索結果など）は、ダイアログを出す前に不可を伝える（#468）。
        if !Self::can_write_to_current(state, &active_fs) {
            Self::warn_and_restore(state, crate::fl!("toast-split-unsupported"));
            return;
        }

        Self::post_modal(
            window,
            ModalDialogKind::Split {
                request: Box::new(SplitRequest {
                    item,
                    dest_dir,
                    active_fs,
                }),
            },
        );
    }

    /// 分割の条件を尋ね、ジョブを投入する（[`ModalDialogKind::Split`] の配送先, #1942）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn open_split_dialog(window: HWND, request: SplitRequest) {
        use crate::domain::split_size::{DEFAULT_PRESET_INDEX, PRESETS, parse_split_size};

        let SplitRequest {
            item,
            dest_dir,
            active_fs,
        } = request;

        // --- 1. 開く前 ---
        let Some(ctx) = (unsafe { popup_host::state_of(window) })
            .map(|state| OperationContext::from_state(state))
        else {
            return;
        };
        let initial_size = PRESETS[DEFAULT_PRESET_INDEX].display_with_note(
            PRESETS[DEFAULT_PRESET_INDEX]
                .note_key
                .map(crate::infrastructure::i18n::tr)
                .as_deref(),
        );
        let choices: Vec<String> = PRESETS
            .iter()
            .map(|p| {
                p.display_with_note(p.note_key.map(crate::infrastructure::i18n::tr).as_deref())
            })
            .collect();

        // --- 2. モーダル中: 借用ゼロ ---
        let chosen = ctx
            .dialog_service
            .show_split_dialog(
                window,
                crate::fl!("op-split-title").as_str(),
                &item.name,
                &initial_size,
                &choices,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_split_dialog failed: {}", e);
                None
            })
            .filter(|(name, _)| !name.is_empty());

        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some((base_name, size_text)) = chosen else {
            LayoutController::restore_focus(state);
            return;
        };

        // 読めないサイズはジョブを起こさずここで返す。ジョブにすると進捗ダイアログが一瞬
        // 開いてから失敗し、何を直せばよいのかが伝わりにくい。
        let Some(part_size) = parse_split_size(&size_text) else {
            Self::warn_and_restore(
                state,
                crate::fl!("toast-split-invalid-size", size = size_text.clone()),
            );
            return;
        };

        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-split"))
                .with_target(summarize_targets(std::slice::from_ref(&item.name), None)),
        );
        Self::with_job_manager(state, |jm| {
            jm.request_split_file(
                item.path, active_fs, dest_dir, base_name, item.size, part_size, size_text,
            )
        });
        LayoutController::restore_focus(state);
    }

    /// 選択したパートと同じ基底名の連番を 1 本のファイルへ結合する（#868）。
    ///
    /// 途中のパートを選んでも結合は `.001` から始まる。連番が欠けていればジョブ側が
    /// [`AppError::SplitPartsMissing`](crate::domain::error::AppError::SplitPartsMissing) で
    /// 止める（半端なファイルを作らない）。ダイアログは投函して開く（#1942）。
    pub fn handle_join_files(state: &mut WindowState, window: HWND) {
        use crate::domain::split_size::parse_part_name;

        let Some(item) = Self::single_selected_file(state) else {
            Self::warn_and_restore(state, crate::fl!("toast-join-needs-single-file"));
            return;
        };

        // 連番でない名前はここで返す。出力名の既定値が作れず、ジョブにしても同じ結論になる。
        let Some((base, _)) = parse_part_name(&item.name) else {
            Self::warn_and_restore(
                state,
                crate::fl!("toast-join-not-a-part", name = item.name.clone()),
            );
            return;
        };
        let default_name = base.to_string();

        let active_idx = state.ui.pane_manager.active_pane_index();
        let dest_dir = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .fs_boundary_path();
        let active_fs = state.ui.pane_manager.panes[active_idx].get_current_fs();

        if !Self::can_write_to_current(state, &active_fs) {
            Self::warn_and_restore(state, crate::fl!("toast-join-unsupported"));
            return;
        }

        Self::post_modal(
            window,
            ModalDialogKind::Join {
                first_part: item.name,
                default_name,
                dest_dir,
                active_fs,
            },
        );
    }

    /// 結合後の名前を尋ね、ジョブを投入する（[`ModalDialogKind::Join`] の配送先, #1942）。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn open_join_dialog(
        window: HWND,
        first_part: String,
        default_name: String,
        dest_dir: PathBuf,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) {
        // --- 1. 開く前 ---
        let Some(ctx) = (unsafe { popup_host::state_of(window) })
            .map(|state| OperationContext::from_state(state))
        else {
            return;
        };
        // --- 2. モーダル中: 借用ゼロ ---
        let out_name = ctx
            .dialog_service
            .show_input_dialog(
                window,
                crate::fl!("op-join-title").as_str(),
                &default_name,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_input_dialog failed: {}", e);
                None::<String>
            })
            .filter(|name| !name.is_empty());
        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some(out_name) = out_name {
            state.ui.current_op_label = Some(
                OpLabel::new(crate::fl!("progress-operation-join"))
                    .with_target(summarize_targets(std::slice::from_ref(&out_name), None)),
            );
            Self::with_job_manager(state, |jm| {
                jm.request_join_files(first_part, active_fs, dest_dir, out_name)
            });
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_file_op_cancel(
        state: &mut WindowState,
        id: crate::application::job_manager::JobId,
    ) {
        if let Some(jm) = state.services.job_manager.as_ref() {
            jm.request_cancel(id);
        }
    }

    /// ごみ箱の選択項目を元の場所へ戻す（#563 / #1326）。
    ///
    /// ジョブを起こさない＝完了通知を持たないので、履歴への記録もここで積む（#1784）。積まないと
    /// 直後の `Z` が一つ前の無関係な操作を取り消す（#541 の柱・#1758 / #1765 と同じ失敗）。
    /// 積むのは**実際に戻ったと確かめたとき**だけ——`undelete` は衝突ダイアログをキャンセル
    /// されても `Ok` を返すので、戻り値ではなく実績（[`RestoreOutcome::restored_any`]）で決める。
    ///
    /// [`RestoreOutcome::restored_any`]: crate::domain::file_system::RestoreOutcome::restored_any
    pub fn handle_restore_items(state: &mut WindowState, window: HWND) {
        let paths = Self::get_selected_paths(state);
        if paths.is_empty() {
            // 圧縮（#1274）と同じ理由でフォーカスを戻す。ごみ箱の一覧でも `..` にカーソルが
            // あるだけの状態がここへ来る。
            LayoutController::restore_focus(state);
            return;
        }

        let active_idx = state.ui.pane_manager.active_pane_index();
        let active_fs = state.ui.pane_manager.panes[active_idx].get_current_fs();

        if let Some(shell_fs) = active_fs.as_shell_actionable() {
            let (outcome, result) = shell_fs.restore_items(&paths, Some(window.0 as isize));
            // 一部だけ戻って `Err` で終わった回も積む——戻った分は実際に動いている（#1764）。
            if outcome.restored_any {
                UndoController::record_forward_opaque(state, file_op::RESTORE_ITEMS);
            }
            if let Err(e) = result {
                let title = crate::fl!("error-title-with-op", opname = "restore");
                crate::presentation::error_notification::ErrorPresenter::post_notify(
                    window, &title, &e,
                );
            }
        }

        // ここは同期実行の後始末で、完了通知（job_id / op_type）を持たない経路。
        // ツリー由来の投入記録は消費しない（対応するジョブの完了で消費される）。
        Self::refresh_ui_after_op(state, window, None);
    }

    /// ごみ箱の全項目を元の場所へ戻す（#1326）。
    ///
    /// 選択に依らずごみ箱の中身すべてが対象なので、[`Self::handle_restore_items`] と違い
    /// 一覧の選択は見ない。対象の列挙と復元はジョブのワーカースレッドで走らせる——ごみ箱は
    /// 実測 3300 件超になることがあり（#1571）、UI スレッドで列挙すると固まる。
    ///
    /// FS はカレントではなく [`shell_fs`](crate::presentation::windows::window_state::Services)
    /// を使う。対象がごみ箱そのもので、アクティブペインが何を開いているかに依らないため。
    ///
    /// 履歴は完了通知の側が積む（#1784）。ジョブが実績を `TransferUndoInfo::changed_any` へ載せ、
    /// `UndoController::has_mutation_evidence` がそれだけを見る——このコマンドは**空のごみ箱でも
    /// 実行できる**ので、成功を実変更の代理にすると 1 件も無いのに履歴へ積まれる。
    pub fn handle_restore_all_items(state: &mut WindowState, window: HWND) {
        let shell_fs = state.services.shell_fs.clone();
        state.ui.current_op_label =
            Some(OpLabel::new(crate::fl!("progress-operation-restore-all")));
        Self::with_job_manager(state, |jm| {
            Some(jm.request_restore_all_items(shell_fs, Some(window.into())))
        });
        LayoutController::restore_focus(state);
    }

    /// ごみ箱を空にする（#1326）。
    ///
    /// 確認・進捗・完了音はシェルが出すので、アプリ側の確認ダイアログは重ねない。同期実行
    /// （UI スレッド）なのは、シェルの確認ダイアログがモーダルで出ている間ユーザーは他の
    /// 操作をしないため——ジョブへ載せると、確認ダイアログだけが別スレッドから浮く。
    ///
    /// ジョブを起こさない＝完了通知を持たないので、履歴への記録もここで積む（#1765）。
    pub fn handle_empty_recycle_bin(state: &mut WindowState, window: HWND) {
        let shell_fs = state.services.shell_fs.clone();
        if let Some(shell) = shell_fs.as_shell_actionable() {
            let (outcome, result) = shell.empty_recycle_bin(Some(window.0 as isize));
            // 恒久削除なので戻せない。実際に空にしたときだけ**記録だけを積む**（#1765）。
            // `SHEmptyRecycleBin` はキャンセルでも `Ok` を返すため、戻り値ではなく実績で決める
            // ——キャンセルでも積むと、何もしていない操作で `Z` が塞がれる。
            if outcome.deleted_any {
                UndoController::record_forward_opaque(state, file_op::DELETE_ITEMS);
            }
            if let Err(e) = result {
                let title = crate::fl!("error-title-with-op", opname = "empty-recycle-bin");
                crate::presentation::error_notification::ErrorPresenter::post_notify(
                    window, &title, &e,
                );
            }
        }

        // 空にした後のごみ箱を開いたままにしない（同期実行なので完了通知は来ない）。
        // **ごみ箱を開いているときだけ**再列挙する。このコマンドはどこからでも実行できる
        // （`enabled: always`）ので、無条件に再列挙するとカレントが SMB / クラウドのときに
        // 無関係な列挙を強いる——`Path::exists()` が SMB で数十秒ブロックした実測がある（#1198）。
        if state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
            .get_current_path()
            .is_recycle_bin()
        {
            Self::refresh_ui_after_op(state, window, None);
        } else {
            LayoutController::restore_focus(state);
        }
    }

    /// 仮想ごみ箱の復元画面（#2714）を開く。開かず投函する——ここは `&mut WindowState` を
    /// 握った文脈で、モーダルループを回すと再入した `wnd_proc` が作る借用と重なる（#1942）。
    ///
    /// 退避フォルダーを一覧で開く動作（#1434 のこのコマンドの元の動作）は、画面の
    /// ［フォルダーを開く］（[`Self::open_virtual_trash_folder`]）へ移した。
    pub fn handle_go_virtual_trash(_state: &mut WindowState, window: HWND) {
        Self::post_modal(window, ModalDialogKind::VirtualTrash);
    }

    /// アクティブペインで仮想ごみ箱の退避フォルダー（#1434）を開く（復元画面の
    /// ［フォルダーを開く］）。
    ///
    /// 退避フォルダーは exe の隣のローカルフォルダーなので、存在確認は UI スレッドで行ってよい。
    /// まだ無いとき（一度も退避していない）は**作らずに**トーストで伝える。
    pub fn open_virtual_trash_folder(state: &mut WindowState, window: HWND) {
        let dir = crate::infrastructure::app_paths::virtual_trash_dir();
        Self::open_virtual_trash_at(state, window, dir);
    }

    /// 復元画面で選んだ退避を元の場所へ戻す（#2714）。退避単位ごとに 1 本のジョブ。
    ///
    /// 元の FS は manifest に記録した場所からアクティブペインのナビゲーターで引き当てる。接続が
    /// 登録されていない（`ConnectionNotRegistered`）など引き当てられない単位は**投入せず**、
    /// 項目名を添えて知らせる——退避側には触れないので、接続してから開き直せば戻せる。
    ///
    /// 履歴文脈は付けない。完了時に `Opaque` として積まれる（`RESTORE_ITEMS` の実変更, #1784）
    /// ——戻した物を消す逆操作は持たないが、積まないと直後の `Z` が一つ前の無関係な操作を
    /// 取り消す（#541 の柱）。
    pub fn submit_virtual_trash_restore(
        state: &mut WindowState,
        window: HWND,
        groups: Vec<crate::presentation::components::virtual_trash::RestoreGroup>,
        local_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        for group in groups {
            let resolved = state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .navigator
                .resolve_fs(&group.location);
            let fs = match resolved {
                Ok(fs) => fs,
                Err(e) => {
                    let title = crate::fl!(
                        "virtual-trash-error-restore-title",
                        names = summarize_targets(&group.names, None)
                    );
                    crate::presentation::error_notification::ErrorPresenter::post_notify(
                        window, &title, &e,
                    );
                    continue;
                }
            };
            state.ui.current_op_label = Some(OpLabel::new(crate::fl!("op-restore-title")));
            if let Some(label) = state.ui.current_op_label.as_mut() {
                label.target = Some(summarize_targets(&group.names, None));
            }
            let local_fs = local_fs.clone();
            Self::with_job_manager(state, |jm| {
                jm.request_restore_virtual_trash(
                    group.items,
                    Vec::new(),
                    fs,
                    local_fs,
                    Some(window.into()),
                )
            });
        }
        LayoutController::restore_focus(state);
    }

    /// 復元画面の［完全に削除］［すべて空にする］（#2714）。確認は済んでいる。
    ///
    /// 仮想ごみ箱の中身は利用者の実体ではないので履歴に積まない（`DISCARD_VIRTUAL_TRASH` は
    /// 記録対象外）。積むと、直前の削除の `Z` が無関係な片付けに塞がれる。
    pub fn submit_virtual_trash_discard(
        state: &mut WindowState,
        window: HWND,
        targets: Vec<PathBuf>,
        root: PathBuf,
        local_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) {
        state.ui.current_op_label =
            Some(OpLabel::new(crate::fl!("op-discard-virtual-trash-title")));
        Self::with_job_manager(state, |jm| {
            jm.request_discard_virtual_trash(targets, root, local_fs, Some(window.into()))
        });
        LayoutController::restore_focus(state);
    }

    fn open_virtual_trash_at(state: &mut WindowState, window: HWND, dir: PathBuf) {
        if !dir.is_dir() {
            use crate::presentation::components::toast_notification::ToastOptions;
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::info(crate::fl!(
                    "toast-virtual-trash-not-created"
                )));
            }
            LayoutController::restore_focus(state);
            return;
        }
        let active_idx = state.ui.pane_manager.active_pane_index();
        NavigationController::navigate_to_path(
            state,
            window,
            active_idx,
            VirtualPath::Physical(dir),
            Some(String::new()),
        );
    }

    /// アクティブペインでごみ箱を開く（#1326）。
    ///
    /// ツリーのごみ箱ノードと同じ行き先（`VirtualPath::Shell`）へ、通常のナビゲーション経路で
    /// 移動する。ツリーを隠していても復元へ辿り着けるようにするための 2 本目の入口。
    pub fn handle_go_recycle_bin(state: &mut WindowState, window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        NavigationController::navigate_to_path(
            state,
            window,
            active_idx,
            crate::domain::virtual_path::VirtualPath::Shell(
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
            ),
            Some(String::new()),
        );
    }
}

/// 作成したフォルダー（`parent` の下の `name`）の場所を、各段の実パス `chain`（親に近い順、
/// 末尾が作ったフォルダー）から組む（#1412 / #1483）。
///
/// `name` は 1 項目の階層入力（#1365）なら `a\b\c` の形で、`chain` は同じ段数を持つ。子は
/// **1 段ずつ、その段の実パスで**結ぶ——`join` へ `a\b` を丸ごと渡すと接続型 FS では `\` 入りの
/// 1 つの名前になり、中間を名前だけで組むと id ベースのクラウド（Google Drive / Box）では
/// 祖先の鎖に実 id の無い段が混ざって、`..` やパンくずで戻った先を列挙できない。
///
/// 段数が合わない（単一作成で、名前に区切りを含まない）ときは末尾を名前全体で結ぶ。
pub(super) fn created_dir_location(
    parent: &VirtualPath,
    chain: &[PathBuf],
    name: &str,
) -> VirtualPath {
    let segments: Vec<&str> = name.split('\\').collect();
    if segments.len() == chain.len() {
        return segments
            .iter()
            .zip(chain)
            .fold(parent.clone(), |dir, (seg, actual)| {
                dir.child_for_listing_item(&actual.to_string_lossy(), seg)
            });
    }
    let last = chain
        .last()
        .map(|p| p.to_string_lossy())
        .unwrap_or_default();
    parent.child_for_listing_item(&last, name)
}

/// `(パス, 表示名)` の列を、同順の 2 本の列へ開く（全項目が同一 FS の経路で使う）。
fn unzip_items(items: Vec<(PathBuf, String)>) -> (Vec<PathBuf>, Vec<String>) {
    items.into_iter().unzip()
}

/// 項目列を `(パス列, 表示名列)` へ開く（ショートカット作成など FS を要さない経路用）。
fn unzip_sources(sources: &[TransferSource]) -> (Vec<PathBuf>, Vec<String>) {
    sources
        .iter()
        .map(|s| (s.path.clone(), s.name.clone()))
        .unzip()
}

/// Shell 一覧（`shell:Desktop` 等）の選択行が共有する親フォルダー（#2408 / #2414）。
///
/// 行は実パスで、`shell:Desktop` はユーザーとパブリックのデスクトップが混在する。親が全行で
/// 一致するときだけ `Some`、割れている・親の無い行がある・行が空なら `None`（規則は
/// [`common_parent`] そのもの）。
fn shell_listing_common_parent(items: &[SelectionEntry]) -> Option<PathBuf> {
    let paths: Vec<PathBuf> = items.iter().map(|(p, _, _, _)| p.clone()).collect();
    common_parent(&paths)
}

/// `paths` の全要素が同一の親ディレクトリを持つときその親を返す。空・親なし・親が割れている
/// ときは `None`。外部ドロップ（#588）の move Undo 戻し先の確定に使う（単一親のときのみ可逆）。
fn common_parent(paths: &[PathBuf]) -> Option<PathBuf> {
    let mut iter = paths.iter().map(|p| p.parent());
    let first = iter.next().flatten()?;
    if iter.all(|p| p == Some(first)) {
        Some(first.to_path_buf())
    } else {
        None
    }
}

/// 修飾なしドロップの既定 copy/move 判定。同一 FS かつ同一ボリューム（ドライブ）なら移動、
/// それ以外はコピー。ボリュームが判定できない（非ローカル等）場合は同一 FS なら移動とする。
///
/// **全ソースを見る**（#1644 レビュー P2）。1 回の選択が複数ボリュームにまたがりうるため
/// ——横断集約一覧（`pinned://`）では `C:\…` と `D:\…` のピンを同時に選べ、どちらも共有
/// ローカル FS なので `same_fs` は真になる。先頭 1 件で決めると、宛先が `C:\dest` のとき
/// **並び順で結果が変わる**（C: が先頭ならバッチ全体が move ＝ D: の項目まで出所が消え、
/// D: が先頭なら copy）。1 件でも別ボリュームがあれば copy へ倒す。
///
/// 効果は選択全体で 1 つに決める（Explorer も同じ）。項目ごとに move/copy を混ぜると、
/// 可否カーソルが提示する 1 つの効果と実際の操作が食い違う。
fn default_is_move<'a>(
    same_fs: bool,
    srcs: impl IntoIterator<Item = &'a std::path::Path>,
    dst: &std::path::Path,
) -> bool {
    if !same_fs {
        return false;
    }
    let Some(dest_volume) = volume_of(dst) else {
        // 宛先のボリュームが分からない（非ローカル）なら、同一 FS なので move。
        return true;
    };
    srcs.into_iter().all(|p| match volume_of(p) {
        Some(v) => v.eq_ignore_ascii_case(&dest_volume),
        // ボリュームを判定できない source は宛先と同一とみなす（従来と同じ）。
        None => true,
    })
}

/// 貼り付け（#873）の move が **全トップレベル項目について完了したか**（Win32 非依存・純粋）。
///
/// ジョブ結果が `Ok` でも「全部 move された」とは限らない。ストリーミング経路は競合の
/// `Skipped` やディレクトリの `CopiedPartial` があっても `Ok(())` を返し、ネイティブ経路も
/// 一部スキップは実宛先件数の不足になるだけでジョブ自体は成功する。どちらの経路でも
/// **完全に転送できたトップレベル項目だけ** `TransferUndoInfo.items` に積まれるため、件数が
/// 投入時の `top_level` と一致することが「全件の宛先ができた」ことの根拠になる。
///
/// 加えて `move_source_retained`（出所削除に失敗し「コピー済みだが出所も残る」中間状態）を
/// 弾く。この状態は move が完了していないので、切り取り元へ完了を申告してはいけない。
///
/// 上書き（`overwrote`）は Undo できないだけで move 自体は成立しているため、ここでは見ない
/// （`clean` を条件にすると通常の上書き貼り付けで申告できなくなる）。
///
/// 判定できないとき（`transfer_undo` が無い）は **申告しない**。取りこぼしても切り取り元の
/// 表示が残るだけだが、誤って申告すると移動されていない項目まで完了扱いになる。
/// `path` / `fs` の組がローカルの物理フォルダー（書き込める）か（#882 / #884 / #1367）。
/// [`FileOperationController::local_physical_dest_ok`] はカレントを、スマートペーストは貼り付けの
/// 宛先（選択フォルダーのこともある）を、この 1 本で判定する。ごみ箱（`VirtualPath::Shell`）は
/// ローカル FS を共有するのでパス種別の方で外れる。
fn is_local_physical_dest(
    path: &VirtualPath,
    fs: &std::sync::Arc<dyn crate::domain::FileSystem>,
    local_fs: &dyn crate::domain::FileSystem,
) -> bool {
    path.is_physical() && is_same_filesystem(fs.as_ref(), local_fs) && fs.as_writable().is_some()
}

pub(super) fn paste_move_completed(
    top_level: usize,
    info: Option<&crate::application::job_manager::TransferUndoInfo>,
) -> bool {
    match info {
        Some(i) => i.items.len() == top_level && !i.move_source_retained,
        None => false,
    }
}

/// パス先頭のボリューム（ドライブ）プレフィックス文字列。ローカル絶対パス以外は `None`。
fn volume_of(p: &std::path::Path) -> Option<String> {
    use std::path::Component;
    match p.components().next() {
        Some(Component::Prefix(pre)) => Some(pre.as_os_str().to_string_lossy().to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::modal_pump::with_modal_pump;
    use std::path::Path;

    /// #1987: 転送の確認文で双方向制御文字を開く。
    ///
    /// `fl!` は `set_use_isolating(false)`（`i18n.rs`）なので挿入値を FSI/PDI で囲まない。
    /// 名前に `U+202E` が残ると**その先の宛先パスまで反転して**「`photoexe.png` を `…\pmeT\`
    /// へ移動しますか」という、名前も行き先も偽の文になる。ここは転送を許すかどうかを
    /// 決める最後の画面なので、上書き確認・削除確認と同じ扱いにする。
    #[test]
    fn the_transfer_confirmation_opens_bidi_controls() {
        use crate::domain::FileSystem;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        // `fl!` は未初期化だとメッセージ ID をそのまま返し、`{$name}` が展開されない
        // （＝どの綴りが載ったかを検査できない）。既に初期化済みならエラーは無視でよい。
        crate::tests::i18n::init_i18n();

        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let sources = TransferSource::all_from(
            vec![PathBuf::from("C:\\src\\photo\u{202E}gnp.exe")],
            vec!["photo\u{202E}gnp.exe".to_string()],
            &fs,
        );
        let (_, message) = FileOperationController::transfer_confirm_text(
            true,
            &sources,
            &VirtualPath::from_string("D:\\dest"),
        );
        assert!(message.contains("photo<U+202E>gnp.exe"), "{message}");
        assert!(!message.contains('\u{202E}'), "制御文字が残っている");
    }

    /// 宛先の綴りも開く（PR#2070 レビュー）。Windows のフォルダー名には `U+202E` を置ける
    /// ので、悪意あるカレント名で確認文の宛先以降（引き上げなら「空になったフォルダーを削除
    /// します」）の見え方を反転できる。素の転送と引き上げ、1 件と複数件の 4 通りで見る。
    #[test]
    fn the_transfer_confirmation_opens_bidi_controls_in_the_destination() {
        use crate::domain::FileSystem;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        crate::tests::i18n::init_i18n();

        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let dest = VirtualPath::from_string("D:\\dest\u{202E}pmet");
        let plain = TransferSource::all_from(
            vec![PathBuf::from("C:\\src\\a"), PathBuf::from("C:\\src\\b")],
            vec!["a".to_string(), "b".to_string()],
            &fs,
        );
        let lifted: Vec<TransferSource> = plain
            .iter()
            .cloned()
            .map(|s| s.with_descend(Some(Descend::Lift)))
            .collect();
        for sources in [&plain[..1], &plain[..], &lifted[..1], &lifted[..]] {
            let (_, message) = FileOperationController::transfer_confirm_text(true, sources, &dest);
            assert!(message.contains("dest<U+202E>pmet"), "{message}");
            assert!(
                !message.contains('\u{202E}'),
                "宛先に制御文字が残っている: {message}"
            );
        }
    }

    /// [`FileOperationController::lifts_contents`] は [`Descend::Lift`] を載せた列だけを見る
    /// （#1439）。`Flatten` や `None` は集中複写 / 素の転送であり、引き上げの確認を巻き添えに
    /// してはいけない。
    #[test]
    fn lifts_contents_sees_only_the_lift_instruction() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let base = TransferSource::all_from(
            vec![PathBuf::from("C:\\src\\dir")],
            vec!["dir".to_string()],
            &fs,
        );

        let lift: Vec<TransferSource> = base
            .clone()
            .into_iter()
            .map(|s| s.with_descend(Some(Descend::Lift)))
            .collect();
        assert!(
            FileOperationController::lifts_contents(&lift),
            "Lift を載せた列は真であるべき"
        );

        let flatten: Vec<TransferSource> = base
            .clone()
            .into_iter()
            .map(|s| s.with_descend(Some(Descend::Flatten { separator: '_' })))
            .collect();
        assert!(
            !FileOperationController::lifts_contents(&flatten),
            "Flatten を載せた列は偽であるべき"
        );

        assert!(
            !FileOperationController::lifts_contents(&base),
            "descend の無い列は偽であるべき"
        );
    }

    /// 引き上げ（#1439）の確認文は専用の文言（`confirm-lift*`）を使う（#1439）。
    ///
    /// 落ちる条件: 素の移動の文言（`confirm-transfer-move*`）が選ばれる（「空になった
    /// フォルダーを削除する」ことが伝わらない）。
    #[test]
    fn the_confirm_text_names_the_lift_when_a_source_lifts() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        crate::tests::i18n::init_i18n();

        let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let dest = VirtualPath::from_string("C:\\dest");

        let one: Vec<TransferSource> = TransferSource::all_from(
            vec![PathBuf::from("C:\\src\\dir")],
            vec!["dir".to_string()],
            &fs,
        )
        .into_iter()
        .map(|s| s.with_descend(Some(Descend::Lift)))
        .collect();
        let (title, body) = FileOperationController::transfer_confirm_text(true, &one, &dest);
        assert_eq!(title, crate::fl!("confirm-lift-title"));
        assert!(body.contains("dir"), "{body}");
        assert!(body.contains("C:\\dest"), "{body}");

        let many: Vec<TransferSource> = TransferSource::all_from(
            vec![PathBuf::from("C:\\src\\a"), PathBuf::from("C:\\src\\b")],
            vec!["a".to_string(), "b".to_string()],
            &fs,
        )
        .into_iter()
        .map(|s| s.with_descend(Some(Descend::Lift)))
        .collect();
        let (title, body) = FileOperationController::transfer_confirm_text(true, &many, &dest);
        assert_eq!(title, crate::fl!("confirm-lift-title"));
        assert!(body.contains('2'), "{body}");
    }

    /// ショートカット生成計画（#882, #590）の一意化。基底名は Explorer 準拠の
    /// 「`<元名> - ショートカット.lnk`」で、**既存の `.lnk`** とも **同一操作内で確定済みの分**
    /// とも衝突させない。連番は投入前に確定させる必要がある（Undo が生成物を特定できるように
    /// するため, #541 と同方針）ので、`fs.exists` だけでは足りず `taken` も見る。
    #[test]
    fn plan_shortcuts_numbers_around_existing_and_planned() {
        use crate::tests::mocks::MockFileSystem;

        crate::tests::i18n::init_i18n();
        // 接尾辞は i18n（`shortcut-name-suffix`）由来なので、期待値も同じ値から組む。
        let suffix = crate::fl!("shortcut-name-suffix");
        let existing = format!("C:\\dir\\a.txt{suffix}.lnk");
        let fs = MockFileSystem::new(vec![existing.as_str()]);

        let targets = vec![
            (PathBuf::from("C:\\src\\a.txt"), "a.txt".to_string()),
            // 同じ名前をもう 1 件。まだ実体は無いが `taken` で衝突を避ける。
            (PathBuf::from("C:\\other\\a.txt"), "a.txt".to_string()),
        ];
        let plan =
            FileOperationController::plan_shortcuts(&fs, std::path::Path::new("C:\\dir"), &targets);

        assert_eq!(
            plan,
            vec![
                (
                    PathBuf::from("C:\\src\\a.txt"),
                    PathBuf::from(format!("C:\\dir\\a.txt{suffix} (2).lnk")),
                ),
                (
                    PathBuf::from("C:\\other\\a.txt"),
                    PathBuf::from(format!("C:\\dir\\a.txt{suffix} (3).lnk")),
                ),
            ],
            "既存 `.lnk` と計画済みの分の両方を避けて連番が付くべき"
        );
    }

    /// テンプレートから作るファイル名の連番規則（#884）。連番は**拡張子の手前**へ入れること。
    ///
    /// 末尾に付けると `新しいテキスト ドキュメント.txt (2)` になり、拡張子が変わって関連付けが
    /// 外れる（Explorer は `... (2).txt`）。i18n には触れない純関数を直接検証する——`fl!` は
    /// 翻訳ローダー未初期化だとキー文字列を返すため、基底名込みで検証するとテストの単体実行が
    /// 他テストによるローダー初期化の有無で揺れる（PR #1067 レビュー P2）。
    #[test]
    fn unique_name_with_stem_inserts_counter_before_extension() {
        let stem = "新しいテキスト ドキュメント";
        let base = FileOperationController::unique_name_with_stem(stem, ".txt", |_| false);
        assert_eq!(base, "新しいテキスト ドキュメント.txt");

        // 基底と (2) が既存なら (3) まで送る。
        let taken = [base.clone(), format!("{stem} (2).txt")];
        let next = FileOperationController::unique_name_with_stem(stem, ".txt", |n| {
            taken.iter().any(|t| t == n)
        });
        assert_eq!(next, "新しいテキスト ドキュメント (3).txt");
    }

    /// 拡張子の無い基底名でも壊れないこと（`ShellNew` は拡張子キー配下にしか無いので実際には
    /// 起きないが、命名規則が拡張子の有無に依存していないことを示す）。
    #[test]
    fn unique_name_with_stem_handles_dotless_extension() {
        let first = FileOperationController::unique_name_with_stem("Thing", "", |_| false);
        assert_eq!(first, "Thing");
        let second =
            FileOperationController::unique_name_with_stem("Thing", "", |n| n == first.as_str());
        assert_eq!(second, "Thing (2)");
    }

    /// 基底名は `ShellNew\ItemName` を優先すること（#884）。i18n の「新しい〜」は
    /// `ItemName` が無いときのフォールバック。
    #[test]
    fn unique_template_name_prefers_registry_item_name() {
        use crate::domain::shell_new::{ShellNewContent, ShellNewTemplate};

        let template = ShellNewTemplate {
            extension: ".zip".to_string(),
            display_name: "圧縮 (zip 形式) フォルダー".to_string(),
            item_name: Some("新しい圧縮された (ZIP) フォルダー".to_string()),
            content: ShellNewContent::Data(vec![]),
        };
        assert_eq!(
            FileOperationController::unique_template_name(&template, |_| false),
            "新しい圧縮された (ZIP) フォルダー.zip",
            "メニュー表示名（display_name）ではなく ItemName を使う"
        );
    }

    /// テンプレート作成の履歴は中身を保持すること（#884、PR #1067 レビュー P1）。
    ///
    /// `CreateKind::File` で記録すると Redo が `request_create_file`（空ファイル作成）へ落ち、
    /// `.zip` や Office のひな形が Undo → Redo で 0 バイトに化ける。`submit_forward` 側の
    /// 取り違えは列挙が網羅的なのでコンパイルが防ぐが、**どちらの種別で記録するか**は防げない。
    #[test]
    fn template_create_record_keeps_template_for_redo() {
        use crate::domain::shell_new::{ShellNewContent, ShellNewTemplate};
        use crate::presentation::windows::window_state::undo_controller::CreateKind;
        use crate::tests::mocks::MockFileSystem;

        let template = ShellNewTemplate {
            extension: ".zip".to_string(),
            display_name: "圧縮 (zip 形式) フォルダー".to_string(),
            item_name: Some("新しい圧縮された (ZIP) フォルダー".to_string()),
            content: ShellNewContent::Data(vec![0x50, 0x4B, 0x05, 0x06]),
        };
        let record = FileOperationController::template_create_record(
            std::sync::Arc::new(MockFileSystem::new(vec![])),
            std::path::Path::new("C:\\dir"),
            std::path::Path::new("C:\\dir\\new.zip"),
            "new.zip",
            &template,
        );

        let OperationRecord::Create { kind, .. } = record else {
            panic!("Create レコードで記録すること");
        };
        match kind {
            CreateKind::FromTemplate {
                parent,
                template: kept,
            } => {
                assert_eq!(parent, PathBuf::from("C:\\dir"));
                assert_eq!(
                    kept.content,
                    ShellNewContent::Data(vec![0x50, 0x4B, 0x05, 0x06]),
                    "Redo が同じ中身を書き戻せるようテンプレートごと持つ"
                );
            }
            _ => panic!("FromTemplate で記録すること（Redo が空ファイルになる）"),
        }
    }

    /// スマートペースト（#1367）の作成物は、名前が書式の基底＋拡張子で衝突時は `(2)` へ送られ、
    /// 記録は**貼り付けたバイト列ごと** `FromTemplate` で持つ（Redo が同じ中身を書き戻す）。
    /// スマートペースト（#1367）の宛先判定。ローカル FS の物理パスだけが通り、別の FS・
    /// ローカル FS を共有するシェル名前空間（ごみ箱など）は落ちる。
    #[test]
    fn local_physical_dest_needs_local_fs_and_physical_path() {
        use crate::tests::mocks::MockFileSystem;

        let local: std::sync::Arc<dyn crate::domain::FileSystem> =
            std::sync::Arc::new(MockFileSystem::new(vec![]));
        let other: std::sync::Arc<dyn crate::domain::FileSystem> =
            std::sync::Arc::new(MockFileSystem::new(vec![]));
        let dir = VirtualPath::Physical(PathBuf::from(r"C:\dir"));
        assert!(is_local_physical_dest(&dir, &local, local.as_ref()));
        assert!(
            !is_local_physical_dest(&dir, &other, local.as_ref()),
            "別の FS（クラウド・書庫）へは作らない"
        );
        assert!(
            !is_local_physical_dest(
                &VirtualPath::Shell("shell:RecycleBinFolder".to_string()),
                &local,
                local.as_ref()
            ),
            "ローカル FS を共有するシェル名前空間はパス種別で落とす"
        );
    }

    #[test]
    fn smart_paste_record_keeps_bytes_for_redo() {
        use crate::domain::shell_new::ShellNewContent;
        use crate::presentation::windows::window_state::undo_controller::CreateKind;
        use crate::tests::mocks::MockFileSystem;

        let template = FileOperationController::clipboard_content_template(
            "clip_20261018_090507".to_string(),
            ".txt",
            b"hello".to_vec(),
        );
        assert_eq!(
            FileOperationController::unique_template_name(&template, |_| false),
            "clip_20261018_090507.txt"
        );
        assert_eq!(
            FileOperationController::unique_template_name(&template, |n| n
                == "clip_20261018_090507.txt"),
            "clip_20261018_090507 (2).txt",
            "同じ秒の 2 回目は番号を送る"
        );

        let record = FileOperationController::template_create_record(
            std::sync::Arc::new(MockFileSystem::new(vec![])),
            std::path::Path::new(r"C:\dir"),
            std::path::Path::new(r"C:\dir\clip_20261018_090507.txt"),
            "clip_20261018_090507.txt",
            &template,
        );
        let OperationRecord::Create {
            kind: CreateKind::FromTemplate { template: kept, .. },
            ..
        } = record
        else {
            panic!("FromTemplate で記録すること（File だと Redo が 0 バイトになる）");
        };
        assert_eq!(kept.content, ShellNewContent::Data(b"hello".to_vec()));
    }

    /// 新規フォルダー作成の投入パスに `\` を混ぜないこと（#1086）。
    ///
    /// `dir.join(name)` は Windows で URL / サーバー絶対パス / ID チェーンにも `\` を挿す。
    /// 作成 API 自体は FS 側が `\` を吸収して通ってしまうため、退行しても実機では「作れた」
    /// ようにしか見えない（#1086 の実機検証で SharePoint / OneDrive / Dropbox とも作成成功）。
    /// **このテストだけが退行を捕まえられる**ので、投入パスと記録される `created` の両方を見る。
    ///
    /// 比較は必ず**文字列**で行うこと（#958 の罠）。Windows の `Path` は `/` と `\` を同じ
    /// 区切りとして分解するため、`PathBuf` 同士の `==` では `Folder1\新しいフォルダー` と
    /// `Folder1/新しいフォルダー` が等しくなり、退行を検出できない（`dir.join` へ戻して
    /// テストが通ってしまうことを実測）。
    #[test]
    fn create_dir_record_never_puts_backslash_in_fs_boundary_paths() {
        use crate::tests::mocks::MockFileSystem;

        // SharePoint / OneDrive / Dropbox の URL、WebDAV / FTP / SFTP のサーバー絶対パス、
        // Google Drive / Box の ID チェーン——FS 境界に来る「`/` 区切り」の全系統。
        for dir in [
            "https://example.sharepoint.com/Shared%20Documents/Folder1",
            "/dav/docs",
            "gdrive://root/0B1a",
            "box://0",
        ] {
            let record = FileOperationController::create_dir_record(
                std::sync::Arc::new(MockFileSystem::new(vec![])),
                std::path::Path::new(dir),
                "新しいフォルダー",
            );

            let OperationRecord::Create { created, kind, .. } = record else {
                panic!("Create レコードで記録すること");
            };
            assert_eq!(
                created.to_string_lossy(),
                format!("{dir}/新しいフォルダー"),
                "記録される created は `/` で連結する（`\\` 入りだと Graph で %5C 化する）: {dir}"
            );
            assert!(matches!(kind, CreateKind::Dir { .. }));
        }
    }

    /// 記録する親は**作成先そのもの**で、生成物から割り戻したものではない（#1855）。
    ///
    /// 名前に区切りが無いうちは両者が一致するので、**区切りを含む名前でしか差が出ない**——
    /// Google Drive は項目名に `/` と `\` を許すので、`gdrive://root/0B1a` の下に `a/b` を
    /// 作ると生成物は `gdrive://root/0B1a/a/b`、その `parent()` は `gdrive://root/0B1a/a`
    /// （実在しない id）になる。Redo はこの親から `create_dir(親, 名前)` を組み直すので、
    /// 割り戻す形へ戻ると存在しない場所へ作りに行く。
    #[test]
    fn create_dir_record_records_the_parent_it_was_given() {
        use crate::tests::mocks::MockFileSystem;

        for (dir, name) in [
            ("gdrive://root/0B1a", "a/b"),
            ("box://0", "2026/08 の記録"),
            ("https://example.sharepoint.com/Shared%20Documents", "普通"),
        ] {
            let record = FileOperationController::create_dir_record(
                std::sync::Arc::new(MockFileSystem::new(vec![])),
                std::path::Path::new(dir),
                name,
            );
            let OperationRecord::Create {
                kind, name: rec, ..
            } = record
            else {
                panic!("Create レコードで記録すること");
            };
            assert_eq!(rec, name, "名前も打たれたまま記録すること: {dir}");
            assert!(
                matches!(kind, CreateKind::Dir { parent } if parent == std::path::Path::new(dir)),
                "作成先の親をそのまま記録すること: {dir} / {name}"
            );
        }
    }

    /// ローカル物理パスは従来どおり OS 区切り（#1086 の修正で変えてはいけない側）。
    #[test]
    fn create_dir_record_keeps_os_separator_for_local_paths() {
        use crate::tests::mocks::MockFileSystem;

        let record = FileOperationController::create_dir_record(
            std::sync::Arc::new(MockFileSystem::new(vec![])),
            std::path::Path::new("C:\\dir"),
            "新しいフォルダー",
        );
        let OperationRecord::Create { created, .. } = record else {
            panic!("Create レコードで記録すること");
        };
        assert_eq!(created.to_string_lossy(), "C:\\dir\\新しいフォルダー");
    }

    /// 検索結果（`search://`, #482）のペインを模した状態を作る（#2256）。
    ///
    /// ペインの FS は**実物の `SearchFileSystem`** を据える。`as_writable()` の基底への委譲
    /// こそが「`writable_or_warn` だけでは検索結果を弾けない」根拠なので、そこをスタブで
    /// 模すと委譲が壊れても緑のままになる（`file_execute_controller.rs` の `search_state` と
    /// 同じ作法）。カレントも本番同様 `VirtualPath::Search` へ進める。
    fn search_state(base_fs: std::sync::Arc<crate::tests::mocks::MockFileSystem>) -> WindowState {
        use crate::application::navigator::{NavCommit, NavKind};
        use crate::domain::virtual_path::SearchQuery;
        use crate::infrastructure::search_filesystem::SearchFileSystem;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;

        let mut state = create_test_state_with_fs(base_fs.clone());
        let query = SearchQuery::new("a");
        let search_fs = std::sync::Arc::new(SearchFileSystem::new(
            base_fs,
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            query.clone(),
        ));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::Search {
                    base: Box::new(VirtualPath::from_physical(PathBuf::from("C:\\"))),
                    query: Box::new(query),
                },
                fs: search_fs,
                kind: NavKind::Push,
                target_name: None,
            });
        state
    }

    /// 検索結果ロケーションでは新規フォルダーを作れない（#2256）。
    ///
    /// `SearchFileSystem::as_writable()` は基底 FS へ委譲するので `writable_or_warn` だけでは
    /// 真になり、`search://…` という無効な正規 URL がそのまま基底へ渡ってしまう。
    #[test]
    fn create_dir_request_refuses_a_search_view() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let base = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut state = search_state(base);

        assert!(
            FileOperationController::create_dir_request(&mut state, false).is_none(),
            "検索結果ロケーションでは新規フォルダーを作れないこと"
        );
    }

    /// タグの横断集約ロケーション（`tag://{id}`, #1318）では新規フォルダーを作れない（#2256）。
    ///
    /// `TagAggregateFileSystem::as_writable()` は `None` なので `writable_or_warn` だけでも
    /// 弾ける——`real_dest_or_warn` が合成ビューの判定を先にしても壊れていないことの回帰。
    /// 合成ビューの判定を先にする理由（トーストの文言）は `create_dir_request_refuses_a_search_view`
    /// と対で読む。
    #[test]
    fn create_dir_request_refuses_a_tag_aggregate_view() {
        use crate::application::navigator::{NavCommit, NavKind};
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::TagColor;
        use crate::infrastructure::tag_aggregate_filesystem::TagAggregateFileSystem;
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let base = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut state = create_test_state_with_fs(base);
        let store = Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        state.ui.tags = TagState::new(store.clone());

        let resolver = state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .location_resolver();
        let tag_fs = Arc::new(TagAggregateFileSystem::new(store, tag.clone(), resolver));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::TagQuery {
                    id: tag.as_str().to_string(),
                },
                fs: tag_fs,
                kind: NavKind::Push,
                target_name: None,
            });

        assert!(
            FileOperationController::create_dir_request(&mut state, false).is_none(),
            "タグ集約ロケーションでは新規フォルダーを作れないこと"
        );
    }

    /// 検索結果ロケーションでは新規ファイルの作成ジョブが投入されない（#2256）。
    #[test]
    fn create_file_in_a_search_view_submits_nothing() {
        use crate::application::job_manager::JobManager;
        use crate::tests::mocks::MockFileSystem;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use std::sync::Arc;

        let base = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut state = search_state(base.clone());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(JobManager::new(notifier));

        FileOperationController::handle_create_file(&mut state, 0, HWND::default());

        assert!(
            state.ui.undo.pending.is_empty(),
            "検索結果ロケーションではジョブが投入されないこと（投入されれば Undo へ登録される）"
        );
        assert!(
            base.get_calls().is_empty(),
            "基底 FS へ作成要求が届いてはいけない: {:?}",
            base.get_calls()
        );
    }

    /// 検索結果ロケーションでは、各項目の元の親フォルダーを複製先にして名前解決ジョブが
    /// 投入される（#2261）。宛先組み立てそのものの正確さは
    /// `search_duplicate_targets_resolve_each_item_under_its_own_parent` と
    /// [`crate::application::navigator::item_location`] の `search_hit_parent_*` が単体で
    /// 検証するので、ここでは実行が通ること（拒否されないこと）を見る。
    #[test]
    fn duplicate_in_a_search_view_resolves_under_each_items_parent() {
        use crate::application::job_manager::JobManager;
        use crate::tests::mocks::MockFileSystem;
        use crate::tests::mocks::MockListView;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use std::sync::Arc;

        let base = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut state = search_state(base.clone());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(JobManager::new(notifier));

        let lv = MockListView::new();
        lv.model_items
            .lock()
            .unwrap()
            .push(crate::domain::FileItem::new(
                "a.txt".to_string(),
                PathBuf::from(r"C:\docs\a.txt"),
                crate::domain::FileType::File,
                0,
                None,
                0,
            ));
        lv.model_items
            .lock()
            .unwrap()
            .push(crate::domain::FileItem::new(
                "b.txt".to_string(),
                PathBuf::from(r"C:\other\b.txt"),
                crate::domain::FileType::File,
                0,
                None,
                0,
            ));
        *lv.item_count.lock().unwrap() = 2;
        lv.checked_indices.lock().unwrap().extend([0, 1]);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

        FileOperationController::handle_duplicate_file(&mut state, 0);

        assert!(
            state.ui.in_flight_duplicate_name.is_some(),
            "検索結果ロケーションでも、各項目の親が決まる限り複製を投入すること"
        );
    }

    /// 検索結果ビューの複製先は**各項目の親**で、カレント（`search://…`）ではない（#2261）。
    /// 1 件でも親を決められなければ全体を `None` にする。
    ///
    /// 投入の配線は上のテストが見るが、あちらは `in_flight` しか観測できない——検索の枝で
    /// カレントをそのまま宛先に渡す退行（この Issue が直した形そのもの）は、ここでしか落ちない。
    #[test]
    fn search_duplicate_targets_resolve_each_item_under_its_own_parent() {
        use crate::domain::virtual_path::SearchQuery;

        let file = |name: &str, path: &str| {
            crate::domain::FileItem::new(
                name.to_string(),
                PathBuf::from(path),
                crate::domain::FileType::File,
                0,
                None,
                0,
            )
        };
        let search_over = |base: VirtualPath| VirtualPath::Search {
            base: Box::new(base),
            query: Box::new(SearchQuery::new("a")),
        };

        let current = search_over(VirtualPath::Physical(PathBuf::from(r"C:\")));
        let targets = FileOperationController::search_duplicate_targets(
            &current,
            vec![
                file("a.txt", r"C:\docs\a.txt"),
                file("a.txt", r"C:\other\a.txt"),
            ],
        )
        .expect("ローカル基点では両方の親が決まる");
        assert_eq!(
            targets,
            vec![
                (
                    PathBuf::from(r"C:\docs\a.txt"),
                    "a.txt".to_string(),
                    VirtualPath::Physical(PathBuf::from(r"C:\docs")),
                ),
                (
                    PathBuf::from(r"C:\other\a.txt"),
                    "a.txt".to_string(),
                    VirtualPath::Physical(PathBuf::from(r"C:\other")),
                ),
            ]
        );

        // ごみ箱基点の検索は宛先を組まない（`search_hit_parent` が `None`）ので、全体が `None`。
        let bin = search_over(VirtualPath::Shell(
            crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
        ));
        assert_eq!(
            FileOperationController::search_duplicate_targets(
                &bin,
                vec![file("a.txt", r"C:\$Recycle.Bin\S-1-5-21\$Ra.txt")],
            ),
            None
        );
    }

    /// タグの横断集約ロケーション（`tag://{id}`, #1318）では、検索結果と違って複製が投入
    /// されない（#2261）。項目ごとに出所 FS が違い、複製先を組む前例が無い。
    #[test]
    fn duplicate_in_a_tag_view_is_still_refused() {
        use crate::application::job_manager::JobManager;
        use crate::application::navigator::{NavCommit, NavKind};
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::TagColor;
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let base = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut state = create_test_state_with_fs(base.clone());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(JobManager::new(notifier));

        let store = Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        state.ui.tags = TagState::new(store.clone());
        let resolver = state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .location_resolver();
        let tag_fs = Arc::new(
            crate::infrastructure::tag_aggregate_filesystem::TagAggregateFileSystem::new(
                store,
                tag.clone(),
                resolver,
            ),
        );
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::TagQuery {
                    id: tag.as_str().to_string(),
                },
                fs: tag_fs,
                kind: NavKind::Push,
                target_name: None,
            });

        let lv = MockListView::new();
        lv.model_items
            .lock()
            .unwrap()
            .push(crate::domain::FileItem::new(
                "a.txt".to_string(),
                PathBuf::from(r"C:\docs\a.txt"),
                crate::domain::FileType::File,
                0,
                None,
                0,
            ));
        *lv.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

        FileOperationController::handle_duplicate_file(&mut state, 0);

        assert!(
            state.ui.in_flight_duplicate_name.is_none(),
            "タグ集約ロケーションでは複製の名前解決ジョブが投入されないこと"
        );
        assert!(
            base.get_calls().is_empty(),
            "基底 FS へ複製の解決要求が届いてはいけない: {:?}",
            base.get_calls()
        );
    }

    /// 検索結果ビューでも、項目の親フォルダーを決められなければ複製を投入しない（#2261）。
    /// Google Drive 基点で `relative_dir` は運ばれているが `location()` が組めていない項目
    /// （サーバー検索が所在を欠く場合、`search_hit_parent` の契約どおり）を混ぜる。
    #[test]
    fn duplicate_in_a_search_view_refuses_when_a_parent_is_unknown() {
        use crate::application::job_manager::JobManager;
        use crate::application::navigator::{NavCommit, NavKind};
        use crate::domain::file_system::RelativeLocation;
        use crate::domain::virtual_path::SearchQuery;
        use crate::infrastructure::search_filesystem::SearchFileSystem;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let base = Arc::new(MockFileSystem::new(vec![]));
        let mut state = create_test_state_with_fs(base.clone());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(JobManager::new(notifier));

        let gd_base = VirtualPath::from_string("gdrive://root:Google%20Drive");
        let query = SearchQuery::new("a");
        let search_fs = Arc::new(SearchFileSystem::new(
            base.clone(),
            gd_base.clone(),
            query.clone(),
        ));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::Search {
                    base: Box::new(gd_base),
                    query: Box::new(query),
                },
                fs: search_fs,
                kind: NavKind::Push,
                target_name: None,
            });

        let lv = MockListView::new();
        let mut item = crate::domain::FileItem::new(
            "a.txt".to_string(),
            PathBuf::from("gdrive://abc123"),
            crate::domain::FileType::File,
            0,
            None,
            0,
        );
        item.relative_dir = RelativeLocation::new(vec![std::sync::Arc::from("報告")], '/');
        lv.model_items.lock().unwrap().push(item);
        *lv.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

        FileOperationController::handle_duplicate_file(&mut state, 0);

        assert!(
            state.ui.in_flight_duplicate_name.is_none(),
            "親フォルダーを決められない項目があるときは複製を投入しないこと"
        );
    }

    /// 登録フォルダーへの転送は、ダイアログが検索結果ロケーションを返しても投入しない
    /// （#2256）。`open_transfer_to_registered_folder` の `vp.is_synthetic_view()` ガードが
    /// 落ちていれば、`search://…` という無効な正規 URL が宛先 FS の解決へそのまま渡る。
    #[test]
    fn registered_folder_transfer_refuses_a_search_destination() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::SearchQuery;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state_observing_dialogs,
        };
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = create_test_state_observing_dialogs(local.clone());
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        let _rx = attach_listing_job_manager(&mut state);

        let lv = MockListView::new();
        lv.model_items.lock().unwrap().push(FileItem::new(
            "a.txt".to_string(),
            PathBuf::from(r"C:\a.txt"),
            FileType::File,
            0,
            None,
            0,
        ));
        lv.checked_indices.lock().unwrap().push(0);
        *lv.item_count.lock().unwrap() = 1;
        let active_idx = state.ui.pane_manager.active_pane_index();
        state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .list_view = Some(Box::new(lv));

        state
            .services
            .registered_folder_manager
            .add(r"D:\dest".to_string());
        let search_dest = VirtualPath::Search {
            base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\x"))),
            query: Box::new(SearchQuery::new("a")),
        }
        .to_canonical_url();
        dialogs.push_registered_folder_result((
            Some(
                crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick::Path(
                    search_dest,
                ),
            ),
            false,
        ));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, false)
        });

        assert!(
            state.ui.undo.pending.is_empty(),
            "検索結果ロケーションは宛先にできず、転送ジョブが投入されないこと"
        );
        assert!(
            local.get_calls().is_empty(),
            "出所 FS へ転送の解決要求が届いてはいけない: {:?}",
            local.get_calls()
        );
    }

    /// 登録フォルダーへの転送のテスト用に、一覧で 1 件マークした状態を作る（#1359）。
    /// 返す受信口は列挙ジョブの通知先で、テストの間生かしておく。
    fn state_with_one_marked_file() -> (
        WindowState,
        std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        std::sync::Arc<crate::tests::mocks::MockDialogService>,
        std::sync::mpsc::Receiver<VirtualPath>,
    ) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state_observing_dialogs,
        };
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = create_test_state_observing_dialogs(local.clone());
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        let rx = attach_listing_job_manager(&mut state);

        let lv = MockListView::new();
        lv.model_items.lock().unwrap().push(FileItem::new(
            "a.txt".to_string(),
            PathBuf::from(r"C:\a.txt"),
            FileType::File,
            0,
            None,
            0,
        ));
        lv.checked_indices.lock().unwrap().push(0);
        *lv.item_count.lock().unwrap() = 1;
        let active_idx = state.ui.pane_manager.active_pane_index();
        state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .list_view = Some(Box::new(lv));
        state
            .services
            .registered_folder_manager
            .add(r"D:\dest".to_string());
        (state, local, dialogs, rx)
    }

    /// カスケード宛先メニュー（#1359）で選んだフォルダーへ、ダイアログ経路と同じ共通部
    /// （`finish_registered_transfer`）が転送を投入すること。宛先が選ばれなかった（`None`）
    /// ときは何も投入しないこと。
    #[test]
    fn cascade_transfer_submits_to_the_chosen_folder() {
        let (mut state, _local, _dialogs, _rx) = state_with_one_marked_file();
        let (active_index, sources, tag_keys) =
            FileOperationController::registered_transfer_sources(
                &mut state,
                HWND::default(),
                false,
            )
            .expect("マークした 1 件と登録フォルダーがあるので対象が決まる");

        FileOperationController::finish_registered_transfer(
            &mut state,
            HWND::default(),
            false,
            active_index,
            sources.clone(),
            tag_keys.clone(),
            None,
        );
        assert!(
            state.ui.undo.pending.is_empty(),
            "選ばずに閉じたら投入しない"
        );

        FileOperationController::finish_registered_transfer(
            &mut state,
            HWND::default(),
            false,
            active_index,
            sources,
            tag_keys,
            Some(VirtualPath::from_string(r"D:\dest\sub\deeper")),
        );
        assert_eq!(
            state.ui.undo.pending.len(),
            1,
            "階層で選んだフォルダーへ転送ジョブが投入されること"
        );
    }

    /// カスケード宛先メニューの宛先も合成ビューを拒むこと（#2256 の門番が共通部にあること）。
    #[test]
    fn cascade_transfer_refuses_a_synthetic_view() {
        use crate::domain::virtual_path::SearchQuery;

        let (mut state, local, _dialogs, _rx) = state_with_one_marked_file();
        let (active_index, sources, tag_keys) =
            FileOperationController::registered_transfer_sources(
                &mut state,
                HWND::default(),
                false,
            )
            .expect("対象が決まる");
        let search = VirtualPath::Search {
            base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\x"))),
            query: Box::new(SearchQuery::new("a")),
        };
        FileOperationController::finish_registered_transfer(
            &mut state,
            HWND::default(),
            false,
            active_index,
            sources,
            tag_keys,
            Some(search),
        );
        assert!(state.ui.undo.pending.is_empty(), "合成ビューへは投入しない");
        assert!(local.get_calls().is_empty(), "{:?}", local.get_calls());
    }

    /// `copy-to-folder-menu` は対象を確定してカスケード宛先メニューを投函すること（#1359）。
    ///
    /// 配送先は自前ポップアップのモーダルループで、`with_modal_pump` からは回せない
    /// （`cannot_pump` が名前付きで panic する）。**その panic を「投函された」ことの観測点に
    /// 使う**——投函されなければ panic せず、別の種類が投函されれば名前が合わない。
    #[test]
    #[should_panic(expected = "ModalDialogKind::TransferCascadeMenu")]
    fn the_cascade_command_posts_the_cascade_popup() {
        let (mut state, _local, _dialogs, _rx) = state_with_one_marked_file();
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_cascade_menu(s, w, false)
        });
    }

    /// 登録フォルダーダイアログの［階層から選ぶ…］（#1359）は、同じ対象のままカスケード宛先
    /// メニューを投函し直すこと。観測点は上と同じ（回せない配送先の panic）。
    #[test]
    #[should_panic(expected = "ModalDialogKind::TransferCascadeMenu")]
    fn the_dialog_cascade_choice_posts_the_cascade_popup() {
        let (mut state, _local, dialogs, _rx) = state_with_one_marked_file();
        dialogs.push_registered_folder_result((
            Some(crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick::Cascade),
            false,
        ));
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, false)
        });
    }

    /// 書庫まるごと展開は、ダイアログが検索結果ロケーションを返しても投入しない（#2256）。
    /// `open_whole_archive_extract` の `vp.is_synthetic_view()` ガードが落ちていれば、
    /// `search://…` という無効な正規 URL が宛先 FS の解決へそのまま渡る。
    #[test]
    fn whole_archive_extract_refuses_a_search_destination() {
        use crate::application::job_manager::JobManager;
        use crate::domain::virtual_path::SearchQuery;
        use crate::tests::mocks::MockFileSystem;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use std::sync::Arc;

        const ARCHIVE_ROW: &str = "C:\\pinned\\data.zip";
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_string("tag://t1"),
            &[],
            None,
        );
        select_single_archive_row(&mut state, "data.zip", ARCHIVE_ROW);
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(JobManager::new(notifier));

        let search_dest = VirtualPath::Search {
            base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\x"))),
            query: Box::new(SearchQuery::new("a")),
        }
        .to_canonical_url();
        dialogs.push_extract_result(Some((search_dest.as_str(), false)));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_extract_paths(s, w)
        });

        // 展開は Undo に載らないので `undo.pending` では見えない。`current_op_label` はジョブ
        // 投入と同時に `with_job_manager_history` の `take()` で消費されるため、投入の有無に
        // 関わらず最終的に `None` になり見分けが付かない。投入だけが同期的に増やす
        // `processing_tasks_count`（[`Self::record_job_submission`]）で見る——ジョブの完了を
        // 待つと、正しくガードされている側は締切まで固まる（#2113 と同じ理由）。
        assert_eq!(
            state.ui.processing_tasks_count, 0,
            "検索結果ロケーションは宛先にできず、展開ジョブが投入されないこと"
        );
    }

    /// 新規ファイル作成の投入では UI スレッドから FS を一切叩かないこと（#1079）。
    ///
    /// 旧実装は一意名の解決のため `resolve_existing` / `exists` をここで回しており、クラウド FS
    /// では同期 HTTP になって UI が数秒固まっていた。解決はジョブ側の責務になったので、投入経路に
    /// FS 呼び出しが 1 つでも現れたら退行。テスト用 `WindowState` は `job_manager` を持たないため、
    /// ここで観測できる呼び出しは**すべて UI スレッド上のもの**（ジョブは走らない）。
    #[test]
    fn create_file_does_not_touch_filesystem_on_ui_thread() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockFileSystem;

        // 同名が既にある状況（旧実装なら採番のため exists を複数回叩く）。
        let fs = std::sync::Arc::new(MockFileSystem::new(vec![
            "C:\\New File",
            "C:\\New File (2)",
        ]));
        let mut state = create_test_state_with_fs(fs.clone());

        FileOperationController::handle_create_file(&mut state, 0, HWND::default());

        assert!(
            fs.get_calls().is_empty(),
            "投入経路で FS を叩いてはいけない（クラウドでは同期 HTTP になる）: {:?}",
            fs.get_calls()
        );
    }

    /// 新規作成物が一覧に現れたら、その行を選んでその場編集を始める（#884）。
    #[test]
    fn pending_inline_rename_starts_inline_edit_when_row_appears() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockListView;

        let mut state = create_test_state();
        let lv = MockListView::new();
        let started = lv.inline_rename_at.clone();
        for (i, name) in ["..", "a.txt", "新しいテキスト ドキュメント.txt"]
            .iter()
            .enumerate()
        {
            lv.model_items.lock().unwrap().push(FileItem::new(
                name.to_string(),
                PathBuf::from(format!("C:\\{name}")),
                if i == 0 {
                    FileType::ParentDir
                } else {
                    FileType::File
                },
                0,
                None,
                0,
            ));
        }
        *lv.item_count.lock().unwrap() = 3;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_inline_rename = Some(PendingInlineEdit::by_name(
            "新しいテキスト ドキュメント.txt".to_string(),
        ));

        FileOperationController::try_begin_pending_inline_rename(&mut state, 0);

        assert_eq!(
            *started.lock().unwrap(),
            Some(2),
            "作成物の行で編集が始まる"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_inline_rename
                .is_none(),
            "保留は使い切る（次の再列挙で再び編集が始まらないように）"
        );
    }

    /// スマートペースト（#1367）の作成物は、一覧に現れたら**カーソルを合わせるだけ**で編集を
    /// 始めない。元のフォーカス行（`..`）が残るので、実体パスが第一候補の `select_after_op`
    /// ではカーソルが動かない（実機で確認した）——この保留に相乗りする形を守る。
    #[test]
    fn pending_focus_selects_row_without_inline_edit() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockListView;

        let mut state = create_test_state();
        let lv = MockListView::new();
        let started = lv.inline_rename_at.clone();
        let selected = lv.selected_index.clone();
        for (i, name) in ["..", "a.txt", "clip_20261018_090507.txt"]
            .iter()
            .enumerate()
        {
            lv.model_items.lock().unwrap().push(FileItem::new(
                name.to_string(),
                PathBuf::from(format!(r"C:\{name}")),
                if i == 0 {
                    FileType::ParentDir
                } else {
                    FileType::File
                },
                0,
                None,
                0,
            ));
        }
        *lv.item_count.lock().unwrap() = 3;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_inline_rename = Some(PendingInlineEdit::focus_by_name(
            "clip_20261018_090507.txt".to_string(),
        ));

        FileOperationController::try_begin_pending_inline_rename(&mut state, 0);

        assert_eq!(
            *selected.lock().unwrap(),
            Some(2),
            "作成物の行へカーソルが移る"
        );
        assert_eq!(*started.lock().unwrap(), None, "その場編集は始めない");
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_inline_rename
                .is_none(),
            "保留は使い切る"
        );
    }

    /// 続行先にパスが付いていれば、**同名の行が並んでいてもそのパスの行**で編集が始まる
    /// （#1453）。
    ///
    /// 検索結果（`search://`）やタグの横断集約は複数フォルダーを平坦化するので、同名の行が
    /// 普通に並ぶ。名前だけで探すと先頭の一致（別フォルダーの同名ファイル）で編集が始まり、
    /// 利用者は隣の行のつもりで違うファイルを改名する。パスを落とす変異はこのテストで落ちる。
    #[test]
    fn a_pending_inline_edit_with_a_path_picks_that_row_among_same_named_ones() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockListView;

        let mut state = create_test_state();
        let lv = MockListView::new();
        let started = lv.inline_rename_at.clone();
        for dir in ["A", "B"] {
            lv.model_items.lock().unwrap().push(FileItem::new(
                "index.js".to_string(),
                PathBuf::from(format!("C:\\{dir}\\index.js")),
                FileType::File,
                0,
                None,
                0,
            ));
        }
        *lv.item_count.lock().unwrap() = 2;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_inline_rename = Some(PendingInlineEdit::by_item(
            "index.js".to_string(),
            PathBuf::from("C:\\B\\index.js"),
        ));

        FileOperationController::try_begin_pending_inline_rename(&mut state, 0);

        assert_eq!(
            *started.lock().unwrap(),
            Some(1),
            "パスで同定するので 2 行目（C:\\B\\index.js）で編集が始まる"
        );
    }

    /// 新規作成物へのカーソル移動（`ensure_visible`）で初めて可視になった行にも、アイコン／
    /// サムネイルの解決が投入されること（#1116）。長い一覧の末尾に並ぶ名前を作ると飛距離が
    /// 大きく、バッファ（10 件）では届かない。列挙完了時の seed はスクロール前の可視範囲で
    /// 投入済みなので、ここで投入しないとユーザーが手でスクロールするまで仮アイコンが残る。
    #[test]
    fn pending_inline_rename_submits_role_resolve_for_revealed_row() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, icon_role_submitted, seed_list_with_viewport,
        };

        let mut state = create_test_state();
        // 100 件の既存項目＋末尾に作成物（表示 index 100）。窓は先頭 10 行だけ。
        let mut items: Vec<FileItem> = (0..100)
            .map(|i| {
                let name = format!("f{i:03}.txt");
                FileItem::new(
                    name.clone(),
                    PathBuf::from(format!("C:\\{name}")),
                    FileType::File,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        items.push(FileItem::new(
            "zebra.txt".to_string(),
            PathBuf::from("C:\\zebra.txt"),
            FileType::File,
            0,
            None,
            0,
        ));
        seed_list_with_viewport(&mut state, items, 10);
        assert!(
            !icon_role_submitted(&state, 100),
            "前提: 窓の外（表示 index 100）は列挙完了時の seed では未投入"
        );
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_inline_rename = Some(PendingInlineEdit::by_name("zebra.txt".to_string()));

        FileOperationController::try_begin_pending_inline_rename(&mut state, 0);

        assert!(
            icon_role_submitted(&state, 100),
            "カーソル移動のスクロールで現れた行にもロール解決が投入される（#1116）"
        );
    }

    /// 作成物がまだ一覧に無いうちは保留を消費しない（#884）。
    ///
    /// 作成ジョブの完了と一覧更新の順序は保証されない。ここで消費すると、監視差分が行を挿す前に
    /// 走った再列挙で保留が消え、編集が始まらないまま終わる。
    #[test]
    fn pending_inline_rename_survives_until_the_row_shows_up() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockListView;

        let mut state = create_test_state();
        let lv = MockListView::new();
        let started = lv.inline_rename_at.clone();
        lv.model_items.lock().unwrap().push(FileItem::new(
            "a.txt".to_string(),
            PathBuf::from("C:\\a.txt"),
            FileType::File,
            0,
            None,
            0,
        ));
        *lv.item_count.lock().unwrap() = 1;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_inline_rename = Some(PendingInlineEdit::by_name(
            "新しいテキスト ドキュメント.txt".to_string(),
        ));

        FileOperationController::try_begin_pending_inline_rename(&mut state, 0);

        assert_eq!(*started.lock().unwrap(), None, "編集は始まらない");
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_inline_rename
                .is_some(),
            "保留は残る"
        );
    }

    /// 生成先の可否判定（#882）。疑似ルートを実体フォルダーと取り違えないこと。
    ///
    /// `drives://` は `VirtualPath::Physical("drives://")` として表されるため、パス種別だけを見ると
    /// 「ローカルの物理フォルダー」に見えてしまう（そこへ `.lnk` は作れない）。FS がローカル実体
    /// FS そのものかまで見て初めて外れる。
    #[test]
    fn shortcut_dest_rejects_pseudo_root_that_looks_physical() {
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::windows::window_state::NavigationController;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockFileSystem;

        let fs = std::sync::Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\test"]));
        let mut state = create_test_state_with_fs(fs);
        assert!(
            FileOperationController::local_physical_dest_ok(&state, 0),
            "ローカルの実体フォルダー（C:\\）は生成先になれる"
        );

        // `C:\` から一段上がるとドライブ一覧セクション（drives://, #656）。
        NavigationController::go_up(&mut state, 0).expect("go_up should succeed");
        assert_eq!(
            state.ui.pane_manager.panes[0].get_current_path(),
            &VirtualPath::Physical(PathBuf::from("drives://")),
            "前提: 疑似ルートも Physical で表される"
        );
        assert!(
            !FileOperationController::local_physical_dest_ok(&state, 0),
            "疑似 FS のロケーションは生成先にできない"
        );
    }

    /// リンク先にできない選択は計画から落とす（#882）。
    ///
    /// `..` はカレントの親そのもので作成対象ではない（#862 の完全削除で同じ穴が空いていた）。
    /// クラウドの合成パス（`gdrive://{id}` 等）は `IShellLinkW::SetPath` が受け付けない。
    /// どちらも「対象が 1 件も残らない ＝ 警告して no-op」へ落ちる入口になる。
    #[test]
    fn plan_shortcuts_skips_parent_entry_and_non_local_targets() {
        use crate::tests::mocks::MockFileSystem;

        crate::tests::i18n::init_i18n();
        let fs = MockFileSystem::new(vec![]);
        let targets = vec![
            (PathBuf::from("C:\\"), "..".to_string()),
            (PathBuf::from("gdrive://file-id"), "cloud.txt".to_string()),
            (PathBuf::from("C:\\src\\ok.txt"), "ok.txt".to_string()),
        ];
        let plan =
            FileOperationController::plan_shortcuts(&fs, std::path::Path::new("C:\\dir"), &targets);

        let suffix = crate::fl!("shortcut-name-suffix");
        assert_eq!(
            plan,
            vec![(
                PathBuf::from("C:\\src\\ok.txt"),
                PathBuf::from(format!("C:\\dir\\ok.txt{suffix}.lnk")),
            )],
            "`..` とクラウド項目は落とし、ローカルの実体だけを残すべき"
        );
    }

    /// ごみ箱を空にする（#1326）はカレントではなく **`shell_fs`** へ届くこと。
    ///
    /// 対象がごみ箱そのものなので、クラウド等シェル能力を持たない FS を開いていても実行できる
    /// （コマンド側も `always` で有効にしている）。カレントの FS を見る実装だと、その状態で
    /// 黙って何も起きない——`empty_recycle_bin` は戻り値を捨てる経路ではないが、呼ばれたか
    /// どうかは記録しないと区別できない（#1123）。
    #[test]
    fn empty_recycle_bin_goes_to_the_shell_fs_even_on_a_non_shell_current() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::{CallLog, MockFileSystem};

        // カレントの FS はシェル能力なし、`shell_fs` は能力あり、という実機に近い組。
        let current = std::sync::Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut state = create_test_state_with_fs(current);
        let shell = std::sync::Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        state.services.shell_fs = shell.clone();

        FileOperationController::handle_empty_recycle_bin(&mut state, HWND(std::ptr::null_mut()));

        assert!(
            shell.get_calls().contains(&CallLog::EmptyRecycleBin),
            "ごみ箱を空にする要求が shell_fs へ届いていない"
        );
    }

    /// ごみ箱の一覧（#1600）で削除を実行すると、シェルの恒久削除へ届くこと。
    ///
    /// `ShellFileSystem` は `as_writable()` を持たないので、通常の削除経路（`submit_delete`）へ
    /// 流れると `writable_or_warn` が警告トーストで返して**何も起きない**。ここで見るのは
    /// 「シェル側の削除が呼ばれたこと」と、**自前の確認ダイアログを重ねていないこと**——シェルの
    /// `delete` verb 自身が確認を出す（`CMIC_MASK_FLAG_NO_UI` でも抑止されない、実測）ため、
    /// アプリ側でも出すと同じ問いが 2 回になる。積んだ結果が消費されずに残ることで観測する。
    ///
    /// 通常削除（`D` / `Delete`）でも恒久削除になる。ごみ箱にある項目をごみ箱へ送る意味は無い。
    #[test]
    fn deleting_inside_the_recycle_bin_goes_to_the_shell_delete_verb() {
        for permanent in [false, true] {
            let (mut state, dialogs, fs) = recycle_bin_list_state(VirtualPath::Shell(
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
            ));
            dialogs.push_delete_confirm_result(true);

            if permanent {
                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_delete_paths_permanently(s, w)
                });
            } else {
                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_delete_paths(s, w)
                });
            }

            assert!(
                fs.get_calls()
                    .contains(&crate::tests::mocks::CallLog::RecycleBinDelete(vec![
                        PathBuf::from(RECYCLED_ITEM)
                    ])),
                "permanent={permanent}: ごみ箱の削除がシェルへ届いていない（{:?}）",
                fs.get_calls()
            );
            assert_eq!(
                dialogs.delete_confirm_results.lock().unwrap().len(),
                1,
                "permanent={permanent}: シェルの確認に自前の確認を重ねている"
            );
            // 恒久削除なので Undo 文脈もジョブも生まれない。
            assert!(state.ui.undo.pending.is_empty());
            assert_eq!(state.ui.processing_tasks_count, 0);
        }
    }

    /// ごみ箱の項目を恒久削除したら、**取り消せない記録**が履歴に積まれること（#1765）。
    ///
    /// この経路はシェルの API を UI スレッドで直接呼ぶ＝ジョブを起こさないので、記録の規則を
    /// 持つ `handle_completion` を通らない（#1758 の修正が効かない）。積まないと、直後の `Z` が
    /// **一つ前の無関係な操作**を取り消す——取り返しのつかない削除ほど履歴を飛び越えさせては
    /// いけない（#541 の柱）。
    ///
    /// **門番は投入側にも置く**（#1758 の教訓）。シェルの戻り値だけを見るテストにすると、
    /// 「キャンセルでも積む」向きの退行を素通しする（下のキャンセルのテストと対で守る）。
    #[test]
    fn permanently_deleting_in_the_recycle_bin_records_an_unundoable_entry() {
        for permanent in [false, true] {
            let (mut state, dialogs, _fs) = recycle_bin_list_state(VirtualPath::Shell(
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
            ));
            dialogs.push_delete_confirm_result(true);
            // 直前に Redo できる系列があった状態を作る。新しい前向き操作なので無効化される。
            state.ui.undo.redo_stack.push(
                crate::presentation::windows::window_state::undo_controller::OperationRecord::Opaque {
                    op_type: file_op::COPY_ITEMS,
                }
                .into(),
            );

            if permanent {
                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_delete_paths_permanently(s, w)
                });
            } else {
                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_delete_paths(s, w)
                });
            }

            assert_eq!(
                state.ui.undo.undo_stack.len(),
                1,
                "permanent={permanent}: ごみ箱の恒久削除が履歴に載っていない"
            );
            assert!(
                !state.ui.undo.undo_stack[0].is_undoable(),
                "permanent={permanent}: 恒久削除は取り消せない記録でなければならない"
            );
            assert!(
                state.ui.undo.redo_stack.is_empty(),
                "permanent={permanent}: 新しい前向き操作なので redo 系列は無効化される"
            );
        }
    }

    /// シェルの確認を**キャンセル**したら履歴を汚さないこと（#1765）。
    ///
    /// `InvokeCommand` は「はい」でも「いいえ」でも `Ok` を返す（実測）ので、戻り値だけを見て
    /// 積むと**何もしていない操作で `Z` が塞がれる**——「取り消せません」と言われるのに、
    /// そもそも何も起きていない。判断は実績（消えたことを実体で確かめた結果）で行う。
    #[test]
    fn a_cancelled_recycle_bin_delete_leaves_the_history_alone() {
        use crate::tests::mocks::MockFileSystem;

        let (mut state, dialogs, fs) = recycle_bin_list_state_with_fs(
            VirtualPath::Shell(crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string()),
            std::sync::Arc::new(
                MockFileSystem::new(vec![])
                    .shell_actionable()
                    .shell_delete_cancelled(),
            ),
        );
        dialogs.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert!(
            fs.get_calls()
                .contains(&crate::tests::mocks::CallLog::RecycleBinDelete(vec![
                    PathBuf::from(RECYCLED_ITEM)
                ])),
            "シェルの削除自体は呼ばれている（キャンセルは戻り値に出ない）"
        );
        assert!(
            state.ui.undo.undo_stack.is_empty(),
            "何も消えていないのに履歴が積まれている（次の Z が「取り消せません」で塞がる）"
        );
    }

    /// 一部がごみ箱に見つからず `Err` になっても、**消えた分は履歴へ載る**こと（#1765）。
    ///
    /// `Result` と実績は別枠（#1764 の教訓）。`Err` を理由に記録を落とすと、実体は消えているのに
    /// 履歴に何も残らず、直後の `Z` が一つ前の無関係な操作を取り消す。エラーの通知は通知で行う。
    #[test]
    fn a_partially_failed_recycle_bin_delete_still_records_what_vanished() {
        use crate::tests::mocks::MockFileSystem;

        let (mut state, dialogs, _fs) = recycle_bin_list_state_with_fs(
            VirtualPath::Shell(crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string()),
            std::sync::Arc::new(
                MockFileSystem::new(vec![])
                    .shell_actionable()
                    .shell_delete_missing(1),
            ),
        );
        dialogs.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "失敗を理由に、消えた分の記録まで落としている"
        );
        assert!(
            !dialogs.error_calls.lock().unwrap().is_empty(),
            "見つからなかった件数が利用者へ通知されていない"
        );
    }

    /// ごみ箱を空にしたら記録が積まれ、キャンセルなら積まれないこと（#1765）。
    ///
    /// `SHEmptyRecycleBin` はキャンセルを `HRESULT_FROM_WIN32(ERROR_CANCELLED)` で返すが、
    /// 実装はそれを成功に畳む（キャンセルのたびにエラーモーダルが出るのを避けるため, #1326）。
    /// **畳む前に実績へ落としておかないと、この 2 つを区別する材料がここには残らない。**
    #[test]
    fn emptying_the_recycle_bin_records_only_when_it_actually_emptied() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::{CallLog, MockFileSystem};

        for cancelled in [false, true] {
            let current = std::sync::Arc::new(MockFileSystem::new(vec!["C:\\"]));
            let mut state = create_test_state_with_fs(current);
            let shell = MockFileSystem::new(vec![]).shell_actionable();
            let shell = std::sync::Arc::new(if cancelled {
                shell.shell_delete_cancelled()
            } else {
                shell
            });
            state.services.shell_fs = shell.clone();

            FileOperationController::handle_empty_recycle_bin(
                &mut state,
                HWND(std::ptr::null_mut()),
            );

            assert!(
                shell.get_calls().contains(&CallLog::EmptyRecycleBin),
                "cancelled={cancelled}: シェルへ届いていない"
            );
            if cancelled {
                assert!(
                    state.ui.undo.undo_stack.is_empty(),
                    "キャンセルしたのに履歴が積まれている"
                );
            } else {
                assert_eq!(
                    state.ui.undo.undo_stack.len(),
                    1,
                    "空にしたのに履歴へ載っていない（直後の Z が一つ前の操作を取り消す）"
                );
                assert!(
                    !state.ui.undo.undo_stack[0].is_undoable(),
                    "ごみ箱を空にする操作は取り消せない"
                );
            }
        }
    }

    /// 選択項目の復元は、**実際に戻ったときだけ**履歴へ積むこと（#1784）。
    ///
    /// この経路はジョブを起こさない同期実行なので完了通知を通らず、記録もここで積むしかない。
    /// 積まないと直後の `Z` が一つ前の無関係な操作を取り消す（#1758 / #1765 と同型）。逆に
    /// 無条件で積むと、衝突ダイアログをキャンセルしただけで `Z` が塞がる——`undelete` は
    /// キャンセルでも `Ok` を返すので、戻り値では区別できない。
    #[test]
    fn restoring_selected_items_records_only_when_something_came_back() {
        use crate::tests::mocks::{CallLog, MockFileSystem};

        for restored in [true, false] {
            let shell = MockFileSystem::new(vec![]).shell_actionable();
            let shell = if restored {
                shell
            } else {
                shell.shell_restore_nothing()
            };
            let (mut state, _dialogs, fs) = recycle_bin_list_state_with_fs(
                VirtualPath::Shell(
                    crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
                ),
                std::sync::Arc::new(shell),
            );
            // 直前に Redo できる系列があった状態を作る。実際に戻ったときだけ無効化される。
            state.ui.undo.redo_stack.push(
                crate::presentation::windows::window_state::undo_controller::OperationRecord::Opaque {
                    op_type: file_op::COPY_ITEMS,
                }
                .into(),
            );

            FileOperationController::handle_restore_items(&mut state, HWND(std::ptr::null_mut()));

            assert!(
                fs.get_calls()
                    .contains(&CallLog::RestoreItems(vec![PathBuf::from(RECYCLED_ITEM)])),
                "restored={restored}: シェルへ届いていない（キャンセルは戻り値に出ない）"
            );
            if restored {
                assert_eq!(
                    state.ui.undo.undo_stack.len(),
                    1,
                    "戻したのに履歴へ載っていない（直後の Z が一つ前の操作を取り消す）"
                );
                assert!(
                    !state.ui.undo.undo_stack[0].is_undoable(),
                    "復元は取り消せない記録（`Opaque`）"
                );
                assert!(
                    state.ui.undo.redo_stack.is_empty(),
                    "新しい前向き操作なので redo 系列は無効化される"
                );
            } else {
                assert!(
                    state.ui.undo.undo_stack.is_empty(),
                    "1 件も戻っていないのに履歴が積まれている（次の Z が塞がる）"
                );
                assert_eq!(
                    state.ui.undo.redo_stack.len(),
                    1,
                    "何も起きていないなら redo 系列も触らない"
                );
            }
        }
    }

    /// ごみ箱を**基点にした検索結果**（#1586）でも同じ経路に乗ること（#1600）。
    ///
    /// 検索結果の行が持つのは `C:\$Recycle.Bin\…` というローカルの物理パスなので、**項目側からは
    /// ごみ箱だと判別できない**。基点まで見る `VirtualPath::is_recycle_bin` に乗せていないと、
    /// 一覧では消せるのに検索結果では消せない、という食い違いになる。
    #[test]
    fn deleting_from_a_recycle_bin_search_result_takes_the_same_path() {
        let base =
            VirtualPath::Shell(crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string());
        let (mut state, _dialogs, fs) = recycle_bin_list_state(VirtualPath::Search {
            base: Box::new(base),
            query: Box::new(crate::domain::virtual_path::SearchQuery::new("report")),
        });

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert!(
            fs.get_calls()
                .contains(&crate::tests::mocks::CallLog::RecycleBinDelete(vec![
                    PathBuf::from(RECYCLED_ITEM)
                ])),
            "検索結果からの削除がシェルへ届いていない（{:?}）",
            fs.get_calls()
        );
    }

    /// ツリーにフォーカスがあるときは、ごみ箱を開いていてもシェル経路へ回さないこと（#1600）。
    ///
    /// そのときの対象はツリーの選択ノード（ごみ箱ノードそのもの）で、ごみ箱の**中の項目**では
    /// ない。回してしまうと「ごみ箱を開いた状態でツリーのフォルダーを消そうとしたら、
    /// ごみ箱の中を探しにいく」になる。
    #[test]
    fn tree_focus_does_not_take_the_recycle_bin_delete_path() {
        use crate::domain::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;

        let (mut state, dialogs, fs) = recycle_bin_list_state(VirtualPath::Shell(
            crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
        ));

        // ツリーで**ごみ箱の外**のフォルダーを選ぶ。選択が無いままフォーカスだけ移すと、
        // 対象ゼロで早期に返ってしまい、経路の違いを観測できない。
        let node = FileItem::new(
            "dir".to_string(),
            PathBuf::from(r"C:\dir"),
            FileType::Directory,
            0,
            None,
            0,
        );
        let tv = MockTreeView::new(vec![node]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::Physical(PathBuf::from(r"C:\dir")));
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        dialogs.push_delete_confirm_result(false);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, crate::tests::mocks::CallLog::RecycleBinDelete(_))),
            "ツリーフォーカスでごみ箱の削除経路へ入っている（{:?}）",
            fs.get_calls()
        );
        // 通常の削除経路へ落ちたこと（＝確認ダイアログまで進んだこと）まで見る。呼ばれなかった
        // ことだけを見ると、対象ゼロで空振りしていても緑になる。
        assert_eq!(
            dialogs.delete_confirm_names.lock().unwrap().clone(),
            vec!["dir".to_string()],
            "ツリーの対象が通常の削除経路へ渡っていない"
        );
    }

    /// ごみ箱の一覧に見える項目の実体パス（シェルが返す `SIGDN_DESKTOPABSOLUTEPARSING` の形）。
    const RECYCLED_ITEM: &str = r"C:\$Recycle.Bin\S-1-5-21-1\$R0AK2OO.txt";

    /// 「ごみ箱（または その検索結果）を開き、一覧で 1 件を選んでいる」状態を作る。
    fn recycle_bin_list_state(
        current: VirtualPath,
    ) -> (
        WindowState,
        std::sync::Arc<crate::tests::mocks::MockDialogService>,
        std::sync::Arc<crate::tests::mocks::MockFileSystem>,
    ) {
        use crate::tests::mocks::MockFileSystem;

        recycle_bin_list_state_with_fs(
            current,
            std::sync::Arc::new(MockFileSystem::new(vec![]).shell_actionable()),
        )
    }

    /// [`recycle_bin_list_state`] の、ごみ箱の FS を差し替えられる版（#1765）。
    ///
    /// シェルの確認をキャンセルした状態（`Ok` だが実体は 1 件も消えていない）を作るのに使う。
    fn recycle_bin_list_state_with_fs(
        current: VirtualPath,
        fs: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
    ) -> (
        WindowState,
        std::sync::Arc<crate::tests::mocks::MockDialogService>,
        std::sync::Arc<crate::tests::mocks::MockFileSystem>,
    ) {
        use crate::application::item_model::FileItemModel;
        use crate::presentation::components::specs::ListViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(fs.clone());

        let items = vec![crate::domain::FileItem::new(
            "report.txt".to_string(),
            PathBuf::from(RECYCLED_ITEM),
            crate::domain::FileType::File,
            0,
            None,
            0,
        )];
        let lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        lv.set_model(Box::new(FileItemModel::new(items)));
        lv.checked_indices.lock().unwrap().push(0);

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(current);
        pane.active_tab_mut().list_view = Some(lv);
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        (state, dialogs, fs)
    }

    /// 復元画面の［元に戻す］（#2714）は、元の FS を引き当てられない単位（登録されていない
    /// 接続）を投入しない——退避側に触れずに知らせるだけ。引き当てられる単位（ローカル。陽性対照）
    /// は同じ呼び出しで投入される。前者を投入する、または後者まで止める、で落ちる。
    #[test]
    fn virtual_trash_restore_skips_unresolvable_groups() {
        use crate::presentation::components::virtual_trash::RestoreGroup;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state_observing_dialogs,
        };
        use crate::tests::mocks::MockFileSystem;

        let local = std::sync::Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let (mut state, _dialogs) = create_test_state_observing_dialogs(local.clone());
        let _rx = attach_listing_job_manager(&mut state);
        let before = state.ui.pending_op_labels.len();

        let unresolvable = RestoreGroup {
            location: VirtualPath::Sftp {
                host: "unregistered.invalid".into(),
                port: 22,
                user: "u".into(),
                path: "/home/u/a.txt".into(),
            },
            items: vec![(
                PathBuf::from("/home/u/a.txt"),
                PathBuf::from(r"C:\vt\20261018-120000-00000001\0\a.txt"),
            )],
            names: vec!["a.txt".into()],
        };
        FileOperationController::submit_virtual_trash_restore(
            &mut state,
            HWND(std::ptr::null_mut()),
            vec![unresolvable.clone()],
            local.clone(),
        );
        assert_eq!(
            state.ui.pending_op_labels.len(),
            before,
            "引き当てられない単位を投入した"
        );

        let resolvable = RestoreGroup {
            location: VirtualPath::Physical(PathBuf::from(r"C:\dir\b.txt")),
            items: vec![(
                PathBuf::from(r"C:\dir\b.txt"),
                PathBuf::from(r"C:\vt\20261018-120000-00000002\0\b.txt"),
            )],
            names: vec!["b.txt".into()],
        };
        FileOperationController::submit_virtual_trash_restore(
            &mut state,
            HWND(std::ptr::null_mut()),
            vec![unresolvable, resolvable],
            local,
        );
        assert_eq!(
            state.ui.pending_op_labels.len(),
            before + 1,
            "引き当てられる単位は投入する（陽性対照）"
        );
    }

    /// 外部への移動の出所削除（#597）は、仮想ごみ箱（#1434）を通さない——中身は運び終えて
    /// いるので、退避すると転送量が倍になり、上限で移動が「コピーだけ」に終わる。利用者の削除
    /// （陽性対照）は同じ FS・同じ方針で退避する。前者が退避する（出所を読む）、で落ちる。
    #[test]
    fn virtual_move_source_delete_bypasses_the_virtual_trash() {
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state_observing_dialogs,
        };
        use crate::tests::mocks::{CallLog, MockFileSystem};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("virtual-trash");
        let make = || {
            let mock = MockFileSystem::new(vec![]);
            mock.set_virtual_trash_support(true);
            mock.set_read_data(PathBuf::from("/r/a.txt"), b"hello".to_vec());
            std::sync::Arc::new(mock)
        };
        let calls = |m: &MockFileSystem, pred: fn(&CallLog) -> bool| {
            m.calls.lock().unwrap().iter().any(pred)
        };
        let deleted: fn(&CallLog) -> bool = |c| matches!(c, CallLog::DeleteItems(_));
        let read: fn(&CallLog) -> bool = |c| matches!(c, CallLog::OpenRead(_));

        let local = std::sync::Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let (mut state, _dialogs) = create_test_state_observing_dialogs(local);
        let _rx = attach_listing_job_manager(&mut state);
        state
            .services
            .job_manager
            .as_ref()
            .unwrap()
            .set_virtual_trash(Some(crate::domain::virtual_trash::VirtualTrashPolicy {
                root: root.clone(),
                local_fs: std::sync::Arc::new(
                    crate::infrastructure::local_filesystem::LocalFileSystem::new(),
                ),
                retention_days: 7,
                max_bytes: 1024,
                verify: false,
            }));

        let moved = make();
        FileOperationController::submit_virtual_move_delete(
            &mut state,
            HWND(std::ptr::null_mut()),
            moved.clone(),
            vec![(PathBuf::from("/r/a.txt"), "a.txt".to_string())],
        );
        crate::tests::wait::until(|| calls(&moved, deleted), "出所の削除");
        assert!(!calls(&moved, read), "外部への移動の出所は退避しない");

        let user = make();
        let user_fs: std::sync::Arc<dyn crate::domain::FileSystem> = user.clone();
        FileOperationController::submit_delete(
            &mut state,
            TransferSource::all_from(vec![PathBuf::from("/r/a.txt")], Vec::new(), &user_fs),
            TagSourceKeys::default(),
            HWND(std::ptr::null_mut()),
            false,
            true,
        );
        crate::tests::wait::until(|| calls(&user, deleted), "利用者の削除");
        assert!(calls(&user, read), "利用者の削除は退避する（陽性対照）");
    }

    /// 退避フォルダーがまだ無いとき、仮想ごみ箱を開くコマンドはフォルダーを作らず、
    /// 移動の要求も出さない（#1434）。
    #[test]
    fn open_virtual_trash_does_not_create_a_missing_folder() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::mocks::MockFileSystem;

        let fs = std::sync::Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let (mut state, dialogs) = create_test_state_observing_dialogs(fs);
        let missing = std::env::temp_dir().join(format!(
            "nf-vtrash-missing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        assert!(!missing.exists());

        FileOperationController::open_virtual_trash_at(
            &mut state,
            HWND(std::ptr::null_mut()),
            missing.clone(),
        );

        assert!(
            !missing.exists(),
            "存在しない退避フォルダーを作ってはならない"
        );
        assert!(dialogs.error_calls.lock().unwrap().is_empty());
    }

    /// ごみ箱を開く（#1326）が、ツリーのごみ箱ノードと**同じ行き先**を要求すること。
    ///
    /// 別の表現（`C:\$Recycle.Bin` の実体パス等）へ移動すると、そこには `undelete` verb が
    /// 無いため復元できない一覧が開く。到達しても復元できない導線は導線ではない。
    ///
    /// 列挙自体は非同期（ジョブ）なので、ここで見るのは**要求の中身**（行き先とその FS）と、
    /// 解決に失敗してエラーダイアログへ落ちていないこと。カレントパスの更新は列挙の完了で
    /// 起きるため、この時点ではまだ動かない。
    #[test]
    fn go_recycle_bin_requests_the_shell_namespace_location() {
        use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::mocks::MockFileSystem;

        // 実機のごみ箱に相当する解析名を「在る」ことにしておく（テスト state は同じモックを
        // `shell_fs` にも据えるので、`shell://` の解決先もこれになる）。
        let fs = std::sync::Arc::new(
            MockFileSystem::new(vec!["C:\\", RECYCLE_BIN_PARSING_NAME]).shell_actionable(),
        );
        let (mut state, dialogs) = create_test_state_observing_dialogs(fs);

        FileOperationController::handle_go_recycle_bin(&mut state, HWND(std::ptr::null_mut()));
        let errors = dialogs.error_calls.lock().unwrap().clone();
        assert!(
            errors.is_empty(),
            "ごみ箱の解析名がルーターで解決できずエラーになっている: {:?}",
            errors
        );

        // 要求そのものを組み直して、行き先の形が変わっていないことを固定する。
        let req = state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .prepare_set_path(VirtualPath::Shell(RECYCLE_BIN_PARSING_NAME.to_string()))
            .expect("ごみ箱の解析名は解決できるべき");
        assert_eq!(
            req.path,
            VirtualPath::Shell(RECYCLE_BIN_PARSING_NAME.to_string()),
            "ツリーのごみ箱ノードと同じ解析名のまま要求されるべき"
        );
    }

    /// インラインリネーム（#899）の開始判断。フォーカス行が何かで 3 通りに分かれる。
    ///
    /// `..` は「その場編集もダイアログも行わない（空振り）」— 指しているのはカレントの親
    /// そのもので改名対象ではなく、ダイアログへ落としても親フォルダーの改名 UI が出るだけ。
    /// **ビューへ開始要求すら出さない**ことも併せて押さえる。
    #[test]
    fn inline_rename_start_decision_table() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::tests::mocks::MockListView;

        // (行の種類, 期待する判断, ビューへ開始要求が出るか, 説明)
        let cases: &[(FileType, InlineRenameStart, bool, &str)] = &[
            (
                FileType::ParentDir,
                InlineRenameStart::Ignored,
                false,
                "`..` は空振り（ダイアログへも落とさない）",
            ),
            (
                FileType::File,
                InlineRenameStart::Started,
                true,
                "通常のファイルはその場編集を開始する",
            ),
            (
                FileType::Directory,
                InlineRenameStart::Started,
                true,
                "フォルダーも対象",
            ),
        ];

        for (file_type, expected, should_request, why) in cases {
            let lv = MockListView::new();
            lv.model_items.lock().unwrap().push(FileItem::new(
                "target".to_string(),
                PathBuf::from("C:\\dir\\target"),
                *file_type,
                0,
                None,
                0,
            ));
            assert_eq!(
                FileOperationController::start_inline_rename_at(&lv, 0, false),
                *expected,
                "{why}"
            );
            assert_eq!(
                lv.inline_rename_at.lock().unwrap().is_some(),
                *should_request,
                "{why}（ビューへの開始要求の有無）"
            );
        }
    }

    /// フォーカスがツリーにあるとき、`F2` は**一覧のフォーカス行を編集しない**（#899 レビュー指摘）。
    ///
    /// `F2` の束縛は `Scope::Any` なのでツリーフォーカスでもこの入口へ来る。一覧には常に
    /// フォーカス行が残っているため、`last_focused_pane` を見ないと「ツリーのフォルダーを
    /// 改名しようとしたのに一覧の項目が編集され始める」ことになる。対象解決の規則は
    /// [`FileOperationController::get_selected_items`] と揃える。
    #[test]
    fn inline_rename_ignores_list_row_when_tree_has_focus() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockListView;
        use windows::Win32::Foundation::HWND;

        // (フォーカス, 一覧へ開始要求が出るか, 説明)
        let cases: &[(FocusedPane, bool, &str)] = &[
            (
                FocusedPane::TreeView,
                false,
                "ツリーフォーカスでは一覧を編集しない（ダイアログ経路へ）",
            ),
            (
                FocusedPane::ListView,
                true,
                "一覧フォーカスならフォーカス行をその場編集する",
            ),
        ];

        for (focus, should_request, why) in cases {
            let mut state = create_test_state();
            state.ui.layout_state.last_focused_pane = *focus;

            // 一覧にはフォーカス行が残っている状態を作る（これがあるから取り違えが起きる）。
            let lv = MockListView::new();
            lv.model_items.lock().unwrap().push(FileItem::new(
                "list-item.txt".to_string(),
                PathBuf::from("C:\\dir\\list-item.txt"),
                FileType::File,
                0,
                None,
                0,
            ));
            *lv.item_count.lock().unwrap() = 1;
            *lv.selected_index.lock().unwrap() = Some(0);
            // 観測用のハンドルを控えてから差し込む（`Box<dyn ...>` へ入れた後は中を覗けない）。
            let observed = lv.inline_rename_at.clone();
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

            FileOperationController::handle_inline_rename(&mut state, HWND::default());

            assert_eq!(observed.lock().unwrap().is_some(), *should_request, "{why}");
        }
    }

    /// ツリーフォーカス時の名前変更（#1050）。実ディレクトリのノードだけが対象で、疑似ノード
    /// （セクション見出し・ピン留め項目）は `F2`・`R`・一括リネーム（`IDM_BATCH_RENAME`）の
    /// いずれでも**空振り**する。メニュー・パレットの［名前の変更］［一括リネーム］の淡色も
    /// 合流点の拒否と一致する（#2461。食い違うと「押せるのに何も起きない」になる）。
    ///
    /// ピン留め項目は実フォルダーのパスを持つため、ダイアログ経路へ落とすとピンの参照先その
    /// ものを改名できてしまう。入口（その場編集／ダイアログ／一括ダイアログ）で対象が食い違わ
    /// ないことを、「ビューへ開始要求が出るか」「リネームダイアログが呼ばれるか」「一括リネーム
    /// ダイアログが呼ばれるか」で押さえる。一括の入口は #2129 まで門番が無く、メニューバー /
    /// `[keybindings]` からピンの参照先を一括改名できていた。
    #[test]
    fn tree_rename_targets_only_real_directory_nodes() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::presentation::command_registry;
        use crate::presentation::components::menu;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::presentation::windows::window_state::StatusUiController;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::mocks::{MockFileSystem, MockTreeView};
        use std::sync::Arc;
        use windows::Win32::Foundation::HWND;

        let dir_item = |path: &str, name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(path),
                FileType::Directory,
                0,
                None,
                0,
            )
        };

        // (選択するノードの添字, その場編集を始めるか, 説明)
        let cases: &[(usize, bool, &str)] = &[
            (0, false, "「ピン留め」セクション見出しは対象外"),
            (
                1,
                false,
                "ピン留め項目は実フォルダーのパスを持つが対象外（ダイアログへも落とさない）",
            ),
            (2, false, "ルートノードは実フォルダーのパスでも対象外"),
            (3, true, "実階層のフォルダーはその場編集"),
        ];
        // `F2`（その場編集の入口）・`R`（ダイアログの入口）・一括（`IDM_BATCH_RENAME` の
        // 明示経路）の 3 本で同じ対象判定になること。
        type RenameEntry = (&'static str, fn(&mut WindowState, HWND));
        let entries: &[RenameEntry] = &[
            ("F2", FileOperationController::handle_inline_rename),
            ("R", FileOperationController::handle_rename_path),
            ("一括", FileOperationController::handle_batch_rename),
        ];

        for (entry_name, entry) in entries {
            for (selected, starts_inline, why) in cases {
                let (mut state, dialog_service) =
                    create_test_state_observing_dialogs(Arc::new(MockFileSystem::new(vec![])));
                state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

                // ルート: [pinned:// 見出し（子＝ピン留めの実フォルダー）, C:\dir（子＝C:\dir\sub）]。
                let tv = MockTreeView::new(vec![
                    dir_item(PINNED_ROOT_PATH, "Pinned"),
                    dir_item("C:\\dir", "dir"),
                ]);
                tv.expand_node(0);
                tv.expand_node(1);
                let pinned = TreeViewOperation::set_children(
                    &tv,
                    0,
                    vec![dir_item("C:\\Users\\me\\Documents", "Documents")],
                );
                let real =
                    TreeViewOperation::set_children(&tv, 1, vec![dir_item("C:\\dir\\sub", "sub")]);
                let nodes = [0usize, pinned[0], 1, real[0]];
                TreeViewOperation::select_node(&tv, nodes[*selected]);
                let observed = tv.inline_rename_at.clone();
                state.ui.tree_view_state.view = Some(Box::new(tv));
                for (node, path) in [
                    (nodes[0], PINNED_ROOT_PATH),
                    (nodes[1], "C:\\Users\\me\\Documents"),
                    (nodes[2], "C:\\dir"),
                    (nodes[3], "C:\\dir\\sub"),
                ] {
                    state
                        .ui
                        .tree_view_state
                        .item_map
                        .insert(node, VirtualPath::Physical(PathBuf::from(path)));
                }
                // ダイアログが呼ばれれば取り出される（＝キューが空になる）。
                dialog_service.push_rename_result(None);
                dialog_service.push_batch_rename_result(None);

                // 合流点の拒否理由まで固定する（#2129）——`Empty` 等の別 variant で偶然
                // 空振りしているのではないこと。
                assert_eq!(
                    FileOperationController::rename_target(&mut state).err(),
                    (!*starts_inline).then_some(RenameRefusal::PseudoTreeNode),
                    "{entry_name}: {why}（rename_target の拒否理由）"
                );
                // メニュー・パレットの淡色も合流点の拒否と一致する（#2461）。疑似ノードで押せるのに
                // 空振りする、を作らない。`has_target` を先に確かめ、対象なしの淡色で通さない。
                let ctx = StatusUiController::command_context(&state);
                assert!(ctx.has_target, "{entry_name}: {why}（前提: 対象がある）");
                for id in [menu::IDM_EDIT_RENAME, menu::IDM_BATCH_RENAME] {
                    assert_eq!(
                        command_registry::enabled(id, &ctx),
                        *starts_inline,
                        "{entry_name}: {why}（id={id} の有効状態）"
                    );
                }

                with_modal_pump(&mut state, entry);

                if *entry_name == "F2" {
                    assert_eq!(
                        observed.lock().unwrap().is_some(),
                        *starts_inline,
                        "{entry_name}: {why}（その場編集の開始要求）"
                    );
                }
                assert_eq!(
                    dialog_service.rename_results.lock().unwrap().is_empty(),
                    // 対象ノードは `R` ならダイアログが開く。`F2` はその場編集で完結し、一括は
                    // 単一改名ダイアログを使わない。
                    *starts_inline && *entry_name == "R",
                    "{entry_name}: {why}（リネームダイアログの呼び出し）"
                );
                // 一括リネームダイアログは一括の入口かつ対象ノードのときだけ開き、渡る対象は
                // ツリーの選択ノード 1 件。疑似ノードでは開かない（ピンの参照先を渡さない）。
                let expected_batch_items: Vec<(PathBuf, String)> =
                    if *starts_inline && *entry_name == "一括" {
                        vec![(PathBuf::from("C:\\dir\\sub"), "sub".to_string())]
                    } else {
                        vec![]
                    };
                assert_eq!(
                    *dialog_service.batch_rename_items.lock().unwrap(),
                    expected_batch_items,
                    "{entry_name}: {why}（一括リネームダイアログの呼び出し）"
                );
            }
        }
    }

    /// 横断集約一覧（`tag://{id}`）の行から改名すると、行の実 FS へ投入される（#2114）。
    ///
    /// 旧形（ペインの疑似 FS を見る）は読み取り専用のセクション疑似 FS で `writable_or_warn`
    /// が断るので、ダイアログが呼ばれない。タグ追従（#1319）の出所キーも合わせて固定する。
    #[test]
    fn a_tag_listing_renames_the_real_item_on_its_own_filesystem() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_string("tag://t1"),
            &[LOCAL_PIN],
            None,
        );
        let _rx = attach_listing_job_manager(&mut state);
        stand_up_tag_store(&mut state, "unused");
        dialogs.push_rename_result(Some("renamed".to_string()));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        assert_eq!(
            dialogs.rename_calls.lock().unwrap().as_slice(),
            ["pin0".to_string()],
            "ダイアログには行の現在名が渡ること"
        );
        let ctx = state
            .ui
            .undo
            .pending
            .values()
            .next()
            .expect("改名ジョブが投入され Undo 文脈が登録されること");
        match ctx {
            JobHistoryContext::Forward(OperationRecord::Rename {
                fs,
                old_path,
                new_name,
                ..
            }) => {
                assert!(
                    is_same_filesystem(fs.as_ref(), local.as_ref()),
                    "行の実 FS（ローカル）へ投入されること"
                );
                assert_eq!(old_path, &PathBuf::from(LOCAL_PIN));
                assert_eq!(new_name, "renamed");
            }
            _ => panic!("Rename 文脈で登録されるべき"),
        }
        let plan = state
            .ui
            .undo
            .tag_follow
            .values()
            .next()
            .expect("タグ追従の計画も登録されること");
        match plan {
            crate::application::tag_follow::TagFollowPlan::Rename { key, new_name } => {
                assert_eq!(
                    key,
                    &VirtualPath::from_string(LOCAL_PIN).to_canonical_url(),
                    "追従キーは行の値（LOCAL_PIN）から導くこと"
                );
                assert_eq!(new_name, "renamed");
            }
            other => panic!("Rename の追従計画であるべき: {other:?}"),
        }
    }

    /// 横断集約一覧の改名追従キーは**行の値**から導く。FS 境界形（`abc123`）から引くと
    /// `file:///abc123` という誰も指さないキーへ流れる（#2069 と同じ構図, #2114）。
    #[test]
    fn a_tag_listing_rename_key_comes_from_the_row_not_the_boundary_path() {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &["gdrive://abc123"],
            None,
        );
        let gd: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.services.cloud_fs.set_google_drive(Some(gd));
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        stand_up_tag_store(&mut state, "unused");
        dialogs.push_rename_result(Some("renamed".to_string()));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        let ctx = state
            .ui
            .undo
            .pending
            .values()
            .next()
            .expect("改名ジョブが投入されること");
        match ctx {
            JobHistoryContext::Forward(OperationRecord::Rename { old_path, .. }) => {
                assert_eq!(old_path, &PathBuf::from("abc123"), "FS へ渡すパスは境界形");
            }
            _ => panic!("Rename 文脈で登録されるべき"),
        }
        let expected_key = VirtualPath::from_string("gdrive://abc123").to_canonical_url();
        assert!(
            !expected_key.starts_with("file://"),
            "前提: 境界パス abc123 から identity_key_of を引く旧実装は file:///abc123 になる"
        );
        let plan = state
            .ui
            .undo
            .tag_follow
            .values()
            .next()
            .expect("タグ追従の計画も登録されること");
        match plan {
            crate::application::tag_follow::TagFollowPlan::Rename { key, .. } => {
                assert_eq!(key, &expected_key, "行の値（gdrive://abc123）から導くこと");
            }
            other => panic!("Rename の追従計画であるべき: {other:?}"),
        }
    }

    /// `pinned://` の行は登録レコード（ピン）なので改名できない（#1050 のツリーのピンと同じ,
    /// #2114）。`rename_target` の理由・ダイアログ経由・その場編集経由の 3 面で固定する。
    #[test]
    fn a_pinned_listing_refuses_rename_as_a_pin() {
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let pinned_current = || VirtualPath::from_physical(PathBuf::from(PINNED_ROOT_PATH));

        // (a) ダイアログ経由（`R` / handle_rename_path）。
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
                local,
                pinned_current(),
                &[LOCAL_PIN],
                None,
            );
            dialogs.push_rename_result(Some("x".to_string()));

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_rename_path(s, w)
            });

            assert!(
                dialogs.rename_calls.lock().unwrap().is_empty(),
                "ピンの参照先を改名するダイアログを開いてはいけない"
            );
            assert!(
                dialogs.error_calls.lock().unwrap().is_empty(),
                "FS 解決の失敗ではないので合流点の案内も出ない"
            );
        }

        // (b) その場編集経由（`F2` / handle_inline_rename）。
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, _dialogs) = cross_fs_source_state_observing_dialogs(
                local,
                pinned_current(),
                &[LOCAL_PIN],
                None,
            );
            let active_idx = state.ui.pane_manager.active_pane_index();
            let lv = MockListView::new();
            lv.model_items
                .lock()
                .unwrap()
                .push(crate::domain::FileItem::new(
                    "pin0".to_string(),
                    PathBuf::from(LOCAL_PIN),
                    crate::domain::FileType::Directory,
                    0,
                    None,
                    0,
                ));
            *lv.item_count.lock().unwrap() = 1;
            *lv.selected_index.lock().unwrap() = Some(0);
            let observed = lv.inline_rename_at.clone();
            state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .list_view = Some(Box::new(lv));

            FileOperationController::handle_inline_rename(&mut state, HWND::default());

            assert!(
                observed.lock().unwrap().is_none(),
                "ピンの行ではその場編集を開始しない"
            );
        }

        // (c) `rename_target` の理由そのもの。
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, _dialogs) = cross_fs_source_state_observing_dialogs(
                local,
                pinned_current(),
                &[LOCAL_PIN],
                None,
            );
            assert_eq!(
                FileOperationController::rename_target(&mut state).err(),
                Some(RenameRefusal::PinnedRow)
            );
        }
    }

    /// `F2` のその場編集は、横断集約一覧のフォーカス行の**実 FS**で書き込み可否を見る
    /// （#2114）。旧形（ペインの疑似 FS）は常に読み取り専用で断り、その場編集が始まらない。
    ///
    /// ツリーにフォーカスが移っているときは横断分岐に入らず、通常のツリー経路
    /// （対象ノードが無ければ空振り）へ行くことも併せて固定する。
    #[test]
    fn inline_rename_in_a_tag_listing_gates_on_the_row_filesystem() {
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        // (a) 一覧フォーカス: 行の実 FS（書き込み可）でその場編集が始まる。
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, _dialogs) = cross_fs_source_state_observing_dialogs(
                local,
                VirtualPath::from_string("tag://t1"),
                &[LOCAL_PIN],
                None,
            );
            let active_idx = state.ui.pane_manager.active_pane_index();
            let lv = MockListView::new();
            lv.model_items
                .lock()
                .unwrap()
                .push(crate::domain::FileItem::new(
                    "pin0".to_string(),
                    PathBuf::from(LOCAL_PIN),
                    crate::domain::FileType::Directory,
                    0,
                    None,
                    0,
                ));
            *lv.item_count.lock().unwrap() = 1;
            *lv.selected_index.lock().unwrap() = Some(0);
            let observed = lv.inline_rename_at.clone();
            state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .list_view = Some(Box::new(lv));

            FileOperationController::handle_inline_rename(&mut state, HWND::default());

            assert_eq!(
                *observed.lock().unwrap(),
                Some(0),
                "行の実 FS は書き込み可なのでその場編集が始まる（旧形は None で断る）"
            );
        }

        // (b) ツリーフォーカス: 横断分岐に入らず、対象ノードが無いので空振りする。
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, _dialogs) = cross_fs_source_state_observing_dialogs(
                local,
                VirtualPath::from_string("tag://t1"),
                &[LOCAL_PIN],
                None,
            );
            state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
            let active_idx = state.ui.pane_manager.active_pane_index();
            let lv = MockListView::new();
            lv.model_items
                .lock()
                .unwrap()
                .push(crate::domain::FileItem::new(
                    "pin0".to_string(),
                    PathBuf::from(LOCAL_PIN),
                    crate::domain::FileType::Directory,
                    0,
                    None,
                    0,
                ));
            *lv.item_count.lock().unwrap() = 1;
            *lv.selected_index.lock().unwrap() = Some(0);
            let observed = lv.inline_rename_at.clone();
            state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .list_view = Some(Box::new(lv));

            FileOperationController::handle_inline_rename(&mut state, HWND::default());

            assert!(
                observed.lock().unwrap().is_none(),
                "ツリーフォーカスでは一覧の行を編集しない（ツリーに対象ノードが無いので空振り）"
            );
        }

        // (c) 行の実 FS が読み取り専用なら、その場編集を**始めない**（(a) の対照。ここが無いと
        //     行 FS の `writable_or_warn` を外す変異が通る）。
        {
            use crate::tests::mocks::MockReadOnlyFs;
            let local = Arc::new(MockFileSystem::new(vec![]));
            let read_only: Arc<dyn crate::domain::FileSystem> =
                Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));
            let (mut state, _dialogs) = cross_fs_source_state_observing_dialogs(
                local,
                VirtualPath::from_string("tag://t1"),
                &[CLOUD_PIN],
                Some(read_only),
            );
            let active_idx = state.ui.pane_manager.active_pane_index();
            let lv = MockListView::new();
            lv.model_items
                .lock()
                .unwrap()
                .push(crate::domain::FileItem::new(
                    "pin0".to_string(),
                    PathBuf::from(CLOUD_PIN),
                    crate::domain::FileType::Directory,
                    0,
                    None,
                    0,
                ));
            *lv.item_count.lock().unwrap() = 1;
            *lv.selected_index.lock().unwrap() = Some(0);
            let observed = lv.inline_rename_at.clone();
            state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .list_view = Some(Box::new(lv));

            FileOperationController::handle_inline_rename(&mut state, HWND::default());

            assert!(
                observed.lock().unwrap().is_none(),
                "行の実 FS が読み取り専用ならその場編集を始めない"
            );
        }
    }

    /// `Tab` / `Shift+Tab` の続行（#1453）は `F2` の門番を通らずに隣の行の編集を始めるので、
    /// 横断集約一覧では**確定時**にも行の実 FS で書き込み可否を見る（#2114 セルフレビュー）。
    /// 通常一覧は全行が同じ FS なので入口の門番で足りるが、`tag://{id}` は行ごとに違う。
    #[test]
    fn committing_an_inline_rename_on_a_read_only_row_of_a_tag_listing_is_refused() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::{MockFileSystem, MockReadOnlyFs};
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let read_only: Arc<dyn crate::domain::FileSystem> =
            Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));
        let (mut state, _dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &[CLOUD_PIN],
            Some(read_only),
        );
        let _rx = attach_listing_job_manager(&mut state);

        let committed = FileOperationController::commit_inline_rename(
            &mut state,
            HWND::default(),
            1,
            0,
            "renamed".to_string(),
        );

        assert!(!committed, "読み取り専用の行の確定は投入しない");
        assert!(
            state.ui.undo.pending.is_empty(),
            "改名ジョブも Undo 文脈も登録されない"
        );
    }

    /// `ILVN_RENAME_COMMIT`（その場編集の確定）も、横断集約一覧の行を確定時に実 FS へ投入する
    /// （#2114）。確定の合流点は `commit_inline_rename` 単体で、`F2` の入口とは別に固定する。
    #[test]
    fn committing_an_inline_rename_in_a_tag_listing_submits_to_the_row_filesystem() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, _dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_string("tag://t1"),
            &[LOCAL_PIN],
            None,
        );
        let _rx = attach_listing_job_manager(&mut state);

        let committed = FileOperationController::commit_inline_rename(
            &mut state,
            HWND::default(),
            1,
            0,
            "renamed".to_string(),
        );

        assert!(committed, "改名ジョブが投入されること");
        let ctx = state
            .ui
            .undo
            .pending
            .values()
            .next()
            .expect("Undo 文脈が登録されること");
        match ctx {
            JobHistoryContext::Forward(OperationRecord::Rename { fs, old_path, .. }) => {
                assert!(
                    is_same_filesystem(fs.as_ref(), local.as_ref()),
                    "行の実 FS（ローカル）へ投入されること"
                );
                assert_eq!(old_path, &PathBuf::from(LOCAL_PIN));
            }
            _ => panic!("Rename 文脈で登録されるべき"),
        }
    }

    /// 横断集約一覧の一括リネームは、全行が同一 FS でなければ 1 回の改名にまとめられない
    /// （#2114）。`request_batch_rename` は FS 1 本を要求し、Undo も「1 バッチ＝1 操作」なので、
    /// 別々の接続先が混ざる選択はまとめて改名できない。
    #[test]
    fn a_tag_listing_batch_rename_requires_a_single_filesystem() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        // (a) ローカルとクラウドが混ざる横断集約一覧の選択は拒否される。
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let cloud: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
                local.clone(),
                VirtualPath::from_string("tag://t1"),
                &[LOCAL_PIN, CLOUD_PIN],
                Some(cloud),
            );

            assert_eq!(
                FileOperationController::rename_target(&mut state).err(),
                Some(RenameRefusal::Scattered)
            );

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_rename_path(s, w)
            });

            assert!(
                dialogs.batch_rename_items.lock().unwrap().is_empty(),
                "一括リネームダイアログを開いてはいけない"
            );
            assert!(
                dialogs.rename_calls.lock().unwrap().is_empty(),
                "単一改名ダイアログも開いてはいけない"
            );
        }

        // (b) 同じ `local` 上の別フォルダーの 2 行は一括リネームダイアログへ進む（対照）。
        //     「別々のフォルダー」は拒否理由にならない——一括の新パスは行ごとの親から組む
        //     （`compute_new_path`）ので、揃えるべきは FS だけ。
        {
            let rows = ["C:\\a\\x.txt", "C:\\b\\y.txt"];
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
                local,
                VirtualPath::from_string("tag://t1"),
                &rows,
                None,
            );
            dialogs.push_batch_rename_result(None);

            assert!(
                FileOperationController::rename_target(&mut state).is_ok(),
                "同一 FS なら Scattered にならない"
            );
            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_rename_path(s, w)
            });

            let items = dialogs.batch_rename_items.lock().unwrap();
            assert_eq!(
                items.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>(),
                rows.iter().map(PathBuf::from).collect::<Vec<_>>(),
                "同一 FS の 2 行は一括リネームダイアログへ渡る（パスは境界形）"
            );
        }
    }

    /// 全件が実行対象（`Ok`）の一括リネームのプランを組む。`(境界パス, 新名)` の列。
    /// 新パスは [`crate::application::batch_rename`] の `compute_new_path` と同じ規則
    /// （親を持たない境界パスは新名そのもの）。
    fn batch_plan(entries: &[(&str, &str)]) -> crate::application::batch_rename::RenamePlan {
        use crate::application::batch_rename::{EntryStatus, RenamePlan, RenamePlanEntry};
        RenamePlan {
            entries: entries
                .iter()
                .map(|(old, new)| {
                    let old_path = PathBuf::from(old);
                    let new_path = match old_path.parent() {
                        Some(parent) if !parent.as_os_str().is_empty() => parent.join(new),
                        _ => PathBuf::from(new),
                    };
                    RenamePlanEntry {
                        old_path: old_path.clone(),
                        old_name: old_path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| (*old).to_string()),
                        new_name: (*new).to_string(),
                        new_path,
                        status: EntryStatus::Ok,
                    }
                })
                .collect(),
        }
    }

    /// 登録されたタグ追従計画がただ 1 件の `BatchRename` で、**一括リネームのジョブと同じ
    /// `JobId`** に載っていることを確かめ、その `sources` を返す。
    ///
    /// 完了処理（`UndoController::handle_completion`）は完了したジョブの ID で `tag_follow` を
    /// 引くので、`pending` の `ForwardBatchRename` と別の ID で登録されると、両方に 1 件ずつ
    /// あっても追従は発火しない。件数と中身だけでなく、同じキーで両方を引けることまで固定する。
    fn the_only_batch_rename_follow_plan(
        state: &WindowState,
    ) -> &std::collections::HashMap<PathBuf, String> {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

        assert_eq!(
            state.ui.undo.tag_follow.len(),
            1,
            "タグ追従の計画がちょうど 1 件登録されること"
        );
        let (job_id, plan) = state.ui.undo.tag_follow.iter().next().unwrap();
        assert!(
            matches!(
                state.ui.undo.pending.get(job_id),
                Some(JobHistoryContext::ForwardBatchRename(_))
            ),
            "追従計画は一括リネームのジョブ（pending の ForwardBatchRename）と同じ JobId に載ること: {job_id:?}"
        );
        match plan {
            crate::application::tag_follow::TagFollowPlan::BatchRename { sources } => sources,
            other => panic!("BatchRename の追従計画であるべき: {other:?}"),
        }
    }

    /// 横断集約一覧（`tag://{id}`）からの一括リネームは、投函時に確定した出所キー表から
    /// `TagFollowPlan::BatchRename` を組んで登録する（#1319 / #2114, #2131）。
    ///
    /// 表の**鍵は境界パス**（完了実績の `(旧パス, 新パス)` は境界形で返るので、それで引く）、
    /// **値は行の値から導いた正規 URL**（境界パス `abc123` から引き直すと `file:///abc123` という
    /// 誰も指さないキーへ潰れる、#2069 と同じ構図）。ローカルの通常一覧では境界形＝行の値なので
    /// この食い違いは見えない——2 行とも Google Drive にして、鍵と値の形が違う場所で固定する。
    #[test]
    fn a_tag_listing_batch_rename_registers_a_follow_plan_keyed_by_boundary_path() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let rows = ["gdrive://abc123", "gdrive://def456"];
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &rows,
            None,
        );
        let gd: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.services.cloud_fs.set_google_drive(Some(gd));
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        stand_up_tag_store(&mut state, "unused");
        dialogs.push_batch_rename_result(Some(batch_plan(&[("abc123", "x"), ("def456", "y")])));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        // 前提: ダイアログには境界形が渡り、ジョブは投入されている。
        assert_eq!(
            dialogs
                .batch_rename_items
                .lock()
                .unwrap()
                .iter()
                .map(|(p, _)| p.clone())
                .collect::<Vec<_>>(),
            [PathBuf::from("abc123"), PathBuf::from("def456")],
        );

        let expected: std::collections::HashMap<PathBuf, String> = rows
            .iter()
            .map(|row| {
                let key = VirtualPath::from_string(row).to_canonical_url();
                assert!(
                    !key.starts_with("file://"),
                    "前提: 境界パスから identity_key_of を引く旧実装は file:///{{id}} になる"
                );
                (PathBuf::from(row.trim_start_matches("gdrive://")), key)
            })
            .collect();
        assert_eq!(
            the_only_batch_rename_follow_plan(&state),
            &expected,
            "鍵は境界パス・値は行の値の正規形で、選択の全行が載ること"
        );
    }

    /// 通常の一覧（ローカル）からの一括リネームでも、選択の全行ぶんの出所キー表から
    /// `TagFollowPlan::BatchRename` を組んで登録する（#1319, #2131）。
    ///
    /// こちらは `rename_target` の通常分岐（境界形＝行の値）。横断集約側だけを固定すると、
    /// 通常分岐で表を作り忘れても緑のままになる。
    #[test]
    fn a_local_batch_rename_registers_a_follow_plan_for_every_row() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let rows = [r"C:\a.txt", r"C:\b.txt"];
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = create_test_state_observing_dialogs(local);
        let lv = MockListView::new();
        for (i, row) in rows.iter().enumerate() {
            let path = PathBuf::from(row);
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            lv.model_items.lock().unwrap().push(FileItem::new(
                name,
                path,
                FileType::File,
                0,
                None,
                0,
            ));
            lv.checked_indices.lock().unwrap().push(i as i32);
        }
        *lv.item_count.lock().unwrap() = rows.len() as i32;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        stand_up_tag_store(&mut state, "unused");
        dialogs.push_batch_rename_result(Some(batch_plan(&[
            (r"C:\a.txt", "x.txt"),
            (r"C:\b.txt", "y.txt"),
        ])));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_batch_rename(s, w)
        });

        let expected: std::collections::HashMap<PathBuf, String> = rows
            .iter()
            .map(|row| {
                (
                    PathBuf::from(row),
                    VirtualPath::from_string(row).to_canonical_url(),
                )
            })
            .collect();
        assert_eq!(
            the_only_batch_rename_follow_plan(&state),
            &expected,
            "通常一覧では鍵＝行の値で、選択の全行が載ること"
        );
    }

    /// 一括リネームの Undo が部分失敗したとき、タグは**実際に戻った項目の分だけ**旧キーへ戻り、
    /// 戻せなかった項目は新キーのまま残る。残った項目は Undo に、戻った項目は Redo に載るので、
    /// Redo の成功でその項目のタグが新キーへ付け直される（#2358）。全体を当てる／何も当てない
    /// 実装では、途中の検査（戻った項目の旧キー・戻せなかった項目の新キー）のどちらかが崩れる。
    #[test]
    fn partial_batch_rename_undo_moves_tags_only_for_items_that_went_back() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::tag::TagStore;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::presentation::windows::window_state::undo_controller::UndoController;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let key = |p: &str| VirtualPath::from_string(p).to_canonical_url();
        let rows = [r"C:\a.txt", r"C:\b.txt"];
        // 一括リネームの Undo はシェル操作能力のあるローカル FS 限定。投入前チェックが通るよう、
        // 旧名・新名の両方を実在させておく。
        let local = Arc::new(
            MockFileSystem::new(vec![r"C:\a.txt", r"C:\b.txt", r"C:\x.txt", r"C:\y.txt"])
                .shell_actionable(),
        );
        let (mut state, dialogs) = create_test_state_observing_dialogs(local);
        let lv = MockListView::new();
        for (i, row) in rows.iter().enumerate() {
            let path = PathBuf::from(row);
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            lv.model_items.lock().unwrap().push(FileItem::new(
                name,
                path,
                FileType::File,
                0,
                None,
                0,
            ));
            lv.checked_indices.lock().unwrap().push(i as i32);
        }
        *lv.item_count.lock().unwrap() = rows.len() as i32;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let store = stand_up_tag_store(&mut state, &key(r"C:\a.txt"));
        let tag = store.tags_for(&key(r"C:\a.txt"))[0].id.clone();
        store.assign(&key(r"C:\b.txt"), &tag);
        dialogs.push_batch_rename_result(Some(batch_plan(&[
            (r"C:\a.txt", "x.txt"),
            (r"C:\b.txt", "y.txt"),
        ])));
        let window = HWND(std::ptr::null_mut());
        let op = crate::application::job_manager::file_op::BATCH_RENAME;
        let pair = |from: &str, to: &str| (PathBuf::from(from), PathBuf::from(to));
        let info =
            |items: Vec<(PathBuf, PathBuf)>| crate::application::job_manager::TransferUndoInfo {
                links: Default::default(),
                items,
                ..transfer_outcome("", "")
            };
        let only_pending_job = |state: &WindowState| {
            assert_eq!(state.ui.undo.pending.len(), 1);
            *state.ui.undo.pending.keys().next().unwrap()
        };
        let has_tag = |k: &str| !store.tags_for(&key(k)).is_empty();

        // 前向き: 2 件とも改名でき、タグは新キーへ付いて行く。
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_batch_rename(s, w)
        });
        let forward = only_pending_job(&state);
        UndoController::handle_completion(
            &mut state,
            forward,
            op,
            true,
            Some(info(vec![
                pair(r"C:\a.txt", r"C:\x.txt"),
                pair(r"C:\b.txt", r"C:\y.txt"),
            ])),
        );
        assert!(has_tag(r"C:\x.txt") && has_tag(r"C:\y.txt"));
        assert!(!has_tag(r"C:\a.txt") && !has_tag(r"C:\b.txt"));

        // Undo は a だけ戻り、b の戻しで失敗する。
        UndoController::perform_undo(&mut state, window);
        let undo = only_pending_job(&state);
        UndoController::handle_completion(
            &mut state,
            undo,
            op,
            false,
            Some(info(vec![pair(r"C:\x.txt", r"C:\a.txt")])),
        );
        assert!(has_tag(r"C:\a.txt"), "戻った項目のタグは旧キーへ");
        assert!(!has_tag(r"C:\x.txt"));
        assert!(has_tag(r"C:\y.txt"), "戻せなかった項目のタグは新キーのまま");
        assert!(!has_tag(r"C:\b.txt"));
        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "戻せなかった分は Undo に残る"
        );
        assert_eq!(state.ui.undo.redo_stack.len(), 1, "戻った分は Redo へ");

        // Redo は戻った a だけを対象にし、成功すればタグが新キーへ戻る。
        UndoController::perform_redo(&mut state, window);
        let redo = only_pending_job(&state);
        UndoController::handle_completion(
            &mut state,
            redo,
            op,
            true,
            Some(info(vec![pair(r"C:\a.txt", r"C:\x.txt")])),
        );
        assert!(has_tag(r"C:\x.txt"));
        assert!(!has_tag(r"C:\a.txt"));
        assert!(has_tag(r"C:\y.txt"));
        assert!(state.ui.undo.redo_stack.is_empty());
    }

    /// 横断集約一覧の行を FS 解決できなければ、ダイアログより前に合流点（#2115）で案内する
    /// （#2114）。
    #[test]
    fn a_tag_listing_row_that_cannot_be_resolved_is_reported_before_the_dialog() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &[UNRESOLVABLE_PIN],
            None,
        );

        assert_eq!(
            FileOperationController::rename_target(&mut state).err(),
            Some(RenameRefusal::Unresolvable(
                SourceResolveFailure::CrossListingRows {
                    count: 1,
                    first_name: "pin0".to_string(),
                }
            ))
        );

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        assert!(
            !dialogs.error_calls.lock().unwrap().is_empty(),
            "案内は出す（無反応にしない）"
        );
        assert!(
            dialogs.rename_calls.lock().unwrap().is_empty(),
            "改名ダイアログを開いてはいけない"
        );
    }

    /// ルート（ドライブ／クラウドサービスのルート／セクション見出し）は転送元にできず、
    /// **投入前に**可読なメッセージで拒否する（#1164）。
    ///
    /// ツリーと一覧の双方を通す。ツリーの選択は `item_map` のフル `VirtualPath`、一覧の選択は
    /// FS が返した項目パスで、GD / Box では**同じ場所でも別の文字列**になる（ツリーの
    /// `to_path_buf()` は末尾 ID だけ、一覧は `gdrive://{id}`）。片方だけ通しても穴が残る。
    #[test]
    fn transfer_rejects_root_sources_from_tree_and_list() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::mocks::{MockFileSystem, MockListView, MockTreeView};
        use std::sync::Arc;

        // (選択した場所, 拒否されるか, 説明)
        let cases: &[(&str, bool, &str)] = &[
            (
                "https://www.dropbox.com/home",
                true,
                "Dropbox のルート（実測で copy_v2 が HTTP 400 になった形）",
            ),
            ("gdrive://root", true, "Google Drive のルート"),
            ("box://0", true, "Box のルート"),
            (
                "https://contoso.sharepoint.com/sites/team/Shared%20Documents",
                true,
                "SharePoint のライブラリルート",
            ),
            ("cloud://", true, "「クラウドドライブ」セクション見出し"),
            (
                "C:\\",
                true,
                "ドライブルート（従来のガードの担当範囲＝回帰防止）",
            ),
            (
                "https://www.dropbox.com/home/Work",
                false,
                "Dropbox のフォルダーは転送できる",
            ),
            (
                "gdrive://root/abc123",
                false,
                "Google Drive のフォルダー（ツリーの親チェーンあり）は転送できる",
            ),
            (
                "gdrive://abc123",
                false,
                "Google Drive の一覧項目（単段）は転送できる——ここを塞ぐと通常のコピーが全滅する",
            ),
            ("C:\\dir\\sub", false, "通常のフォルダーは転送できる"),
        ];

        for (path, rejected, why) in cases {
            for from_tree in [true, false] {
                let (mut state, dialog_service) =
                    create_test_state_observing_dialogs(Arc::new(MockFileSystem::new(vec![])));
                // ツリーにクラウドのノードが見えている＝その FS は解決できている、という状態を
                // 作る。#1545 で転送元 FS を**ノードのパス**から引くようになったため、スロットが
                // 空のままだと解決に失敗して、ルート判定より手前で弾かれてしまう。
                let cloud: std::sync::Arc<dyn crate::domain::FileSystem> =
                    Arc::new(MockFileSystem::new(vec![]));
                state.services.cloud_fs.set_dropbox(Some(cloud.clone()));
                state
                    .services
                    .cloud_fs
                    .set_google_drive(Some(cloud.clone()));
                state.services.cloud_fs.set_box_storage(Some(cloud.clone()));
                state.services.cloud_fs.set_sharepoint(Some(cloud.clone()));
                if from_tree {
                    state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
                    let tv = MockTreeView::new(vec![FileItem::new(
                        "node".to_string(),
                        PathBuf::from(*path),
                        FileType::Directory,
                        0,
                        None,
                        0,
                    )]);
                    TreeViewOperation::select_node(&tv, 0);
                    state.ui.tree_view_state.view = Some(Box::new(tv));
                    state
                        .ui
                        .tree_view_state
                        .item_map
                        .insert(0, VirtualPath::from_string(path));
                } else {
                    state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
                    let lv = MockListView::new();
                    lv.model_items.lock().unwrap().push(FileItem::new(
                        "node".to_string(),
                        PathBuf::from(*path),
                        FileType::Directory,
                        0,
                        None,
                        0,
                    ));
                    *lv.item_count.lock().unwrap() = 1;
                    lv.checked_indices.lock().unwrap().push(0);
                    state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
                }
                // 1 ペインなのでガードを抜けると転送先の入力ダイアログが開く（＝投入へ進んだ印）。
                dialog_service.push_transfer_dest_result(None);

                let entry = if from_tree { "ツリー" } else { "一覧" };
                assert_eq!(
                    FileOperationController::selection_contains_root(&state),
                    *rejected,
                    "{entry}: {why}（D&D 側もこの判定を共有する）"
                );

                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_transfer_paths(
                        s,
                        w,
                        false,
                        TransferPlacement::Flat,
                    )
                });

                assert_eq!(
                    dialog_service.error_calls.lock().unwrap().len(),
                    usize::from(*rejected),
                    "{entry}: {why}（拒否は無反応にせず通知する）"
                );
                assert_eq!(
                    dialog_service
                        .transfer_dest_calls
                        .lock()
                        .unwrap()
                        .is_empty(),
                    *rejected,
                    "{entry}: {why}（拒否したなら転送先を尋ねない）"
                );
            }
        }
    }

    /// ツリーにフォーカスがあるとき、FS 操作へ渡す対象パスは **FS 境界形**（#1545 / #963）。
    ///
    /// ツリーの `to_path_buf()` は接続型（SFTP / FTP / WebDAV / S3）で**正規 URL**、アーカイブでは
    /// `書庫.zip\内部パス` を返す。これをそのまま FS へ渡すと #870 の事故そのもので、接続型では
    /// `debug_assert_server_path` が鳴る。**FS の解決だけ直してパス形を直さないと、正しくなった
    /// 接続型 FS へ URL を送ることになり症状が悪化する**ため、両者は必ず一緒に確かめる。
    ///
    /// 同時に、表示・ログ用の [`TreeController::get_tree_selected_path_with_name`] は従来の形の
    /// ままであることも押さえる（D&D の収集元 `selected_virtual_sources` 等が読んでいる）。
    /// **この形から復元する経路はもう無い**——クリップボードのパステキスト（#863）は
    /// ノードの `VirtualPath` を直に使う形へ移した（#1880）。
    #[test]
    fn tree_operation_target_uses_fs_boundary_path() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockTreeView;

        // (ノードの VirtualPath, FS へ渡す形, 表示・ログ用の形, 説明)
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "sftp://user@host:22/upload/sub",
                "/upload/sub",
                "sftp://user@host:22/upload/sub",
                "SFTP はサーバー絶対パス（正規 URL を渡すと #870 の MKCOL 事故になる）",
            ),
            (
                "webdav://user@host:8080/dav/docs",
                "/dav/docs",
                "webdav://user@host:8080/dav/docs",
                "WebDAV も同じ（#963 の assert が鳴る形）",
            ),
            (
                "archive:///C:/a.zip!/inner/leaf",
                "inner\\leaf",
                "C:\\a.zip\\inner\\leaf",
                "アーカイブは内部パス。`to_path_buf()` は実在しないローカル絶対パスに化ける",
            ),
            (
                "gdrive://root/abc123",
                "abc123",
                "abc123",
                "ID ベースは末尾 ID（境界形と表示形が一致する側＝非回帰の確認）",
            ),
            (
                "C:\\dir\\sub",
                "C:\\dir\\sub",
                "C:\\dir\\sub",
                "ローカルは両者とも同じ（従来経路の非回帰）",
            ),
        ];

        for (path, boundary, lossy, why) in cases {
            let mut state = create_test_state();
            state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
            let tv = MockTreeView::new(vec![FileItem::new(
                "node".to_string(),
                PathBuf::from(*path),
                FileType::Directory,
                0,
                None,
                0,
            )]);
            TreeViewOperation::select_node(&tv, 0);
            state.ui.tree_view_state.view = Some(Box::new(tv));
            state
                .ui
                .tree_view_state
                .item_map
                .insert(0, VirtualPath::from_string(path));

            let items = FileOperationController::selection_operation_items(&state);
            assert_eq!(
                items.first().map(|(p, _)| p.to_string_lossy().to_string()),
                Some((*boundary).to_string()),
                "{why}（FS 操作の対象）"
            );
            assert_eq!(
                TreeController::get_tree_selected_path_with_name(&state)
                    .map(|(p, _)| p.to_string_lossy().to_string()),
                Some((*lossy).to_string()),
                "{why}（表示・ログ用は従来のまま＝#863 の非回帰）"
            );
        }
    }

    /// ツリーにフォーカスがあるとき、FS は**ノードのパス**から解決する（#1545）。
    ///
    /// 以前は対象だけが `last_focused_pane` で切り替わり、FS は無条件でアクティブペインの
    /// カレントだった。アクティブペインがアーカイブを開いたままツリーでローカルフォルダーを
    /// 消す、のような組み合わせでパスと FS が食い違ったまま投入される。
    ///
    /// ここで確かめるのは「ペインのカレント FS ではなく対象由来の FS が返る」こと。ペインの
    /// カレント FS だけを別インスタンスへ差し替えると、ツリーノード（ローカル）の解決結果は
    /// ルーターのローカル provider が持つ元の FS のままで、両者はポインタで区別できる。
    /// 一覧フォーカスは従来どおりペインのカレント FS。
    #[test]
    fn tree_focus_resolves_fs_from_the_node_not_the_active_pane() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::{MockFileSystem, MockTreeView};
        use std::sync::Arc;

        let tree_node = "C:\\dir\\sub";

        for focus in [FocusedPane::TreeView, FocusedPane::ListView] {
            let mut state = create_test_state();
            state.ui.layout_state.last_focused_pane = focus;

            // ペインだけが別の場所（別 FS）を開いている状況。ツリーはローカルを指したまま。
            let pane_fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .navigator
                .set_current_fs_for_test(pane_fs.clone());

            let tv = MockTreeView::new(vec![FileItem::new(
                "sub".to_string(),
                PathBuf::from(tree_node),
                FileType::Directory,
                0,
                None,
                0,
            )]);
            TreeViewOperation::select_node(&tv, 0);
            state.ui.tree_view_state.view = Some(Box::new(tv));
            state
                .ui
                .tree_view_state
                .item_map
                .insert(0, VirtualPath::from_string(tree_node));

            let (_, fs) = FileOperationController::selection_operation_target(&mut state)
                .expect("対象と FS が解決できること");

            match focus {
                FocusedPane::TreeView => assert!(
                    !Arc::ptr_eq(&fs, &pane_fs),
                    "ツリーフォーカス時の FS はノード由来。ペインのカレントを使うと、\
                     ツリーのパスを別 FS へ投げることになる（#1545）"
                ),
                FocusedPane::ListView => assert!(
                    Arc::ptr_eq(&fs, &pane_fs),
                    "一覧フォーカス時は従来どおりペインのカレント FS"
                ),
            }
        }
    }

    /// D&D のルート拒否は **copy/move だけ**で、ショートカット作成（Ctrl+Shift, #590）は
    /// 従来どおり通す（#1164 レビュー [P2]）。
    ///
    /// `.lnk` はルートを指せる（`C:\` のショートカットは Explorer でも作れる）。Link 分岐の手前で
    /// 弾くと `drop_effect_at` / `link_eligible` / `plan_shortcuts` が揃って「作成可能」と
    /// 答えているのにドロップしても何も起きない。逆に copy/move はカーソル可否
    /// （`drop_effect_at`）にも同じ条件を反映しないと、許可カーソルの後に無反応になる。
    #[test]
    fn drop_rejects_root_for_copy_move_but_keeps_shortcut() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;
        use windows::Win32::Foundation::HWND;

        // 選択 1 件だけを載せた一覧ペインを作る（ドロップ先＝ペインのカレント `C:\`）。
        let state_with = |path: &str, name: &str| {
            let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
            state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
            let lv = MockListView::new();
            lv.model_items.lock().unwrap().push(FileItem::new(
                name.to_string(),
                PathBuf::from(path),
                FileType::Directory,
                0,
                None,
                0,
            ));
            *lv.item_count.lock().unwrap() = 1;
            lv.checked_indices.lock().unwrap().push(0);
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
            state
        };

        // (選択, Ctrl, Shift, 期待する効果, 説明)
        let cases: &[(&str, bool, bool, Option<DropEffectKind>, &str)] = &[
            (
                "C:\\",
                true,
                true,
                Some(DropEffectKind::Link),
                "ルートでもショートカットは作れる（Link は拒否対象外）",
            ),
            (
                "C:\\",
                true,
                false,
                None,
                "ルートのコピーはカーソルの時点で不可（許可の後に無反応にしない）",
            ),
            (
                "https://www.dropbox.com/home",
                true,
                false,
                None,
                "クラウドのルートのコピーも不可",
            ),
            (
                "C:\\dir\\sub",
                true,
                false,
                Some(DropEffectKind::Copy),
                "通常のフォルダーは従来どおりコピー可",
            ),
        ];

        for (path, ctrl, shift, expected, why) in cases {
            let mut state = state_with(path, "item");
            assert_eq!(
                FileOperationController::drop_effect_at(
                    &mut state,
                    DropDestination::View {
                        view: HWND::default(),
                        x: 0,
                        y: 0,
                    },
                    *ctrl,
                    *shift
                ),
                *expected,
                "{why}"
            );
        }

        // 投入側も同じ切り分けになること。投入経路に入ったかは `current_op_label` が**消費された
        // か**で見る——投入直前に置かれたラベルは `with_job_manager_history` が `take()` する
        // （`operations.rs` 冒頭）。テスト状態は `job_manager: None` なので `pending_op_labels`
        // へは載らず、ラベルの有無だけが手掛かりになる。ジョブを実行させるわけにはいかない
        // （実 `JobManager` を挿すと `NativeShortcutResolver` が本物の `C:\` へ `.lnk` を作る）。
        const SENTINEL: &str = "not-submitted";
        // (選択, ドロップ効果, 投入されるか, 説明)
        let drops: &[(&str, DropEffectKind, bool, &str)] = &[
            (
                "C:\\",
                DropEffectKind::Link,
                true,
                "ルートのショートカット作成は投入される（Link は拒否対象外）",
            ),
            (
                "C:\\",
                DropEffectKind::Copy,
                false,
                "ルートのコピーは投入されない",
            ),
            (
                "C:\\dir\\sub",
                DropEffectKind::Copy,
                true,
                "通常のフォルダーのコピーは投入される",
            ),
        ];

        for (path, effect, submitted, why) in drops {
            let mut state = state_with(path, "item");
            state.ui.current_op_label = Some(OpLabel::new(SENTINEL.to_string()));
            FileOperationController::handle_internal_drop(
                &mut state,
                HWND::default(),
                PendingDrop {
                    target: DropDestination::View {
                        view: HWND::default(),
                        x: 0,
                        y: 0,
                    },
                    effect: *effect,
                },
            );
            assert_eq!(
                state
                    .ui
                    .current_op_label
                    .as_ref()
                    .map(|l| l.operation.as_str())
                    != Some(SENTINEL),
                *submitted,
                "{why}"
            );
        }
    }

    /// `pinned://` 一覧をアクティブペイン（＝ドラッグソース）にしたテスト状態を作る（#1252）。
    /// 開始パスを `pinned://` にすることで、ルーターが**実物の** `SectionRootFileSystem`
    /// （読み取り専用）をそのペインへ載せる。ソースのピンは `pin` 1 件だけを選択状態にする。
    ///
    /// ペイン 0 は宛先（`local` そのもの・書き込み可、カレント `C:\`）。宛先解決は
    /// 「`list_view` を持つ最初のペイン」で止まるので、ペイン 0 にも空の一覧を据える——
    /// 据えないとソースの `pinned://` ペインが宛先に選ばれ、読み取り専用宛先で全件不可になり、
    /// 見たいソース FS の分岐まで到達しない。
    fn pinned_source_state(
        local: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        pin: &str,
    ) -> WindowState {
        pinned_source_state_with(local, &[pin], None)
    }

    /// [`pinned_source_state`] の一般形（#1644）。ピンを複数選択でき、Consumer OneDrive の FS を
    /// モックへ差し替えられる。
    ///
    /// `cloud` を注ぐと `https://onedrive.live.com/…` のピンが**実在するクラウド**として
    /// 解決するようになる。注がないと解決に失敗し、per-item 解決の成功経路を通れない。
    fn pinned_source_state_with(
        local: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        pins: &[&str],
        cloud: Option<std::sync::Arc<dyn crate::domain::FileSystem>>,
    ) -> WindowState {
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        cross_fs_source_state_with(
            local,
            VirtualPath::from_physical(PathBuf::from(PINNED_ROOT_PATH)),
            pins,
            cloud,
        )
    }

    /// [`pinned_source_state_with`] の一般形（#1757）。カレントを `tag://{id}` にも据えられる。
    ///
    /// 横断集約一覧はピンとタグの 2 つがあり、**入口の分岐はカレントの形で決まる**
    /// （`pinned://` は解除 #1755、`tag://{id}` は実体の削除 #1757）。同じ器を両方から見るので、
    /// 状態の作り方は 1 つにして「カレントだけが違う」ことを保つ。
    fn cross_fs_source_state_with(
        local: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        current: VirtualPath,
        pins: &[&str],
        cloud: Option<std::sync::Arc<dyn crate::domain::FileSystem>>,
    ) -> WindowState {
        cross_fs_source_state_observing_dialogs(local, current, pins, cloud).0
    }

    /// [`cross_fs_source_state_with`] と同じ状態を作り、据えた `MockDialogService` も返す。
    /// 削除の確認ダイアログを観測・応答したいテスト用。
    fn cross_fs_source_state_observing_dialogs(
        local: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        current: VirtualPath,
        pins: &[&str],
        cloud: Option<std::sync::Arc<dyn crate::domain::FileSystem>>,
    ) -> (
        WindowState,
        std::sync::Arc<crate::tests::mocks::MockDialogService>,
    ) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::pane::Pane;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::mocks::MockListView;

        let (mut state, dialogs) = create_test_state_observing_dialogs(local);
        let p0 = &state.ui.pane_manager.panes[0];
        let pinned_pane = Pane::new(
            current,
            p0.fs.clone(),
            p0.shell_fs.clone(),
            p0.cloud_fs.clone(),
            p0.auth_services.clone(),
            p0.sftp_connections.clone(),
            p0.ftp_connections.clone(),
            p0.webdav_connections.clone(),
            p0.s3_connections.clone(),
            p0.seafile_connections.clone(),
            p0.mega_connections.clone(),
            p0.wpd_devices.clone(),
            p0.archive_factory.clone_box(),
            p0.archive_providers.clone(),
            p0.tab_decorations.clone(),
        );
        state.ui.pane_manager.panes.push(pinned_pane);
        state.ui.pane_manager.set_active_pane_index(1);
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(Box::new(MockListView::new()));

        let lv = MockListView::new();
        for (i, pin) in pins.iter().enumerate() {
            lv.model_items.lock().unwrap().push(FileItem::new(
                format!("pin{i}"),
                PathBuf::from(*pin),
                FileType::Directory,
                0,
                None,
                0,
            ));
            lv.checked_indices.lock().unwrap().push(i as i32);
        }
        *lv.item_count.lock().unwrap() = pins.len() as i32;
        state.ui.pane_manager.panes[1].active_tab_mut().list_view = Some(Box::new(lv));
        if let Some(cloud) = cloud {
            // 解決はソースペイン（`pinned://` / `tag://{id}`）の navigator を通る。
            state.ui.pane_manager.panes[1]
                .active_tab_mut()
                .navigator
                .inject_onedrive_personal_fs(cloud);
        }
        (state, dialogs)
    }

    /// ローカルピン（項目のパスが実体の絶対パス, #657）。
    const LOCAL_PIN: &str = "C:\\pinned\\folder";
    /// クラウドピン（`is_absolute()` が偽）。ルートではない子パスを使う——ルートだと
    /// #1164 の門番で落ちて、ソース FS の分岐まで到達しない。Consumer OneDrive にしてあるのは
    /// テストからモック FS を注げる唯一のクラウドだから（`inject_onedrive_personal_fs`）。
    const CLOUD_PIN: &str = "https://onedrive.live.com/root/docs";
    /// FS を解決できないピン（サインアウト・未対応スキーム相当）。
    const UNRESOLVABLE_PIN: &str = "gdrive://abc123:docs";

    /// 横断集約一覧（`pinned://` / `tag://{id}`）の行から圧縮すると、行ごとの実 FS と全行の
    /// 共通の親フォルダーを対象にする（#2106）。
    ///
    /// 旧形（ペインの疑似 FS を見る）は読み取り専用のセクション疑似 FS で `as_compressible()`
    /// が `None` になり断るので、ダイアログが開かない。
    #[test]
    fn compress_from_a_cross_fs_listing_uses_the_rows_filesystem_and_parent() {
        use crate::application::job_manager::JobManager;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::tests::mocks::CallLog;
        use crate::tests::mocks::MockFileSystem;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use std::sync::Arc;

        for current in [
            VirtualPath::from_physical(PathBuf::from(PINNED_ROOT_PATH)),
            VirtualPath::from_string("tag://t1"),
        ] {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, dialogs) =
                cross_fs_source_state_observing_dialogs(local.clone(), current, &[LOCAL_PIN], None);

            let notifier = Arc::new(CapturingFileOperationNotifier::new());
            state.services.file_operation_notifier = notifier.clone();
            state.services.job_manager = Some(JobManager::new(notifier.clone()));

            dialogs.push_compress_result(Some((
                "pin0.zip".to_string(),
                ArchiveFormat::Zip,
                String::new(),
            )));

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_compress_paths(s, w)
            });

            // ダイアログの検査はジョブ完了を待つ**前**に置く——門番がペインの疑似 FS を見る
            // 旧形ではジョブが投入されず、`wait_for_completion` の締切まで待ってから落ちる
            // （#2086 と同じ理由）。
            let calls = dialogs.compress_calls.lock().unwrap();
            assert_eq!(
                calls.len(),
                1,
                "行の FS が圧縮可能なのでダイアログが開くべき"
            );
            assert_eq!(calls[0].0, "pin0.zip", "既定名は行の表示名から");
            drop(calls);

            notifier.wait_for_completion(file_op::COMPRESS_ITEMS);

            match local.get_calls().as_slice() {
                [CallLog::CompressItems(srcs, dest, ..)] => {
                    assert_eq!(srcs, &vec![PathBuf::from(LOCAL_PIN)], "対象は行そのもの");
                    assert_eq!(
                        dest,
                        &PathBuf::from("C:\\pinned\\pin0.zip"),
                        "宛先は行の親フォルダー（pinned:// / tag:// 由来なら落ちる）"
                    );
                }
                other => panic!("圧縮が 1 回だけ届くはず: {other:?}"),
            }
        }
    }

    /// 横断集約一覧で**同じ親**の複数行を選ぶと、1 本の書庫に揃う（#2106）。
    ///
    /// 単一行の成功と親違いの拒否だけでは、「2 行以上なら必ず断る」変異（`items.len() > 1`）が
    /// 生き残る。Issue の主張は「全行の親が 1 つに揃うときだけそこを宛先にする」なので、揃う
    /// 側の複数行も固定する。
    #[test]
    fn compress_from_a_cross_fs_listing_bundles_rows_sharing_a_parent() {
        use crate::application::job_manager::JobManager;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::tests::mocks::CallLog;
        use crate::tests::mocks::MockFileSystem;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use std::sync::Arc;

        const SIBLING_PIN: &str = "C:\\pinned\\sibling";
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_physical(PathBuf::from(PINNED_ROOT_PATH)),
            &[LOCAL_PIN, SIBLING_PIN],
            None,
        );
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(JobManager::new(notifier.clone()));
        dialogs.push_compress_result(Some((
            "both.zip".to_string(),
            ArchiveFormat::Zip,
            String::new(),
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        assert_eq!(
            dialogs.compress_calls.lock().unwrap().len(),
            1,
            "親が揃う複数行はダイアログが開くべき"
        );
        notifier.wait_for_completion(file_op::COMPRESS_ITEMS);
        match local.get_calls().as_slice() {
            [CallLog::CompressItems(srcs, dest, ..)] => {
                assert_eq!(
                    srcs,
                    &vec![PathBuf::from(LOCAL_PIN), PathBuf::from(SIBLING_PIN)],
                    "2 行とも 1 本の書庫の対象になる"
                );
                assert_eq!(dest, &PathBuf::from("C:\\pinned\\both.zip"));
            }
            other => panic!("圧縮が 1 回だけ届くはず: {other:?}"),
        }
    }

    /// 横断集約一覧の選択行の親フォルダーが 2 つ以上に分かれていれば、圧縮を拒否する
    /// （#2106）。先頭行の親を無条件で宛先にする実装だと通ってしまう。
    ///
    /// 拒否の**理由**も固定する（`Scattered`）——ダイアログとジョブの不在だけでは、無音の
    /// `Empty` へ倒す変異や `toast_message` の腕を `None` にする変異が捕まらない。
    #[test]
    fn compress_from_a_cross_fs_listing_refuses_rows_in_different_folders() {
        use crate::application::job_manager::JobManager;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_physical(PathBuf::from(PINNED_ROOT_PATH)),
            &[LOCAL_PIN, "C:\\elsewhere\\folder2"],
            None,
        );
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        assert_eq!(
            FileOperationController::compress_target(&mut state).err(),
            Some(CompressRefusal::Scattered),
            "断る理由は「別々のフォルダー」であるべき"
        );
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        assert!(
            dialogs.compress_calls.lock().unwrap().is_empty(),
            "親が揃わない選択はダイアログを開いてはいけない"
        );
        assert!(local.get_calls().is_empty(), "ジョブも投入されない");
    }

    /// [`cross_fs_source_state_observing_dialogs`] の一覧を、書庫ファイル 1 件だけを選んだ形へ
    /// 差し替える（#2113）。あちらの行は全部フォルダー（ピンの形）なので、書庫の行はここで作る。
    fn select_single_archive_row(state: &mut WindowState, name: &str, path: &str) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::tests::mocks::MockListView;

        let lv = MockListView::new();
        lv.model_items.lock().unwrap().push(FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::File,
            0,
            None,
            0,
        ));
        lv.checked_indices.lock().unwrap().push(0);
        *lv.item_count.lock().unwrap() = 1;
        let active_idx = state.ui.pane_manager.active_pane_index();
        state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .list_view = Some(Box::new(lv));
    }

    /// 横断集約一覧（`tag://{id}`）の書庫の行から展開すると、行の実 FS を対象にする（#2113）。
    ///
    /// 旧形（ペインの疑似 FS を `as_compressible()` で見る）は読み取り専用のセクション疑似 FS で
    /// 断るので、ダイアログが開かない。既定の展開先も同時に見る——旧形のカレント由来
    /// （`tag://t1`）は書き込めない場所で、そのまま Enter を押した利用者が読み取り専用の場所へ
    /// 書きに行く。
    #[test]
    fn extract_from_a_cross_fs_listing_uses_the_rows_filesystem() {
        use crate::application::job_manager::JobManager;
        use crate::domain::archive_format::ExtractOptions;
        use crate::tests::mocks::CallLog;
        use crate::tests::mocks::MockFileSystem;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use std::sync::Arc;

        const ARCHIVE_ROW: &str = "C:\\pinned\\data.zip";
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_string("tag://t1"),
            &[],
            None,
        );
        select_single_archive_row(&mut state, "data.zip", ARCHIVE_ROW);

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(JobManager::new(notifier.clone()));
        dialogs.push_extract_result(Some(("C:\\out", false)));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_extract_paths(s, w)
        });

        // ダイアログの検査はジョブ完了を待つ**前**に置く——旧形ではジョブが投入されず、
        // `wait_for_completion` の締切まで待ってから落ちる（#2086 / #2106 と同じ理由）。
        let calls = dialogs.extract_calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "行の FS が展開可能なのでダイアログが開くべき"
        );
        assert_eq!(
            calls[0].0, "C:\\pinned",
            "既定の展開先は書庫が置かれているフォルダー（カレント tag://t1 ではない）"
        );
        drop(calls);

        notifier.wait_for_completion(file_op::EXTRACT_ITEMS);
        match local.get_calls().as_slice() {
            [CallLog::ExtractItems(src, dest, options)] => {
                assert_eq!(src, &PathBuf::from(ARCHIVE_ROW), "書庫は行そのもの");
                assert_eq!(dest, &PathBuf::from("C:\\out"));
                assert_eq!(
                    *options,
                    ExtractOptions {
                        skip_single_root: false
                    }
                );
            }
            other => panic!("展開が 1 回だけ行の FS へ届くはず: {other:?}"),
        }
    }

    /// 展開先の入力もフォルダーエイリアスを展開する（#2706）。コピー / 移動・リンクと別の
    /// 確定経路（`open_whole_archive_extract`）で、展開しなければ `\proj\out` へ書く。
    #[test]
    fn an_extract_destination_expands_a_folder_alias() {
        use crate::application::job_manager::JobManager;
        use crate::tests::mocks::CallLog;
        use crate::tests::mocks::MockFileSystem;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_string("tag://t1"),
            &[],
            None,
        );
        select_single_archive_row(&mut state, "data.zip", "C:\\pinned\\data.zip");
        state
            .services
            .registered_folder_manager
            .add("C:\\p".to_string());
        state
            .services
            .registered_folder_manager
            .set_alias(0, Some("proj".to_string()))
            .expect("proj は別名にできる綴り");

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(JobManager::new(notifier.clone()));
        dialogs.push_extract_result(Some(("/proj\\out", false)));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_extract_paths(s, w)
        });

        assert_eq!(dialogs.extract_calls.lock().unwrap().len(), 1, "前提: 開く");
        notifier.wait_for_completion(file_op::EXTRACT_ITEMS);
        match local.get_calls().as_slice() {
            [CallLog::ExtractItems(_, dest, _)] => {
                assert_eq!(dest, &PathBuf::from("C:\\p\\out"));
            }
            other => panic!("展開が 1 回だけ届くはず: {other:?}"),
        }
    }

    /// 横断集約一覧（`tag://{id}`）の書庫の行の FS を解決できなければ、展開も同じ合流点
    /// （#2115）を通って案内する。旧形はペインの疑似 FS を見てトースト（単体テストでは
    /// 観測不能）で終わっていた。
    #[test]
    fn extracting_from_a_cross_fs_listing_with_an_unresolvable_row_tells_the_user() {
        use crate::application::job_manager::JobManager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        crate::tests::i18n::init_i18n();
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_string("tag://t1"),
            &[],
            None,
        );
        select_single_archive_row(&mut state, "docs.zip", "gdrive://abc123:docs.zip");
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_extract_paths(s, w)
        });

        let calls = dialogs.error_calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "解決できない行があれば案内をちょうど 1 回出す"
        );
        assert_eq!(
            calls[0].1,
            crate::fl!(
                "error-source-rows-unresolvable",
                name = "docs.zip".to_string(),
                count = 1usize
            ),
            "文言は合流点（SourceResolveFailure::message）から"
        );
        drop(calls);
        assert!(
            dialogs.extract_calls.lock().unwrap().is_empty(),
            "解決できない行があれば展開ダイアログを開かない"
        );
        assert!(local.get_calls().is_empty(), "ジョブも投入されない");
    }

    /// 横断集約一覧の行の FS が展開（圧縮能力）に対応していなければ、理由 `Unsupported` で
    /// 断る（#2113）。理由の variant まで固定するのは、無音の `Empty` へ倒す変異や
    /// `toast_message` の腕を `None` にする変異を捕まえるため（#2106 と同じ）。
    ///
    /// 対象の解決は成功させる（`inject_onedrive_personal_fs` で読み取り専用モックを注ぐ）ので、
    /// `Unresolvable` と区別できる。
    #[test]
    fn extract_target_refuses_a_cross_fs_listing_row_whose_filesystem_cannot_extract() {
        use crate::tests::mocks::MockFileSystem;
        use crate::tests::mocks::file_system_mock::MockReadOnlyFs;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let cloud: Arc<dyn crate::domain::FileSystem> =
            Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_string("tag://t1"),
            &[],
            Some(cloud),
        );
        select_single_archive_row(
            &mut state,
            "docs.zip",
            "https://onedrive.live.com/root/docs.zip",
        );

        assert_eq!(
            FileOperationController::extract_target(&mut state).err(),
            Some(ExtractRefusal::Unsupported),
            "断る理由は「FS が展開に対応していない」であるべき"
        );
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_extract_paths(s, w)
        });
        assert!(
            dialogs.extract_calls.lock().unwrap().is_empty(),
            "対応しない FS の行はダイアログを開いてはいけない"
        );
        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "解決はできているので解決失敗の案内は出ない"
        );
        assert!(local.get_calls().is_empty(), "ジョブも投入されない");
    }

    /// 横断集約一覧の行の親を対象にできない場合は拒否する（#2106）。
    ///
    /// (a) 圧縮不可の FS が混ざる・(b) FS を解決できない行がある・(c) 親がセクション疑似ルート
    /// （ドライブ直下の選択、親は `drives://`）——(a) は圧縮可否の門番を飛ばすと、(c) は親検査を
    /// 飛ばすと落ちる。
    #[test]
    fn compress_from_a_cross_fs_listing_refuses_rows_without_a_compressible_parent() {
        use crate::application::job_manager::JobManager;
        use crate::tests::mocks::{MockFileSystem, MockReadOnlyFs};
        use std::sync::Arc;

        struct Case {
            pins: &'static [&'static str],
            cloud: Option<Arc<dyn crate::domain::FileSystem>>,
            refusal: CompressRefusal,
            why: &'static str,
        }

        let cases = [
            Case {
                pins: &[CLOUD_PIN],
                cloud: Some(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])))),
                refusal: CompressRefusal::Unsupported,
                why: "圧縮不可の FS が混ざる",
            },
            Case {
                pins: &[UNRESOLVABLE_PIN],
                cloud: None,
                refusal: CompressRefusal::Unresolvable(SourceResolveFailure::CrossListingRows {
                    count: 1,
                    first_name: "pin0".to_string(),
                }),
                why: "FS を解決できない行がある",
            },
            Case {
                pins: &["C:\\"],
                cloud: None,
                refusal: CompressRefusal::NoParent,
                why: "親がセクション疑似ルート（drives://）",
            },
        ];

        for Case {
            pins,
            cloud,
            refusal,
            why,
        } in cases
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
                local.clone(),
                VirtualPath::from_string("tag://t1"),
                pins,
                cloud,
            );
            state.services.job_manager = Some(JobManager::new(
                state.services.file_operation_notifier.clone(),
            ));

            assert_eq!(
                FileOperationController::compress_target(&mut state).err(),
                Some(refusal),
                "{why}: 断る理由が違う"
            );
            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_compress_paths(s, w)
            });

            assert!(
                dialogs.compress_calls.lock().unwrap().is_empty(),
                "{why}: ダイアログを開いてはいけない"
            );
            assert!(local.get_calls().is_empty(), "{why}: ジョブも投入されない");
        }
    }

    /// タグ集約一覧（`tag://{id}`）の行に解決できないものが混ざると、削除は合流点（#2115）で
    /// 案内を出し、確認ダイアログは開かない。従来は無音で戻っていた（`handle_delete_selection`）。
    #[test]
    fn deleting_from_a_tag_listing_with_an_unresolvable_row_tells_the_user() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        crate::tests::i18n::init_i18n();
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &[LOCAL_PIN, UNRESOLVABLE_PIN],
            None,
        );
        let _rx = attach_listing_job_manager(&mut state);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        let calls = dialogs.error_calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "解決できない行があれば案内をちょうど 1 回出す"
        );
        assert_eq!(
            calls[0].1,
            crate::fl!(
                "error-source-rows-unresolvable",
                name = "pin1".to_string(),
                count = 1usize
            ),
            "文言は合流点（SourceResolveFailure::message）から"
        );
        drop(calls);
        assert!(
            dialogs.delete_confirm_names.lock().unwrap().is_empty(),
            "解決失敗は削除確認ダイアログより前に断る"
        );
    }

    /// 横断集約一覧（`pinned://`）からの圧縮も同じ合流点（#2115）を通る。旧形は
    /// `cross_fs_listing_compress_target` が無音で `None`（Empty 相当の扱い）を返していた。
    #[test]
    fn compressing_from_a_cross_fs_listing_with_an_unresolvable_row_tells_the_user() {
        use crate::application::job_manager::JobManager;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        crate::tests::i18n::init_i18n();
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_physical(PathBuf::from(PINNED_ROOT_PATH)),
            &[LOCAL_PIN, UNRESOLVABLE_PIN],
            None,
        );
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        let calls = dialogs.error_calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "解決できない行があれば案内をちょうど 1 回出す"
        );
        assert_eq!(
            calls[0].1,
            crate::fl!(
                "error-source-rows-unresolvable",
                name = "pin1".to_string(),
                count = 1usize
            ),
            "文言は合流点（SourceResolveFailure::message）から"
        );
        drop(calls);
        assert!(
            dialogs.compress_calls.lock().unwrap().is_empty(),
            "解決できない行があれば圧縮ダイアログを開かない"
        );
        assert!(local.get_calls().is_empty(), "ジョブも投入されない");
    }

    /// 転送（コピー/移動）の解決失敗の文言も合流点（#2115）から出る。旧文言
    /// `error-source-fs-unavailable` の直書きのままだと落ちる。
    #[test]
    fn transferring_from_a_cross_fs_listing_with_an_unresolvable_row_names_the_count() {
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        crate::tests::i18n::init_i18n();
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_physical(PathBuf::from(PINNED_ROOT_PATH)),
            &[LOCAL_PIN, UNRESOLVABLE_PIN],
            None,
        );

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
        });

        let calls = dialogs.error_calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "解決できない行があれば案内をちょうど 1 回出す"
        );
        assert_eq!(
            calls[0].1,
            crate::fl!(
                "error-source-rows-unresolvable",
                name = "pin1".to_string(),
                count = 1usize
            ),
            "旧文言 error-source-fs-unavailable のままだと落ちる"
        );
    }

    /// 可否カーソル（`drop_effect_at`）と投入（`handle_internal_drop`）は**同じソース解決**を
    /// 見る（#1252）。片方だけがアクティブペインの現在 FS を読むと、`pinned://` 一覧で
    /// 両方向の食い違いが出る——`pinned://` の実体は読み取り専用のセクション疑似 FS だが、
    /// `selection_transfer_sources` は項目ごとに実 FS を引くため：
    ///
    /// - ローカルピンの **move**: ペイン FS を読むと `SrcReadOnly`＝カーソル不可。投入は
    ///   解決済みなので通る（禁止カーソルのまま移動が走る）
    /// - 解決できないピンの **copy**: ペイン FS を読むと読み取り専用ソースからの copy は
    ///   `Eligible`＝カーソル可。投入は `None` で黙って何もしない（許可カーソルの後に無反応）
    ///
    /// 表 1 つから両方を回すことで、どちらの向きの食い違いも 1 本で押さえる。
    #[test]
    fn drop_cursor_and_submit_share_the_source_fs() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;
        use windows::Win32::Foundation::HWND;

        let state_with =
            |pin: &str| pinned_source_state(Arc::new(MockFileSystem::new(vec![])), pin);

        // 前提: ソースペインの現在 FS が読み取り専用でなければ、本テストは何も検出しない。
        {
            let state = state_with(LOCAL_PIN);
            assert!(
                state.ui.pane_manager.panes[1]
                    .get_current_fs()
                    .as_writable()
                    .is_none(),
                "前提: pinned:// のペイン FS は読み取り専用（書き込み可だと食い違いが生じない）"
            );
        }

        struct Case {
            pin: &'static str,
            /// カーソル側の修飾キー。投入側は確定済みの `effect` を受け取るため、
            /// 同じ操作になるよう `ctrl`/`shift` と `effect` を対で書く。
            ctrl: bool,
            shift: bool,
            effect: DropEffectKind,
            cursor: Option<DropEffectKind>,
            submitted: bool,
            why: &'static str,
        }

        let cases = &[
            Case {
                pin: LOCAL_PIN,
                ctrl: false,
                shift: true,
                effect: DropEffectKind::Move,
                cursor: Some(DropEffectKind::Move),
                submitted: true,
                why: "ローカルピンは move できる（ペイン FS を読むとカーソルだけが不可になる）",
            },
            Case {
                pin: LOCAL_PIN,
                ctrl: true,
                shift: false,
                effect: DropEffectKind::Copy,
                cursor: Some(DropEffectKind::Copy),
                submitted: true,
                why: "ローカルピンの copy は従来どおり可（対照）",
            },
            Case {
                pin: UNRESOLVABLE_PIN,
                ctrl: false,
                shift: true,
                effect: DropEffectKind::Move,
                cursor: None,
                submitted: false,
                why: "FS を解決できないピンは転送元にできない（move）",
            },
            Case {
                pin: UNRESOLVABLE_PIN,
                ctrl: true,
                shift: false,
                effect: DropEffectKind::Copy,
                cursor: None,
                submitted: false,
                why: "解決できないピンは copy も不可（ペイン FS を読むとカーソルだけが可になる）",
            },
        ];

        // 投入経路に入ったかは `current_op_label` が**消費されたか**で見る（`submit_transfer` が
        // 先頭で `take()` する）。テスト状態は `job_manager: None` なのでジョブは走らない。
        const SENTINEL: &str = "not-submitted";

        for Case {
            pin,
            ctrl,
            shift,
            effect,
            cursor,
            submitted,
            why,
        } in cases
        {
            let mut state = state_with(pin);
            assert_eq!(
                FileOperationController::drop_effect_at(
                    &mut state,
                    DropDestination::View {
                        view: HWND::default(),
                        x: 0,
                        y: 0,
                    },
                    *ctrl,
                    *shift
                ),
                *cursor,
                "カーソル: {why}"
            );

            let mut state = state_with(pin);
            state.ui.current_op_label = Some(OpLabel::new(SENTINEL.to_string()));
            FileOperationController::handle_internal_drop(
                &mut state,
                HWND::default(),
                PendingDrop {
                    target: DropDestination::View {
                        view: HWND::default(),
                        x: 0,
                        y: 0,
                    },
                    effect: *effect,
                },
            );
            assert_eq!(
                state
                    .ui
                    .current_op_label
                    .as_ref()
                    .map(|l| l.operation.as_str())
                    != Some(SENTINEL),
                *submitted,
                "投入: {why}"
            );
        }
    }

    /// スプリング遷移（#902）が凍結するソースも 1 つ（#1252）。凍結側で可否用と投入用を
    /// 分けて持つと、遷移を挟んだドラッグでだけ食い違いが復活する。
    ///
    /// 凍結値が**ペインの現在 FS ではなく `selection_transfer_sources` の結果**であることを、
    /// `pinned://`（ペイン FS は読み取り専用のセクション疑似 FS）で見分ける。
    #[test]
    fn frozen_drag_source_holds_one_source_fs() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        // (ピン, 凍結される sources があるか, 説明)
        let cases: &[(&str, bool, &str)] = &[
            (
                LOCAL_PIN,
                true,
                "ローカルピンは共有ローカル FS へ解決される（読み取り専用のペイン FS ではない）",
            ),
            (
                UNRESOLVABLE_PIN,
                false,
                "FS を解決できないピンは転送元にできない",
            ),
        ];

        for (pin, has_fs, why) in cases {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let mut state = pinned_source_state(local.clone(), pin);

            FileOperationController::freeze_drag_source(&mut state);

            let frozen = state
                .ui
                .frozen_drag_source
                .as_ref()
                .expect("凍結されている");
            assert_eq!(frozen.sources.is_some(), *has_fs, "{why}");
            if let Some(sources) = &frozen.sources {
                assert!(
                    sources
                        .iter()
                        .all(|s| is_same_filesystem(s.fs.as_ref(), local.as_ref())),
                    "{why}（共有ローカル FS そのもの）"
                );
            }
        }
    }

    /// FS 混在の選択でも、可否カーソルと投入は一致する（#1252 / #1644）。
    ///
    /// 「1 件でも読み取り専用なら move 不可」「宛先と同一 FS の項目だけ自己/子孫を見る」を
    /// 門番が per-item に評価しているかは、**混在させないと**確かめられない——単一 FS の表
    /// （`drop_cursor_and_submit_share_the_source_fs`）はどちらの規則にも触れない。
    #[test]
    fn drop_cursor_and_submit_agree_on_a_mixed_fs_selection() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;
        use windows::Win32::Foundation::HWND;

        const SENTINEL: &str = "not-submitted";
        let target = DropDestination::View {
            view: HWND::default(),
            x: 0,
            y: 0,
        };
        let state_with = || {
            let cloud: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
            pinned_source_state_with(
                Arc::new(MockFileSystem::new(vec![])),
                &[LOCAL_PIN, CLOUD_PIN],
                Some(cloud),
            )
        };

        let cases = &[
            MixedCase {
                ctrl: true,
                shift: false,
                effect: DropEffectKind::Copy,
                cursor: Some(DropEffectKind::Copy),
                submitted: true,
                why: "混在のコピーは可（クラウドが 1 つ混ざるだけで全体が不可、が本 Issue）",
            },
            MixedCase {
                ctrl: false,
                shift: true,
                effect: DropEffectKind::Move,
                cursor: Some(DropEffectKind::Move),
                submitted: true,
                why: "混在の移動も可（両 FS とも書き込み可なので `SrcReadOnly` にならない）",
            },
        ];

        for MixedCase {
            ctrl,
            shift,
            effect,
            cursor,
            submitted,
            why,
        } in cases
        {
            let mut state = state_with();
            assert_eq!(
                FileOperationController::drop_effect_at(&mut state, target, *ctrl, *shift),
                *cursor,
                "カーソル: {why}"
            );

            let mut state = state_with();
            state.ui.current_op_label = Some(OpLabel::new(SENTINEL.to_string()));
            FileOperationController::handle_internal_drop(
                &mut state,
                HWND::default(),
                PendingDrop {
                    target,
                    effect: *effect,
                },
            );
            assert_eq!(
                state
                    .ui
                    .current_op_label
                    .as_ref()
                    .map(|l| l.operation.as_str())
                    != Some(SENTINEL),
                *submitted,
                "投入: {why}"
            );
        }
    }

    /// [`drop_cursor_and_submit_agree_on_a_mixed_fs_selection`] の 1 ケース。
    /// カーソル側は修飾キー、投入側は確定済みの効果を受け取るので、両者を対で書く。
    struct MixedCase {
        ctrl: bool,
        shift: bool,
        effect: DropEffectKind,
        cursor: Option<DropEffectKind>,
        submitted: bool,
        why: &'static str,
    }

    /// 合成一覧の選択は**項目ごとに**出所 FS を解決する（#1644）。
    ///
    /// ローカルピンとクラウドピンを 1 つずつ選び、
    ///
    /// - 項目の FS が食い違うこと（＝代表 1 つに潰していない）
    /// - クラウド側のパスが**正規 URL ではなく FS 境界形**であること（#963。境界形でないと
    ///   FS は自分の知らない綴りを受け取る）
    /// - 選択全体が転送可能になること（以前はクラウドが 1 つ混ざるだけで全体が不可だった）
    ///
    /// を一度に押さえる。`is_absolute()` で分けていた旧実装は、クラウド側で `None` を返すので
    /// 1 つ目の `expect` で落ちる。
    #[test]
    fn a_synthetic_listing_resolves_the_filesystem_per_item() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let cloud: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let mut state =
            pinned_source_state_with(local.clone(), &[LOCAL_PIN, CLOUD_PIN], Some(cloud.clone()));

        let sources = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::Flat,
        )
        .expect("ローカル + クラウドの混在選択は転送元にできる");
        assert_eq!(sources.len(), 2, "選択した 2 件がそのまま対象になる");

        assert_eq!(sources[0].path, PathBuf::from(LOCAL_PIN));
        assert!(
            is_same_filesystem(sources[0].fs.as_ref(), local.as_ref()),
            "ローカルピンは共有ローカル FS"
        );

        assert!(
            is_same_filesystem(sources[1].fs.as_ref(), cloud.as_ref()),
            "クラウドピンは注入したクラウド FS（ローカルへ潰れていない）"
        );
        assert_eq!(
            sources[1].path,
            VirtualPath::from_string(CLOUD_PIN).fs_boundary_path(),
            "クラウド側は FS 境界形で渡す"
        );
        assert!(
            !is_same_filesystem(sources[0].fs.as_ref(), sources[1].fs.as_ref()),
            "2 項目の FS は別物（代表 1 つに潰していない）"
        );
    }

    /// タグの横断集約一覧（`tag://{id}`）からの削除は、**項目ごとの FS**で投入されること
    /// （#1757 / #1318）。
    ///
    /// タグ一覧の行はファイル実体（Explorer の検索結果と同じ）なので、そこでの削除は実体の削除が
    /// 正しい——`pinned://` の行が登録レコードでピン解除に倒れる（#1755）のとは別物。1 回の選択が
    /// ローカルとクラウドにまたがるので、
    ///
    /// - 確認ダイアログまで進むこと（カレントの FS は読み取り専用の疑似 FS だが、対象の FS は違う）
    /// - 逆操作の材料を持たないこと（`PendingDelete::fs` が `None`＝完了時に `Opaque`）
    ///
    /// を対で押さえる。前者だけだと「押せるが履歴が壊れる」、後者だけだと「履歴は正しいが押せない」
    /// のどちらかを見落とす。
    #[test]
    fn a_tag_listing_deletes_the_real_items_per_filesystem() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let cloud: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &[LOCAL_PIN, CLOUD_PIN],
            Some(cloud),
        );
        let _rx = attach_listing_job_manager(&mut state);
        dialogs.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert_eq!(
            dialogs.delete_confirm_names.lock().unwrap().len(),
            2,
            "選んだ 2 件について確認ダイアログまで進むこと（実体の削除であってタグ外しではない）"
        );
        let ctx = state
            .ui
            .undo
            .pending
            .values()
            .next()
            .expect("削除ジョブが投入され Undo 文脈が登録されること");
        match ctx {
            JobHistoryContext::ForwardDelete(pd) => {
                assert!(
                    pd.fs.is_none(),
                    "複数 FS にまたがる削除は逆操作の材料を持たない（#1545 の事故形を封じる）"
                );
                assert_eq!(pd.paths.len(), 2, "対象は選んだ 2 件");
            }
            _ => panic!("削除は ForwardDelete 文脈で登録されるべき"),
        }
    }

    /// **ルートが 1 件でも混ざれば削除を拒否する**（#1759 / PR#1773 レビュー P1）。
    ///
    /// 転送（#1164）に入れた `selection_contains_root` を削除にも置いた。一覧側で露見して
    /// いなかったのは疑似ルート一覧のカレント FS が読み取り専用だったから＝**偶然**で、
    /// 横断集約一覧の行は項目ごとに実 FS を引くのでその偶然が効かない。
    ///
    /// **確認ダイアログより前**に返ること（通すと「削除しますか」に答えた後で FS へ
    /// 「親のないパス」が渡り、生の API エラーになる）。
    #[test]
    fn a_selection_containing_a_root_is_refused_before_the_confirm_dialog() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        for permanent in [false, true] {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
                local,
                VirtualPath::from_string("tag://t1"),
                // 通常のファイルとドライブルートが同居する選択。
                &[LOCAL_PIN, "C:\\"],
                None,
            );
            let _rx = attach_listing_job_manager(&mut state);
            dialogs.push_delete_confirm_result(true);

            if permanent {
                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_delete_paths_permanently(s, w)
                });
            } else {
                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_delete_paths(s, w)
                });
            }

            assert!(
                dialogs.delete_confirm_names.lock().unwrap().is_empty(),
                "ルートが混ざれば確認ダイアログを開かない (permanent={permanent})"
            );
            assert!(
                state.ui.undo.pending.is_empty(),
                "削除ジョブも投入されない (permanent={permanent})"
            );
            assert!(
                !dialogs.error_calls.lock().unwrap().is_empty(),
                "案内は出す（無反応にしない） (permanent={permanent})"
            );
        }
    }

    /// 空の選択に「ルートは削除できません」を出さないこと（#1759。判定の順序）。
    ///
    /// ルート判定を空選択の確認より前に置くと、`..` にカーソルがあるだけの状態で `Delete` を
    /// 押しただけで案内が出る。
    #[test]
    fn an_empty_selection_does_not_raise_the_root_warning() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &[],
            None,
        );

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "空の選択では案内を出さず黙って戻る"
        );
        assert!(dialogs.delete_confirm_names.lock().unwrap().is_empty());
    }

    /// 横断集約一覧の削除で、**1 件でも書き込み不可なら選択全体を拒否する**（#1757）。
    ///
    /// 規則は移動（`sources_writable_or_warn`）と同じ。「消せる項目だけ消す」にすると、利用者が
    /// 選んだ集合と実際に消えるものがずれる。**確認ダイアログより前**に返すこと——通すと
    /// 「削除しますか」に答えたあとでジョブが失敗する（#1328）。
    #[test]
    fn a_tag_listing_delete_is_rejected_when_one_item_is_read_only() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::{MockFileSystem, MockReadOnlyFs};
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let readonly: Arc<dyn crate::domain::FileSystem> =
            Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &[LOCAL_PIN, CLOUD_PIN],
            Some(readonly),
        );
        let _rx = attach_listing_job_manager(&mut state);
        dialogs.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert!(
            dialogs.delete_confirm_names.lock().unwrap().is_empty(),
            "書き込み不可が 1 件でも混ざれば確認ダイアログを開かない"
        );
        assert!(state.ui.undo.pending.is_empty(), "削除ジョブも投入されない");
    }

    /// 恒久削除の可否も**選択全体で 1 つに倒す**（#862 / #1757）。
    ///
    /// 恒久削除を保証できない FS（クラウド相当）が 1 件でも混ざれば、選択全体を通常削除にする
    /// ——利用者が答える確認は 1 つなので、判定も 1 つ。項目ごとに分けると「元に戻せません」と
    /// 答えたのに一部だけ戻せる（あるいはその逆）ことになる。
    #[test]
    fn a_mixed_selection_falls_back_to_the_trash_when_one_fs_cannot_delete_permanently() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![])); // 既定で恒久削除に対応
        let cloud_inner = MockFileSystem::new(vec![]);
        cloud_inner.set_permanent_delete_support(false); // サーバー側ごみ箱行き
        let cloud: Arc<dyn crate::domain::FileSystem> = Arc::new(cloud_inner);
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &[LOCAL_PIN, CLOUD_PIN],
            Some(cloud),
        );
        let _rx = attach_listing_job_manager(&mut state);
        dialogs.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths_permanently(s, w)
        });

        assert_eq!(
            *dialogs.delete_confirm_permanent.lock().unwrap(),
            Some(false),
            "1 件でも恒久削除を保証できなければ、確認も削除も通常削除へ倒す"
        );
    }

    /// 混在選択のうち **1 件でも解決できなければ選択全体を拒否する**（#1644）。
    ///
    /// 解決できた分だけ運ぶと、利用者が選んだうちの一部が黙って転送される。理由も固定する
    /// （#2115）——`pin1` が解決できないので `count: 1, first_name: "pin1"`。
    #[test]
    fn a_synthetic_listing_rejects_the_whole_selection_when_one_item_is_unresolvable() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let mut state = pinned_source_state_with(local, &[LOCAL_PIN, UNRESOLVABLE_PIN], None);

        let result = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::Flat,
        );
        assert_eq!(
            result.err(),
            Some(SourceResolveFailure::CrossListingRows {
                count: 1,
                first_name: "pin1".to_string(),
            }),
            "解決できない項目が 1 件でもあれば選択全体が転送元にならない"
        );
    }

    /// 横断集約一覧の解決失敗は**全行を回して数える**（#2115）。最初の失敗で返る実装だと
    /// `count` が 1 になって落ちる——ここでは解決できない行が 2 件（`UNRESOLVABLE_PIN` と
    /// 3 件目）ある。
    #[test]
    fn cross_fs_listing_sources_counts_every_unresolvable_row() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let mut state = pinned_source_state_with(
            local,
            &[LOCAL_PIN, UNRESOLVABLE_PIN, "gdrive://zzz999:other"],
            None,
        );

        let result = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::Flat,
        );
        assert_eq!(
            result.err(),
            Some(SourceResolveFailure::CrossListingRows {
                count: 2,
                first_name: "pin1".to_string(),
            }),
            "解決できない 2 行すべてを数え、先頭の名前を報告する"
        );
    }

    /// 所在（`FileItem::relative_dir`, #1303）を載せた一覧の選択を、`(パス, 所在)` の組で
    /// 用意した状態にする（#1645）。所在が `None` の項目も混ぜられる。
    fn located_selection_state(
        local: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        items: &[(&str, Option<&str>)],
    ) -> WindowState {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockListView;

        let mut state = create_test_state_with_fs(local);
        state.ui.pane_manager.set_active_pane_index(0);
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        let lv = MockListView::new();
        for (i, (path, rel)) in items.iter().enumerate() {
            let name = std::path::Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            lv.model_items.lock().unwrap().push(
                FileItem::new(name, PathBuf::from(*path), FileType::File, 0, None, 0)
                    .with_relative_dir(rel.and_then(|r| {
                        crate::domain::file_system::RelativeLocation::from_joined(r, '\\')
                    })),
            );
            lv.checked_indices.lock().unwrap().push(i as i32);
        }
        *lv.item_count.lock().unwrap() = items.len() as i32;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state
    }

    /// 固定の `AppConfig` を返す `ConfigStore`（保持フィルターのマスク付与テスト #2229 用。
    /// `omnibar_controller` のテストと同じ流儀）。
    struct FixedConfigStore(crate::domain::config::AppConfig);

    impl crate::domain::config::ConfigStore for FixedConfigStore {
        fn load(&self) -> crate::domain::config::AppConfig {
            self.0.clone()
        }
        fn save(
            &self,
            _config: &crate::domain::config::AppConfig,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    /// 保持フィルターのマスク付与テスト（#2229）用の一覧選択状態。全項目を選択済みにし、
    /// `is_dir` で file/folder を混在させられる。設定 `held_scopes_operations` と、アクティブ
    /// タブの保持フィルター（`held`）を差す。
    fn scoped_selection_state(
        items: &[(&str, bool)],
        held: Option<&str>,
        held_scopes_operations: bool,
    ) -> WindowState {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        state.ui.pane_manager.set_active_pane_index(0);
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        let lv = MockListView::new();
        for (i, (path, is_dir)) in items.iter().enumerate() {
            let name = std::path::Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let file_type = if *is_dir {
                FileType::Directory
            } else {
                FileType::File
            };
            lv.model_items.lock().unwrap().push(FileItem::new(
                name,
                PathBuf::from(*path),
                file_type,
                0,
                None,
                0,
            ));
            lv.checked_indices.lock().unwrap().push(i as i32);
        }
        *lv.item_count.lock().unwrap() = items.len() as i32;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.pane_manager.panes[0].active_tab_mut().held_filter = held.map(str::to_string);
        state.services.config_repository = Some(Arc::new(FixedConfigStore(
            crate::domain::config::AppConfig {
                filter: Some(crate::domain::config::FilterConfig {
                    clear_on_go_up: None,
                    hide_patterns: None,
                    held_scopes_operations: Some(held_scopes_operations),
                }),
                ..Default::default()
            },
        )));
        state
    }

    /// 設定オン＋保持中なら、フォルダーの項目にだけマスクが付く（ファイルには付かない）。
    #[test]
    fn scoped_sources_attach_mask_only_to_folders_when_enabled() {
        let items = [("C:\\proj\\src", true), ("C:\\proj\\readme.md", false)];
        let mut state = scoped_selection_state(&items, Some("*.txt"), true);

        let (sources, _) =
            FileOperationController::selection_transfer_sources_scoped_with_tag_keys(
                &mut state,
                TransferPlacement::Flat,
            )
            .expect("通常の一覧は転送元にできる");

        let masks: Vec<Option<&str>> = sources.iter().map(|s| s.include_mask()).collect();
        assert_eq!(
            masks,
            vec![Some("*.txt"), None],
            "フォルダーにだけマスクが付き、トップレベルのファイルには付かない"
        );
    }

    /// 設定オフなら、保持中でもマスクは付かない。
    #[test]
    fn scoped_sources_carry_no_mask_when_disabled() {
        let items = [("C:\\proj\\src", true)];
        let mut state = scoped_selection_state(&items, Some("*.txt"), false);

        let (sources, _) =
            FileOperationController::selection_transfer_sources_scoped_with_tag_keys(
                &mut state,
                TransferPlacement::Flat,
            )
            .expect("通常の一覧は転送元にできる");

        assert!(
            sources.iter().all(|s| s.subtree.is_none()),
            "設定オフなら保持中でもマスクを付けない"
        );
    }

    /// ツリーにフォーカスがあるときはマスクを付けない——`held_scope` は一覧経路専用
    /// （[`FileOperationController::selection_sources_inner`] の doc）。
    ///
    /// **実際にツリーノードを選ばせて解決を通す**——対象が 0 件（`Err`）で通す形にすると、
    /// ツリー分岐で誤って `list_scope = true` にする退行が緑のまま残る（#1274 と同じ罠）。
    #[test]
    fn scoped_sources_carry_no_mask_from_the_tree() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;

        let items = [("C:\\proj\\src", true)];
        let mut state = scoped_selection_state(&items, Some("*.txt"), true);
        // ツリーへ実際にノードを選ばせる（`select_tree_node` と同じ形。この mod からは
        // `copy_path_text_tests` 側の private ヘルパーへ届かない）。
        let tree_path = "C:\\proj\\src";
        let vpath = VirtualPath::from_string(tree_path);
        let tv = MockTreeView::new(vec![FileItem::new(
            "src".to_string(),
            vpath.to_path_buf(),
            FileType::Directory,
            0,
            None,
            0,
        )]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state.ui.tree_view_state.item_map.insert(0, vpath);
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

        let (sources, _) =
            FileOperationController::selection_transfer_sources_scoped_with_tag_keys(
                &mut state,
                TransferPlacement::Flat,
            )
            .expect("ツリーで選んだフォルダーも転送元にできる");

        assert!(!sources.is_empty(), "ツリーの選択ノードが対象になるべき");
        assert!(
            sources.iter().all(|s| s.subtree.is_none()),
            "ツリー起点の解決ではマスクを付けない"
        );
    }

    /// 条件付きの転送（#1451）が断る理由は、条件ごとに区別される。
    ///
    /// 落ちる条件: 照合から落ちるトークンが他の条件と混ざったとき（`*.log content:ERROR`）に
    /// 通してしまう（`content:` を黙って捨てて `*.log` 全部を運ぶ）、または断る理由を取り違える。
    #[test]
    fn filtered_transfer_accepts_metadata_tokens() {
        // メタデータ条件（#2572）はジョブの展開が 1 件ずつ読んで評価する（#2577）ので断らない。
        // メタデータ条件だけの条件も「条件なし」にしない。
        assert_eq!(filtered_transfer_refusal("*.jpg width:>1920"), None);
        assert_eq!(filtered_transfer_refusal("taken:2024"), None);
    }

    #[test]
    fn filtered_transfer_refusal_names_the_reason() {
        assert_eq!(filtered_transfer_refusal("*.jpg"), None);
        assert_eq!(filtered_transfer_refusal("size:>=1MB"), None);
        assert_eq!(
            filtered_transfer_refusal("*.log content:ERROR"),
            Some(FilteredTransferRefusal::UnsupportedToken(vec!["content"]))
        );
        assert_eq!(
            filtered_transfer_refusal("content:foo"),
            Some(FilteredTransferRefusal::UnsupportedToken(vec!["content"]))
        );
        assert_eq!(
            filtered_transfer_refusal(""),
            Some(FilteredTransferRefusal::NoCondition)
        );
        // 既知キーの読めない値は、名前部が残っていても断る（PR#2239 レビュー P1）。
        assert_eq!(
            filtered_transfer_refusal("*.log after:tomorrow"),
            Some(FilteredTransferRefusal::UnreadableToken(vec![
                "after:tomorrow".to_string()
            ]))
        );
        // 評価に I/O が要るキーの読めない値も断る（`dropped` にも載らない、PR#2239 再レビュー）。
        assert_eq!(
            filtered_transfer_refusal("*.log empty:bogus"),
            Some(FilteredTransferRefusal::UnreadableToken(vec![
                "empty:bogus".to_string()
            ]))
        );
        assert_eq!(
            filtered_transfer_refusal("*.log size:big"),
            Some(FilteredTransferRefusal::UnreadableToken(vec![
                "size:big".to_string()
            ]))
        );
        assert!(matches!(
            filtered_transfer_refusal("m/^img"),
            Some(FilteredTransferRefusal::BadPattern(_))
        ));
    }

    /// 検索の範囲を決めるトークン（`in:` / `exclude:`、#1400）は転送に運べない条件として断る
    /// （`ItemCondition::parse` の `dropped` 網、#1451 / #1406 と同じ形）。
    #[test]
    fn exclude_token_refuses_a_filtered_transfer() {
        assert_eq!(
            filtered_transfer_refusal("*.js exclude:node_modules/"),
            Some(FilteredTransferRefusal::UnsupportedToken(vec!["exclude"]))
        );
    }

    /// 除外パターンに一致する行は落ちる（#1406）。落ちる条件: フォルダー `node_modules` が
    /// 残る、ファイル `b.tmp` が残る、名前が同じでも種別違い（ファイルの `node_modules`）が
    /// 誤って落ちる。
    #[test]
    fn retain_not_excluded_drops_matching_rows() {
        use crate::domain::exclude_patterns::ExcludePatterns;

        let patterns = ExcludePatterns::parse("*.tmp;node_modules/")
            .unwrap()
            .unwrap();
        let entries: Vec<SelectionEntry> = vec![
            (
                PathBuf::from("C:\\proj\\a.txt"),
                "a.txt".to_string(),
                None,
                false,
            ),
            (
                PathBuf::from("C:\\proj\\b.tmp"),
                "b.tmp".to_string(),
                None,
                false,
            ),
            (
                PathBuf::from("C:\\proj\\node_modules"),
                "node_modules".to_string(),
                None,
                true,
            ),
            (
                PathBuf::from("C:\\proj\\node_modules.txt"),
                "node_modules".to_string(),
                None,
                false,
            ),
        ];

        let kept = retain_not_excluded(entries, &patterns);
        let names: Vec<&str> = kept.iter().map(|(_, name, _, _)| name.as_str()).collect();
        assert_eq!(
            names,
            vec!["a.txt", "node_modules"],
            "*.tmp のファイルと、フォルダーの node_modules だけが落ち、\
             同名でもファイルの node_modules は残る（dir_only はフォルダーにだけ効く）"
        );
        assert!(
            kept.iter().any(|(_, _, _, is_dir)| !*is_dir),
            "残った node_modules はファイル側（is_dir=false）である"
        );
    }

    /// 除外パターンで絞ったとき、フォルダーの項目にだけ `SubtreeFilter::Exclude` が付き、
    /// ファイルには付かない（#1406。保持フィルター・条件付き転送のマスク付与と同型）。
    #[test]
    fn exclude_scope_attaches_to_folders_only() {
        use crate::domain::exclude_patterns::ExcludePatterns;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        state.ui.pane_manager.set_active_pane_index(0);
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        let items = [("C:\\proj\\src", true), ("C:\\proj\\readme.md", false)];
        let lv = MockListView::new();
        for (i, (path, is_dir)) in items.iter().enumerate() {
            let name = std::path::Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let file_type = if *is_dir {
                crate::domain::file_system::FileType::Directory
            } else {
                crate::domain::file_system::FileType::File
            };
            lv.model_items
                .lock()
                .unwrap()
                .push(crate::domain::file_system::FileItem::new(
                    name,
                    PathBuf::from(*path),
                    file_type,
                    0,
                    None,
                    0,
                ));
            lv.checked_indices.lock().unwrap().push(i as i32);
        }
        *lv.item_count.lock().unwrap() = items.len() as i32;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

        let patterns = ExcludePatterns::parse("*.log").unwrap().unwrap();
        let (sources, _) =
            FileOperationController::selection_transfer_sources_excluded_with_tag_keys(
                &mut state,
                TransferPlacement::Flat,
                &patterns,
            )
            .expect("通常の一覧は転送元にできる");

        assert_eq!(sources.len(), 2, "一致しない行はどちらも残る");
        let subtrees: Vec<bool> = sources.iter().map(|s| s.subtree.is_some()).collect();
        assert_eq!(
            subtrees,
            vec![true, false],
            "フォルダーにだけ SubtreeFilter::Exclude が付き、トップレベルのファイルには付かない"
        );
        assert!(matches!(
            sources[0].subtree,
            Some(SubtreeFilter::Exclude(_))
        ));
    }

    /// ダイアログを閉じた後（#1406）: 読めたパターンは `HistoryManager` の除外履歴へ積む
    /// （終了時の `save_config` がそこから書き出す）。
    ///
    /// 落ちる条件: 設定ファイルへ直接書く形に戻す（終了時の `[history]` 差し替えで消える）／
    /// 履歴へ積まない。
    #[test]
    fn finishing_with_readable_patterns_records_history() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        FileOperationController::finish_transfer_excluding(
            &mut state,
            HWND::default(),
            false,
            Some("*.tmp;node_modules/".to_string()),
        );

        assert_eq!(
            state
                .services
                .history_manager
                .get_exclude_patterns()
                .unwrap(),
            vec!["*.tmp;node_modules/".to_string()]
        );
    }

    /// キャンセル・空欄・読めないパターンは履歴へ積まない（何も転送しない）。
    ///
    /// 落ちる条件: 空欄や `a/b` まで履歴に残り、次回の初期値が読めない入力になる。
    #[test]
    fn finishing_without_readable_patterns_records_nothing() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        for input in [None, Some(" ; ".to_string()), Some("a/b".to_string())] {
            FileOperationController::finish_transfer_excluding(
                &mut state,
                HWND::default(),
                false,
                input,
            );
        }

        assert!(
            state
                .services
                .history_manager
                .get_exclude_patterns()
                .unwrap()
                .is_empty()
        );
    }

    /// 条件付きの転送（#1451）は、フォルダーに条件のマスクを付け、直接選んだファイルは
    /// 一致するものだけを残す。
    ///
    /// 落ちる条件: 一致しないファイル（`b.txt`）が残る、一致するファイルにマスクが付く、
    /// またはフォルダーにマスクが付かない。
    #[test]
    fn filtered_sources_mask_folders_and_drop_unmatched_files() {
        let items = [
            (r"C:\proj\src", true),
            (r"C:\proj\a.jpg", false),
            (r"C:\proj\b.txt", false),
        ];
        let mut state = scoped_selection_state(&items, None, false);

        let (sources, _) =
            FileOperationController::selection_transfer_sources_filtered_with_tag_keys(
                &mut state,
                TransferPlacement::Flat,
                "*.jpg",
            )
            .expect("通常の一覧は転送元にできる");

        let got: Vec<(&str, Option<&str>)> = sources
            .iter()
            .map(|s| (s.name.as_str(), s.include_mask()))
            .collect();
        assert_eq!(
            got,
            vec![("src", Some("*.jpg")), ("a.jpg", None)],
            "フォルダーには条件のマスク、ファイルは一致するものだけ"
        );
    }

    /// 条件がメタデータ条件を含むと（#2577）、直接選んだファイルは安い条件（名前）だけで落とし、
    /// 残ったファイルにもマスクを付けてジョブへ評価を委ねる。
    ///
    /// 落ちる条件: 名前で落ちるファイル（`b.txt`）が残る、メタデータ条件のせいで UI 側で全ファイルを
    /// 落とす（`matches` はメタデータ条件があると常に偽）、または残ったファイルにマスクが付かない。
    #[test]
    fn filtered_sources_hand_metadata_conditions_on_files_to_the_job() {
        let items = [
            (r"C:\proj\src", true),
            (r"C:\proj\a.jpg", false),
            (r"C:\proj\b.txt", false),
        ];
        let mut state = scoped_selection_state(&items, None, false);

        let (sources, _) =
            FileOperationController::selection_transfer_sources_filtered_with_tag_keys(
                &mut state,
                TransferPlacement::Flat,
                "*.jpg width:>1000",
            )
            .expect("通常の一覧は転送元にできる");

        let got: Vec<(&str, Option<&str>)> = sources
            .iter()
            .map(|s| (s.name.as_str(), s.include_mask()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("src", Some("*.jpg width:>1000")),
                ("a.jpg", Some("*.jpg width:>1000"))
            ],
        );
    }

    /// 条件付きの転送は保持フィルターと重ねない——保持中・操作にも適用の設定オンでも、
    /// 付くのは選んだ条件だけ。
    #[test]
    fn filtered_sources_ignore_the_held_filter() {
        let items = [(r"C:\proj\src", true)];
        let mut state = scoped_selection_state(&items, Some("*.txt"), true);

        let (sources, _) =
            FileOperationController::selection_transfer_sources_filtered_with_tag_keys(
                &mut state,
                TransferPlacement::Flat,
                "*.jpg",
            )
            .expect("通常の一覧は転送元にできる");

        let masks: Vec<Option<&str>> = sources.iter().map(|s| s.include_mask()).collect();
        assert_eq!(masks, vec![Some("*.jpg")]);
    }

    /// 条件付きの転送は、ツリーで選んだフォルダーにもマスクを付ける（保持フィルターと違い
    /// 利用者がその場で条件を名指ししているので、一覧経路に限らない）。
    ///
    /// 実際にツリーノードを選ばせて解決を通す（`scoped_sources_carry_no_mask_from_the_tree`
    /// と同じ理由）。
    #[test]
    fn filtered_sources_mask_the_tree_node_too() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;

        let items = [(r"C:\proj\src", true)];
        let mut state = scoped_selection_state(&items, None, false);
        let vpath = VirtualPath::from_string(r"C:\proj\src");
        let tv = MockTreeView::new(vec![FileItem::new(
            "src".to_string(),
            vpath.to_path_buf(),
            FileType::Directory,
            0,
            None,
            0,
        )]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state.ui.tree_view_state.item_map.insert(0, vpath);
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

        let (sources, _) =
            FileOperationController::selection_transfer_sources_filtered_with_tag_keys(
                &mut state,
                TransferPlacement::Flat,
                "*.jpg",
            )
            .expect("ツリーで選んだフォルダーも転送元にできる");

        assert!(!sources.is_empty(), "ツリーの選択ノードが対象になるべき");
        assert!(
            sources.iter().all(|s| s.include_mask() == Some("*.jpg")),
            "ツリー起点でも条件のマスクが付くべき"
        );
    }

    /// 削除等が使う `selection_transfer_sources_with_tag_keys`（`held_scope=false`）は、
    /// 設定オン＋保持中でもマスクを付けない。
    #[test]
    fn unscoped_entries_never_carry_a_mask() {
        let items = [("C:\\proj\\src", true)];
        let mut state = scoped_selection_state(&items, Some("*.txt"), true);

        let (sources, _) = FileOperationController::selection_transfer_sources_with_tag_keys(
            &mut state,
            TransferPlacement::Flat,
        )
        .expect("通常の一覧は転送元にできる");

        assert!(
            sources.iter().all(|s| s.subtree.is_none()),
            "held_scope=false の入口はマスクを付けない"
        );
    }

    /// 階層再現（#1645）の相対階層は**一覧が載せた所在**から来る。
    ///
    /// 選択のパスから共通祖先を割り出す方式は採らない——ここで見ているのは「所在を持つ項目だけが
    /// サブフォルダーを得る」こと。パス演算なら `C:\proj\readme.md` にも `C:\proj` 基準の相対が
    /// 付いてしまい、`x.rs` の 2 件も共通祖先が `C:\proj\src` へずれて `src` が落ちる。
    #[test]
    fn keep_folders_carries_the_listing_location_into_the_sources() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let items = [
            ("C:\\proj\\src\\a\\x.rs", Some("src\\a")),
            ("C:\\proj\\src\\b\\x.rs", Some("src\\b")),
            ("C:\\proj\\readme.md", None),
        ];
        let mut state = located_selection_state(Arc::new(MockFileSystem::new(vec![])), &items);

        let sources = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::KeepFolders,
        )
        .expect("通常の一覧は転送元にできる");
        let rel_dirs: Vec<Vec<String>> = sources.iter().map(|s| s.rel_dir.clone()).collect();
        assert_eq!(
            rel_dirs,
            vec![
                vec!["src".to_string(), "a".to_string()],
                vec!["src".to_string(), "b".to_string()],
                Vec::new(),
            ],
            "所在を持つ項目だけが宛先の下にサブフォルダーを得る"
        );
    }

    /// **タグ集約（`tag://{id}`）の絶対所在は `KeepFolders` でも配置に使わない**（#1772）。
    ///
    /// 上の検索結果は起点からの相対なのでサブフォルダーになるが、タグ集約の所在は絶対
    /// （`C:\work\docs` / `sftp://alice@host:22/home/alice`）で、宛先の下へ再現しても意味が
    /// 無い（`docs/dev/specs/ui/tags.md`）。**上の相対のケースと対で見るのが要点**——
    /// `RelativeLocation::root` の判定が外れると、こちらだけが黙って `work\docs` を作り始める。
    ///
    /// これを「`C:` が実名にならないこと」に頼っていたのが #1772 以前の形で、割り戻せない頭を
    /// `root` へ移した時点でその偶然は消えた（#1757）。
    #[test]
    fn keep_folders_does_not_reproduce_an_absolute_location() {
        use crate::domain::file_system::RelativeLocation;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let items = [
            (
                "C:\\work\\docs\\report.txt",
                RelativeLocation::absolute(
                    "C:\\",
                    vec![Arc::from("work"), Arc::from("docs")],
                    '\\',
                ),
            ),
            (
                "sftp://alice@example.com:22/home/alice/note.md",
                RelativeLocation::absolute(
                    "sftp://alice@example.com:22/",
                    vec![Arc::from("home"), Arc::from("alice")],
                    '/',
                ),
            ),
        ];
        let mut state =
            absolute_located_selection_state(Arc::new(MockFileSystem::new(vec![])), &items);

        let sources = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::KeepFolders,
        )
        .expect("タグ集約の項目は転送元にできる");
        assert!(
            sources.iter().all(|s| s.rel_dir.is_empty()),
            "絶対所在は宛先直下へ倒す: {:?}",
            sources.iter().map(|s| &s.rel_dir).collect::<Vec<_>>()
        );
    }

    /// 絶対所在（#1772）を載せた一覧の選択を用意する（[`located_selection_state`] の絶対版）。
    fn absolute_located_selection_state(
        local: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        items: &[(&str, Option<crate::domain::file_system::RelativeLocation>)],
    ) -> WindowState {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockListView;

        let mut state = create_test_state_with_fs(local);
        state.ui.pane_manager.set_active_pane_index(0);
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        let lv = MockListView::new();
        for (i, (path, rel)) in items.iter().enumerate() {
            let name = std::path::Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            lv.model_items.lock().unwrap().push(
                FileItem::new(name, PathBuf::from(*path), FileType::File, 0, None, 0)
                    .with_relative_dir(rel.clone()),
            );
            lv.checked_indices.lock().unwrap().push(i as i32);
        }
        *lv.item_count.lock().unwrap() = items.len() as i32;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state
    }

    /// 既定（`Flat`）では所在を写さない——従来のコピー / 移動の配置は変わらない（#1645）。
    ///
    /// 所在は検索結果なら常に載っているので、`placement` を見ずに写す実装にすると
    /// **素の `copy` の宛先が黙って変わる**。
    #[test]
    fn flat_placement_ignores_the_listing_location() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let items = [("C:\\proj\\src\\a\\x.rs", Some("src\\a"))];
        let mut state = located_selection_state(Arc::new(MockFileSystem::new(vec![])), &items);

        let sources = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::Flat,
        )
        .expect("通常の一覧は転送元にできる");
        assert!(
            sources[0].rel_dir.is_empty(),
            "Flat では所在を写さない（従来の配置のまま）"
        );
    }

    /// 合成一覧（`pinned://`）の per-item 解決は `KeepFolders` でも壊れない（#1644 / #1645）。
    ///
    /// ピンの項目は所在を持たないので結果は宛先直下——階層再現のコマンドを、階層の無い一覧で
    /// 実行しても素のコピーとして成立する（＝コマンドがそこで死なない）。
    #[test]
    fn keep_folders_reaches_the_synthetic_listing_branch_too() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let mut state = pinned_source_state_with(local, &[LOCAL_PIN], None);

        let sources = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::KeepFolders,
        )
        .expect("ローカルピンは転送元にできる");
        assert!(
            sources[0].rel_dir.is_empty(),
            "ピンの項目は所在を持たないので宛先直下"
        );
    }

    /// 合成一覧からの move は Undo の戻し先を持たない（#1644）。
    ///
    /// ピンはそれぞれ別の場所の実体を指すので「戻し先のディレクトリ」が 1 つに定まらない。
    /// カレントをそのまま返していた頃は、`pinned://` という**どこも指さない文字列**が
    /// 戻し転送の宛先になっていた（ツリー側だけが疑似ルートを除外していた）。
    #[test]
    fn a_synthetic_listing_has_no_undo_source_dir() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let state = pinned_source_state(Arc::new(MockFileSystem::new(vec![])), LOCAL_PIN);
        assert_eq!(
            FileOperationController::selection_src_parent(&state),
            None,
            "合成一覧の戻し先は一意に定まらない（`pinned://` を返してはならない）"
        );
    }

    /// Shell 一覧（`shell:Desktop` 等）の行の解析名は実ファイルシステムのパス（#2408）。
    const DESKTOP_ROW: &str = "C:\\Users\\u\\Desktop\\nf_probe";
    /// ごみ箱の行の解析名（削除済み項目の内部表現, #1564）。
    const BIN_ROW: &str = "C:\\$Recycle.Bin\\S-1-5-21\\$R0AK2OO";

    /// カレントを Shell の場所にした、`rows` 全選択の状態（#2408）。`cross_fs_source_state_with`
    /// と同じ器で、カレントだけが違う。
    fn shell_source_state(
        local: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        current: VirtualPath,
        rows: &[&str],
    ) -> WindowState {
        cross_fs_source_state_with(local, current, rows, None)
    }

    /// Shell 一覧で選んだ実パスの行は、ペインの現在 FS（`ShellFileSystem`）ではなくローカル FS を
    /// 出所にする（#2408）。
    ///
    /// ペインの FS を出所にする旧形は `open_read` が無く、コピーが「Read operation is not
    /// supported」で失敗して宛先に空のフォルダーだけが残る——その形なら `fs` がペインの FS と
    /// 一致するか、ローカル FS と一致しなくなって落ちる。
    #[test]
    fn a_shell_listing_resolves_physical_rows_to_the_local_fs() {
        use crate::domain::file_system::is_same_filesystem;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let mut state = shell_source_state(
            local,
            VirtualPath::from_shell("::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}".to_string()),
            &[DESKTOP_ROW],
        );

        let sources = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::Flat,
        )
        .expect("実パスの行は転送元にできる");
        let pane_fs = state.ui.pane_manager.panes[1].get_current_fs();
        assert_eq!(sources.len(), 1);
        assert_eq!(
            sources[0].path,
            PathBuf::from(DESKTOP_ROW),
            "行のパスのまま"
        );
        assert!(
            is_same_filesystem(sources[0].fs.as_ref(), state.services.file_system.as_ref()),
            "出所はローカル FS"
        );
        assert!(
            !is_same_filesystem(sources[0].fs.as_ref(), pane_fs.as_ref()),
            "ペインの現在 FS（読み取り手段の無い ShellFileSystem）を出所にしてはならない"
        );
    }

    /// Shell 一覧で実ファイルシステムのパスでない行（`::{GUID}`）は**全行を回して数え**、1 件でも
    /// あれば選択全体を断る（#2408）。最初の失敗で返る実装だと `count` が 1 になり、解決できた
    /// 分だけ運ぶ実装だと `Ok` になって落ちる。
    #[test]
    fn a_shell_listing_counts_every_row_that_is_not_a_filesystem_path() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let mut state = shell_source_state(
            local,
            VirtualPath::from_shell("::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}".to_string()),
            &[
                "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
                DESKTOP_ROW,
                "::{21EC2020-3AEA-1069-A2DD-08002B30309D}",
            ],
        );

        let result = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::Flat,
        );
        assert_eq!(
            result.err(),
            Some(SourceResolveFailure::NotFileSystemRows {
                count: 2,
                first_name: "pin0".to_string(),
            }),
            "解析名が実パスでない 2 行すべてを数え、先頭の名前を報告する"
        );
    }

    /// ごみ箱（基点にした検索を含む）の選択は転送の出所にならない（#2408）。行の
    /// `C:\$Recycle.Bin\…` を実パスとして通すと、元の名前でない内部表現のまま複製・移動される。
    /// ごみ箱の判定が無い／Shell 一覧の分岐より後ろだと、ごみ箱そのもの（`Shell`）は Shell 一覧の
    /// 分岐で `NotFileSystemRows` に、ごみ箱基点の検索（`Search`）は通常の分岐で `Ok` になって落ちる。
    #[test]
    fn a_recycle_bin_listing_refuses_transfer_sources() {
        use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        for current in [
            VirtualPath::from_shell(RECYCLE_BIN_PARSING_NAME.to_string()),
            VirtualPath::from_string(&format!("search://shell://{RECYCLE_BIN_PARSING_NAME}?q=x")),
        ] {
            assert!(current.is_recycle_bin(), "前提: ごみ箱の文脈 {current:?}");
            let local = Arc::new(MockFileSystem::new(vec![]));
            let mut state = shell_source_state(local, current.clone(), &[BIN_ROW]);

            let result = FileOperationController::selection_transfer_sources(
                &mut state,
                TransferPlacement::Flat,
            );
            assert_eq!(
                result.err(),
                Some(SourceResolveFailure::RecycleBinItems),
                "{current:?}"
            );
        }
    }

    /// カレントが `shell:RecycleBinFolder` のまま残ったごみ箱は `is_recycle_bin` が偽になる
    /// （#2408 で実機観測。アドレス欄の直打ちは #2416 で遷移の合流点が GUID の解析名へ揃えるが、
    /// 列挙に失敗したタブの再読込など正規化を通らない経路は残る）。それでも行が内部表現なら
    /// ごみ箱の行として断る。行側の判定が無いと `NotFileSystemRows`（場所ではない、という案内）で
    /// 落ちる。
    #[test]
    fn a_recycle_bin_opened_by_its_shell_alias_still_refuses_with_the_bin_reason() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let current = VirtualPath::from_string("shell:RecycleBinFolder");
        assert!(
            current.is_shell() && !current.is_recycle_bin(),
            "前提: ごみ箱の文脈と判定されない綴り"
        );
        let mut state = shell_source_state(
            Arc::new(MockFileSystem::new(vec![])),
            current,
            &[DESKTOP_ROW, BIN_ROW],
        );
        assert_eq!(
            FileOperationController::selection_transfer_sources(
                &mut state,
                TransferPlacement::Flat
            )
            .err(),
            Some(SourceResolveFailure::RecycleBinItems)
        );
    }

    /// Shell 一覧からの move の Undo は、行の物理的な親へ戻す（#2408）。カレントの解析名
    /// （`::{GUID}`）は戻し転送の宛先にならない。
    #[test]
    fn move_from_a_shell_listing_undoes_to_the_physical_parent() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let state = shell_source_state(
            Arc::new(MockFileSystem::new(vec![])),
            VirtualPath::from_shell("::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}".to_string()),
            &[DESKTOP_ROW, "C:\\Users\\u\\Desktop\\other"],
        );
        assert_eq!(
            FileOperationController::selection_src_parent(&state),
            Some(PathBuf::from("C:\\Users\\u\\Desktop")),
            "同じ親の行なら、その親が戻し先"
        );
    }

    /// `shell:Desktop` はユーザーとパブリックのデスクトップが混在する。親が割れた選択は戻し先が
    /// 1 つに定まらず `None`（非可逆の記録）になる（#2408）。先頭行の親を無条件で返す実装だと
    /// `Some` になって落ちる。
    #[test]
    fn move_from_a_shell_listing_with_scattered_parents_is_opaque() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let state = shell_source_state(
            Arc::new(MockFileSystem::new(vec![])),
            VirtualPath::from_shell("::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}".to_string()),
            &[DESKTOP_ROW, "C:\\Users\\Public\\Desktop\\shared"],
        );
        assert_eq!(
            FileOperationController::selection_src_parent(&state),
            None,
            "親が割れた選択の戻し先は一意に定まらない"
        );
    }

    const SHELL_DESKTOP_GUID: &str = "::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}";

    fn shell_desktop_state(rows: &[&str]) -> WindowState {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        shell_source_state(
            Arc::new(MockFileSystem::new(vec![])),
            VirtualPath::from_shell(SHELL_DESKTOP_GUID.to_string()),
            rows,
        )
    }

    /// 転送元の名前は行の表示名でなくパス末尾（実名）（#2414）。行の名前（フィクスチャでは
    /// `pin0`）は拡張子が落ち `desktop.ini` の別名にもなる表示名で、`CreateLinksJob` と引き上げの
    /// Undo 戻しがそれを宛先名に使う。表示名のままだと `pin0` になって落ちる。
    #[test]
    fn shell_listing_sources_name_rows_by_their_file_name() {
        let mut state = shell_desktop_state(&[DESKTOP_ROW]);
        let sources = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::Flat,
        )
        .expect("実パスの行は転送元にできる");
        assert_eq!(sources[0].name, "nf_probe");
    }

    /// Shell 一覧の改名は行の実パスをローカル FS で、実名で行う（#2414）。ペインの FS
    /// （`ShellFileSystem`）を返す旧形は改名を断られ、表示名のままだと `pin0` になる。
    #[test]
    fn rename_target_in_a_shell_listing_uses_the_local_fs_and_file_name() {
        use crate::domain::file_system::is_same_filesystem;

        let mut state = shell_desktop_state(&[DESKTOP_ROW]);
        let (items, fs, _table) =
            FileOperationController::rename_target(&mut state).expect("実パスの行は改名できる");
        let pane_fs = state.ui.pane_manager.panes[1].get_current_fs();
        assert_eq!(
            items,
            vec![(PathBuf::from(DESKTOP_ROW), "nf_probe".to_string())]
        );
        assert!(is_same_filesystem(
            fs.as_ref(),
            state.services.file_system.as_ref()
        ));
        assert!(!is_same_filesystem(fs.as_ref(), pane_fs.as_ref()));
    }

    /// Shell 一覧でも `::{GUID}` の行とごみ箱の内部表現の行は改名の対象にならない（#2414）。
    /// 理由の variant まで固定する。
    #[test]
    fn rename_target_in_a_shell_listing_refuses_recycle_and_guid_rows() {
        let mut state = shell_desktop_state(&["::{21EC2020-3AEA-1069-A2DD-08002B30309D}"]);
        assert_eq!(
            FileOperationController::rename_target(&mut state).err(),
            Some(RenameRefusal::Unresolvable(
                SourceResolveFailure::NotFileSystemRows {
                    count: 1,
                    first_name: "pin0".to_string(),
                }
            ))
        );

        let mut state = shell_desktop_state(&[BIN_ROW]);
        assert_eq!(
            FileOperationController::rename_target(&mut state).err(),
            Some(RenameRefusal::Unresolvable(
                SourceResolveFailure::RecycleBinItems
            ))
        );
    }

    /// Shell 一覧の圧縮は行の親へ、ローカル FS で書く（#2414）。親が割れたら `Scattered`。
    #[test]
    fn compress_target_in_a_shell_listing_writes_next_to_the_rows() {
        use crate::domain::file_system::is_same_filesystem;

        let mut state = shell_desktop_state(&[DESKTOP_ROW]);
        let (items, fs, dest_dir) =
            FileOperationController::compress_target(&mut state).expect("実パスの行は圧縮できる");
        assert_eq!(dest_dir, PathBuf::from("C:\\Users\\u\\Desktop"));
        assert_eq!(
            items,
            vec![(PathBuf::from(DESKTOP_ROW), "nf_probe".to_string())]
        );
        assert!(is_same_filesystem(
            fs.as_ref(),
            state.services.file_system.as_ref()
        ));

        let mut state = shell_desktop_state(&[DESKTOP_ROW, "C:\\Users\\Public\\Desktop\\x"]);
        assert_eq!(
            FileOperationController::compress_target(&mut state).err(),
            Some(CompressRefusal::Scattered)
        );
    }

    /// Shell 一覧の書庫の展開は、書庫の親を既定の展開先にしローカル FS で行う（#2414）。
    #[test]
    fn extract_target_in_a_shell_listing_defaults_to_the_archive_parent() {
        use crate::domain::file_system::is_same_filesystem;

        let mut state = shell_desktop_state(&[DESKTOP_ROW]);
        let (path, fs, initial_dest) = FileOperationController::extract_target(&mut state)
            .expect("実パスの行は展開の対象にできる");
        assert_eq!(path, PathBuf::from(DESKTOP_ROW));
        assert_eq!(initial_dest, "C:\\Users\\u\\Desktop");
        assert!(is_same_filesystem(
            fs.as_ref(),
            state.services.file_system.as_ref()
        ));
    }

    /// 親の一致判定（#2414）。一致なら Some、割れ・空なら None。
    #[test]
    fn shell_listing_common_parent_requires_every_row_to_agree() {
        fn entry(path: &str) -> SelectionEntry {
            (PathBuf::from(path), "n".to_string(), None, true)
        }
        assert_eq!(
            shell_listing_common_parent(&[entry(DESKTOP_ROW), entry("C:\\Users\\u\\Desktop\\b")]),
            Some(PathBuf::from("C:\\Users\\u\\Desktop"))
        );
        assert_eq!(
            shell_listing_common_parent(&[
                entry(DESKTOP_ROW),
                entry("C:\\Users\\Public\\Desktop\\x")
            ]),
            None
        );
        assert_eq!(shell_listing_common_parent(&[]), None);
    }

    /// Shell 一覧の行（表示名 `pin0`・実パス）でその場編集を始めると、初期テキストは実名
    /// （パス末尾）になる（#2414）。`rows_named_by_path` が偽なら従来どおり上書き無し。
    #[test]
    fn inline_rename_in_a_shell_listing_starts_with_the_file_name() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::tests::mocks::MockListView;

        for (rows_named_by_path, expected) in [(true, Some("nf_probe".to_string())), (false, None)]
        {
            let lv = MockListView::new();
            lv.model_items.lock().unwrap().push(FileItem::new(
                "pin0".to_string(),
                PathBuf::from(DESKTOP_ROW),
                FileType::File,
                0,
                None,
                0,
            ));
            *lv.item_count.lock().unwrap() = 1;
            assert_eq!(
                FileOperationController::start_inline_rename_at(&lv, 0, rows_named_by_path),
                InlineRenameStart::Started
            );
            assert_eq!(*lv.inline_rename_initial.lock().unwrap(), expected);
        }

        // パス末尾の無い行（ドライブ）は Shell 一覧では編集を始めない（PR#2425 レビュー P2）。
        // 始めるとビューへ「実名で編集する一覧」が伝わらず、そこからの `Tab` 続行が表示名で開く。
        let lv = MockListView::new();
        lv.model_items.lock().unwrap().push(FileItem::new(
            "ローカル ディスク (C:)".to_string(),
            PathBuf::from("C:\\"),
            FileType::Directory,
            0,
            None,
            0,
        ));
        *lv.item_count.lock().unwrap() = 1;
        assert_eq!(
            FileOperationController::start_inline_rename_at(&lv, 0, true),
            InlineRenameStart::Ignored
        );
        assert_eq!(*lv.inline_rename_at.lock().unwrap(), None, "編集を始めない");
    }

    /// `Tab` 続行などの保留（`try_begin_pending_inline_rename`）も、Shell 一覧なら実名から
    /// 編集を始める（#2414）。ペインのカレントを見ずに `false` を渡す変異で落ちる。
    #[test]
    fn a_pending_inline_edit_in_a_shell_listing_starts_with_the_file_name() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::tests::mocks::MockListView;

        let mut state = shell_desktop_state(&[]);
        let lv = MockListView::new();
        let initial = lv.inline_rename_initial.clone();
        lv.model_items.lock().unwrap().push(FileItem::new(
            "pin0".to_string(),
            PathBuf::from(DESKTOP_ROW),
            FileType::File,
            0,
            None,
            0,
        ));
        *lv.item_count.lock().unwrap() = 1;
        state.ui.pane_manager.panes[1].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .pending_inline_rename = Some(PendingInlineEdit::by_item(
            "pin0".to_string(),
            PathBuf::from(DESKTOP_ROW),
        ));

        FileOperationController::try_begin_pending_inline_rename(&mut state, 1);

        assert_eq!(initial.lock().unwrap().as_deref(), Some("nf_probe"));
    }

    /// Shell 一覧のその場編集の確定は、行の実パスをローカル FS へ、実名を旧名として投入する
    /// （#2414）。ペインの `ShellFileSystem` へ投げる旧形は確定時に失敗し、行の表示名
    /// （`pin0`）を旧名にすると Undo が `pin0` へ戻そうとする。
    #[test]
    fn commit_inline_rename_in_a_shell_listing_targets_the_local_fs() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

        let mut state = shell_desktop_state(&[DESKTOP_ROW]);
        let _rx = attach_listing_job_manager(&mut state);

        let committed = FileOperationController::commit_inline_rename(
            &mut state,
            HWND::default(),
            1,
            0,
            "renamed".to_string(),
        );

        assert!(committed, "改名ジョブが投入されること");
        let ctx = state
            .ui
            .undo
            .pending
            .values()
            .next()
            .expect("Undo 文脈が登録されること");
        match ctx {
            JobHistoryContext::Forward(OperationRecord::Rename {
                fs,
                old_path,
                old_name,
                ..
            }) => {
                assert!(is_same_filesystem(
                    fs.as_ref(),
                    state.services.file_system.as_ref()
                ));
                assert_eq!(old_path, &PathBuf::from(DESKTOP_ROW));
                assert_eq!(old_name, "nf_probe", "旧名は実名");
            }
            _ => panic!("Rename 文脈で登録されるべき"),
        }
    }

    /// 確定時にも行を検証する（`Tab` 続行は入口の門番を通らない, #2114 の教訓）。`::{GUID}` 行は
    /// 投入されない。
    #[test]
    fn commit_inline_rename_in_a_shell_listing_refuses_a_non_filesystem_row() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let mut state = shell_desktop_state(&["::{21EC2020-3AEA-1069-A2DD-08002B30309D}"]);
        let _rx = attach_listing_job_manager(&mut state);

        let committed = FileOperationController::commit_inline_rename(
            &mut state,
            HWND::default(),
            1,
            0,
            "renamed".to_string(),
        );

        assert!(!committed);
        assert!(state.ui.undo.pending.is_empty());
    }

    /// 「PC」（`::{20D04FE0-…}`）も Shell 一覧で、ドライブの行は絶対パス（`C:\`）なので実パスの
    /// 判定を通る。根の行は改名の対象にしない（#2414 セルフレビュー high）——通すと `C:\` を
    /// ローカル FS の改名へ投げ、旧名に表示名を載せた戻せない記録が残る。ダイアログ経路
    /// （`rename_target`）と、`Tab` 続行が素通りする確定（`commit_inline_rename`）の両方で断る。
    #[test]
    fn a_drive_row_in_a_shell_listing_is_not_renamed() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let mut state = shell_desktop_state(&["C:\\"]);
        assert_eq!(
            FileOperationController::rename_target(&mut state).err(),
            Some(RenameRefusal::RootRow)
        );

        let mut state = shell_desktop_state(&["C:\\"]);
        let _rx = attach_listing_job_manager(&mut state);
        let committed = FileOperationController::commit_inline_rename(
            &mut state,
            HWND::default(),
            1,
            0,
            "renamed".to_string(),
        );
        assert!(!committed, "ドライブの行は投入しない");
        assert!(state.ui.undo.pending.is_empty());
    }

    /// `F2` の入口（`handle_inline_rename`）の Shell 分岐（#2414 セルフレビュー medium）。
    ///
    /// - 実パスの行は**実名**から編集を始める。入口が `start_inline_rename_at(.., false)` を渡す
    ///   変異だと表示名（`pin0`）で始まり、拡張子を落とす改名になる。
    /// - `::{GUID}` の行・ドライブの行は編集を始めない（入口で行を検証する）。
    #[test]
    fn inline_rename_entry_in_a_shell_listing_starts_with_the_file_name() {
        use crate::tests::mocks::MockListView;

        for (row, expected_start, expected_initial) in [
            (DESKTOP_ROW, Some(0), Some("nf_probe".to_string())),
            ("::{21EC2020-3AEA-1069-A2DD-08002B30309D}", None, None),
            ("C:\\", None, None),
        ] {
            let mut state = shell_desktop_state(&[row]);
            let active_idx = state.ui.pane_manager.active_pane_index();
            let lv = MockListView::new();
            lv.model_items
                .lock()
                .unwrap()
                .push(crate::domain::FileItem::new(
                    "pin0".to_string(),
                    PathBuf::from(row),
                    crate::domain::FileType::File,
                    0,
                    None,
                    0,
                ));
            *lv.item_count.lock().unwrap() = 1;
            *lv.selected_index.lock().unwrap() = Some(0);
            let started = lv.inline_rename_at.clone();
            let initial = lv.inline_rename_initial.clone();
            state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .list_view = Some(Box::new(lv));

            FileOperationController::handle_inline_rename(&mut state, HWND::default());

            assert_eq!(*started.lock().unwrap(), expected_start, "row={row}");
            assert_eq!(*initial.lock().unwrap(), expected_initial, "row={row}");
        }
    }

    /// Shell 一覧のドラッグ元は実パス（`CF_HDROP`）で、仮想ストリームではない。ごみ箱は両方 `None`
    /// （#2408）。ローカル判定が現在 FS の同一性だけを見る旧形だと `local_paths` が `None` になり、
    /// 仮想エントリの側が `ShellFileSystem` から作ろうとして落ちる。
    #[test]
    fn drag_source_from_a_shell_listing_is_local_paths_not_virtual() {
        use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;
        use windows::Win32::Foundation::HWND;

        let state = shell_source_state(
            Arc::new(MockFileSystem::new(vec![])),
            VirtualPath::from_shell("::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}".to_string()),
            &[DESKTOP_ROW],
        );
        assert_eq!(
            FileOperationController::drag_source_local_paths(&state),
            Some(vec![PathBuf::from(DESKTOP_ROW)])
        );
        assert!(
            FileOperationController::drag_source_virtual_entries(&state, HWND::default()).is_none()
        );

        let bin = shell_source_state(
            Arc::new(MockFileSystem::new(vec![])),
            VirtualPath::from_shell(RECYCLE_BIN_PARSING_NAME.to_string()),
            &[BIN_ROW],
        );
        assert!(
            FileOperationController::drag_source_local_paths(&bin).is_none(),
            "ごみ箱の行は内部表現なので CF_HDROP に載せない"
        );
        assert!(
            FileOperationController::drag_source_virtual_entries(&bin, HWND::default()).is_none()
        );

        // 別名のまま残った `shell:RecycleBinFolder` はカレントがごみ箱と判定されない
        // （PR#2413 レビュー。直打ちは #2416 で正規化されるが、正規化を通らない経路が残る）。行が内部表現なら、カレントの綴りによらず CF_HDROP に載せない。
        let alias = shell_source_state(
            Arc::new(MockFileSystem::new(vec![])),
            VirtualPath::from_string("shell:RecycleBinFolder"),
            &[DESKTOP_ROW, BIN_ROW],
        );
        assert!(
            FileOperationController::drag_source_local_paths(&alias).is_none(),
            "別名で開いたごみ箱の行も CF_HDROP に載せない"
        );
        assert!(
            FileOperationController::drag_source_virtual_entries(&alias, HWND::default()).is_none()
        );
    }

    /// Shell 一覧からの削除は実体（ローカル FS）に対して成立し、実パスでない行が混ざれば選択全体を
    /// 断る（#2408）。ペインの現在 FS は書き込み手段の無い FS（`ShellFileSystem` の代役）に差し替える。
    ///
    /// ペインの FS を出所にする旧形は読み取り専用ガードで止まり、確認ダイアログが出ない（`None`）
    /// ので 1 つ目の表明で落ちる。`::{GUID}` の行を黙って落として残りを消す形は 2 つ目で落ちる。
    #[test]
    fn delete_from_a_shell_listing_reaches_the_local_fs_and_refuses_non_filesystem_rows() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::{MockFileSystem, MockReadOnlyFs};
        use std::sync::Arc;

        let desktop =
            VirtualPath::from_shell("::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}".to_string());
        let read_only_pane = |state: &mut WindowState| {
            state.ui.pane_manager.panes[1]
                .active_tab_mut()
                .navigator
                .set_current_fs_for_test(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![]))));
        };

        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            Arc::new(MockFileSystem::new(vec![])),
            desktop.clone(),
            &[DESKTOP_ROW],
            None,
        );
        read_only_pane(&mut state);
        let _rx = attach_listing_job_manager(&mut state);
        dialogs.push_delete_confirm_result(false);
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });
        assert_eq!(
            *dialogs.delete_confirm_permanent.lock().unwrap(),
            Some(false),
            "実パスの行はローカル FS を出所にして削除の確認まで届く"
        );

        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            Arc::new(MockFileSystem::new(vec![])),
            desktop,
            &[DESKTOP_ROW, "::{21EC2020-3AEA-1069-A2DD-08002B30309D}"],
            None,
        );
        read_only_pane(&mut state);
        let _rx = attach_listing_job_manager(&mut state);
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });
        assert_eq!(
            *dialogs.delete_confirm_permanent.lock().unwrap(),
            None,
            "実パスでない行が混ざれば、確認を出す前に選択全体を断る"
        );
    }

    /// `pinned://` 一覧を開いて `pins` を全選択し、ピン管理とダイアログ観測を据えた状態（#1755）。
    fn pinned_listing_state(
        pins: &[&str],
    ) -> (
        WindowState,
        std::sync::Arc<crate::application::pinned_folder_manager::PinnedFolderManager>,
        std::sync::Arc<crate::tests::mocks::MockDialogService>,
    ) {
        use crate::application::pinned_folder_manager::PinnedFolderManager;
        use crate::tests::mocks::{MockDialogService, MockFileSystem};
        use std::sync::Arc;

        let mut state = pinned_source_state_with(Arc::new(MockFileSystem::new(vec![])), pins, None);
        let mgr = Arc::new(PinnedFolderManager::new());
        // `load_state` は各文字列を正規 URL へ揃える（config 読み込みと同じ経路）。
        mgr.load_state(&pins.iter().map(|p| (*p).to_string()).collect::<Vec<_>>());
        state
            .services
            .cloud_fs
            .set_pinned_folder_manager(mgr.clone());
        let dialogs = Arc::new(MockDialogService::new());
        state.services.dialog_service = dialogs.clone();
        (state, mgr, dialogs)
    }

    /// `pinned://` 一覧の行は「ピン」という登録レコードで、参照先のフォルダーではない（#1755）。
    ///
    /// 複数選択の `Delete` は選んだピンを**全部**解除し、実体の削除へは進まない。**恒久削除
    /// （`Shift+Delete`）も同じ**——レコードに「恒久」という段階は無い。
    ///
    /// 「進まない」の観測点は**確認ダイアログ**にする。出ていれば「削除しますか」に答えさせた
    /// 末に実体を消す道へ入っている（ジョブの有無だけを見ると、確認で止まった場合と区別できない）。
    #[test]
    fn deleting_in_the_pinned_listing_unpins_instead_of_deleting_the_folders() {
        for permanent in [false, true] {
            let (mut state, mgr, dialogs) = pinned_listing_state(&[LOCAL_PIN, CLOUD_PIN]);
            // 確認が出たら「はい」と答える。出ないことを主張するテストだが、答えを用意して
            // おかないと「既定の false で止まっただけ」と区別できない。
            dialogs
                .delete_confirm_results
                .lock()
                .unwrap()
                .push_back(true);

            if permanent {
                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_delete_paths_permanently(s, w)
                });
            } else {
                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_delete_paths(s, w)
                });
            }

            assert!(
                mgr.to_vec().is_empty(),
                "選んだピンは全部解除される（permanent={permanent}）: {:?}",
                mgr.to_vec()
            );
            assert!(
                dialogs.delete_confirm_names.lock().unwrap().is_empty(),
                "実体の削除の確認を出してはいけない（permanent={permanent}）"
            );
        }
    }

    /// 同期クライアントのルート（絶対ローカルパス, #1508）。
    const SYNC_ROOT_A: &str = r"C:\Users\x\OneDrive";
    const SYNC_ROOT_B: &str = r"C:\Users\x\Dropbox";

    /// `sync://` 一覧を開いて `roots` を全選択し、ダイアログ観測を据えた状態（#2440）。
    /// 宛先はペイン 0（ローカル・書き込み可・カレント `C:\`）。
    fn synced_listing_state(
        roots: &[&str],
    ) -> (
        WindowState,
        std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        std::sync::Arc<crate::tests::mocks::MockDialogService>,
    ) {
        use crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_physical(PathBuf::from(SYNCED_ROOT_PATH)),
            roots,
            None,
        );
        (state, local, dialogs)
    }

    /// ツリーの「同期フォルダー」節の行（`SYNC_ROOT_A`）を選択した状態（#2440）。
    /// `real` が真なら、同期節ではない実階層のノード（`C:\dir\sub`）を選ぶ（対照用）。
    /// アクティブペインは 0（ローカル・書き込み可）で、一覧の選択は空。
    fn synced_tree_state(
        real: bool,
    ) -> (
        WindowState,
        std::sync::Arc<crate::tests::mocks::MockDialogService>,
    ) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::mocks::{MockFileSystem, MockListView, MockTreeView};
        use std::sync::Arc;

        let dir = |path: &str, name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(path),
                FileType::Directory,
                0,
                None,
                0,
            )
        };
        let (mut state, dialogs) =
            create_test_state_observing_dialogs(Arc::new(MockFileSystem::new(vec![])));
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(Box::new(MockListView::new()));
        let tv = MockTreeView::new(vec![
            dir(SYNCED_ROOT_PATH, SYNCED_ROOT_PATH),
            dir(r"C:\dir", "dir"),
        ]);
        let roots = tv.root_nodes();
        tv.expand_node(roots[0]);
        let synced =
            TreeViewOperation::set_children(&tv, roots[0], vec![dir(SYNC_ROOT_A, "OneDrive")]);
        tv.expand_node(roots[1]);
        let sub = TreeViewOperation::set_children(&tv, roots[1], vec![dir(r"C:\dir\sub", "sub")]);
        TreeViewOperation::select_node(&tv, if real { sub[0] } else { synced[0] });
        state.ui.tree_view_state.view = Some(Box::new(tv));
        let map = &mut state.ui.tree_view_state.item_map;
        map.insert(
            roots[0],
            VirtualPath::Physical(PathBuf::from(SYNCED_ROOT_PATH)),
        );
        map.insert(roots[1], VirtualPath::Physical(PathBuf::from(r"C:\dir")));
        map.insert(synced[0], VirtualPath::Physical(PathBuf::from(SYNC_ROOT_A)));
        map.insert(sub[0], VirtualPath::Physical(PathBuf::from(r"C:\dir\sub")));
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        (state, dialogs)
    }

    /// `sync://` 一覧の行のコピーは、行ごとに**ローカル FS** を出所にする（#2440）。
    ///
    /// **落ちる条件**: `is_cross_fs_listing` から `sync://` を外す（出所がカレントの
    /// セクション疑似 FS へ戻り、`is_same_filesystem` が偽になる／行の絶対パスが引けない）。
    #[test]
    fn copying_from_the_synced_listing_resolves_each_row_to_the_local_fs() {
        use crate::domain::file_system::is_same_filesystem;

        let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A, SYNC_ROOT_B]);
        let sources = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::Flat,
        )
        .expect("同期ルートの行は転送元にできる");
        assert_eq!(sources.len(), 2);
        let local = state.services.file_system.clone();
        for (src, want) in sources.iter().zip([SYNC_ROOT_A, SYNC_ROOT_B]) {
            assert!(
                is_same_filesystem(src.fs.as_ref(), local.as_ref()),
                "行の出所はローカル FS（セクション疑似 FS ではない）"
            );
            assert_eq!(src.path, PathBuf::from(want), "行の絶対パスのまま");
        }
    }

    /// `sync://` 一覧の行は削除できない（通常・恒久・条件付きのどれも確認の手前で断る, #2440）。
    ///
    /// **落ちる条件**: `synced_root_selection` が一覧フォーカス（カレント `sync://`）を見ない
    /// ——`is_cross_fs_listing` に入れた結果、削除が行ごとの実 FS（同期ルートそのもの）へ届き、
    /// 確認ダイアログまで進む。
    #[test]
    fn deleting_from_the_synced_listing_is_refused_without_a_confirm() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        crate::tests::i18n::init_i18n();
        let refused = crate::fl!("error-synced-root-not-deletable");
        for permanent in [false, true] {
            let (mut state, _local, dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
            dialogs
                .delete_confirm_results
                .lock()
                .unwrap()
                .push_back(true);
            with_modal_pump(&mut state, |s, w| {
                if permanent {
                    FileOperationController::handle_delete_paths_permanently(s, w)
                } else {
                    FileOperationController::handle_delete_paths(s, w)
                }
            });
            assert!(
                dialogs.delete_confirm_names.lock().unwrap().is_empty(),
                "確認ダイアログを出してはいけない（permanent={permanent}）"
            );
            let calls = dialogs.error_calls.lock().unwrap();
            assert_eq!(
                calls.len(),
                1,
                "断りをちょうど 1 回（permanent={permanent}）"
            );
            assert_eq!(calls[0].1, refused);
        }

        // 条件付き削除も同じ（走査ジョブを投入せず、専用の断り文言）。
        let (mut state, _local, dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
        let _rx = attach_listing_job_manager(&mut state);
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_filtered(s, w, "*", "all")
        });
        let calls = dialogs.error_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].1,
            crate::fl!("error-filtered-delete-unsupported-location")
        );
        assert!(dialogs.delete_confirm_names.lock().unwrap().is_empty());
    }

    /// `sync://` 一覧・ツリーの同期ノードからの**移動**は、どの入口でも断り、コピーは通る（#2440）。
    ///
    /// **落ちる条件**: 移動の門番（`transfer_paths_inner` / `handle_transfer_to_registered_folder`
    /// / `plan_move_into_new_dir`）のどれかを外す。コピー側の対照は、門番が `is_move` を見ずに
    /// 全転送を止める退行を捕まえる。
    #[test]
    fn moving_from_the_synced_listing_is_refused() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        crate::tests::i18n::init_i18n();
        let refused = crate::fl!("error-synced-root-not-movable");
        for is_move in [true, false] {
            // 転送（コピー / 移動）。
            let (mut state, _local, dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
            let _rx = attach_listing_job_manager(&mut state);
            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_transfer_paths(
                    s,
                    w,
                    is_move,
                    TransferPlacement::Flat,
                )
            });
            {
                let calls = dialogs.error_calls.lock().unwrap();
                if is_move {
                    assert_eq!(calls.len(), 1, "移動は断る");
                    assert_eq!(calls[0].1, refused);
                    assert!(state.ui.undo.pending.is_empty(), "ジョブは投入されない");
                } else {
                    assert!(calls.is_empty(), "コピーは門番で止まらない: {calls:?}");
                    assert_eq!(state.ui.undo.pending.len(), 1, "コピーのジョブが投入される");
                }
            }

            // 登録フォルダーへの転送。
            let (mut state, _local, dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
            let _rx = attach_listing_job_manager(&mut state);
            state
                .services
                .registered_folder_manager
                .add(r"D:\dest".to_string());
            dialogs.push_registered_folder_result((
                Some(
                    crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick::Path(
                        r"D:\dest".to_string(),
                    ),
                ),
                false,
            ));
            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_transfer_to_registered_folder(s, w, is_move)
            });
            let calls = dialogs.error_calls.lock().unwrap();
            if is_move {
                assert_eq!(calls.len(), 1, "登録フォルダーへの移動も断る");
                assert_eq!(calls[0].1, refused);
                assert!(state.ui.undo.pending.is_empty(), "ジョブは投入されない");
            } else {
                assert!(calls.is_empty(), "コピーは門番で止まらない: {calls:?}");
                assert_eq!(state.ui.undo.pending.len(), 1, "コピーのジョブが投入される");
            }
        }

        // ツリーの同期ノード（一覧は空）。実階層のノードは対照として通る。
        for (real, want_refused) in [(false, true), (true, false)] {
            let (mut state, dialogs) = synced_tree_state(real);
            let _rx = attach_listing_job_manager(&mut state);
            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_transfer_paths(s, w, true, TransferPlacement::Flat)
            });
            let calls = dialogs.error_calls.lock().unwrap();
            assert_eq!(
                calls.iter().any(|c| c.1 == refused),
                want_refused,
                "ツリー real={real}: {calls:?}"
            );
        }

        // 「新規フォルダーへ移動」の計画段（作成の前）も断る。実階層のノードは対照。
        let parent = VirtualPath::Physical(PathBuf::from(r"C:\dest"));
        let (mut state, _dialogs) = synced_tree_state(false);
        assert!(
            FileOperationController::plan_move_into_new_dir(&mut state, &parent, "new").is_none(),
            "同期ノードは新規フォルダーへ移動できない"
        );
        let (mut state, _dialogs) = synced_tree_state(true);
        assert!(
            FileOperationController::plan_move_into_new_dir(&mut state, &parent, "new").is_some(),
            "対照: 実階層のノードは計画が組める（門番が全部を止めていない）"
        );
    }

    /// `sync://` 一覧の行の改名は、一括・1 行（その場編集の確定）の両方で断る（#2440）。
    ///
    /// **落ちる条件**: `record_row_refusal` が `sync://` を見ない（改名が同期ルートそのものへ届く）。
    #[test]
    fn renaming_a_synced_row_is_refused() {
        crate::tests::i18n::init_i18n();
        let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
        assert_eq!(
            FileOperationController::rename_target(&mut state).err(),
            Some(RenameRefusal::SyncedRow)
        );
        assert_eq!(
            FileOperationController::cross_fs_listing_row_fs(
                &mut state,
                1,
                "OneDrive",
                Path::new(SYNC_ROOT_A)
            )
            .err(),
            Some(RenameRefusal::SyncedRow)
        );
        assert_eq!(
            RenameRefusal::SyncedRow.toast_message(),
            Some(crate::fl!("toast-rename-synced-root"))
        );
    }

    /// `sync://` 一覧の行を切り取ろうとしても、カット状態にならない（#2440）。
    ///
    /// **落ちる条件**: `handle_clipboard_transfer` の切り取りの門番を外す——OS クリップボードへ
    /// 載せて `mark_cut` まで進み、貼り付け先で同期ルートが移動になる。門番は OS クリップボードへ
    /// 触れる前に止めるので、このテストは正常系では OS クリップボードへ書かない。
    #[test]
    fn cutting_from_the_synced_listing_is_refused() {
        // 既存のカット表示を種にしておく。門番が効けば**何にも触れず**に戻るので残り、効かなければ
        // `clear_cut` が先に走って消える（テストでは OLE が未初期化で投入に失敗し、そこで戻る）。
        let seed = [PathBuf::from(r"C:\seed\kept.txt")];

        let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
        state.ui.clipboard.mark_cut(&seed);
        FileOperationController::handle_clipboard_transfer(&mut state, HWND::default(), true);
        assert!(
            state.ui.clipboard.is_cut_active(),
            "切り取りは門番で止まり、既存のカット表示にも触れない"
        );

        // ツリーの同期ノードも同じ。
        let (mut state, _dialogs) = synced_tree_state(false);
        state.ui.clipboard.mark_cut(&seed);
        FileOperationController::handle_clipboard_transfer(&mut state, HWND::default(), true);
        assert!(state.ui.clipboard.is_cut_active());
    }

    /// `sync://` 一覧の行は絶対ローカルパスなので、`CF_HDROP` のソース（コピー・シェルの対象）になる
    /// （#2440）。
    ///
    /// **落ちる条件**: `drag_source_local_paths` が `sync://` を通さない（現在 FS がセクション疑似 FS
    /// なので `None` になり、コピーが「コピー非対応」で止まる）。
    #[test]
    fn drag_source_local_paths_accepts_synced_rows() {
        let (state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A, SYNC_ROOT_B]);
        assert_eq!(
            FileOperationController::drag_source_local_paths(&state),
            Some(vec![PathBuf::from(SYNC_ROOT_A), PathBuf::from(SYNC_ROOT_B)])
        );
    }

    /// `sync://` 一覧の行のドラッグはコピーとリンクだけを許して OLE で始め、通常のローカル
    /// 一覧は移動も許す（#2447）。**落ちる条件**: 同期ルートのドラッグに MOVE が混ざる・
    /// 同期判定が配線から外れる（ドロップ先は許可で絞るので、既定の移動で同期ルートが動く）、
    /// 通常のドラッグから MOVE が落ちる（OLE が内部 move を NONE へマスクする）。
    #[test]
    fn drag_start_plan_restricts_synced_rows_to_copy_and_link() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;
        use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};

        let (state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A, SYNC_ROOT_B]);
        assert_eq!(
            FileOperationController::drag_start_plan(&state),
            DragStartPlan::Local {
                paths: vec![PathBuf::from(SYNC_ROOT_A), PathBuf::from(SYNC_ROOT_B)],
                ok_effects: DROPEFFECT_COPY | DROPEFFECT_LINK,
            }
        );

        // 対照: 同期でない通常のローカル一覧の行は移動も許す。
        let (state, _dialogs) = cross_fs_source_state_observing_dialogs(
            Arc::new(MockFileSystem::new(vec![])),
            VirtualPath::from_physical(PathBuf::from(r"C:\src")),
            &[r"C:\src\a"],
            None,
        );
        assert_eq!(
            FileOperationController::drag_start_plan(&state),
            DragStartPlan::Local {
                paths: vec![PathBuf::from(r"C:\src\a")],
                ok_effects: DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
            }
        );
    }

    /// ツリーの同期ノード（#2440 / #2449 の `is_synced_section_node`）から掴んだドラッグも、
    /// 一覧と同じ判定でコピーとリンクだけを許す（#2447）。アクティブペインが非ローカルで
    /// `CF_HDROP` を作れないときは、同期ノードなら手動の内部 D&D、そうでなければ仮想ドラッグ。
    ///
    /// **落ちる条件**: 同期の判定が一覧側（カレントが `sync://`）だけに残りツリーから全許可で
    /// 運べる、`Manual` の分岐が消えて同期ルートが仮想ドラッグ（セクション疑似 FS を出所に
    /// して壊れる）へ落ちる、実階層のノードまで移動を禁じる。
    #[test]
    fn drag_start_plan_restricts_synced_tree_nodes_to_copy_and_link() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;
        use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};

        let (state, _dialogs) = synced_tree_state(false);
        assert_eq!(
            FileOperationController::drag_start_plan(&state),
            DragStartPlan::Local {
                paths: vec![PathBuf::from(SYNC_ROOT_A)],
                ok_effects: DROPEFFECT_COPY | DROPEFFECT_LINK,
            }
        );
        // 対照: 実階層のノードは移動も許す。
        let (state, _dialogs) = synced_tree_state(true);
        assert_eq!(
            FileOperationController::drag_start_plan(&state),
            DragStartPlan::Local {
                paths: vec![PathBuf::from(r"C:\dir\sub")],
                ok_effects: DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
            }
        );

        // アクティブペインが非ローカル（共有ローカル FS と別の FS）で `CF_HDROP` を作れない。
        let non_local = |real: bool| {
            let (mut state, _dialogs) = synced_tree_state(real);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .navigator
                .set_current_fs_for_test(Arc::new(MockFileSystem::new(vec![])));
            FileOperationController::drag_start_plan(&state)
        };
        assert_eq!(non_local(false), DragStartPlan::Manual);
        assert_eq!(non_local(true), DragStartPlan::Virtual);
    }

    /// `sync://` 一覧からのドロップは既定がコピーで、移動は不可（#2440）。凍結ソースも同じ。
    ///
    /// **落ちる条件**: `drop_effect_at` / `handle_internal_drop` が `synced_root_selection`
    /// （凍結なら `FrozenDragSource::synced_roots`）を見ない——同一ボリュームなので既定が移動に
    /// なり、同期ルートが動く。
    #[test]
    fn drop_from_the_synced_listing_defaults_to_copy() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

        let target = DropDestination::View {
            view: HWND::default(),
            x: 0,
            y: 0,
        };

        let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
        // (ctrl, shift, 期待)
        let cases = [
            (false, false, Some(DropEffectKind::Copy)),
            (true, false, Some(DropEffectKind::Copy)),
            (false, true, None),
        ];
        for (ctrl, shift, want) in cases {
            assert_eq!(
                FileOperationController::drop_effect_at(&mut state, target, ctrl, shift),
                want,
                "ライブ ctrl={ctrl} shift={shift}"
            );
        }

        // 凍結後は、生の状態（フォーカスがツリーへ移り選択が変わる）を読まず凍結値に従う。
        FileOperationController::freeze_drag_source(&mut state);
        assert!(
            state
                .ui
                .frozen_drag_source
                .as_ref()
                .is_some_and(|f| f.synced_roots),
            "凍結時に同期ルートであることを確定させる"
        );
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        for (ctrl, shift, want) in cases {
            assert_eq!(
                FileOperationController::drop_effect_at(&mut state, target, ctrl, shift),
                want,
                "凍結 ctrl={ctrl} shift={shift}"
            );
        }

        // 投入側。移動の効果は黙殺、既定・コピーの効果は投入される。
        for (effect, submitted) in [
            (DropEffectKind::Move, false),
            (DropEffectKind::Default, true),
            (DropEffectKind::Copy, true),
        ] {
            let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
            let _rx = attach_listing_job_manager(&mut state);
            FileOperationController::handle_internal_drop(
                &mut state,
                HWND::default(),
                PendingDrop { target, effect },
            );
            // 投入されたジョブは Undo 文脈（`ForwardTransfer`）として登録される。
            let queued: Vec<bool> = state
                .ui
                .undo
                .pending
                .values()
                .map(|ctx| match ctx {
                    JobHistoryContext::ForwardTransfer(pt) => pt.is_move,
                    _ => panic!("転送以外の文脈が登録された"),
                })
                .collect();
            assert_eq!(
                queued,
                if submitted { vec![false] } else { vec![] },
                "{effect:?}: 投入されるのはコピーだけ（移動は黙殺）"
            );
        }
    }

    /// `handle_internal_drop` の戻り値は「投入・適用したか」（#2463）。手動 D&D のマークの控えと
    /// 仮想ドラッグの効果の返却がこれを使うので、固定値にすると、何も運ばないドロップでも控えが残る／
    /// 受理されないドロップを受理したと返す。
    ///
    /// **落ちる条件**: 戻り値が常に真（黙殺された移動・宛先が解決できないドロップで真になる）か、
    /// 常に偽（投入された転送で偽になる）。
    #[test]
    fn handle_internal_drop_reports_whether_it_submitted() {
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state,
        };

        let target = DropDestination::View {
            view: HWND::default(),
            x: 0,
            y: 0,
        };

        // 投入される転送（コピー・既定）は真、同期ルートの移動は黙殺されるので偽。
        for (effect, want) in [
            (DropEffectKind::Copy, true),
            (DropEffectKind::Default, true),
            (DropEffectKind::Move, false),
        ] {
            let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
            let _rx = attach_listing_job_manager(&mut state);
            assert_eq!(
                FileOperationController::handle_internal_drop(
                    &mut state,
                    HWND::default(),
                    PendingDrop { target, effect },
                ),
                want,
                "{effect:?}"
            );
        }

        // 確認（#1484）へ回したコピーも真。`submit_transfer` は確認を投函して `None` で戻るが、
        // 承認されれば転送が走る——偽にすると仮想ドラッグのドラッグ元へ NONE と伝えたうえで
        // 転送し、マークの控えも取り消してしまう。
        {
            use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
            let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
            let _rx = attach_listing_job_manager(&mut state);
            let config_store = std::sync::Arc::new(RecordingConfigStore::new());
            config_store.0.lock().unwrap().confirmations =
                Some(crate::domain::config::ConfirmationsConfig {
                    before_copy: Some(true),
                    ..Default::default()
                });
            state.services.config_repository = Some(config_store);
            assert!(
                FileOperationController::transfer_needs_confirm(&state, false),
                "前提: コピーは確認へ回る"
            );
            assert!(
                FileOperationController::handle_internal_drop(
                    &mut state,
                    HWND::default(),
                    PendingDrop {
                        target,
                        effect: DropEffectKind::Copy,
                    },
                ),
                "確認へ回した転送は受理"
            );
        }

        // 宛先が解決できない（一覧を持つペインが無い）ドロップは偽。
        let mut state = create_test_state();
        assert!(
            !FileOperationController::handle_internal_drop(
                &mut state,
                HWND::default(),
                PendingDrop {
                    target,
                    effect: DropEffectKind::Copy,
                },
            ),
            "宛先が解決できなければ何も投入しない"
        );
    }

    /// 手動の内部 D&D の確定（`ILVN_DROP`）は、受理したかを LRESULT（1／0）でドラッグ元のビューへ
    /// 返す（#2463）。ビューはこれだけを見て直前のマークの控えを残すか取り消すかを決める。
    ///
    /// **落ちる条件**: 通知の腕が `handle_drop` の結果を捨てて固定値を返す（0 固定なら受理された
    /// 手動 D&D のたびに控えが取り消され、1 固定なら何も運ばないドロップでも残る）。
    #[test]
    fn internal_drop_notification_returns_whether_it_was_accepted() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::itemviews::item_list_view::ILVN_DROP;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockListView;
        use windows::Win32::Foundation::{LPARAM, LRESULT};
        use windows::Win32::UI::Controls::NMHDR;

        /// ドラッグ元（ペイン 1）の一覧を、同期ルート 1 行をマークして `pending` を保留した
        /// モックへ差し替え、その一覧から `ILVN_DROP` を送る。
        fn send_drop(state: &mut WindowState, pending: Option<PendingDrop>) -> Option<LRESULT> {
            let lv = MockListView::new();
            lv.model_items.lock().unwrap().push(FileItem::new(
                "pin0".to_string(),
                PathBuf::from(SYNC_ROOT_A),
                FileType::Directory,
                0,
                None,
                0,
            ));
            lv.checked_indices.lock().unwrap().push(0);
            *lv.item_count.lock().unwrap() = 1;
            *lv.pending_drop.lock().unwrap() = pending;
            state.ui.pane_manager.panes[1].active_tab_mut().list_view = Some(Box::new(lv));
            let nmhdr = NMHDR {
                hwndFrom: HWND::default(),
                idFrom: crate::presentation::constants::id::LIST_VIEW_2 as usize,
                code: ILVN_DROP,
            };
            let lparam = LPARAM(&nmhdr as *const NMHDR as isize);
            unsafe {
                crate::presentation::windows::listview_notify_handler::handle(
                    state,
                    HWND::default(),
                    lparam,
                    &nmhdr,
                    ILVN_DROP,
                )
            }
        }

        let target = DropDestination::View {
            view: HWND::default(),
            x: 0,
            y: 0,
        };
        for (effect, want) in [(DropEffectKind::Copy, 1), (DropEffectKind::Move, 0)] {
            let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
            let _rx = attach_listing_job_manager(&mut state);
            assert_eq!(
                send_drop(&mut state, Some(PendingDrop { target, effect })),
                Some(LRESULT(want)),
                "{effect:?}"
            );
        }

        // 確定情報の無い通知は何も投入しない。
        let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
        assert_eq!(send_drop(&mut state, None), Some(LRESULT(0)));
    }

    /// リネーム確定は「改名後の名前」を対象ペインのタブへ積む（#1049）。完了後の再列挙で
    /// カーソルをその行へ追従させるための唯一の手掛かりで、投入時点でしか分からない
    /// （完了時の一覧はまだ旧名を表示している）。
    ///
    /// 無変更・空白のみのリネームでは積まない（そもそもジョブを投入しないので、残すと後続の
    /// 無関係な再列挙がそれを消費してしまう）。
    #[test]
    fn inline_rename_commit_records_new_name_for_cursor_follow() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockListView;
        use windows::Win32::Foundation::HWND;

        // (確定した名前, 積まれる値, 説明)
        let cases: &[(&str, Option<&str>, &str)] = &[
            ("renamed.txt", Some("renamed.txt"), "改名後の名前を持ち越す"),
            (
                "  spaced.txt  ",
                Some("spaced.txt"),
                "前後空白は落とした名前で持ち越す（実際に作られる名前と一致させる）",
            ),
            ("old.txt", None, "無変更なら何も積まない"),
            ("   ", None, "空白のみなら何も積まない"),
        ];

        for (typed, expected, why) in cases {
            let mut state = create_test_state();
            let lv = MockListView::new();
            lv.model_items.lock().unwrap().push(FileItem::new(
                "old.txt".to_string(),
                PathBuf::from("C:\\old.txt"),
                FileType::File,
                0,
                None,
                0,
            ));
            *lv.item_count.lock().unwrap() = 1;
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

            FileOperationController::commit_inline_rename(
                &mut state,
                HWND::default(),
                0,
                0,
                typed.to_string(),
            );

            assert_eq!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .select_after_op
                    .as_deref(),
                *expected,
                "{why}"
            );
        }
    }

    /// 行が取れないとき（モデル未設定・範囲外）は従来のダイアログ経路へ落とす（#899）。
    #[test]
    fn inline_rename_falls_back_when_row_is_unavailable() {
        use crate::tests::mocks::MockListView;
        let lv = MockListView::new();
        assert_eq!(
            FileOperationController::start_inline_rename_at(&lv, 0, false),
            InlineRenameStart::Started,
            "行が取れなくてもビューが開始できると答えたならそれに従う"
        );
    }

    /// `TransferUndoInfo` を作る（#873 の完了申告テスト用）。`items` は実際に宛先ができた
    /// トップレベル項目数ぶんだけ積む。
    fn transfer_undo(
        moved: usize,
        move_source_retained: bool,
    ) -> crate::application::job_manager::TransferUndoInfo {
        crate::application::job_manager::TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: (0..moved)
                .map(|i| {
                    (
                        PathBuf::from(format!("C:\\src\\{i}.txt")),
                        PathBuf::from(format!("C:\\dst\\{i}.txt")),
                    )
                })
                .collect(),
            // 部分スキップでは false になるが、判定はあくまで件数で行う（上書きでも false に
            // なるため、clean を条件にすると通常の上書き貼り付けで申告できなくなる）。
            clean: moved > 0,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained,
            // 転送は「戻せない形で失う」操作ではない（#1757）。
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        }
    }

    #[test]
    fn paste_move_completed_when_every_top_level_item_moved() {
        assert!(paste_move_completed(3, Some(&transfer_undo(3, false))));
    }

    #[test]
    fn paste_move_not_completed_on_partial_skip() {
        // 競合スキップ・ディレクトリの部分コピーはジョブ結果 Ok のまま items に載らない。
        // 移動されず残った項目があるのに完了申告してはいけない（#873 レビュー P1 再指摘）。
        assert!(!paste_move_completed(3, Some(&transfer_undo(2, false))));
        assert!(!paste_move_completed(1, Some(&transfer_undo(0, false))));
    }

    #[test]
    fn paste_move_not_completed_when_source_retained() {
        // 出所削除に失敗した中間状態は move が完了していない（#544 Phase 2）。
        assert!(!paste_move_completed(2, Some(&transfer_undo(2, true))));
    }

    #[test]
    fn paste_move_not_completed_without_transfer_info() {
        // 実績が分からないときは申告しない（取りこぼしは切り取り表示が残るだけで済む）。
        assert!(!paste_move_completed(1, None));
    }

    #[test]
    fn common_parent_single_when_all_share_parent() {
        let paths = vec![PathBuf::from("C:\\a\\x.txt"), PathBuf::from("C:\\a\\y.txt")];
        assert_eq!(common_parent(&paths), Some(PathBuf::from("C:\\a")));
    }

    #[test]
    fn common_parent_none_when_parents_differ() {
        // 複数親（外部 move の非可逆ケース, #588）。
        let paths = vec![PathBuf::from("C:\\a\\x.txt"), PathBuf::from("C:\\b\\y.txt")];
        assert_eq!(common_parent(&paths), None);
    }

    #[test]
    fn common_parent_none_when_empty() {
        assert_eq!(common_parent(&[]), None);
    }

    #[test]
    fn volume_of_extracts_drive() {
        assert_eq!(
            volume_of(std::path::Path::new("C:\\foo\\bar")),
            Some("C:".to_string())
        );
        assert_eq!(
            volume_of(std::path::Path::new("D:\\baz")),
            Some("D:".to_string())
        );
        // 相対パスや UNC でないものはボリューム不明。
        assert_eq!(volume_of(std::path::Path::new("foo\\bar")), None);
    }

    /// `default_is_move` へ渡す source 列（テストの読みやすさ用）。
    fn vols(paths: &[&str]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    fn is_move_default(same_fs: bool, srcs: &[PathBuf], dst: &str) -> bool {
        default_is_move(
            same_fs,
            srcs.iter().map(|p| p.as_path()),
            std::path::Path::new(dst),
        )
    }

    #[test]
    fn default_is_move_same_volume_moves() {
        // 同一 FS・同一ドライブ → 移動。
        assert!(is_move_default(true, &vols(&["C:\\a\\file.txt"]), "C:\\b"));
    }

    #[test]
    fn default_is_move_other_volume_copies() {
        // 同一 FS でも別ドライブ → コピー。
        assert!(!is_move_default(true, &vols(&["C:\\a\\file.txt"]), "D:\\b"));
        // 大文字小文字は無視する。
        assert!(is_move_default(true, &vols(&["c:\\a\\file.txt"]), "C:\\b"));
    }

    #[test]
    fn default_is_move_cross_fs_copies() {
        // 別 FS は常にコピー。
        assert!(!is_move_default(
            false,
            &vols(&["C:\\a\\file.txt"]),
            "C:\\b"
        ));
    }

    #[test]
    fn default_is_move_unknown_volume_moves_on_same_fs() {
        // ボリューム不明（非ローカル等）は同一 FS なら移動。
        assert!(is_move_default(true, &vols(&[]), "gdrive://xyz"));
        assert!(is_move_default(
            true,
            &vols(&["gdrive://abc"]),
            "gdrive://xyz"
        ));
    }

    /// 既定効果は**全ソース**のボリュームで決める（#1644 レビュー P2）。
    ///
    /// 横断集約一覧（`pinned://`）では `C:\…` と `D:\…` のピンを同時に選べ、どちらも共有
    /// ローカル FS なので `same_fs` は真になる。先頭 1 件で決めていたときは、宛先が `C:\dest`
    /// なら**並び順で結果が変わっていた**——C: が先頭ならバッチ全体が move ＝ **D: の項目まで
    /// 出所が消える**。1 件でも別ボリュームがあれば copy へ倒す。
    ///
    /// 並びを入れ替えた対で見るのが要点で、片方だけだと先頭を見る実装でも緑になる。
    #[test]
    fn default_is_move_needs_every_source_on_the_dest_volume() {
        let dest = "C:\\dest";
        for order in [
            vols(&["C:\\a\\one.txt", "D:\\b\\two.txt"]),
            vols(&["D:\\b\\two.txt", "C:\\a\\one.txt"]),
        ] {
            assert!(
                !is_move_default(true, &order, dest),
                "別ボリュームが 1 件でも混ざれば copy: {order:?}"
            );
        }
        // 全件が宛先と同じボリュームなら従来どおり move。
        assert!(is_move_default(
            true,
            &vols(&["C:\\a\\one.txt", "C:\\b\\two.txt"]),
            dest
        ));
    }

    // ─── タブへの直接ドロップ（#1730）─────────────────────────────────────

    /// ペイン 0 に「`C:\src\a.txt` を選択したアクティブタブ」を据え、背面タブを 1 枚足す。
    /// 戻り値は背面タブの index。
    fn state_with_background_tab(
        background: &str,
        background_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) -> (WindowState, usize) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::ListViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        let lv = MockListView::new();
        lv.set_model(Box::new(
            crate::application::item_model::FileItemModel::new(vec![FileItem::new(
                "a.txt".to_string(),
                PathBuf::from(r"C:\src\a.txt"),
                FileType::File,
                0,
                None,
                0,
            )]),
        ));
        lv.checked_indices.lock().unwrap().push(0);

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\src")));
        pane.active_tab_mut().list_view = Some(Box::new(lv));

        let index = pane.add_tab(VirtualPath::from_string(background));
        let nav = &mut pane.tabs[index].navigator;
        nav.set_current_path_for_test(VirtualPath::from_string(background));
        nav.set_current_fs_for_test(background_fs);
        (state, index)
    }

    /// [`state_with_background_tab`] の、背面タブが**アクティブタブと同じ FS インスタンス**を
    /// 開いている版（同一 FS 側の対照）。
    fn state_with_background_tab_on_same_fs(background: &str) -> (WindowState, usize) {
        use crate::tests::mocks::MockFileSystem;
        let (mut state, index) =
            state_with_background_tab(background, std::sync::Arc::new(MockFileSystem::new(vec![])));
        let active_fs = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_fs();
        state.ui.pane_manager.panes[0].tabs[index]
            .navigator
            .set_current_fs_for_test(active_fs);
        (state, index)
    }

    fn tab_target(tab_index: usize) -> DropDestination {
        DropDestination::Tab {
            pane_index: 0,
            tab_index,
        }
    }

    /// 宛先は**そのタブが開いている場所**（#1730）。
    ///
    /// アクティブタブ（選択の親と同じ `C:\src`）と背面タブ（`C:\dst`）で結果が割れることで、
    /// どちらのタブを読んだかが一意に決まる——アクティブタブを見ていれば `Redundant` で不可に
    /// なり、背面タブを見ていれば移動できる。
    #[test]
    fn tab_drop_target_is_the_location_of_that_tab() {
        let (mut state, background) = state_with_background_tab_on_same_fs(r"C:\dst");

        assert_eq!(
            FileOperationController::drop_effect_at(
                &mut state,
                tab_target(background),
                false,
                false
            ),
            Some(DropEffectKind::Move),
            "背面タブが開いている `C:\\dst` へ移動できる"
        );
        assert_eq!(
            FileOperationController::drop_effect_at(&mut state, tab_target(0), false, false),
            None,
            "アクティブタブは選択の親そのものなので Redundant＝不可（宛先がタブごとに違う証拠）"
        );
    }

    /// FS も**そのタブのもの**を使う（#1730）。背面タブだけ別 FS にすると、同一 FS 前提の
    /// 既定（移動）ではなくクロス FS の既定（コピー）になる。`Pane::get_current_fs`（＝
    /// アクティブタブの FS）で代用すると同一 FS と判定され、ここが `Move` に化ける。
    #[test]
    fn tab_drop_target_uses_the_filesystem_of_that_tab() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let other: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, background) = state_with_background_tab(r"C:\dst", other);

        assert_eq!(
            FileOperationController::drop_effect_at(
                &mut state,
                tab_target(background),
                false,
                false
            ),
            Some(DropEffectKind::Copy),
            "背面タブの FS が別インスタンスならクロス FS コピー"
        );
    }

    /// 検索結果タブは宛先にできない（#1730）。
    ///
    /// **`SearchFileSystem` は `as_writable()` を基底 FS へ委譲する**ので、`evaluate_drop` は
    /// 「書き込み可」と答えてしまう。宛先パスは実体を持たない `search://…` なので、ここで
    /// 弾かないと存在しない場所へ転送を投入する（一覧の余白ドロップを拒否しているのと同じ
    /// 理由）。FS は書き込み可なもの（ローカル）を据えて、**門番では止まらない**ことを固定する。
    #[test]
    fn search_result_tabs_are_not_drop_targets() {
        let (mut state, background) =
            state_with_background_tab("search://file:///C:/dst?q=report", {
                use crate::tests::mocks::MockFileSystem;
                std::sync::Arc::new(MockFileSystem::new(vec![]))
            });
        assert!(
            state.ui.pane_manager.panes[0].tabs[background]
                .navigator
                .get_current_fs()
                .as_writable()
                .is_some(),
            "前提: 据えた FS は書き込み可（門番だけでは弾けない状況を作る）"
        );

        assert_eq!(
            FileOperationController::drop_effect_at(
                &mut state,
                tab_target(background),
                false,
                false
            ),
            None,
            "検索結果タブへは落とせない"
        );
    }

    /// 疑似ルートの合成リスティング（`drives://` 等）と読み取り専用の宛先は、**既存の門番へ
    /// 委ねる**（#1730）。これらの FS は `as_writable()` を持たないので `evaluate_drop` が
    /// `DestReadOnly` を返す＝タブ側に判定を書き足す必要がない、という前提そのものを固定する。
    #[test]
    fn pseudo_root_tabs_are_rejected_by_the_existing_gate() {
        use crate::infrastructure::section_root_filesystem::SectionRootFileSystem;
        use std::sync::Arc;

        let drives: Arc<dyn crate::domain::FileSystem> = Arc::new(SectionRootFileSystem::new(
            "drives://",
            || "Drives".to_string(),
            Box::new(Vec::new),
        ));
        assert!(
            drives.as_writable().is_none(),
            "前提: 疑似ルートの FS は書き込み不可（これが成り立つから追加の門番が要らない）"
        );

        let (mut state, background) = state_with_background_tab("drives://", drives);
        assert_eq!(
            FileOperationController::drop_effect_at(
                &mut state,
                tab_target(background),
                false,
                false
            ),
            None,
            "疑似ルートのタブへは落とせない"
        );
    }

    /// 存在しないタブ（帯とペインの食い違い）は宛先にならない。`panes[i].tabs[j]` を
    /// 添字で引くので、ここを `Option` で受けないとタブを閉じた直後のドロップで panic する。
    #[test]
    fn out_of_range_tab_is_not_a_drop_target() {
        use crate::tests::mocks::MockFileSystem;
        let (mut state, background) = state_with_background_tab(r"C:\dst", {
            std::sync::Arc::new(MockFileSystem::new(vec![]))
        });

        for target in [
            DropDestination::Tab {
                pane_index: 0,
                tab_index: background + 1,
            },
            DropDestination::Tab {
                pane_index: 99,
                tab_index: 0,
            },
        ] {
            assert_eq!(
                FileOperationController::drop_effect_at(&mut state, target, false, false),
                None,
            );
        }
    }

    // ===== フォルダーバーのボタンへのドロップ（#1431） =====

    /// 登録フォルダー `index` を宛先にしたドロップは、そのフォルダーへの転送として解決される
    /// （可否カーソルが出る）。選択の親（`C:\src`）そのものを登録した行は冗長で不可になり、
    /// どの行を読んだかが一意に決まる。
    #[test]
    fn registered_folder_drop_resolves_to_transfer() {
        let (mut state, _) = state_with_background_tab_on_same_fs(r"C:\other");
        let manager = state.services.registered_folder_manager.clone();
        manager.add(r"C:\src".to_string());
        manager.add(r"C:\dst".to_string());
        let generation = manager.generation();

        let to = |index| DropDestination::RegisteredFolder { index, generation };
        assert!(
            FileOperationController::drop_effect_at(&mut state, to(1), false, false).is_some(),
            "登録フォルダー `C:\\dst` へは落とせる"
        );
        assert_eq!(
            FileOperationController::drop_effect_at(&mut state, to(0), false, false),
            None,
            "選択の親そのもの（`C:\\src`）は Redundant＝不可（宛先が行ごとに違う証拠）"
        );
    }

    /// ドラッグ中に一覧が変わった（世代の食い違い）・範囲外の行は宛先にならない。
    /// 世代を見ないと、削除で詰まった同じ index が**別のフォルダー**を指したまま投入される。
    #[test]
    fn stale_registered_folder_drop_is_rejected() {
        let (mut state, _) = state_with_background_tab_on_same_fs(r"C:\other");
        let manager = state.services.registered_folder_manager.clone();
        manager.add(r"C:\dst".to_string());
        manager.add(r"C:\dst2".to_string());
        let generation = manager.generation();
        assert_eq!(
            FileOperationController::drop_effect_at(
                &mut state,
                DropDestination::RegisteredFolder {
                    index: 9,
                    generation
                },
                false,
                false
            ),
            None,
            "範囲外"
        );

        manager.remove(r"C:\dst");
        assert_eq!(
            FileOperationController::drop_effect_at(
                &mut state,
                DropDestination::RegisteredFolder {
                    index: 0,
                    generation
                },
                false,
                false
            ),
            None,
            "世代が変わった後の index 0（今は `C:\\dst2`）へは落とさない"
        );
    }

    // ===== 移動・リネームへのタグ追従（#1319） =====

    /// タグを 1 つ定義して `key` へ付けた状態の `WindowState` を作る。
    fn state_with_tagged(
        key: &str,
        existing: Vec<&str>,
    ) -> (
        WindowState,
        std::sync::Arc<crate::application::tag_manager::TagManager>,
        crate::domain::tag::TagId,
    ) {
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::{TagColor, TagStore};
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockFileSystem;

        let mut state =
            create_test_state_with_fs(std::sync::Arc::new(MockFileSystem::new(existing)));
        let store = std::sync::Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        store.assign(key, &tag);
        state.ui.tags = TagState::new(store.clone());
        (state, store, tag)
    }

    fn transfer_outcome(
        src: &str,
        dest: &str,
    ) -> crate::application::job_manager::TransferUndoInfo {
        crate::application::job_manager::TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(PathBuf::from(src), PathBuf::from(dest))],
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        }
    }

    /// 投入 → 完了 → `Z` の一巡で、タグが実体に付いていって戻ってくる。
    ///
    /// **投入側と完了側を通す**のが要点。純ロジック（`TagFollowPlan`）だけを検証すると、
    /// 計画を登録し忘れても完了時に適用し忘れても緑のままになる。
    #[test]
    fn a_move_carries_its_tag_and_undo_brings_it_back() {
        use crate::domain::tag::TagStore;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let src_key = VirtualPath::from_string(r"C:\src\a.txt").to_canonical_url();
        let dest_key = VirtualPath::from_string(r"D:\dst\a.txt").to_canonical_url();
        // `Z` は逆操作の対象が実在することを確かめてから投入する（#561）。
        let (mut state, store, tag) = state_with_tagged(&src_key, vec![r"D:\dst\a.txt"]);
        let _rx = attach_listing_job_manager(&mut state);
        let src_fs = state.services.file_system.clone();
        // 宛先は別インスタンス＝FS 跨ぎの move。同一 FS の move が可逆になる条件は
        // ごみ箱能力（`build_transfer_record`）で、モックはそれを持たない。
        let dest_fs: std::sync::Arc<dyn crate::domain::FileSystem> =
            std::sync::Arc::new(crate::tests::mocks::MockFileSystem::new(vec![
                r"D:\dst\a.txt",
            ]));

        let sources = TransferSource::all_from(
            vec![PathBuf::from(r"C:\src\a.txt")],
            vec!["a.txt".to_string()],
            &src_fs,
        );
        let tag_keys = crate::application::tag_follow::TagSourceKeys::single_fs(
            src_fs.clone(),
            crate::application::tag_follow::source_keys(
                Some(&VirtualPath::from_string(r"C:\src")),
                [(Path::new(r"C:\src\a.txt"), "a.txt")],
            ),
        );
        let job = FileOperationController::submit_transfer(
            &mut state,
            true,
            sources,
            VirtualPath::from_string(r"D:\dst"),
            dest_fs,
            HWND(std::ptr::null_mut()),
            Some(PathBuf::from(r"C:\src")),
            tag_keys,
            PasteFollowUp::default(),
        )
        .expect("ジョブが採番される");

        UndoController::handle_completion(
            &mut state,
            job,
            crate::application::job_manager::file_op::MOVE_ITEMS,
            true,
            Some(crate::application::job_manager::TransferUndoInfo {
                links: Default::default(),
                // 出所 FS（#2073）。`tag_keys` の表を組んだのと同じ FS でなければ突き合わない。
                item_src_fs: vec![crate::application::job_manager::SourceFs(src_fs.clone())],
                ..transfer_outcome(r"C:\src\a.txt", r"D:\dst\a.txt")
            }),
        );
        assert!(store.tags_for(&src_key).is_empty(), "出所からは外れる");
        assert_eq!(store.tags_for(&dest_key).len(), 1, "宛先へ付く");

        // `Z`。逆操作ジョブの完了で、記録した実績が逆向きに当たる。
        UndoController::perform_undo(&mut state, HWND(std::ptr::null_mut()));
        let undo_job = *state
            .ui
            .undo
            .pending
            .keys()
            .next()
            .expect("逆操作ジョブが投入される");
        UndoController::handle_completion(
            &mut state,
            undo_job,
            crate::application::job_manager::file_op::MOVE_ITEMS,
            true,
            None,
        );
        assert_eq!(
            store.tags_for(&src_key).first().map(|t| &t.id),
            Some(&tag),
            "Undo で出所へ戻る"
        );
        assert!(store.tags_for(&dest_key).is_empty());
    }

    /// コピーの Undo が一部の宛先だけをごみ箱へ送れたとき、写したタグは**送れた宛先の分だけ**
    /// 消え、残った宛先のタグは残る（#2495）。残りは Undo に残り、次の `Z` で取り消せる。
    ///
    /// 前向きのタグ追従が返す項目ごとの区切りから通す。区切りを手で渡す単体テストでは、
    /// 前向きの区切りが記録に載らない退行（タグが全部残る側へ寄る）が見えない。
    #[test]
    fn a_partially_trashed_copy_undo_forgets_only_the_copied_tags_it_trashed() {
        use crate::application::job_manager::{SourceFs, TransferUndoInfo, file_op};
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::{TagColor, TagStore};
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state_with_fs,
        };
        use crate::tests::mocks::MockFileSystem;

        let key = |p: &str| VirtualPath::from_string(p).to_canonical_url();
        let (src_a, src_b) = (r"C:\src\a.txt", r"C:\src\b.txt");
        let (dst_a, dst_b) = (r"C:\dst\a.txt", r"C:\dst\b.txt");
        // コピーの Undo はごみ箱能力のある同一 FS が要る（`build_transfer_record`）。`Z` の投入前
        // チェック（#561）が通るよう、宛先を実在させておく。
        let mut state = create_test_state_with_fs(std::sync::Arc::new(
            MockFileSystem::new(vec![src_a, src_b, dst_a, dst_b]).shell_actionable(),
        ));
        let store = std::sync::Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        store.assign(&key(src_a), &tag);
        store.assign(&key(src_b), &tag);
        state.ui.tags = TagState::new(store.clone());
        let _rx = attach_listing_job_manager(&mut state);
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let sources = TransferSource::all_from(
            vec![PathBuf::from(src_a), PathBuf::from(src_b)],
            vec!["a.txt".to_string(), "b.txt".to_string()],
            &fs,
        );
        let tag_keys = crate::application::tag_follow::TagSourceKeys::single_fs(
            fs.clone(),
            crate::application::tag_follow::source_keys(
                Some(&VirtualPath::from_string(r"C:\src")),
                [(Path::new(src_a), "a.txt"), (Path::new(src_b), "b.txt")],
            ),
        );
        let job = FileOperationController::submit_transfer(
            &mut state,
            false,
            sources,
            VirtualPath::from_string(r"C:\dst"),
            fs.clone(),
            window,
            Some(PathBuf::from(r"C:\src")),
            tag_keys,
            PasteFollowUp::default(),
        )
        .expect("ジョブが採番される");
        let pair = |from: &str, to: &str| (PathBuf::from(from), PathBuf::from(to));
        UndoController::handle_completion(
            &mut state,
            job,
            file_op::COPY_ITEMS,
            true,
            Some(TransferUndoInfo {
                items: vec![pair(src_a, dst_a), pair(src_b, dst_b)],
                item_src_fs: vec![SourceFs(fs.clone()), SourceFs(fs.clone())],
                ..transfer_outcome("", "")
            }),
        );
        let has_tag = |p: &str| !store.tags_for(&key(p)).is_empty();
        assert!(has_tag(dst_a) && has_tag(dst_b), "宛先へ写る");

        let only_pending_job = |state: &WindowState| {
            assert_eq!(state.ui.undo.pending.len(), 1);
            *state.ui.undo.pending.keys().next().unwrap()
        };
        let trashed = |paths: &[&str]| TransferUndoInfo {
            items: Vec::new(),
            deleted_paths: paths.iter().map(PathBuf::from).collect(),
            ..transfer_outcome("", "")
        };

        // `Z`: a だけごみ箱へ送れ、b は使用中で残る。
        UndoController::perform_undo(&mut state, window);
        let undo = only_pending_job(&state);
        UndoController::handle_completion(
            &mut state,
            undo,
            file_op::DELETE_ITEMS,
            false,
            Some(trashed(&[dst_a])),
        );
        assert!(!has_tag(dst_a), "送れた宛先の写しは消える");
        assert!(has_tag(dst_b), "残った宛先の写しは残る");
        assert!(has_tag(src_a) && has_tag(src_b), "出所のタグは触らない");
        assert_eq!(state.ui.undo.undo_stack.len(), 1, "残った分は Undo に残る");
        assert_eq!(state.ui.undo.redo_stack.len(), 1, "送れた分は Redo へ");

        // 次の `Z` は残った b だけを対象にし（送り済みの a で記録ごと破棄されない）、写しを消す。
        UndoController::perform_undo(&mut state, window);
        let undo = only_pending_job(&state);
        UndoController::handle_completion(
            &mut state,
            undo,
            file_op::DELETE_ITEMS,
            true,
            Some(trashed(&[dst_b])),
        );
        assert!(!has_tag(dst_b));
        assert!(state.ui.undo.undo_stack.is_empty());
        assert_eq!(state.ui.undo.redo_stack.len(), 2);
    }

    /// コピーの Redo が一部の項目だけ作り直して失敗したら、作り直せた宛先にだけタグがまた写り、
    /// その分が Undo に載る（#2513）。残りは Redo に残る。全体を Redo に戻すと、作り直した宛先は
    /// どの記録にも載らず `Z` で取り消せない。
    ///
    /// 前向きのタグ追従が返す項目ごとの区切りから通す（#2495 の通しテストと同じ理由）。
    #[test]
    fn a_partially_redone_copy_reapplies_only_the_copied_tags_it_redid() {
        use crate::application::job_manager::{SourceFs, TransferUndoInfo, file_op};
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::{TagColor, TagStore};
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state_with_fs,
        };
        use crate::tests::mocks::MockFileSystem;

        let key = |p: &str| VirtualPath::from_string(p).to_canonical_url();
        let (src_a, src_b) = (r"C:\src\a.txt", r"C:\src\b.txt");
        let (dst_a, dst_b) = (r"C:\dst\a.txt", r"C:\dst\b.txt");
        // 投入前チェック（#561）は存在だけを見るので、出所と宛先を実在させておく。
        let mut state = create_test_state_with_fs(std::sync::Arc::new(
            MockFileSystem::new(vec![src_a, src_b, dst_a, dst_b]).shell_actionable(),
        ));
        let store = std::sync::Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        store.assign(&key(src_a), &tag);
        store.assign(&key(src_b), &tag);
        state.ui.tags = TagState::new(store.clone());
        let _rx = attach_listing_job_manager(&mut state);
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let sources = TransferSource::all_from(
            vec![PathBuf::from(src_a), PathBuf::from(src_b)],
            vec!["a.txt".to_string(), "b.txt".to_string()],
            &fs,
        );
        let tag_keys = crate::application::tag_follow::TagSourceKeys::single_fs(
            fs.clone(),
            crate::application::tag_follow::source_keys(
                Some(&VirtualPath::from_string(r"C:\src")),
                [(Path::new(src_a), "a.txt"), (Path::new(src_b), "b.txt")],
            ),
        );
        let job = FileOperationController::submit_transfer(
            &mut state,
            false,
            sources,
            VirtualPath::from_string(r"C:\dst"),
            fs.clone(),
            window,
            Some(PathBuf::from(r"C:\src")),
            tag_keys,
            PasteFollowUp::default(),
        )
        .expect("ジョブが採番される");
        let pair = |from: &str, to: &str| (PathBuf::from(from), PathBuf::from(to));
        let copied = |pairs: Vec<(PathBuf, PathBuf)>| TransferUndoInfo {
            item_src_fs: pairs.iter().map(|_| SourceFs(fs.clone())).collect(),
            items: pairs,
            ..transfer_outcome("", "")
        };
        UndoController::handle_completion(
            &mut state,
            job,
            file_op::COPY_ITEMS,
            true,
            Some(copied(vec![pair(src_a, dst_a), pair(src_b, dst_b)])),
        );
        let has_tag = |p: &str| !store.tags_for(&key(p)).is_empty();
        assert!(has_tag(dst_a) && has_tag(dst_b), "宛先へ写る");

        let only_pending_job = |state: &WindowState| {
            assert_eq!(state.ui.undo.pending.len(), 1);
            *state.ui.undo.pending.keys().next().unwrap()
        };

        // `Z`: 両方の宛先をごみ箱へ送る。
        UndoController::perform_undo(&mut state, window);
        let undo = only_pending_job(&state);
        UndoController::handle_completion(
            &mut state,
            undo,
            file_op::DELETE_ITEMS,
            true,
            Some(TransferUndoInfo {
                items: Vec::new(),
                deleted_paths: vec![PathBuf::from(dst_a), PathBuf::from(dst_b)],
                ..transfer_outcome("", "")
            }),
        );
        assert!(!has_tag(dst_a) && !has_tag(dst_b), "写しは消える");
        assert_eq!(state.ui.undo.redo_stack.len(), 1);

        // `Y`: a だけ作り直せ、b は失敗する。
        UndoController::perform_redo(&mut state, window);
        let redo = only_pending_job(&state);
        UndoController::handle_completion(
            &mut state,
            redo,
            file_op::COPY_ITEMS,
            false,
            Some(copied(vec![pair(src_a, dst_a)])),
        );
        assert!(has_tag(dst_a), "作り直せた宛先へ写る");
        assert!(!has_tag(dst_b), "作れなかった宛先へは写らない");
        assert_eq!(state.ui.undo.undo_stack.len(), 1, "作り直せた分は Undo へ");
        assert_eq!(state.ui.undo.redo_stack.len(), 1, "残りは Redo に残る");

        // 次の `Z` は作り直した a だけを取り消す（記録が Redo に居残ると届かない）。
        UndoController::perform_undo(&mut state, window);
        let undo = only_pending_job(&state);
        UndoController::handle_completion(
            &mut state,
            undo,
            file_op::DELETE_ITEMS,
            true,
            Some(TransferUndoInfo {
                items: Vec::new(),
                deleted_paths: vec![PathBuf::from(dst_a)],
                ..transfer_outcome("", "")
            }),
        );
        assert!(!has_tag(dst_a));
        assert!(state.ui.undo.undo_stack.is_empty());
        assert_eq!(state.ui.undo.redo_stack.len(), 2);
    }

    /// 転送の追従は**実績**で確定する。投入した項目でも実績に現れなければ触らない。
    #[test]
    fn a_move_that_reports_no_outcome_leaves_the_tag_alone() {
        use crate::domain::tag::TagStore;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let src_key = VirtualPath::from_string(r"C:\src\a.txt").to_canonical_url();
        let (mut state, store, _) = state_with_tagged(&src_key, vec![]);
        let _rx = attach_listing_job_manager(&mut state);
        let fs = state.services.file_system.clone();

        let sources = TransferSource::all_from(
            vec![PathBuf::from(r"C:\src\a.txt")],
            vec!["a.txt".to_string()],
            &fs,
        );
        let tag_keys = crate::application::tag_follow::TagSourceKeys::single_fs(
            fs.clone(),
            crate::application::tag_follow::source_keys(
                Some(&VirtualPath::from_string(r"C:\src")),
                [(Path::new(r"C:\src\a.txt"), "a.txt")],
            ),
        );
        let job = FileOperationController::submit_transfer(
            &mut state,
            true,
            sources,
            VirtualPath::from_string(r"D:\dst"),
            fs,
            HWND(std::ptr::null_mut()),
            Some(PathBuf::from(r"C:\src")),
            tag_keys,
            PasteFollowUp::default(),
        )
        .expect("ジョブが採番される");

        UndoController::handle_completion(
            &mut state,
            job,
            crate::application::job_manager::file_op::MOVE_ITEMS,
            false,
            None,
        );
        assert_eq!(store.tags_for(&src_key).len(), 1, "出所のタグはそのまま");
        assert!(
            store
                .tags_for(&VirtualPath::from_string(r"D:\dst\a.txt").to_canonical_url())
                .is_empty(),
            "作られていない宛先へタグを移さない"
        );
    }

    /// ごみ箱送りでは付与を落とさない（復元でタグが残っているべき）。恒久削除では落とす。
    #[test]
    fn only_the_permanent_delete_forgets_the_tag() {
        use crate::domain::tag::TagStore;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        for permanent in [false, true] {
            let key = VirtualPath::from_string(r"C:\a.txt").to_canonical_url();
            let (mut state, store, _) = state_with_tagged(&key, vec![]);
            let _rx = attach_listing_job_manager(&mut state);
            let fs = state.services.file_system.clone();

            FileOperationController::submit_delete(
                &mut state,
                TransferSource::all_from(
                    vec![PathBuf::from(r"C:\a.txt")],
                    vec!["a.txt".to_string()],
                    &fs,
                ),
                crate::application::tag_follow::TagSourceKeys::single_fs(
                    fs.clone(),
                    crate::application::tag_follow::source_keys(
                        Some(&VirtualPath::from_string(r"C:\")),
                        [(Path::new(r"C:\a.txt"), "a.txt")],
                    ),
                ),
                HWND(std::ptr::null_mut()),
                permanent,
                true,
            );
            let job = *state
                .ui
                .undo
                .tag_follow
                .keys()
                .next()
                .or_else(|| state.ui.undo.pending.keys().next())
                .expect("ジョブが採番される");
            UndoController::handle_completion(
                &mut state,
                job,
                crate::application::job_manager::file_op::DELETE_ITEMS,
                true,
                None,
            );

            assert_eq!(
                store.tags_for(&key).is_empty(),
                permanent,
                "permanent={permanent}"
            );
        }
    }

    // ===== 出所キーは境界形へ落とす前のロケーションから組む（#2069） =====

    /// タグストアを「使っている」状態にする。[`state_with_tagged`] と同じ手順
    /// （`TagManager::new()` → `create` → `assign` → `TagState::new`）を、
    /// 別の仕立てで既に組んだ `state` へ後付けする。
    ///
    /// `transfer_tag_keys` / `selection_transfer_sources_with_tag_keys` はストアが空だと
    /// 導出コストを掛けずに空の表を返す契約なので、鍵の値に関係なく 1 件は付与しておく。
    fn stand_up_tag_store(
        state: &mut WindowState,
        assigned_key: &str,
    ) -> std::sync::Arc<crate::application::tag_manager::TagManager> {
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::{TagColor, TagStore};
        use crate::presentation::itemviews::tag_badges::TagState;

        let store = std::sync::Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        store.assign(assigned_key, &tag);
        state.ui.tags = TagState::new(store.clone());
        store
    }

    /// 転送 / 削除の出所キー（`selection_transfer_sources_with_tag_keys` の 2 つめ）は、
    /// **FS 境界形へ落とす前のロケーション**から組む（#2069）。
    ///
    /// 境界パス（`abc123`）から `identity_key_of` を引く旧実装は、ツリーの Google Drive
    /// ノードでも横断集約一覧の行でも `file:///abc123` という誰も指さないキーへ潰れる
    /// ——ローカルの通常一覧では境界形＝正規形なので、この食い違いは検出できない
    /// （PR#2068 レビュー P2 / `tree_controller.rs::drop_keys_come_from_the_location_not_the_boundary_path`
    /// と同じ構図）。
    #[test]
    fn transfer_keys_come_from_the_location_not_the_boundary_path() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::gd_path;
        use crate::tests::mocks::{MockFileSystem, MockTreeView};
        use std::sync::Arc;

        let expected_key = VirtualPath::from_string("gdrive://abc123").to_canonical_url();
        assert!(
            !expected_key.starts_with("file://"),
            "前提: 境界パス abc123 から identity_key_of を引く旧実装は file:///abc123 になる"
        );

        // (説明, 状態の組み立て)
        type Build = fn() -> WindowState;
        let cases: &[(&str, Build)] = &[
            ("ツリーの Google Drive ノード", || {
                let local = Arc::new(MockFileSystem::new(vec![]));
                let mut state = cross_fs_source_state_with(
                    local,
                    VirtualPath::from_string("tag://t1"),
                    &[],
                    None,
                );
                let gd: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
                state.services.cloud_fs.set_google_drive(Some(gd));
                stand_up_tag_store(&mut state, "unused");

                let tv = MockTreeView::new(vec![FileItem::new(
                    "node".to_string(),
                    PathBuf::from("abc123"),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )]);
                TreeViewOperation::select_node(&tv, 0);
                state.ui.tree_view_state.view = Some(Box::new(tv));
                state.ui.tree_view_state.item_map.insert(
                    0,
                    gd_path(&[("root", "Google Drive"), ("abc123", "報告書")]),
                );
                state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
                state
            }),
            ("tag://t1 一覧の Google Drive の行", || {
                let local = Arc::new(MockFileSystem::new(vec![]));
                let mut state = cross_fs_source_state_with(
                    local,
                    VirtualPath::from_string("tag://t1"),
                    &["gdrive://abc123"],
                    None,
                );
                let gd: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
                state.services.cloud_fs.set_google_drive(Some(gd));
                stand_up_tag_store(&mut state, "unused");
                state
            }),
        ];

        for (why, build) in cases {
            let mut state = build();
            let (sources, tag_keys) =
                FileOperationController::selection_transfer_sources_with_tag_keys(
                    &mut state,
                    TransferPlacement::Flat,
                )
                .unwrap_or_else(|e| panic!("{why}: 転送元にできる: {e:?}"));
            assert_eq!(sources.len(), 1, "{why}");
            assert_eq!(sources[0].path, PathBuf::from("abc123"), "{why}");
            assert_eq!(
                tag_keys.get(sources[0].fs.as_ref(), Path::new("abc123")),
                Some(&expected_key),
                "{why}"
            );
        }
    }

    /// 横断集約一覧（`tag://{id}`）の Google Drive の行を移動すると、フラット ID の
    /// 正規形キーで出所から外れ、宛先の正規形キーへ付く（#2069）。
    #[test]
    fn a_move_from_a_cross_fs_listing_carries_the_flat_id_key() {
        use crate::domain::tag::TagStore;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &["gdrive://abc123"],
            None,
        );
        let gd: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.services.cloud_fs.set_google_drive(Some(gd.clone()));
        let gd_key = VirtualPath::from_string("gdrive://abc123").to_canonical_url();
        let store = stand_up_tag_store(&mut state, &gd_key);
        let _rx = attach_listing_job_manager(&mut state);

        FileOperationController::handle_transfer_paths(
            &mut state,
            HWND::default(),
            true,
            TransferPlacement::Flat,
        );
        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "門番に弾かれず投入されること"
        );

        let job = *state
            .ui
            .undo
            .tag_follow
            .keys()
            .next()
            .expect("キー表が空でなければ計画が登録される");
        UndoController::handle_completion(
            &mut state,
            job,
            crate::application::job_manager::file_op::MOVE_ITEMS,
            true,
            Some(crate::application::job_manager::TransferUndoInfo {
                links: Default::default(),
                items: vec![(PathBuf::from("abc123"), PathBuf::from(r"C:\報告書"))],
                // 出所 FS（#2073）。`transfer_tag_keys` が組んだ表も同じ `gd` を鍵にしている。
                item_src_fs: vec![crate::application::job_manager::SourceFs(gd.clone())],
                ..transfer_outcome("abc123", r"C:\報告書")
            }),
        );

        assert!(
            store.tags_for(&gd_key).is_empty(),
            "出所（フラット ID の正規形）からは外れる"
        );
        assert_eq!(
            store
                .tags_for(&VirtualPath::from_string(r"C:\報告書").to_canonical_url())
                .len(),
            1,
            "宛先へ付く"
        );
    }

    /// 横断集約一覧（`tag://{id}`）の Google Drive の行を恒久削除すると、フラット ID の
    /// 正規形キーで付与を忘れる（#2069）。
    #[test]
    fn a_permanent_delete_from_a_cross_fs_listing_forgets_the_flat_id_key() {
        use crate::domain::tag::TagStore;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &["gdrive://abc123"],
            None,
        );
        let gd: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.services.cloud_fs.set_google_drive(Some(gd));
        let gd_key = VirtualPath::from_string("gdrive://abc123").to_canonical_url();
        let store = stand_up_tag_store(&mut state, &gd_key);
        let _rx = attach_listing_job_manager(&mut state);
        dialogs.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths_permanently(s, w)
        });

        let job = *state
            .ui
            .undo
            .tag_follow
            .keys()
            .next()
            .expect("キー表が空でなければ Forget 計画が登録される");
        UndoController::handle_completion(
            &mut state,
            job,
            crate::application::job_manager::file_op::DELETE_ITEMS,
            true,
            Some(crate::application::job_manager::TransferUndoInfo {
                links: Default::default(),
                deleted_paths: vec![PathBuf::from("abc123")],
                ..transfer_outcome("abc123", "abc123")
            }),
        );

        assert!(
            store.tags_for(&gd_key).is_empty(),
            "フラット ID の正規形から忘れる"
        );
    }

    /// 横断集約一覧で**別の接続先の同じ境界パス**（`sftp://host-a/home/a.txt` と
    /// `sftp://host-b/home/a.txt` はどちらも `/home/a.txt`）を同時に移動しても、それぞれの
    /// タグがそれぞれの宛先へ付く（#2073）。片方だけを残す・両方落とす・パスだけで引く実装
    /// では、宛先の一方にタグが付かない・両方に付く・逆に付くのいずれかで崩れる。
    #[test]
    fn a_move_of_two_hosts_with_the_same_boundary_path_follows_each_tag() {
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::{TagColor, TagStore};
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &["sftp://host-a/home/a.txt", "sftp://host-b/home/a.txt"],
            None,
        );

        // 別インスタンスの SFTP FS を別ホストへ据える（同じ境界パスでも区別できることの前提）。
        let fs_a: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let fs_b: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.ui.pane_manager.panes[1]
            .sftp_connections
            .inject_for_test("host-a", 22, fs_a.clone());
        state.ui.pane_manager.panes[1]
            .sftp_connections
            .inject_for_test("host-b", 22, fs_b.clone());

        let key_a = VirtualPath::from_string("sftp://host-a/home/a.txt").to_canonical_url();
        let key_b = VirtualPath::from_string("sftp://host-b/home/a.txt").to_canonical_url();
        let store = Arc::new(TagManager::new());
        let tag_a = store.create("tag-a", TagColor::Red).id;
        let tag_b = store.create("tag-b", TagColor::Blue).id;
        store.assign(&key_a, &tag_a);
        store.assign(&key_b, &tag_b);
        state.ui.tags = TagState::new(store.clone());
        let _rx = attach_listing_job_manager(&mut state);

        FileOperationController::handle_transfer_paths(
            &mut state,
            HWND::default(),
            true,
            TransferPlacement::Flat,
        );
        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "門番に弾かれず投入されること"
        );

        let job = *state
            .ui
            .undo
            .tag_follow
            .keys()
            .next()
            .expect("キー表が空でなければ計画が登録される");
        // 順を入れ替えた検証のために、消費される前に計画を控えておく。
        let plan = state
            .ui
            .undo
            .tag_follow
            .get(&job)
            .cloned()
            .expect("直前に確認した計画");

        UndoController::handle_completion(
            &mut state,
            job,
            crate::application::job_manager::file_op::MOVE_ITEMS,
            true,
            Some(crate::application::job_manager::TransferUndoInfo {
                links: Default::default(),
                items: vec![
                    (PathBuf::from("/home/a.txt"), PathBuf::from(r"C:\a.txt")),
                    (PathBuf::from("/home/a.txt"), PathBuf::from(r"C:\a (2).txt")),
                ],
                item_src_fs: vec![
                    crate::application::job_manager::SourceFs(fs_a.clone()),
                    crate::application::job_manager::SourceFs(fs_b.clone()),
                ],
                ..transfer_outcome("/home/a.txt", r"C:\a.txt")
            }),
        );

        assert_eq!(
            store
                .tags_for(&VirtualPath::from_string(r"C:\a.txt").to_canonical_url())
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            vec![tag_a.clone()],
            "host-a の宛先には host-a のタグだけ付く"
        );
        assert_eq!(
            store
                .tags_for(&VirtualPath::from_string(r"C:\a (2).txt").to_canonical_url())
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            vec![tag_b.clone()],
            "host-b の宛先には host-b のタグだけ付く"
        );
        assert!(store.tags_for(&key_a).is_empty(), "host-a の出所は空になる");
        assert!(store.tags_for(&key_b).is_empty(), "host-b の出所は空になる");

        // 出所 FS の順を入れ替えても、表が FS で引けていれば A/B が入れ替わって付く
        // （表がパスだけで引いていれば、この入れ替えでは何も変わらないはず）。
        let store2 = Arc::new(TagManager::new());
        let tag_a2 = store2.create("tag-a", TagColor::Red).id;
        let tag_b2 = store2.create("tag-b", TagColor::Blue).id;
        store2.assign(&key_a, &tag_a2);
        store2.assign(&key_b, &tag_b2);
        let changes = plan.resolve(
            &store2,
            true,
            Some(&crate::application::job_manager::TransferUndoInfo {
                links: Default::default(),
                items: vec![
                    (PathBuf::from("/home/a.txt"), PathBuf::from(r"C:\a.txt")),
                    (PathBuf::from("/home/a.txt"), PathBuf::from(r"C:\a (2).txt")),
                ],
                item_src_fs: vec![
                    crate::application::job_manager::SourceFs(fs_b.clone()),
                    crate::application::job_manager::SourceFs(fs_a.clone()),
                ],
                ..transfer_outcome("/home/a.txt", r"C:\a.txt")
            }),
        );
        crate::application::tag_follow::apply_all(&store2, &changes);
        assert_eq!(
            store2
                .tags_for(&VirtualPath::from_string(r"C:\a.txt").to_canonical_url())
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            vec![tag_b2.clone()],
            "FS の順を入れ替えると宛先の付き方も入れ替わる（表が FS で引けている証拠）"
        );
        assert_eq!(
            store2
                .tags_for(&VirtualPath::from_string(r"C:\a (2).txt").to_canonical_url())
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            vec![tag_a2.clone()],
            "入れ替え後は逆側の宛先へ付く"
        );
    }

    /// 横断集約一覧で**別の接続先の同じ境界パス**を同時に恒久削除し、部分失敗（host-b だけ
    /// 消えた）なら host-b の付与だけを忘れる（#2073）。パスだけで引く実装では、host-a の
    /// 付与まで巻き添えで消えるか、host-b が残ってしまう。
    #[test]
    fn a_permanent_delete_of_two_hosts_with_the_same_boundary_path_forgets_only_what_was_deleted() {
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::{TagColor, TagStore};
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &["sftp://host-a/home/a.txt", "sftp://host-b/home/a.txt"],
            None,
        );

        let fs_a: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let fs_b: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.ui.pane_manager.panes[1]
            .sftp_connections
            .inject_for_test("host-a", 22, fs_a.clone());
        state.ui.pane_manager.panes[1]
            .sftp_connections
            .inject_for_test("host-b", 22, fs_b.clone());

        let key_a = VirtualPath::from_string("sftp://host-a/home/a.txt").to_canonical_url();
        let key_b = VirtualPath::from_string("sftp://host-b/home/a.txt").to_canonical_url();
        let store = Arc::new(TagManager::new());
        let tag_a = store.create("tag-a", TagColor::Red).id;
        let tag_b = store.create("tag-b", TagColor::Blue).id;
        store.assign(&key_a, &tag_a);
        store.assign(&key_b, &tag_b);
        state.ui.tags = TagState::new(store.clone());
        let _rx = attach_listing_job_manager(&mut state);
        dialogs.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths_permanently(s, w)
        });

        let job = *state
            .ui
            .undo
            .tag_follow
            .keys()
            .next()
            .expect("キー表が空でなければ Forget 計画が登録される");

        // host-b だけ消え、host-a は失敗した（部分失敗）。
        UndoController::handle_completion(
            &mut state,
            job,
            crate::application::job_manager::file_op::DELETE_ITEMS,
            false,
            Some(crate::application::job_manager::TransferUndoInfo {
                links: Default::default(),
                deleted_paths: vec![PathBuf::from("/home/a.txt")],
                deleted_src_fs: vec![crate::application::job_manager::SourceFs(fs_b.clone())],
                ..transfer_outcome("/home/a.txt", "/home/a.txt")
            }),
        );

        assert!(store.tags_for(&key_b).is_empty(), "host-b だけ忘れる");
        assert_eq!(
            store
                .tags_for(&key_a)
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            vec![tag_a.clone()],
            "host-a の付与は残る"
        );
    }

    /// [`TagController::transfer_tag_keys`] は横断集約一覧の行・ツリーのノードのどちらでも
    /// 出所の**スキームを保ったまま**キーを組む（#2069）。境界形（`/home/alice/a.txt`）から
    /// 導き直すと、ローカルとして解釈され `file:///…` へ流れる。
    #[test]
    fn transfer_tag_keys_keep_the_scheme_of_a_cross_fs_row() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::{MockFileSystem, MockTreeView};
        use std::sync::Arc;

        // 横断集約一覧の SFTP の行。境界パス（`/home/alice/a.txt`）は無視し、行の値
        // （境界形へ落とす前）から正規 URL を組む。
        {
            let sftp_row = "sftp://host/home/alice/a.txt";
            let local = Arc::new(MockFileSystem::new(vec![]));
            let mut state = cross_fs_source_state_with(
                local,
                VirtualPath::from_string("tag://t1"),
                &[sftp_row],
                None,
            );
            stand_up_tag_store(&mut state, "unused");
            let expected_key = VirtualPath::from_string(sftp_row).to_canonical_url();
            assert!(!expected_key.starts_with("file://"));

            let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
            let entries = [(
                Path::new(sftp_row),
                "pin0",
                &fs,
                PathBuf::from("/home/alice/a.txt"),
            )];
            let table = TagController::transfer_tag_keys(&state, entries);
            assert_eq!(
                table.get(fs.as_ref(), Path::new("/home/alice/a.txt")),
                Some(&expected_key),
                "一覧の SFTP 行"
            );
        }

        // ツリーの SFTP ノード。渡した境界パス（`/home/alice`）は無視され、選択ノードの
        // `VirtualPath` から導く。
        {
            let sftp_node = "sftp://host/home/alice";
            let local = Arc::new(MockFileSystem::new(vec![]));
            let mut state =
                cross_fs_source_state_with(local, VirtualPath::from_string("tag://t1"), &[], None);
            stand_up_tag_store(&mut state, "unused");

            let tv = MockTreeView::new(vec![FileItem::new(
                "alice".to_string(),
                PathBuf::from("/home/alice"),
                FileType::Directory,
                0,
                None,
                0,
            )]);
            TreeViewOperation::select_node(&tv, 0);
            state.ui.tree_view_state.view = Some(Box::new(tv));
            state
                .ui
                .tree_view_state
                .item_map
                .insert(0, VirtualPath::from_string(sftp_node));
            state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

            let expected_key = crate::application::navigator::location_identity_key(
                &VirtualPath::from_string(sftp_node),
            )
            .expect("SFTP のロケーションはキーを導ける");
            assert!(!expected_key.starts_with("file://"));

            let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
            let entries = [(
                Path::new("/home/alice"),
                "alice",
                &fs,
                PathBuf::from("/home/alice"),
            )];
            let table = TagController::transfer_tag_keys(&state, entries);
            assert_eq!(
                table.get(fs.as_ref(), Path::new("/home/alice")),
                Some(&expected_key),
                "ツリーの SFTP ノード"
            );
        }
    }

    /// 横断集約一覧で**別の接続先の同じ境界パス**を同時に選んでも、鍵が `(出所 FS, 境界パス)`
    /// の対になったので、どちらも表に残り、それぞれ自分の FS で引ける（#2073）。
    #[test]
    fn transfer_tag_keys_keep_both_keys_when_boundary_paths_collide_across_filesystems() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let host_a = "sftp://host-a/home/a.txt";
        let host_b = "sftp://host-b/home/a.txt";
        let other = "sftp://host-a/home/b.txt";
        let local = Arc::new(MockFileSystem::new(vec![]));
        let mut state = cross_fs_source_state_with(
            local,
            VirtualPath::from_string("tag://t1"),
            &[host_a, host_b, other],
            None,
        );
        stand_up_tag_store(&mut state, "unused");

        // 別インスタンスの FS（同じ境界パスでも区別できることの前提）。
        let fs_a: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let fs_b: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));

        let entries = [
            (
                Path::new(host_a),
                "pin0",
                &fs_a,
                PathBuf::from("/home/a.txt"),
            ),
            (
                Path::new(host_b),
                "pin1",
                &fs_b,
                PathBuf::from("/home/a.txt"),
            ),
            (
                Path::new(other),
                "pin2",
                &fs_a,
                PathBuf::from("/home/b.txt"),
            ),
            // 同じ項目が 2 度並んでも問題ない（同じ FS・同じキーへ上書きするだけ）。
            (
                Path::new(other),
                "pin2",
                &fs_a,
                PathBuf::from("/home/b.txt"),
            ),
        ];
        let table = TagController::transfer_tag_keys(&state, entries);
        assert_eq!(
            table.get(fs_a.as_ref(), Path::new("/home/a.txt")),
            Some(&VirtualPath::from_string(host_a).to_canonical_url()),
            "host-a の境界パスは host-a の FS で引ける"
        );
        assert_eq!(
            table.get(fs_b.as_ref(), Path::new("/home/a.txt")),
            Some(&VirtualPath::from_string(host_b).to_canonical_url()),
            "host-b の同じ境界パスは host-b の FS で引ける"
        );
        assert_eq!(
            table.get(fs_a.as_ref(), Path::new("/home/b.txt")),
            Some(&VirtualPath::from_string(other).to_canonical_url()),
            "衝突しない項目も引ける"
        );
        assert_eq!(table.len(), 3);
    }

    /// タグを使っていない（ストアが無い／定義はあっても付与が無い）ときは、導出コストを
    /// 掛けずに空の表を返す（#2069）。
    #[test]
    fn transfer_tag_keys_are_empty_without_tags() {
        use crate::application::tag_manager::TagManager;
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let sftp_row = "sftp://host/home/alice/a.txt";
        let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let entries = || {
            [(
                Path::new(sftp_row),
                "pin0",
                &fs,
                PathBuf::from("/home/alice/a.txt"),
            )]
        };

        // ストアが配線されていない（既定）。
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let state = cross_fs_source_state_with(
                local,
                VirtualPath::from_string("tag://t1"),
                &[sftp_row],
                None,
            );
            assert!(state.ui.tags.store().is_none(), "前提: 既定はストア無し");
            assert!(
                TagController::transfer_tag_keys(&state, entries()).is_empty(),
                "ストア無し"
            );
        }

        // ストアはあるがタグの定義も付与も無い。
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let mut state = cross_fs_source_state_with(
                local,
                VirtualPath::from_string("tag://t1"),
                &[sftp_row],
                None,
            );
            state.ui.tags = TagState::new(Arc::new(TagManager::new()));
            assert!(
                TagController::transfer_tag_keys(&state, entries()).is_empty(),
                "タグ定義 0"
            );
        }
    }

    /// 登録フォルダーへの転送を投入した直後の Undo 文脈（`ForwardTransfer`）と、タグ追従の
    /// 出所キー表を取り出す（#2079 の観測点）。
    ///
    /// `src_fs` は項目列が単一 FS なら `Some(その FS)`——「ペインのカレント FS でなく対象由来の
    /// FS が載ったか」はここで読む。キー表は `(出所 FS, 境界パス)` が鍵なので、投入された項目
    /// 列の FS とパス形が両方正しいときだけ引ける。
    fn registered_folder_transfer_outcome(
        state: &WindowState,
    ) -> (
        Option<std::sync::Arc<dyn crate::domain::FileSystem>>,
        crate::application::tag_follow::TagSourceKeys,
    ) {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        let (job, ctx) = state
            .ui
            .undo
            .pending
            .iter()
            .next()
            .expect("転送ジョブが投入され Undo 文脈が登録されること");
        let JobHistoryContext::ForwardTransfer(pt) = ctx else {
            panic!("転送は ForwardTransfer 文脈で登録されるべき");
        };
        let plan = state
            .ui
            .undo
            .tag_follow
            .get(job)
            .cloned()
            .expect("タグを付けた項目を運ぶので追従の計画が登録される");
        let crate::application::tag_follow::TagFollowPlan::Transfer {
            sources, dest_fs, ..
        } = plan
        else {
            panic!("転送の追従計画は Transfer");
        };
        // 計画の宛先 FS はジョブへ渡す宛先 FS そのもの（#2755）。ここが `None` や別の FS だと、
        // MEGA 内の移動のタグ追従だけが黙って止まる（追従側のテストは計画を直に組むので見えない）。
        let dest_fs = dest_fs.expect("投入した転送の追従計画は宛先 FS を持つ（#2755）");
        assert!(
            is_same_filesystem(dest_fs.0.as_ref(), pt.dest_fs.as_ref()),
            "追従計画の宛先 FS は Undo 文脈（＝ジョブ）の宛先 FS と同じインスタンス"
        );
        (pt.src_fs.clone(), sources)
    }

    /// 登録フォルダーへの転送は、ツリーにフォーカスがあるとき**ノードの FS** で投入する
    /// （#2079）。
    ///
    /// アクティブペインはローカル `C:\` のまま、ツリーで Google Drive のノードを選んで実行する。
    /// 以前は FS を無条件にペインのカレントで取っていたので、`src_fs` にローカル FS が載り、
    /// 裸の ID `abc123` がローカル FS へ相対パスとして渡っていた（#1545 の事故形）。タグ追従の
    /// 表も同じ `active_fs` を鍵にしていたので、正しい FS で引くと空になる。
    #[test]
    fn a_registered_folder_transfer_from_the_tree_uses_the_node_fs() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state_observing_dialogs,
        };
        use crate::tests::mocks::{MockFileSystem, MockTreeView};
        use std::sync::Arc;

        let gd_node = "gdrive://root/abc123";
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = create_test_state_observing_dialogs(local.clone());
        let gd: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.services.cloud_fs.set_google_drive(Some(gd.clone()));

        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        let tv = MockTreeView::new(vec![FileItem::new(
            "報告書".to_string(),
            PathBuf::from("abc123"),
            FileType::Directory,
            0,
            None,
            0,
        )]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::from_string(gd_node));

        let gd_key = crate::application::navigator::location_identity_key(
            &VirtualPath::from_string(gd_node),
        )
        .expect("Google Drive のノードはキーを導ける");
        stand_up_tag_store(&mut state, &gd_key);
        state
            .services
            .registered_folder_manager
            .add(r"D:\dest".to_string());
        dialogs.push_registered_folder_result((
            Some(
                crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick::Path(
                    r"D:\dest".to_string(),
                ),
            ),
            false,
        ));
        let _rx = attach_listing_job_manager(&mut state);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, true)
        });
        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "門番に弾かれず投入されること"
        );

        let (src_fs, tag_keys) = registered_folder_transfer_outcome(&state);
        let src_fs = src_fs.expect("単一 FS の項目列なので出所 FS は 1 つに定まる");
        assert!(
            Arc::ptr_eq(&src_fs, &gd),
            "ツリーフォーカス時の出所 FS はノード由来（Google Drive）。ペインのカレントを使うと\
             裸の ID をローカル FS へ投げる（#1545 / #2079）"
        );
        assert!(
            !is_same_filesystem(src_fs.as_ref(), local.as_ref()),
            "ペインのローカル FS ではない"
        );
        assert_eq!(
            tag_keys.get(gd.as_ref(), Path::new("abc123")),
            Some(&gd_key),
            "タグ追従の表は投入する項目列と同じ (出所 FS, 境界パス) を鍵に組む（#2073）"
        );
    }

    /// 登録フォルダーへの転送は、横断集約一覧（`tag://{id}`）の行を**行ごとの実 FS**と
    /// **境界形パス**で投入する（#2079）。
    ///
    /// SFTP の行 `sftp://host-a/home/a.txt` は接続先の FS と `/home/a.txt` で投入されるべき。
    /// 以前はペインのカレント FS（読み取り専用のセクション疑似 FS）と行の値そのままの
    /// `sftp://…` で投入していたので、正しい FS と境界パスで表を引くと空になる。
    #[test]
    fn a_registered_folder_transfer_from_a_tag_listing_resolves_the_fs_per_row() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let sftp_row = "sftp://host-a/home/a.txt";
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &[sftp_row],
            None,
        );
        let fs_a: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.ui.pane_manager.panes[1]
            .sftp_connections
            .inject_for_test("host-a", 22, fs_a.clone());
        let section_fs = state.ui.pane_manager.panes[1].get_current_fs();

        let key_a = VirtualPath::from_string(sftp_row).to_canonical_url();
        stand_up_tag_store(&mut state, &key_a);
        state
            .services
            .registered_folder_manager
            .add(r"D:\dest".to_string());
        dialogs.push_registered_folder_result((
            Some(
                crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick::Path(
                    r"D:\dest".to_string(),
                ),
            ),
            false,
        ));
        let _rx = attach_listing_job_manager(&mut state);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, false)
        });
        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "門番に弾かれず投入されること"
        );

        let (src_fs, tag_keys) = registered_folder_transfer_outcome(&state);
        let src_fs = src_fs.expect("1 行だけなので出所 FS は 1 つに定まる");
        assert!(
            Arc::ptr_eq(&src_fs, &fs_a),
            "横断集約一覧の行は行ごとに解決した実 FS（SFTP）で投入する"
        );
        assert!(
            !is_same_filesystem(src_fs.as_ref(), section_fs.as_ref()),
            "ペインのカレント（セクション疑似 FS）ではない"
        );
        assert_eq!(
            tag_keys.get(fs_a.as_ref(), Path::new("/home/a.txt")),
            Some(&key_a),
            "パスは境界形（`/home/a.txt`）で、表の鍵もそれに揃う"
        );
    }
}

/// 選択サブフォルダーへの貼り付けの**宛先解決**（#1501）。
///
/// 転送そのものは素の貼り付けと同じ実装を通るので、このコマンド固有の正しさは
/// 「どのロケーションとどの FS を宛先に選ぶか」に尽きる。
#[cfg(test)]
mod paste_into_folder_tests {
    use super::*;
    use crate::domain::file_system::{FileItem, FileType};
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, gd_path, show_gdrive_folder,
    };
    use crate::tests::mocks::{MockFileSystem, MockListView};
    use std::sync::Arc;

    /// ペイン 0 の一覧に `items` を据え、`focused` 行にカーソルを、`checked` 行にマークを置く。
    fn show_rows_with(
        state: &mut WindowState,
        items: Vec<FileItem>,
        focused: Option<i32>,
        checked: Vec<i32>,
    ) {
        let lv = MockListView::new();
        *lv.item_count.lock().unwrap() = items.len() as i32;
        *lv.model_items.lock().unwrap() = items;
        *lv.selected_index.lock().unwrap() = focused;
        *lv.checked_indices.lock().unwrap() = checked;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    }

    /// マーク無しで `focused` 行にだけカーソルを置く（もっとも普通の状態）。
    fn show_rows(state: &mut WindowState, items: Vec<FileItem>, focused: i32) {
        show_rows_with(state, items, Some(focused), Vec::new());
    }

    fn dir_row(name: &str, path: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn show_local_folder(state: &mut WindowState, path: &str) {
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(path)));
    }

    /// 普通のフォルダーを開いているときは、カレントの下の選択行が宛先になる。
    #[test]
    fn the_destination_is_the_selected_row_under_the_current_folder() {
        let mut state = create_test_state();
        show_local_folder(&mut state, "C:\\work");
        show_rows(&mut state, vec![dir_row("sub", "C:\\work\\sub")], 0);

        let dest = FileOperationController::selected_folder_paste_dest(&mut state)
            .expect("1 件のフォルダーを選んでいれば解決できる");

        assert_eq!(
            dest.dest,
            VirtualPath::from_physical(PathBuf::from("C:\\work\\sub")),
            "選択フォルダー自身が宛先になるべき（カレントではない）"
        );
        assert_eq!(
            dest.dest.fs_boundary_path(),
            PathBuf::from("C:\\work\\sub"),
            "転送へ渡る境界形も選択フォルダーを指すべき"
        );
    }

    /// フラット ID のクラウド（Google Drive）では、宛先は**行の ID** から組む（#774 / #1501）。
    ///
    /// `current.join(&item.name)` だと表示名を ID の位置へ積むため、API は 404 を返す。
    /// 導出を `child_location_of` から外した瞬間にここが赤くなる。
    #[test]
    fn the_destination_of_a_flat_id_cloud_row_is_built_from_its_id() {
        let mut state = create_test_state();
        let fs = Arc::new(MockFileSystem::new(vec![]));
        show_gdrive_folder(&mut state, &[("root-id", "マイドライブ")], fs);
        // 行のパスは表示名ではなく不透明 ID（一覧が載せる形）。
        show_rows(&mut state, vec![dir_row("報告書", "gdrive://child-id")], 0);

        let dest = FileOperationController::selected_folder_paste_dest(&mut state)
            .expect("クラウドのフォルダー行でも解決できる");

        assert_eq!(
            dest.dest,
            gd_path(&[("root-id", "マイドライブ"), ("child-id", "報告書")]),
            "行の ID で子を組むべき（表示名を連結してはいけない）"
        );
    }

    /// 検索結果のヒット行がフォルダーなら、**基点から復元した実体**が宛先になる（#1774 / #1501）。
    ///
    /// 行が持つのは基底 FS の境界パスであって正規 URL ではない。カレント（`search://`）は
    /// 実体を持たないが、宛先は実体なので貼り付けは成立する。
    #[test]
    fn a_search_hit_folder_resolves_to_the_real_location_under_the_base() {
        use crate::domain::virtual_path::SearchQuery;

        let mut state = create_test_state();
        let base = VirtualPath::from_physical(PathBuf::from("C:\\work"));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Search {
                base: Box::new(base),
                query: Box::new(SearchQuery::new("sub")),
            });
        show_rows(&mut state, vec![dir_row("sub", "C:\\work\\deep\\sub")], 0);

        let dest = FileOperationController::selected_folder_paste_dest(&mut state)
            .expect("検索結果のフォルダー行でも解決できる");

        assert_eq!(
            dest.dest,
            VirtualPath::from_physical(PathBuf::from("C:\\work\\deep\\sub")),
            "ヒット行が指す実体（基点の配下）が宛先になるべき"
        );
        assert!(
            !dest.dest.is_synthetic_view(),
            "宛先が合成ビューのままだと `submit_clipboard_paste` が最後の砦で弾く"
        );
    }

    /// ツリーにフォーカスがあるときは解決しない（#1501）。
    ///
    /// そのときの利用者の対象はツリーのノードで、一覧の選択で実行すると別の場所へ貼る。
    /// `Pane::get_selected_file_items` はフォーカスの所在を見ないため、ここで外さないと
    /// 「ツリーを操作しているのに一覧のカーソル行へ貼る」になる。
    #[test]
    fn nothing_resolves_while_the_tree_has_focus() {
        let mut state = create_test_state();
        show_local_folder(&mut state, "C:\\work");
        show_rows(&mut state, vec![dir_row("sub", "C:\\work\\sub")], 0);
        // 対照: 一覧にフォーカスがあれば解決できる状態であること。
        assert!(FileOperationController::selected_folder_paste_dest(&mut state).is_ok());

        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

        assert_eq!(
            FileOperationController::selected_folder_paste_dest(&mut state).err(),
            Some(PasteDestRefusal::NoSingleFolder),
            "ツリー操作中に一覧の選択を宛先にしてはならない"
        );
    }

    /// セクション見出し（`drives://` 等）のように**子のロケーションを組めない**場所では、
    /// 選ばれた行がフォルダーでも解決しない（#1501）。
    ///
    /// 理由が `NoSingleFolder` と分かれていること自体を見る——同じにすると、フォルダーを
    /// 選んでいるのに「フォルダーを選べ」と言う誤った理由の警告になる（#1274 の型）。
    #[test]
    fn a_listing_without_derivable_children_refuses_for_a_different_reason() {
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_string("drives://"));
        show_rows(&mut state, vec![dir_row("C:", "C:\\")], 0);

        assert_eq!(
            FileOperationController::selected_folder_paste_dest(&mut state).err(),
            Some(PasteDestRefusal::Unresolvable),
            "選び直しても通らない場所は `NoSingleFolder` と区別されるべき"
        );
    }

    /// 対象が 1 件のフォルダーに定まらなければ解決しない（#1501）。
    #[test]
    fn nothing_resolves_without_exactly_one_selected_folder() {
        let rows = vec![
            dir_row("sub", "C:\\work\\sub"),
            dir_row("sub2", "C:\\work\\sub2"),
            FileItem::new(
                "a.txt".to_string(),
                PathBuf::from("C:\\work\\a.txt"),
                FileType::File,
                0,
                None,
                0,
            ),
        ];
        for (why, focused, checked) in [
            ("カーソルがファイル行", Some(2), vec![]),
            ("フォルダーを 2 件チェック", Some(0), vec![0, 1]),
            ("カーソルも選択も無い", None, vec![]),
        ] {
            let mut state = create_test_state();
            show_local_folder(&mut state, "C:\\work");
            show_rows_with(&mut state, rows.clone(), focused, checked);

            assert_eq!(
                FileOperationController::selected_folder_paste_dest(&mut state).err(),
                Some(PasteDestRefusal::NoSingleFolder),
                "{why}: 選び直せば通る形の拒否になるべき"
            );
        }
    }
}

/// パステキストのコピー（#863）が**選択行から材料を落としていない**ことの検証（#1873）。
///
/// 純粋ロジック側（`path_text`）は同名モジュールのテストが持つ。ここが見るのはその手前——
/// 一覧の `FileItem` から `SelectedEntry` を作る射影で、`FileItem` が運んできた種別を落としても
/// **コンパイルは通り、既存のテストも全部緑のまま**になる層。実際 #1859 ではここが `is_dir` の
/// 2 値しか渡しておらず、症状は「貼り付けた URL が Box 内の 404」だった。
#[cfg(test)]
mod copy_path_text_tests {
    use super::*;
    use crate::domain::file_system::{FileItem, FileType, ItemSubkind};
    use crate::presentation::itemviews::clipboard::path_text::build_text;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockListView;

    /// ペイン 0 の一覧に `items` を据え、全行にマークを置く。
    fn show_marked_rows(state: &mut WindowState, items: Vec<FileItem>) {
        let lv = MockListView::new();
        *lv.item_count.lock().unwrap() = items.len() as i32;
        *lv.checked_indices.lock().unwrap() = (0..items.len() as i32).collect();
        *lv.model_items.lock().unwrap() = items;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    }

    fn box_row(name: &str, id: &str, file_type: FileType) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("box://{id}")),
            file_type,
            0,
            None,
            0,
        )
    }

    /// Box のブックマーク（`web_link`）は `/web_link/{id}`。実測 2026-08-26（#1859）:
    /// `/file/{web_link の id}` は Box 内の 404 で、`/web_link/{id}` は Box 側が参照先へ
    /// リダイレクトする。
    ///
    /// 同じ一覧に通常のファイルとフォルダーを混ぜてあるのは、**3 つの経路が 1 回の選択の中で
    /// 別々に決まる**ことを見るため（種別を一律に扱う実装では必ずどれかが外れる）。
    #[test]
    fn box_bookmark_row_copies_the_web_link_url() {
        let mut state = create_test_state();
        show_marked_rows(
            &mut state,
            vec![
                box_row("memo.txt", "123", FileType::File),
                box_row("Docs", "456", FileType::Directory),
                box_row("Folder1 へのリンク", "48284096920", FileType::File)
                    .with_subkind(Some(ItemSubkind::Bookmark)),
            ],
        );

        let entries = FileOperationController::selected_path_entries(&state);
        assert_eq!(entries.len(), 3, "マークした 3 行が対象になるべき");
        assert_eq!(
            build_text(&entries, PathTextKind::Full, &PathFormatter::native())
                .unwrap()
                .text,
            "https://app.box.com/file/123\r\n\
             https://app.box.com/folder/456\r\n\
             https://app.box.com/web_link/48284096920"
        );
    }

    /// ペイン 0 のツリーに `path` のノードを 1 つ据えて選択する。
    ///
    /// ノードの表示テキストと `item_map` の `VirtualPath` を別々に渡すのは実物と同じ形
    /// ——`gdrive://{id}` のようにパスと表示名が一致しない FS があるため。
    fn select_tree_node(state: &mut WindowState, path: &str, name: &str) {
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;

        let vpath = VirtualPath::from_string(path);
        let item = FileItem::new(
            name.to_string(),
            vpath.to_path_buf(),
            FileType::Directory,
            0,
            None,
            0,
        );
        let tv = MockTreeView::new(vec![item]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state.ui.tree_view_state.item_map.insert(0, vpath);
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
    }

    /// ツリーのノードは常にフォルダーで、細分種別を持ち得ない。
    ///
    /// **実際にノードを選ばせる**——選択を空のままにすると「対象が 0 件だから何も言えない」
    /// で通ってしまい、ツリー側に誤った種別を書く実装でも緑になる（#1274 と同じ罠）。
    #[test]
    fn a_tree_node_carries_no_subkind() {
        let mut state = create_test_state();
        select_tree_node(&mut state, "box://394572347602", "Folder1");

        let entries = FileOperationController::selected_path_entries(&state);
        assert_eq!(entries.len(), 1, "ツリーの選択ノードが対象になるべき");
        assert_eq!(entries[0].subkind, None);
        assert!(entries[0].is_dir);
    }

    /// ツリーで選んだノードのパステキストは、**ノードの `VirtualPath` がそのまま決める**
    /// （#1880）。
    ///
    /// 以前はロッシー形（`to_path_buf()`）を `VirtualPath::from_string` で復元していたため、
    /// 往復しない FS——フラット ID の Google Drive / Box——だけが裸の ID に潰れていた。
    /// **実測 2026-08-27（実アプリ・ツリーへ `SetFocus` して `IDM_COPY_PATH`）**:
    /// Box の `Folder1` が `394572347602`、Google Drive のルートが `root`。同じ項目を一覧の
    /// 行からコピーすると URL になるので、壊れていたのはツリー経路だけ。
    ///
    /// ローカルと疑似ルートを混ぜてあるのは、**往復をやめたことで壊れやすい側**を同じ表で
    /// 押さえるため。疑似ルート（`drives://` 等）は `is_navigation_pseudo_path` が
    /// `VirtualPath::Physical` に対して見るので、渡す形が変われば真っ先に外れる。
    #[test]
    fn tree_node_path_text_uses_the_node_virtual_path() {
        // (ノードの VirtualPath, 表示名, Full の期待, Parent の期待)
        let cases: &[(&str, &str, Option<&str>, Option<&str>)] = &[
            (
                "box://0:Box/394572347602:Folder1",
                "Folder1",
                Some("https://app.box.com/folder/394572347602"),
                Some("https://app.box.com/folder/0"),
            ),
            (
                "gdrive://root:Google%20Drive/abc123:Docs",
                "Docs",
                Some("https://drive.google.com/open?id=abc123"),
                // ルートは ID を持たないマイドライブなので固定 URL（`google_drive_web_url`）。
                Some("https://drive.google.com/drive/my-drive"),
            ),
            (
                "sftp://user@host:22/upload/sub",
                "sub",
                Some("sftp://user@host:22/upload/sub"),
                Some("sftp://user@host:22/upload"),
            ),
            ("C:\\dir\\sub", "sub", Some("C:\\dir\\sub"), Some("C:\\dir")),
            // セクション見出しはパスではないので、どちらの種別でも行を作らない。
            ("drives://", "ドライブ", None, None),
        ];

        for (path, name, full, parent) in cases {
            let mut state = create_test_state();
            select_tree_node(&mut state, path, name);
            let entries = FileOperationController::selected_path_entries(&state);
            assert_eq!(
                entries.len(),
                1,
                "{path}: ツリーの選択ノードが対象になるべき"
            );

            assert_eq!(
                build_text(&entries, PathTextKind::Full, &PathFormatter::native()).map(|c| c.text),
                full.map(str::to_string),
                "{path}: フルパスのコピー"
            );
            assert_eq!(
                build_text(&entries, PathTextKind::Parent, &PathFormatter::native())
                    .map(|c| c.text),
                parent.map(str::to_string),
                "{path}: 親フォルダーのパスのコピー"
            );
            assert_eq!(
                build_text(&entries, PathTextKind::Name, &PathFormatter::native()).map(|c| c.text),
                Some((*name).to_string()),
                "{path}: 名前のコピーはノードの表示テキスト"
            );
        }
    }
}

#[cfg(test)]
mod dest_input_tests {
    //! 宛先ダイアログの入力のエイリアス展開（#2706）。`expand_dest_input` の規則だけを見る。
    use super::FileOperationController;
    use crate::application::location_alias::{AliasSources, BuiltinFolder, Volume};
    use crate::domain::config::RegisteredFolder;
    use crate::domain::error::AppError;

    /// `proj` → `C:\p`、ホームは `home` が真のときだけ解ける。
    struct Sources {
        home: bool,
    }

    impl AliasSources for Sources {
        fn registered(&self) -> Vec<RegisteredFolder> {
            let mut f = RegisteredFolder::new(r"C:\p".to_string());
            f.alias = Some("proj".to_string());
            vec![f]
        }
        fn builtin(&self, folder: BuiltinFolder) -> Option<String> {
            (self.home && folder == BuiltinFolder::Home).then(|| r"C:\Users\u".to_string())
        }
        fn volumes(&self) -> Vec<Volume> {
            Vec::new()
        }
    }

    fn dest(raw: &str, home: bool) -> Result<String, AppError> {
        FileOperationController::expand_dest_input(raw, &Sources { home })
    }

    /// エイリアスは前後の空白を落として展開する。
    #[test]
    fn aliases_expand_after_trimming() {
        assert_eq!(dest("/proj", true).unwrap(), r"C:\p");
        assert_eq!(dest(" /proj\\sub ", true).unwrap(), r"C:\p\sub");
        assert_eq!(dest("~\\Documents", true).unwrap(), r"C:\Users\u\Documents");
    }

    /// エイリアスでない入力は**空白ごとそのまま**（宛先の欄は前後を落とさない契約, #1894）。
    /// UNC 風・`\` 始まりのルート相対・`~user` もエイリアスの形ではないので素通り。
    #[test]
    fn non_alias_input_is_returned_verbatim() {
        for raw in [" C:\\a b ", "//srv/share", "\\proj", "~user", "C:\\x", "/"] {
            assert_eq!(dest(raw, true).unwrap(), raw, "{raw:?}");
        }
    }

    /// 一致しないエイリアスの形は、ルート相対・cwd 相対へ落とさずに止める。
    #[test]
    fn unmatched_alias_forms_are_errors() {
        for (raw, name) in [("/nosuch", "nosuch"), (" /nosuch\\x", "nosuch")] {
            assert!(
                matches!(dest(raw, true), Err(AppError::LocationAliasNotFound(n)) if n == name),
                "{raw:?}"
            );
        }
        assert!(matches!(
            dest("~", false),
            Err(AppError::LocationAliasNotFound(n)) if n == "~"
        ));
        // ボリュームラベルは展開側の固有のエラーのまま。`/$` 単独はラベルの書き忘れとして同じ種類。
        assert!(matches!(
            dest("/$usb", true),
            Err(AppError::VolumeLabelNotFound(_))
        ));
        assert!(matches!(
            dest("/$", true),
            Err(AppError::VolumeLabelNotFound(l)) if l.is_empty()
        ));
    }

    /// `~` には「`\` で始めて」の案内を付けない（`\~` は別物）。`/名前` には付ける。
    #[test]
    fn the_root_hint_is_only_for_slash_names() {
        assert_eq!(
            AppError::LocationAliasNotFound("~".into()).message_key(),
            "error-location-alias-not-found"
        );
        assert_eq!(
            AppError::LocationAliasNotFound("nosuch".into()).message_key(),
            "error-location-alias-not-found-root-hint"
        );
    }
}

/// クリップボード履歴（#1433）から貼る経路の判定と、move 完了での切り取り世代の消費。
#[cfg(test)]
mod clipboard_history_tests {
    use super::*;

    /// 履歴に 1 世代（ローカルのコピー）を積み、その id を返す。
    fn push_local_history(state: &mut WindowState, path: &str, cut: bool) -> u64 {
        state
            .ui
            .clipboard
            .history_mut()
            .push(
                HistoryPayload::Local {
                    paths: vec![PathBuf::from(path)],
                    cut,
                },
                chrono::Local::now(),
                15,
            )
            .expect("上限 15 なら記録される")
    }

    /// 履歴から貼る世代は、書き込めない場所・合成ビューでは**載せ直す前に**断る（#1433）。
    ///
    /// **落ちる条件**: 前段が書き込み可否（`writable_or_warn`）しか見ない——検索結果の FS は
    /// `as_writable()` が基底 FS へ委譲して真を返すので、`search://` で計画が通り、断る前に
    /// クリップボードが選んだ世代へ入れ替わる。対照の物理フォルダーは通ること。
    #[test]
    fn history_paste_is_refused_before_touching_the_clipboard_where_it_cannot_land() {
        use crate::domain::virtual_path::SearchQuery;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::{MockFileSystem, MockReadOnlyFs};
        use std::sync::Arc;

        // 対照: ローカルの物理フォルダーなら世代と宛先が決まる。
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\work")));
        let id = push_local_history(&mut state, r"C:\src\a.txt", false);
        let (payload, dest) = FileOperationController::history_paste_plan(&mut state, id)
            .expect("物理フォルダーは通る");
        assert!(!payload.is_cut());
        assert_eq!(
            dest.dest,
            VirtualPath::from_physical(PathBuf::from(r"C:\work"))
        );

        // 検索結果（合成ビュー）。
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Search {
                base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\work"))),
                query: Box::new(SearchQuery::new("a")),
            });
        let id = push_local_history(&mut state, r"C:\src\a.txt", false);
        assert!(
            FileOperationController::history_paste_plan(&mut state, id).is_none(),
            "検索結果では載せ直さない"
        );

        // 読み取り専用の FS（書庫の中など）。
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![]))));
        let id = push_local_history(&mut state, r"C:\src\a.txt", false);
        assert!(
            FileOperationController::history_paste_plan(&mut state, id).is_none(),
            "読み取り専用の場所では載せ直さない"
        );
    }

    /// ポップアップを開いている間に追い出された世代の id では何もしない（#1433）。
    ///
    /// **落ちる条件**: 行を並び順の index で持ち越す・id を使い回す——追い出しの後に、表示した行
    /// とは別の世代を貼る。
    #[test]
    fn history_paste_does_nothing_for_an_evicted_generation() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\work")));
        let shown = push_local_history(&mut state, r"C:\src\a.txt", false);
        // 開いている間に、上限 1 で別の世代が載って `shown` が追い出された。
        state.ui.clipboard.history_mut().push(
            HistoryPayload::Local {
                paths: vec![PathBuf::from(r"C:\src\b.txt")],
                cut: false,
            },
            chrono::Local::now(),
            1,
        );
        assert!(FileOperationController::history_paste_plan(&mut state, shown).is_none());
    }

    /// 貼り付けの move が完了したら、同じ集合の切り取り世代を履歴から消す（#1433）。
    ///
    /// **落ちる条件**: 完了処理（`finish_paste_move`）が `consume_cut` を呼ばない、または投入時の
    /// 項目（`PendingPasteMove::paths`）でなく別の集合を渡す——移動済みの場所を指す行が残り、
    /// 選ぶと「見つからない」で失敗する。別の集合の切り取り世代は残ること。
    #[test]
    fn a_completed_paste_move_consumes_the_matching_cut_generation() {
        use crate::presentation::itemviews::shell_binding::tests::HdropDataObject;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use windows::Win32::System::Com::IDataObject;

        let mut state = create_test_state();
        let other = push_local_history(&mut state, r"C:\src\other.txt", true);
        let moved = push_local_history(&mut state, r"C:\src\a.txt", true);
        let data: IDataObject = HdropDataObject {
            paths: Some(vec![r"C:\src\a.txt".into()]),
        }
        .into();

        FileOperationController::finish_paste_move(
            &mut state,
            &data,
            &[PathBuf::from(r"C:\src\a.txt")],
        );

        let history = state.ui.clipboard.history();
        assert!(
            history.get(moved).is_none(),
            "移動し終えた切り取り世代は消える"
        );
        assert!(history.get(other).is_some(), "別の集合の切り取り世代は残る");
    }
}
