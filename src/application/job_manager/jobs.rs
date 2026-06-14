use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::{ProgressInfo, is_same_filesystem};
use crate::domain::job_ui::{ConflictResolver, JobUiDelegate};
use crate::presentation::constants::file_op;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use super::{ItemOutcome, ItemOutcomeKind, TransferUndoInfo, cross_fs_copy_items};
use crate::domain::file_system::TransferDest;

/// copy/move 実行中に「実際に作られたトップレベル宛先」を集約し、Undo 可能か（`clean`）を
/// 判定する補助（#560）。ネイティブ捕捉・ストリーミング双方の結果を受け取り、最後に
/// [`JobContext::transfer_undo`] へ書き出す。
struct TransferUndoAccumulator {
    items: Vec<(PathBuf, PathBuf)>,
    clean: bool,
    /// 上書きで消えた旧宛先のごみ箱内パス `(dest, trash)`（#543）。捕捉できた上書きのみ積む。
    overwrite_backups: Vec<(PathBuf, PathBuf)>,
    /// 退避先を捕捉できなかった上書きがあったか（ストリーミング上書き含む）。true なら可逆化不可。
    overwrite_unrecoverable: bool,
    /// 上書き以外の理由（複数 FS グループ・部分コピー失敗・捕捉漏れ等）で非 clean になったか。
    non_overwrite_unclean: bool,
    /// move の出所削除が失敗し「コピー済みだが出所も残る」中間状態が生じたか（#544 Phase 2）。
    /// true のとき完了済み項目は完全な move ではない（出所が残存）ため、失敗時の部分 Undo
    /// （dest を出所へ戻す）が現存する出所と衝突する。可逆 Move 記録を抑止するのに使う。
    move_source_retained: bool,
}

impl TransferUndoAccumulator {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            clean: true,
            overwrite_backups: Vec::new(),
            overwrite_unrecoverable: false,
            non_overwrite_unclean: false,
            move_source_retained: false,
        }
    }

    /// move の出所削除失敗を記録する（#544 Phase 2）。完了済み項目の出所が残るため、失敗時の
    /// 部分 Undo を可逆 Move として記録しない（中間状態を放置せず安全停止）。
    fn mark_move_source_retained(&mut self) {
        self.move_source_retained = true;
    }

    /// 複数の src_fs グループにまたがる操作は「同一 FS で完結」していないため非可逆扱い。
    fn note_group_count(&mut self, count: usize) {
        if count != 1 {
            self.clean = false;
            self.non_overwrite_unclean = true;
        }
    }

    fn mark_unclean(&mut self) {
        self.clean = false;
        self.non_overwrite_unclean = true;
    }

    /// ネイティブ捕捉の結果（実宛先・上書き有無）を取り込む。
    fn add_native(&mut self, paths: &[PathBuf], dests: Vec<TransferDest>) {
        if dests.len() != paths.len() {
            self.clean = false;
            self.non_overwrite_unclean = true;
        }
        for d in dests {
            if d.overwrote {
                self.clean = false;
                // 退避先を捕捉できた上書きは backups に積み Undo で復元可能にする（#543）。
                // 捕捉漏れの上書きは復元手段が無いため可逆化不可とマークする。
                match d.trash {
                    Some(trash) => self.overwrite_backups.push((d.dest.clone(), trash)),
                    None => self.overwrite_unrecoverable = true,
                }
            }
            self.items.push((d.src, d.dest));
        }
    }

    /// ストリーミングコピーの結果（`ItemOutcome`）を取り込む。完全コピー以外は非可逆。
    fn add_streaming(&mut self, outcomes: &[ItemOutcome]) {
        for o in outcomes {
            match &o.kind {
                ItemOutcomeKind::Copied { dest } => self.items.push((o.src.clone(), dest.clone())),
                ItemOutcomeKind::CopiedPartial { .. }
                | ItemOutcomeKind::Skipped
                | ItemOutcomeKind::Failed => {
                    self.clean = false;
                    self.non_overwrite_unclean = true;
                }
            }
        }
    }

    /// 上書き発生を反映し、結果を `ctx` へ書き出す。
    fn finish(mut self, conflict: &ConflictResolver, ctx: &JobContext) {
        if conflict.overwrote() {
            // 上書きが起きた操作は完全コピーではない（clean=false）。ただし可逆化可否は
            // overwrite_backups の有無で判断する（ネイティブ経路は事前退避済みなので可逆、
            // ストリーミング経路は backups が空のため後段の条件で自然に非可逆になる, #543）。
            self.clean = false;
        }
        // clean==false の原因が「退避済みの上書きのみ」（他の非可逆要因なし、かつ捕捉漏れ上書き
        // なし、かつ backups あり）のときだけ可逆化する（#543）。
        let overwrite_recoverable = !self.clean
            && !self.non_overwrite_unclean
            && !self.overwrite_unrecoverable
            && !self.overwrite_backups.is_empty();
        // 部分失敗ロールバック（#544）の安全判定用。上書きが 1 件でも起きた操作は、完了済み
        // 項目を失敗時に Undo（削除/戻し）すると上書きで消えた旧ファイルを失い得るため、
        // Phase 1 では上書きありを失敗時の部分 Undo 記録の抑止に使う。
        let overwrote = conflict.overwrote()
            || !self.overwrite_backups.is_empty()
            || self.overwrite_unrecoverable;
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            items: self.items,
            clean: self.clean,
            overwrite_backups: self.overwrite_backups,
            overwrite_recoverable,
            overwrote,
            move_source_retained: self.move_source_retained,
        });
    }
}

/// コピー/移動の 1 項目: `(パス, 表示名, 出所 FS)`。表示名は進捗ダイアログ用（#467）。
type TransferItem = (PathBuf, String, Arc<dyn FileSystem>);

/// `group_by_src_fs` のグループ: 出所 FS と、その配下の `(パス, 表示名)` 群。
type SrcFsGroup = (Arc<dyn FileSystem>, Vec<(PathBuf, String)>);

/// ネイティブ転送（サーバーサイド / OS レベルの `copy_items` / `move_items`）を
/// 使えるかを判定する。同一インスタンスかつ src 側が `supports_native_transfer()`
/// を満たす場合のみ true。それ以外（別 FS・別アカウント・ネイティブ転送非対応）は
/// `cross_fs_copy_items` のストリーミング経路へフォールバックする。
fn use_native_transfer(src_fs: &dyn FileSystem, dest_fs: &dyn FileSystem) -> bool {
    is_same_filesystem(src_fs, dest_fs)
        && src_fs
            .as_writable()
            .is_some_and(|w| w.supports_native_transfer())
}

/// コピー/移動対象の項目を、出所 FS のインスタンス同一性（`is_same_filesystem` = `Arc::ptr_eq`）で
/// グループ化する。各グループ内は同一 FS インスタンスなので、ネイティブ一括転送（`copy_items` /
/// `move_items`）かストリーミングかをグループ単位で振り分けられる。最初に現れた順序を保つ。
///
/// 各項目は `(パス, 表示名)` のペアで保持する。表示名は進捗ダイアログ用で、Google Drive の
/// ように `gdrive://{id}` パスから実名を導けない FS で使う（#467）。
fn group_by_src_fs(items: &[TransferItem]) -> Vec<SrcFsGroup> {
    let mut groups: Vec<SrcFsGroup> = Vec::new();
    for (path, name, fs) in items {
        if let Some((_, pairs)) = groups
            .iter_mut()
            .find(|(group_fs, _)| is_same_filesystem(group_fs.as_ref(), fs.as_ref()))
        {
            pairs.push((path.clone(), name.clone()));
        } else {
            groups.push((fs.clone(), vec![(path.clone(), name.clone())]));
        }
    }
    groups
}

/// ジョブ実行時に渡されるコンテキスト。進捗・キャンセル・UI 委譲先を束ねる。
pub struct JobContext<'a> {
    /// 実行中のジョブの ID。`Concurrent` レーンのジョブが結果通知に自身の JobId を載せるために使う。
    pub job_id: super::JobId,
    pub progress: &'a (dyn Fn(ProgressInfo) + Send + Sync),
    pub cancellation_token: &'a AtomicBool,
    /// 上書き競合などの UI 確認を委譲する先。
    pub ui: &'a dyn JobUiDelegate,
    /// copy/move ジョブが「実際に作られた宛先」を記録して返す出力枠（#560）。
    /// `run_job` が実行後に取り出し、完了通知へ載せる。それ以外のジョブは触らない。
    pub transfer_undo: std::cell::RefCell<Option<super::TransferUndoInfo>>,
}

/// ジョブを実行するレーン。`JobManager` が振り分けに使用する。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobLane {
    /// 直列キューで 1 件ずつ実行する（進捗ダイアログを伴う長時間操作向け）。
    Exclusive,
    /// ジョブごとにスレッドを生成して並列実行する（進捗ダイアログを伴わない読み取り系向け）。
    Concurrent,
}

/// バックエンドで実行される 1 操作分のジョブ。
///
/// 各操作種別ごとに実装が存在し、`execute` 内で対応する `FileSystem` 操作を呼び出す。
/// KIO の `CopyJob` / `DeleteOrTrashJob` 等に相当する。
pub trait FileJob: Send {
    /// 完了通知 (`WM_APP_FILE_OP_COMPLETE`) に載せる操作種別 (`file_op::*`)。
    fn op_type(&self) -> usize;

    /// ジョブを実行する。
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError>;

    /// 実行レーン。デフォルトは `Exclusive`（直列キュー）。
    ///
    /// ファイル操作はクラウドストレージ等で時間がかかり得るため、現状の実装はすべて
    /// `Exclusive` を採用する。`Concurrent` は読み取り系ジョブ（一覧取得・ツリー展開など）
    /// の追加時に使用する。
    fn lane(&self) -> JobLane {
        JobLane::Exclusive
    }
}

fn unsupported_write_err() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "File system does not support write operations",
    ))
}

fn unsupported_compress_err() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "File system does not support compression operations",
    ))
}

fn unsupported_extract_err() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "File system does not support extraction operations",
    ))
}

pub struct CreateDirJob {
    pub path: PathBuf,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for CreateDirJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_DIR
    }

    fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
        self.fs
            .as_writable()
            .map(|w| w.create_dir(&self.path, self.hwnd).map(|_| ()))
            .unwrap_or_else(|| Err(unsupported_write_err()))
    }
}

pub struct CreateFileJob {
    pub parent_path: PathBuf,
    /// 作成するファイル名。一意名の解決は呼び出し側（presentation）で行い、ここでは
    /// 受け取った名前をそのまま作成する。これにより生成パスが決定的になり、Undo
    /// （生成物の削除）が確実に対象を特定できる（#541）。
    pub name: String,
    pub fs: Arc<dyn FileSystem>,
}

impl FileJob for CreateFileJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_FILE
    }

    fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
        if let Some(w) = self.fs.as_writable() {
            w.create_file(&self.parent_path, &self.name).map(|_| ())
        } else {
            Err(unsupported_write_err())
        }
    }
}

pub struct RenameJob {
    pub target: PathBuf,
    pub new_name: String,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for RenameJob {
    fn op_type(&self) -> usize {
        file_op::RENAME
    }

    fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
        self.fs
            .as_writable()
            .map(|w| w.rename(&self.target, &self.new_name, self.hwnd))
            .unwrap_or_else(|| Err(unsupported_write_err()))
    }
}

pub struct ChangeAttributesJob {
    pub target: PathBuf,
    pub attributes: u32,
    pub fs: Arc<dyn FileSystem>,
}

impl FileJob for ChangeAttributesJob {
    fn op_type(&self) -> usize {
        file_op::CHANGE_ATTRIBUTES
    }

    fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
        self.fs
            .as_writable()
            .map(|w| w.set_attributes(&self.target, self.attributes))
            .unwrap_or_else(|| Err(unsupported_write_err()))
    }
}

pub struct DeleteJob {
    pub paths: Vec<PathBuf>,
    /// `paths` と同順の表示名。進捗ダイアログ用（#467）。
    pub names: Vec<String>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for DeleteJob {
    fn op_type(&self) -> usize {
        file_op::DELETE_ITEMS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // ごみ箱内の新パスを捕捉できる FS（ローカル）は tracked 経由で削除し、Undo 基盤（#563）
        // 向けに `(元パス, ごみ箱内パス)` を `transfer_undo` へ載せる。全件捕捉できたときのみ可逆。
        if let Some(tracked) = self.fs.as_native_tracked_delete() {
            let trashed = tracked.delete_items_tracked(
                &self.paths,
                Some(&self.names),
                self.hwnd,
                Some(ctx.progress),
                Some(ctx.cancellation_token),
            )?;
            let clean = trashed.len() == self.paths.len();
            let items = trashed.into_iter().map(|t| (t.src, t.trash)).collect();
            *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
                items,
                clean,
                // delete ジョブに上書き退避は無い（#543）。
                overwrite_backups: Vec::new(),
                overwrite_recoverable: false,
                // delete は上書き・move 出所残存いずれも無い（#544）。
                overwrote: false,
                move_source_retained: false,
            });
            return Ok(());
        }
        // 捕捉非対応の FS（クラウド等）は従来削除（Undo 対象外）。
        self.fs
            .as_writable()
            .map(|w| {
                w.delete_items(
                    &self.paths,
                    Some(&self.names),
                    self.hwnd,
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                )
            })
            .unwrap_or_else(|| Err(unsupported_write_err()))
    }
}

/// ごみ箱に送られた項目を元のパスへ復元するジョブ（Delete の Undo 逆操作。#541）。
///
/// 復元は `ShellActionFileSystem::restore_items`（IContextMenu 経由）で行うため、
/// ごみ箱を持つローカル FS でのみ機能する。能力が無い FS では未対応エラーを返す。
pub struct RestoreItemsJob {
    pub paths: Vec<PathBuf>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for RestoreItemsJob {
    fn op_type(&self) -> usize {
        file_op::RESTORE_ITEMS
    }

    fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
        self.fs
            .as_shell_actionable()
            .map(|s| s.restore_items(&self.paths, self.hwnd))
            .unwrap_or_else(|| Err(unsupported_write_err()))
    }
}

/// 上書きを伴った copy/move の Undo（#543）。コピー/移動物を除去してから、上書きで退避した
/// 旧宛先をごみ箱から元の場所へ復元する 2 段階を 1 ジョブで原子的（順序保証）に行う。
/// Phase 1 はローカル同一 FS（`dest_fs` がごみ箱能力 `as_shell_actionable` を持つ）専用。
pub struct UndoOverwriteTransferJob {
    /// true なら除去は move（`dests` を `src_parent` へ戻す）、false なら delete（ごみ箱送り）。
    pub is_move: bool,
    pub dests: Vec<PathBuf>,
    pub names: Vec<String>,
    /// move の戻し先ディレクトリ（`is_move` のときのみ使用）。
    pub src_parent: PathBuf,
    pub dest_fs: Arc<dyn FileSystem>,
    /// 退避した旧宛先のごみ箱内パス。除去後に元の場所（dest）へ復元する。
    pub trashes: Vec<PathBuf>,
    pub hwnd: Option<isize>,
}

impl FileJob for UndoOverwriteTransferJob {
    fn op_type(&self) -> usize {
        if self.is_move {
            file_op::MOVE_ITEMS
        } else {
            file_op::COPY_ITEMS
        }
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let w = self
            .dest_fs
            .as_writable()
            .ok_or_else(unsupported_write_err)?;
        // 1. コピー/移動物を除去する（move は src_parent へ戻し、copy は dest をごみ箱送り）。
        if self.is_move {
            let mut conflict = ConflictResolver::new(ctx.ui, self.dests.len() > 1);
            w.move_items(
                &self.dests,
                Some(&self.names),
                &self.src_parent,
                self.hwnd,
                &mut conflict,
                Some(ctx.progress),
                Some(ctx.cancellation_token),
            )?;
        } else {
            w.delete_items(
                &self.dests,
                Some(&self.names),
                self.hwnd,
                Some(ctx.progress),
                Some(ctx.cancellation_token),
            )?;
        }
        // 2. 上書きで退避した旧宛先をごみ箱から元の場所（dest）へ復元する（順序: 除去後）。
        if !self.trashes.is_empty() {
            self.dest_fs
                .as_shell_actionable()
                .ok_or_else(unsupported_write_err)?
                .restore_items(&self.trashes, self.hwnd)?;
        }
        Ok(())
    }
}

pub struct CopyJob {
    /// コピー対象。項目ごとに `(パス, 表示名, 出所 FS)` を持ち、複数 FS 跨ぎの選択にも対応する。
    pub items: Vec<TransferItem>,
    pub dest: PathBuf,
    pub dest_fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for CopyJob {
    fn op_type(&self) -> usize {
        file_op::COPY_ITEMS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // ジョブ全体で 1 つの ConflictResolver を共有し、「すべて上書き/スキップ」を全グループへ及ぼす。
        let mut conflict = ConflictResolver::new(ctx.ui, self.items.len() > 1);

        // Undo 基盤（#560）向けに「実際に作られた宛先」を集約する。複数 src_fs グループに
        // またがる場合は同一 FS で完結していないため非可逆扱いにする。
        let mut undo = TransferUndoAccumulator::new();
        let groups = group_by_src_fs(&self.items);
        undo.note_group_count(groups.len());

        // 途中失敗しても完了済みの宛先を Undo 基盤へ運べるよう、結果に関わらず最後に
        // `undo.finish()` を通す（#544）。`?` で早期 return すると finish を飛ばして部分成果を
        // 失うため、可変借用を閉じたクロージャでループを実行し、結果を捕捉してから finish する。
        let result = (|| -> Result<(), AppError> {
            for (src_fs, pairs) in groups {
                let (paths, names): (Vec<PathBuf>, Vec<String>) = pairs.into_iter().unzip();
                if use_native_transfer(src_fs.as_ref(), self.dest_fs.as_ref()) {
                    if let Some(tracked) = src_fs.as_native_tracked_transfer() {
                        // 同一インスタンスのローカル FS: 実宛先と上書き有無を捕捉して Undo 可能にする。
                        let dests = tracked.copy_items_tracked(
                            &paths,
                            Some(&names),
                            &self.dest,
                            self.hwnd,
                            &mut conflict,
                            Some(ctx.progress),
                            Some(ctx.cancellation_token),
                        )?;
                        undo.add_native(&paths, dests);
                    } else {
                        // ネイティブ転送対応だが捕捉非対応（クラウド同一インスタンス）。Undo 対象外。
                        src_fs
                            .as_writable()
                            .map(|w| {
                                w.copy_items(
                                    &paths,
                                    Some(&names),
                                    &self.dest,
                                    self.hwnd,
                                    &mut conflict,
                                    Some(ctx.progress),
                                    Some(ctx.cancellation_token),
                                )
                            })
                            .unwrap_or_else(|| Err(unsupported_write_err()))?;
                        undo.mark_unclean();
                    }
                } else {
                    // 異なる FS 間、またはネイティブ転送非対応の同一 FS はストリーミングでコピー。
                    // 名前は cross_fs 側が FileItem から取得するため不要。
                    let (outcomes, res) = cross_fs_copy_items(
                        paths,
                        src_fs,
                        self.dest.clone(),
                        self.dest_fs.clone(),
                        ctx.progress,
                        Some(ctx.cancellation_token),
                        &mut conflict,
                    );
                    undo.add_streaming(&outcomes);
                    res?;
                }
            }
            Ok(())
        })();

        undo.finish(&conflict, ctx);
        result
    }
}

pub struct MoveJob {
    /// 移動対象。項目ごとに `(パス, 表示名, 出所 FS)` を持ち、複数 FS 跨ぎの選択にも対応する。
    pub items: Vec<TransferItem>,
    pub dest: PathBuf,
    pub dest_fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for MoveJob {
    fn op_type(&self) -> usize {
        file_op::MOVE_ITEMS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // ジョブ全体で 1 つの ConflictResolver を共有する（Copy と同様）。
        let mut conflict = ConflictResolver::new(ctx.ui, self.items.len() > 1);

        // Undo 基盤（#560）向けに「実際に作られた宛先」を集約する（Copy と同様）。
        let mut undo = TransferUndoAccumulator::new();
        let groups = group_by_src_fs(&self.items);
        undo.note_group_count(groups.len());

        // Copy と同様、途中失敗しても完了済みの宛先を Undo 基盤へ運べるよう、結果に関わらず
        // 最後に `undo.finish()` を通す（#544）。可変借用を閉じたクロージャでループを実行する。
        let result = (|| -> Result<(), AppError> {
            for (src_fs, pairs) in groups {
                if use_native_transfer(src_fs.as_ref(), self.dest_fs.as_ref()) {
                    let (paths, names): (Vec<PathBuf>, Vec<String>) = pairs.into_iter().unzip();
                    if let Some(tracked) = src_fs.as_native_tracked_transfer() {
                        // 同一インスタンスのローカル FS: 実宛先と上書き有無を捕捉して Undo 可能にする。
                        let dests = tracked.move_items_tracked(
                            &paths,
                            Some(&names),
                            &self.dest,
                            self.hwnd,
                            &mut conflict,
                            Some(ctx.progress),
                            Some(ctx.cancellation_token),
                        )?;
                        undo.add_native(&paths, dests);
                    } else {
                        // ネイティブ転送対応だが捕捉非対応（クラウド同一インスタンス）。Undo 対象外。
                        src_fs
                            .as_writable()
                            .map(|w| {
                                w.move_items(
                                    &paths,
                                    Some(&names),
                                    &self.dest,
                                    self.hwnd,
                                    &mut conflict,
                                    Some(ctx.progress),
                                    Some(ctx.cancellation_token),
                                )
                            })
                            .unwrap_or_else(|| Err(unsupported_write_err()))?;
                        undo.mark_unclean();
                    }
                } else {
                    // 異なる FS 間、またはネイティブ転送非対応の同一 FS は、コピーしてから
                    // 「コピー成功項目のみ」を出所 FS から削除する（部分失敗時に未コピー項目を消さない）。
                    // 後段削除で実名を表示するため、パス→表示名の対応を保持しておく（#467）。
                    let name_by_path: std::collections::HashMap<PathBuf, String> =
                        pairs.iter().cloned().collect();
                    let paths: Vec<PathBuf> = pairs.into_iter().map(|(p, _)| p).collect();
                    let (outcomes, copy_res) = cross_fs_copy_items(
                        paths,
                        src_fs.clone(),
                        self.dest.clone(),
                        self.dest_fs.clone(),
                        ctx.progress,
                        Some(ctx.cancellation_token),
                        &mut conflict,
                    );

                    undo.add_streaming(&outcomes);

                    // 完全コピー（Copied）した項目のみ出所を削除する。CopiedPartial（配下に
                    // スキップが残るディレクトリ）は削除すると未コピー項目を失うため除外する。
                    let copied: Vec<PathBuf> = outcomes
                        .into_iter()
                        .filter_map(|o| match o.kind {
                            ItemOutcomeKind::Copied { .. } => Some(o.src),
                            ItemOutcomeKind::CopiedPartial { .. }
                            | ItemOutcomeKind::Skipped
                            | ItemOutcomeKind::Failed => None,
                        })
                        .collect();

                    let del_res = if copied.is_empty() {
                        Ok(())
                    } else {
                        // 削除する項目に対応する表示名を引く（出所が GD のとき file_id でなく実名を出す）。
                        let copied_names: Vec<String> = copied
                            .iter()
                            .map(|p| {
                                name_by_path
                                    .get(p)
                                    .cloned()
                                    .unwrap_or_else(|| p.to_string_lossy().to_string())
                            })
                            .collect();
                        src_fs
                            .as_writable()
                            .map(|w| {
                                w.delete_items(
                                    &copied,
                                    Some(&copied_names),
                                    self.hwnd,
                                    Some(ctx.progress),
                                    Some(ctx.cancellation_token),
                                )
                            })
                            .unwrap_or_else(|| Err(unsupported_write_err()))
                    };

                    // 出所削除に失敗したら「コピー済みだが出所も残る」中間状態。完了済み項目を
                    // 可逆 Move として記録しないよう印を付ける（#544 Phase 2）。
                    if del_res.is_err() {
                        undo.mark_move_source_retained();
                    }

                    // コピーのエラーを優先して伝播し、コピーが成功なら削除のエラーを伝播する。
                    copy_res.and(del_res)?;
                }
            }
            Ok(())
        })();

        undo.finish(&conflict, ctx);
        result
    }
}

pub struct DuplicateJob {
    pub source: PathBuf,
    pub dest_dir: PathBuf,
    pub new_name: String,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for DuplicateJob {
    fn op_type(&self) -> usize {
        file_op::DUPLICATE_ITEM
    }

    fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
        self.fs
            .as_writable()
            .map(|w| w.duplicate_item(&self.source, &self.dest_dir, &self.new_name, self.hwnd))
            .unwrap_or_else(|| Err(unsupported_write_err()))
    }
}

pub struct CompressJob {
    pub srcs: Vec<PathBuf>,
    pub src_fs: Arc<dyn FileSystem>,
    pub dest: PathBuf,
}

impl FileJob for CompressJob {
    fn op_type(&self) -> usize {
        file_op::COMPRESS_ITEMS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        self.src_fs
            .as_compressible()
            .map(|c| {
                c.compress_items(
                    &self.srcs,
                    &self.dest,
                    None,
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                )
            })
            .unwrap_or_else(|| Err(unsupported_compress_err()))
    }
}

pub struct ExtractJob {
    pub src: PathBuf,
    pub src_fs: Arc<dyn FileSystem>,
    pub dest: PathBuf,
}

impl FileJob for ExtractJob {
    fn op_type(&self) -> usize {
        file_op::EXTRACT_ITEMS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        self.src_fs
            .as_compressible()
            .map(|c| {
                c.extract_items(
                    &self.src,
                    &self.dest,
                    None,
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                )
            })
            .unwrap_or_else(|| Err(unsupported_extract_err()))
    }
}

pub struct UpdateTimestampsJob {
    pub path: PathBuf,
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for UpdateTimestampsJob {
    fn op_type(&self) -> usize {
        file_op::UPDATE_TIMESTAMPS
    }

    fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
        self.fs
            .as_writable()
            .map(|w| {
                w.update_timestamps(
                    &self.path,
                    self.created,
                    self.modified,
                    self.accessed,
                    self.hwnd,
                )
            })
            .unwrap_or_else(|| Err(unsupported_write_err()))
    }
}

// ─── RoleResolveJob (Concurrent レーン) ───────────────────────────────────
// ListView / TreeView の可視範囲ロール（アイコン等）を非同期に解決する。
// 結果は専用の `RoleResolvedNotifier` 経由でカスタムウィンドウメッセージとして UI へ送る。

use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, ViewId};

/// 可視範囲ロール解決ジョブ。Concurrent レーンで `thread::spawn` 実行される。
///
/// `resolver` でロール値を解決し、`role_notifier` 経由で UI スレッドへ結果を渡す。
pub struct RoleResolveJob {
    pub view_id: ViewId,
    pub item: RoleItem,
    pub kind: RoleKind,
    pub resolver: Arc<dyn RoleResolver>,
    pub role_notifier: Arc<dyn super::RoleResolvedNotifier>,
}

impl FileJob for RoleResolveJob {
    fn op_type(&self) -> usize {
        file_op::ROLE_RESOLVE
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 実行直前にキャンセル確認。スクロールで範囲外に出た要求を中断するため。
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        if let Ok(value) = self.resolver.resolve(&self.item, self.kind) {
            // 解決後の二度目のキャンセル確認。長時間処理（PIDL 解決等）の後に
            // スクロールで範囲外になった結果を捨てる。
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                return Ok(());
            }
            self.role_notifier
                .notify_role_resolved(super::RoleResolvedPayload {
                    view_id: self.view_id,
                    index: self.item.index,
                    kind: self.kind,
                    value,
                });
        }
        Ok(())
    }
}

// ─── ListDirectoryJob (Concurrent レーン) ─────────────────────────────────
// list view のディレクトリ列挙を JobManager の Concurrent レーンで実行する。
// 結果データ (Vec<FileItem>) は execute の戻り値では運べないため、専用の
// `ListDirectoryNotifier` 経由でカスタムウィンドウメッセージとして UI へ送る。

use crate::application::navigator::Navigator;

/// list view のディレクトリ列挙ジョブ。Concurrent レーンで `thread::spawn` 実行される。
pub struct ListDirectoryJob {
    pub req: crate::application::navigator::NavigationRequest,
    pub pane_index: usize,
    pub list_notifier: Arc<dyn super::ListDirectoryNotifier>,
}

impl FileJob for ListDirectoryJob {
    fn op_type(&self) -> usize {
        file_op::LIST_DIR
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 実行直前にキャンセルトークンを確認しつつ、スキャン自体にもトークンを渡して
        // バッチ境界での中途キャンセルを効かせる（巨大ディレクトリのスキャンが
        // ナビ切替後に数百件以内で停止する）。完了後の load は、列挙完了後に
        // 古いナビゲーション要求として捨てるケースを拾う。
        let cancelled_before = ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed);
        let result = if cancelled_before {
            Err(AppError::OperationCancelled)
        } else {
            // 各バッチ到着ごとに WM_APP_LIST_DIR_PARTIAL を UI へ送り、巨大ディレクトリでも
            // 全件スキャン完了を待たずに行を逐次表示する (#533)。確定は notify_list_complete。
            let on_batch =
                |items: Vec<FileItem>, nav: Option<crate::application::navigator::NavCommit>| {
                    self.list_notifier
                        .notify_list_partial(super::ListDirPartial {
                            job_id: ctx.job_id,
                            pane_index: self.pane_index,
                            items,
                            nav,
                        });
                };
            match Navigator::list_for_request(
                &self.req,
                Some(ctx.cancellation_token),
                Some(&on_batch),
            ) {
                Ok(prep) => {
                    if ctx
                        .cancellation_token
                        .load(std::sync::atomic::Ordering::Relaxed)
                    {
                        Err(AppError::OperationCancelled)
                    } else {
                        Ok(prep)
                    }
                }
                Err(e) => Err(e),
            }
        };

        // 完了通知は成功・失敗・キャンセルのいずれでも必ず 1 回送る。受信側 (UI スレッド) で
        // `Box::from_raw` による回収・JobId 一致タブ照合・stale 破棄を行う。
        self.list_notifier
            .notify_list_complete(super::ListDirCompletion {
                job_id: ctx.job_id,
                pane_index: self.pane_index,
                path: self.req.path.clone(),
                result,
            });

        // `run_job` の汎用 `notify_complete` は UI 側で `op_type == LIST_DIR` を早期 return
        // するため、ここでは常に `Ok(())` を返して JobStatus::Succeeded として扱ってよい。
        Ok(())
    }
}

// ─── TreeExpansionJob (Concurrent レーン) ────────────────────────────────
// tree view の子要素展開を JobManager の Concurrent レーンで実行する。
// 結果データ (Vec<FileItem>) は execute の戻り値では運べないため、専用の
// `TreeExpansionNotifier` 経由でカスタムウィンドウメッセージとして UI へ送る。
//
// `producer` をクロージャとして受け取ることで、標準的なディレクトリ列挙
// (fs.list_directory + filter + sort) と、OneDrive ルート等のカスタム展開
// (OAuth API + ラベル動的構築) の両方を同じジョブ型で扱える。

use crate::domain::file_system::FileItem;

/// tree view 子要素展開ジョブが Concurrent ワーカースレッドで呼び出すクロージャ型。
///
/// 引数の `&AtomicBool` はキャンセルトークン。長時間処理の途中で
/// `load(Relaxed)` を覗いて早期中断できる（現状の呼び出し元では未使用、
/// `execute` 側で前後チェックのみ行う）。
pub type TreeExpansionProducer =
    Box<dyn FnOnce(&std::sync::atomic::AtomicBool) -> Result<Vec<FileItem>, AppError> + Send>;

/// tree view の子要素展開ジョブ。Concurrent レーンで `thread::spawn` 実行される。
pub struct TreeExpansionJob {
    pub h_item: isize,
    // `&self` でしか呼べない `execute` の中で FnOnce を消費するため、Mutex+Option で take する。
    producer: std::sync::Mutex<Option<TreeExpansionProducer>>,
    pub tree_notifier: Arc<dyn super::TreeExpansionNotifier>,
}

impl TreeExpansionJob {
    /// 標準的なディレクトリ展開: `fs.list_directory()` → `is_dir()` フィルタ → 名前順ソート。
    pub fn new_for_directory(
        fs: Arc<dyn FileSystem>,
        path: PathBuf,
        h_item: isize,
        tree_notifier: Arc<dyn super::TreeExpansionNotifier>,
    ) -> Self {
        Self::new_custom(
            h_item,
            Box::new(move |_token| {
                let items = crate::domain::file_system::collect_directory(fs.as_ref(), &path)?;
                let mut dirs: Vec<FileItem> =
                    items.into_iter().filter(|i| i.file_type.is_dir()).collect();
                dirs.sort_by(|a, b| a.name.cmp(&b.name));
                Ok(dirs)
            }),
            tree_notifier,
        )
    }

    /// カスタム展開: `producer` クロージャが任意ロジックで `Vec<FileItem>` を組み立てる。
    /// OneDrive ルート展開（OAuth API + ラベル動的構築）等で使用する。
    pub fn new_custom(
        h_item: isize,
        producer: TreeExpansionProducer,
        tree_notifier: Arc<dyn super::TreeExpansionNotifier>,
    ) -> Self {
        Self {
            h_item,
            producer: std::sync::Mutex::new(Some(producer)),
            tree_notifier,
        }
    }
}

impl FileJob for TreeExpansionJob {
    fn op_type(&self) -> usize {
        file_op::TREE_EXPAND
    }

    /// 進捗ダイアログを伴わない読み取り系ジョブなので Concurrent レーンで実行する。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 実行直前/直後にキャンセルトークンを確認する。producer 内のロジックは同期 API なので
        // 途中での中断はできないが、(1) spawn 直後の早期キャンセルと (2) 長時間 I/O 完了後に
        // 折りたたみ等で古い展開要求として捨てる、の 2 ケースを拾える。
        let cancelled_before = ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed);
        let result: Result<Vec<FileItem>, AppError> = if cancelled_before {
            Err(AppError::OperationCancelled)
        } else {
            let producer = self.producer.lock().ok().and_then(|mut g| g.take());
            match producer {
                Some(p) => match p(ctx.cancellation_token) {
                    Ok(items) => {
                        if ctx
                            .cancellation_token
                            .load(std::sync::atomic::Ordering::Relaxed)
                        {
                            Err(AppError::OperationCancelled)
                        } else {
                            Ok(items)
                        }
                    }
                    Err(e) => Err(e),
                },
                None => Err(AppError::Io(std::io::Error::other(
                    "TreeExpansionJob producer already consumed",
                ))),
            }
        };

        // 完了通知は成功・失敗・キャンセルのいずれでも必ず 1 回送る。受信側 (UI スレッド) で
        // `Box::from_raw` による回収・`completion.job_id == in_flight_expansions[h_item]` の
        // 照合・不一致時の payload 破棄を行う。
        self.tree_notifier
            .notify_tree_expansion_complete(super::TreeExpansionCompletion {
                job_id: ctx.job_id,
                h_item: self.h_item,
                result,
            });

        // `run_job` の汎用 `notify_complete` は UI 側で `op_type == TREE_EXPAND` を早期 return
        // するため、ここでは常に `Ok(())` を返して JobStatus::Succeeded として扱ってよい。
        Ok(())
    }
}
