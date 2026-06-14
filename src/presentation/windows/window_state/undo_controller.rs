//! Undo/Redo コマンドスタック基盤（Issue #541 / T5-1）。
//!
//! 設計方針: **すべてのファイル操作を統一履歴 (`undo_stack`) に記録**し、そのうち
//! **逆操作が定義済みのエントリだけ Undo 可能**とする。これにより、今後 reverse 実装を
//! 増やすだけで Undo 可能範囲を拡張でき、スタック構造を作り直す必要がない。
//!
//! Phase 1 では Rename / Create(dir/file/duplicate) / Delete のみ reverse を実装する。
//! Copy/Move/Compress/Extract/属性/timestamp は記録のみ（`OperationRecord::Opaque`）で
//! `undo_action()` が `None` を返すため、現状は Undo 対象にならない（データを壊さない）。
//!
//! クラウド FS は本 Issue ではスコープ外のため、可逆性をごみ箱能力
//! (`ShellActionFileSystem`) の有無で判定し、ローカル FS のみ Undo 可能にする。

use super::WindowState;
use super::pane_controller::PaneController;
use crate::application::job_manager::{JobId, JobManager, TransferUndoInfo};
use crate::domain::FileSystem;
use crate::domain::file_system::is_same_filesystem;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::constants::file_op;
use crate::presentation::windows::window_state::FocusedPane;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

/// `Create` レコードが「どの前向き操作で生成されたか」を保持し、Redo（再適用）に使う。
/// Undo（取り消し）はいずれも `created` の削除（ごみ箱送り）で共通。
#[derive(Clone)]
pub enum CreateKind {
    /// `create_dir(created)` で再生成。
    Dir,
    /// `create_file(parent, name)` で再生成。
    File { parent: PathBuf },
    /// `duplicate_item(source, dest_dir, name)` で再生成。
    Duplicate { source: PathBuf, dest_dir: PathBuf },
}

/// すべてのファイル操作を記録する統一履歴レコード。
///
/// `undo_action`/`redo_action` 相当の逆操作・再適用は [`UndoController`] が種別ごとに
/// JobManager へ投入する。`is_undoable` が `false` のレコードは記録されるだけで Undo されない。
#[derive(Clone)]
pub enum OperationRecord {
    /// リネーム。Undo = `new_path` を `old_name` へ戻す。Redo = `old_path` を `new_name` へ。
    Rename {
        fs: Arc<dyn FileSystem>,
        old_path: PathBuf,
        old_name: String,
        new_path: PathBuf,
        new_name: String,
    },
    /// 生成（create_dir / create_file / duplicate）。Undo = `created` を削除（ごみ箱）。
    /// Redo = `kind` に応じて元の前向き操作を再実行する。
    Create {
        fs: Arc<dyn FileSystem>,
        created: PathBuf,
        name: String,
        kind: CreateKind,
    },
    /// 削除（ごみ箱送り）。Undo = `trash_paths`（ごみ箱内パス）へ `restore_items` で復元。
    /// Redo = 元 `paths` を再度ごみ箱送り。`trash_paths` は削除時に捕捉したごみ箱内シェルパスで、
    /// 空（捕捉漏れ／恒久削除／クラウド）のときは Undo 不可（記録のみ。#563）。
    Delete {
        fs: Arc<dyn FileSystem>,
        paths: Vec<PathBuf>,
        names: Vec<String>,
        trash_paths: Vec<PathBuf>,
    },
    /// 同一 FS・上書きなしのコピー（#560）。`items` はトップレベルの `(src, dest)` 対。
    /// Undo = 生成した `dest` 群をごみ箱送り。Redo = `src` 群を `dest_dir` へ再コピー。
    Copy {
        src_fs: Arc<dyn FileSystem>,
        dest_fs: Arc<dyn FileSystem>,
        dest_dir: PathBuf,
        items: Vec<(PathBuf, PathBuf)>,
        /// 上書きで退避した旧宛先の `(dest, ごみ箱内パス)`（#543）。Undo で dest 除去後に復元する。
        /// 空なら上書きなし（従来の #560 経路）。
        overwrite_backups: Vec<(PathBuf, PathBuf)>,
    },
    /// 上書きなしの移動。`src_parent` は出所ディレクトリ（投入時に捕捉した Undo の戻し先）。
    /// Undo = `dest` 群を `src_parent` へ move（元の場所へ戻す）。Redo = `src` 群を `dest_dir` へ。
    /// 同一 FS（ローカル, #560）と FS 跨ぎ（ローカル⇔クラウド双方向／別アカウント間, #542）の双方を
    /// 表す。`request_move_items` が `is_same_filesystem` でネイティブ／戻し転送を自動選択する。
    Move {
        src_fs: Arc<dyn FileSystem>,
        dest_fs: Arc<dyn FileSystem>,
        dest_dir: PathBuf,
        items: Vec<(PathBuf, PathBuf)>,
        src_parent: PathBuf,
        /// 上書きで退避した旧宛先の `(dest, ごみ箱内パス)`（#543）。Undo で dest を src_parent へ
        /// 戻した後に復元する。空なら上書きなし（従来の #560/#542 経路）。
        overwrite_backups: Vec<(PathBuf, PathBuf)>,
    },
    /// 記録のみ（現状 Undo 不可）。種別は `op_type` で保持し将来の reverse 実装で拡張する。
    Opaque { op_type: usize },
}

impl OperationRecord {
    /// このレコードが現在 Undo 可能か。
    ///
    /// Phase 1 では安全側に倒し、操作対象 FS がごみ箱（`ShellActionFileSystem`）を
    /// 持つ＝ローカル FS の場合のみ可逆とする。これにより Undo の削除（create/duplicate の
    /// 逆操作）が常にごみ箱送りになり、クラウド FS の永続削除を Undo 経由で引き起こさない。
    pub fn is_undoable(&self) -> bool {
        match self {
            OperationRecord::Rename { fs, .. } | OperationRecord::Create { fs, .. } => {
                fs.as_shell_actionable().is_some()
            }
            // Delete の Undo（ごみ箱からの復元）は、削除時に捕捉したごみ箱内パス（`trash_paths`）
            // へ `restore_items`（undelete verb）を実行する（#563）。捕捉できた（＝ごみ箱送りに
            // 成功した）かつ復元能力を持つローカル FS のときのみ可逆。捕捉漏れ／恒久削除／クラウドは
            // `trash_paths` が空になり Undo 不可（記録のみ・厳密逆順は維持）。
            OperationRecord::Delete {
                fs, trash_paths, ..
            } => !trash_paths.is_empty() && fs.as_shell_actionable().is_some(),
            // Copy/Move は可逆条件を満たしたときのみ構築されるため常に Undo 可能（#560）。
            OperationRecord::Copy { .. } | OperationRecord::Move { .. } => true,
            OperationRecord::Opaque { .. } => false,
        }
    }
}

/// copy/move 投入時に保持し、完了通知の `TransferUndoInfo`（実宛先）と突き合わせて
/// Copy/Move レコードを確定するための文脈（#560）。
pub struct PendingTransfer {
    pub is_move: bool,
    pub src_fs: Arc<dyn FileSystem>,
    pub dest_fs: Arc<dyn FileSystem>,
    pub dest_dir: PathBuf,
    /// コピー元ディレクトリ（FS 境界形）。move の Undo の戻し先に使う（#542）。投入時の
    /// アクティブペインの現在パスを捕捉したもの。`src.parent()` 由来だと ID ベース FS（GD,
    /// `gdrive://{id}`）で親フォルダを導けず cloud→local の復元が壊れるため、実ディレクトリを保持する。
    pub src_dir: PathBuf,
}

/// delete 投入時に保持し、完了通知の `TransferUndoInfo`（捕捉したごみ箱内パス）と突き合わせて
/// Delete レコードを確定するための文脈（#563）。元 `paths`/`names` は Redo の再削除・進捗表示に使う。
pub struct PendingDelete {
    pub fs: Arc<dyn FileSystem>,
    pub paths: Vec<PathBuf>,
    pub names: Vec<String>,
}

/// `PendingDelete` と完了時の `TransferUndoInfo` から Delete レコードを確定する（#563）。
///
/// 削除時に全トップレベル項目のごみ箱内パスを捕捉でき（`clean`）、復元能力を持つローカル FS の
/// ときのみ可逆な `trash_paths` を載せる。捕捉漏れ／恒久削除／クラウドは `trash_paths` を空にし、
/// 記録のみ・Undo 不可とする（厳密逆順は維持）。WindowState を介さない純粋ロジック。
fn build_delete_record(pd: PendingDelete, undo_info: Option<TransferUndoInfo>) -> OperationRecord {
    let trash_paths = match undo_info {
        Some(info) if info.clean && pd.fs.as_shell_actionable().is_some() => {
            info.items.into_iter().map(|(_, trash)| trash).collect()
        }
        _ => Vec::new(),
    };
    OperationRecord::Delete {
        fs: pd.fs,
        paths: pd.paths,
        names: pd.names,
        trash_paths,
    }
}

/// Redo（再適用）成功後にスタックへ戻すレコードを、再実行で捕捉した `undo_info` で更新する（#563）。
///
/// Delete の Redo（再削除）はごみ箱内に**新しい `$R` パス**を作るため、元レコードの古い
/// `trash_paths` のままだと次の Undo が存在しないパスを復元しようとして失敗する。再削除で捕捉した
/// ごみ箱内パスから `trash_paths` を作り直す。Delete 以外は宛先が変わらない（または Redo が
/// ロッシーな既存制約のまま）ため、そのまま返す。WindowState を介さない純粋ロジック。
fn rebuild_redo_record(
    record: OperationRecord,
    undo_info: Option<TransferUndoInfo>,
) -> OperationRecord {
    match record {
        OperationRecord::Delete {
            fs, paths, names, ..
        } => build_delete_record(PendingDelete { fs, paths, names }, undo_info),
        // 上書きを伴った Copy/Move の Redo（再コピー/再移動）は旧宛先を新しいごみ箱位置へ退避し
        // 直すため、元の `overwrite_backups` のままだと次の Undo が存在しないパスを復元しようとして
        // 失敗する。再実行で捕捉した `undo_info.overwrite_backups` に作り直す（#543, #563 と同型）。
        OperationRecord::Copy {
            src_fs,
            dest_fs,
            dest_dir,
            items,
            overwrite_backups,
        } => OperationRecord::Copy {
            src_fs,
            dest_fs,
            dest_dir,
            items,
            overwrite_backups: refreshed_backups(overwrite_backups, undo_info),
        },
        OperationRecord::Move {
            src_fs,
            dest_fs,
            dest_dir,
            items,
            src_parent,
            overwrite_backups,
        } => OperationRecord::Move {
            src_fs,
            dest_fs,
            dest_dir,
            items,
            src_parent,
            overwrite_backups: refreshed_backups(overwrite_backups, undo_info),
        },
        other => other,
    }
}

/// Redo（再コピー/再移動）後に `overwrite_backups` を更新する（#543）。元々上書きなし（空）の
/// レコードはそのまま空を保つ（Redo も上書きしない想定）。上書きありなら再実行で捕捉した
/// `undo_info.overwrite_backups`（新しいごみ箱位置）へ作り直す。
fn refreshed_backups(
    old: Vec<(PathBuf, PathBuf)>,
    undo_info: Option<TransferUndoInfo>,
) -> Vec<(PathBuf, PathBuf)> {
    if old.is_empty() {
        return old;
    }
    undo_info.map(|i| i.overwrite_backups).unwrap_or_default()
}

/// `paths` の各要素の表示名（`file_name`）を返す。Copy/Move の Undo は常にローカル FS が
/// 対象（`as_shell_actionable` 必須）のため、`file_name` が実名になる。
fn file_names(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        })
        .collect()
}

/// 上書き退避 `(dest, ごみ箱内パス)` 群から、復元に渡すごみ箱内パスだけを取り出す（#543）。
fn backup_trashes(backups: &[(PathBuf, PathBuf)]) -> Vec<PathBuf> {
    backups.iter().map(|(_, trash)| trash.clone()).collect()
}

/// move の Undo の戻し先となる「コピー元ディレクトリ」を FS 境界形で決める（#542）。
///
/// 選択経路でコピー元の親が異なる:
/// - **ListView**: 選択項目は現在ディレクトリの子なので、戻し先は現在ディレクトリ自身。
/// - **TreeView**: 選択ノード自体が move 対象なので、戻し先はその親。ツリー選択時はリストが
///   ノード自身へナビゲートしており `current_path` がノードと一致しうるため、ノードの
///   `VirtualPath::parent()` から親を導く（GD の segments も正しく辿れる）。親が取れない
///   （ルート選択等）場合は現在ディレクトリにフォールバックする。
///
/// `to_path_buf()` が FS 境界形（GD は実フォルダ ID、SharePoint は正規 URL、ローカルは実パス）を返す。
pub(crate) fn source_parent_dir(
    focused: FocusedPane,
    current_path: &VirtualPath,
    tree_selected: Option<&VirtualPath>,
) -> PathBuf {
    match focused {
        FocusedPane::TreeView => tree_selected
            .and_then(|vp| vp.parent())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| current_path.to_path_buf()),
        FocusedPane::ListView => current_path.to_path_buf(),
    }
}

/// `PendingTransfer` と完了時の `TransferUndoInfo` から Copy/Move レコードを確定する（#560）。
///
/// 可逆条件を満たさない場合は記録のみの `Opaque` を返す。move は同一 FS（ごみ箱能力あり,
/// #560）と FS 跨ぎ（戻し転送で取り消し, #542）の双方が可逆で、戻し先には投入時に捕捉した
/// `src_dir` を使う。copy は同一 FS かつごみ箱能力ありのみ可逆。WindowState を介さない純粋ロジック。
fn build_transfer_record(
    pt: PendingTransfer,
    undo_info: Option<TransferUndoInfo>,
) -> OperationRecord {
    let opaque = OperationRecord::Opaque {
        op_type: if pt.is_move {
            file_op::MOVE_ITEMS
        } else {
            file_op::COPY_ITEMS
        },
    };

    let Some(info) = undo_info else {
        return opaque;
    };
    // 完全コピー＆上書きゼロ（clean）か、上書きが全件退避済みで可逆（overwrite_recoverable,
    // #543）のいずれかで、かつ宛先が判明していること。部分失敗・捕捉漏れ等は記録のみ。
    if (!info.clean && !info.overwrite_recoverable) || info.items.is_empty() {
        return opaque;
    }

    let items = info.items;
    let overwrite_backups = info.overwrite_backups;
    let same_fs = is_same_filesystem(pt.src_fs.as_ref(), pt.dest_fs.as_ref());
    if pt.is_move {
        // 同一 FS（#560）はごみ箱能力（ローカル）を要件とする。FS跨ぎ（#542）は逆 move が
        // 「戻し転送 → 戻せた項目のみ削除」の cross_fs 経路（`request_move_items` が自動選択）を
        // 通り、ごみ箱能力に依存せず双方向（local⇔cloud）で安全に取り消せるため許可する。
        // 別アカウント間も `is_same_filesystem == false` で同経路を通る。
        if same_fs && pt.dest_fs.as_shell_actionable().is_none() {
            return opaque;
        }
        OperationRecord::Move {
            src_fs: pt.src_fs,
            dest_fs: pt.dest_fs,
            dest_dir: pt.dest_dir,
            items,
            // 戻し先は投入時に捕捉した実ディレクトリ。ID ベース FS（GD）でも親フォルダを
            // 正しく指すため、cloud→local 方向の Undo でも元の場所へ復元できる（#542）。
            src_parent: pt.src_dir,
            overwrite_backups,
        }
    } else {
        // copy の Undo は生成した dest をごみ箱送りするため、同一 FS かつごみ箱能力
        // （ローカル）が必須。FS跨ぎ copy の Undo（クラウドからの恒久削除）はスコープ外。
        if !same_fs || pt.dest_fs.as_shell_actionable().is_none() {
            return opaque;
        }
        OperationRecord::Copy {
            src_fs: pt.src_fs,
            dest_fs: pt.dest_fs,
            dest_dir: pt.dest_dir,
            items,
            overwrite_backups,
        }
    }
}

/// 途中失敗した copy/move（#544）の「完了済みの可逆な部分集合」から手動 Undo 用の
/// Copy/Move レコードを組む。`build_transfer_record` と異なり `clean` を要求しない（失敗時は
/// 常に非 clean だが、`info.items` は完全コピー済みのトップレベル項目のみを含むため）。
///
/// Explorer 準拠で部分結果は保持し、取り消したいユーザーが Ctrl+Z で消せるようにするのが目的。
/// 安全のため上書きを伴った操作（`overwrote`）は対象外とする（上書きで消えた旧ファイルの復元は
/// Phase 2）。可逆条件（copy=同一 FS＋ごみ箱能力／move=同一 FS はごみ箱能力／FS 跨ぎは戻し転送で
/// 可）を満たさない、または完了済み項目が無いときは `None`（記録せず古い Undo を塞がない）。
/// WindowState を介さない純粋ロジック。
fn build_partial_transfer_record(
    pt: PendingTransfer,
    undo_info: Option<TransferUndoInfo>,
) -> Option<OperationRecord> {
    let info = undo_info?;
    if info.items.is_empty() || info.overwrote {
        return None;
    }
    // overwrote == false のため backups は空。形を揃えて引き継ぐ。
    let overwrite_backups = info.overwrite_backups;
    let items = info.items;
    let same_fs = is_same_filesystem(pt.src_fs.as_ref(), pt.dest_fs.as_ref());
    if pt.is_move {
        // 出所削除に失敗した move は「コピー済みだが出所も残る」中間状態。dest を出所へ戻す
        // Undo が現存する出所と衝突するため記録しない（#544 Phase 2, 中間状態を放置せず安全停止）。
        if info.move_source_retained {
            return None;
        }
        // 同一 FS の戻し move はごみ箱能力を要さないが、`build_transfer_record` と整合させ
        // 同一 FS かつごみ箱能力なし（クラウド同士）は対象外にする。FS 跨ぎは #542 経路で可。
        if same_fs && pt.dest_fs.as_shell_actionable().is_none() {
            return None;
        }
        Some(OperationRecord::Move {
            src_fs: pt.src_fs,
            dest_fs: pt.dest_fs,
            dest_dir: pt.dest_dir,
            items,
            src_parent: pt.src_dir,
            overwrite_backups,
        })
    } else {
        // copy の Undo は生成 dest をごみ箱送りするため同一 FS かつごみ箱能力が必須。
        if !same_fs || pt.dest_fs.as_shell_actionable().is_none() {
            return None;
        }
        Some(OperationRecord::Copy {
            src_fs: pt.src_fs,
            dest_fs: pt.dest_fs,
            dest_dir: pt.dest_dir,
            items,
            overwrite_backups,
        })
    }
}

/// 投入済みジョブ（`JobId`）が Undo/Redo 履歴のどの遷移に属するかを示す。
/// 完了通知受信時にこの文脈を見てスタック間でレコードを移動する。
pub enum JobHistoryContext {
    /// 通常の前向き操作。成功で `undo_stack` に push し、`redo_stack` をクリアする。
    Forward(OperationRecord),
    /// copy/move の前向き操作（#560）。成功時に完了通知の実宛先（`TransferUndoInfo`）と
    /// 突き合わせて Copy/Move か Opaque を確定し `undo_stack` へ push、`redo_stack` をクリアする。
    ForwardTransfer(PendingTransfer),
    /// delete の前向き操作（#563）。成功時に完了通知のごみ箱内パス（`TransferUndoInfo`）と
    /// 突き合わせて可逆/非可逆の Delete を確定し `undo_stack` へ push、`redo_stack` をクリアする。
    ForwardDelete(PendingDelete),
    /// Undo の逆操作。成功で `redo_stack` へ、失敗で `undo_stack` へ戻す。
    Undo(OperationRecord),
    /// Redo の再適用。成功で `undo_stack` へ、失敗で `redo_stack` へ戻す。
    Redo(OperationRecord),
}

/// Undo/Redo の状態。`UIState` が 1 つ保持する。
#[derive(Default)]
pub struct UndoState {
    pub undo_stack: Vec<OperationRecord>,
    pub redo_stack: Vec<OperationRecord>,
    /// 投入中ジョブの履歴文脈。完了通知で参照して解決する。
    pub pending: HashMap<JobId, JobHistoryContext>,
}

impl UndoState {
    /// 完了したジョブの履歴文脈を解決し、成否に応じてスタック間でレコードを移動する。
    /// 当該ジョブが履歴に関与していれば（pending を消費したら）`true` を返す。無関係なら
    /// `false`（呼び出し側が非可逆操作の記録判断に使う）。WindowState を介さない純粋ロジック。
    pub fn apply_completion(
        &mut self,
        job_id: JobId,
        success: bool,
        undo_info: Option<TransferUndoInfo>,
    ) -> bool {
        let Some(ctx) = self.pending.remove(&job_id) else {
            return false;
        };
        match ctx {
            JobHistoryContext::Forward(record) => {
                if success {
                    self.undo_stack.push(record);
                    // 新規前向き操作で redo 系列は無効化する（標準的な undo セマンティクス）。
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::ForwardTransfer(pt) => {
                if success {
                    // 実宛先から可逆なら Copy/Move、不可逆なら Opaque を積む（厳密逆順を維持）。
                    self.undo_stack.push(build_transfer_record(pt, undo_info));
                    self.redo_stack.clear();
                } else {
                    // 失敗でも実ファイルが部分的に変更されたか（完了済み項目／上書き／move 出所残存）。
                    // 可逆レコードを作れない失敗（cross-FS copy・上書きあり・move_source_retained）でも、
                    // 実変更が残るなら新たな前向き変更として redo 系列を無効化する。これを怠ると直前の
                    // Undo 後にこの失敗を挟んだとき古い Redo が不整合な状態に対して実行可能なまま残る。
                    let mutated = undo_info.as_ref().is_some_and(|i| {
                        !i.items.is_empty() || i.overwrote || i.move_source_retained
                    });
                    if let Some(record) = build_partial_transfer_record(pt, undo_info) {
                        // 完了済みの可逆な部分集合は手動 Undo（Ctrl+Z）で取り消せるよう記録する
                        // （#544, Explorer 準拠: 部分結果は保持し取り消しはユーザー起動）。可逆なレコードが
                        // 得られたときのみ積み、Opaque は積まない（古い Undo を塞がない）。
                        self.undo_stack.push(record);
                        self.redo_stack.clear();
                    } else if mutated {
                        // 可逆レコードは作らないが実変更は残った。履歴の分岐破壊を防ぐため redo のみ無効化。
                        self.redo_stack.clear();
                    }
                }
            }
            JobHistoryContext::ForwardDelete(pd) => {
                if success {
                    // ごみ箱内パスを全件捕捉できたなら可逆な Delete、できなければ非可逆な Delete
                    // （`trash_paths` 空）を積む（厳密逆順を維持）。
                    self.undo_stack.push(build_delete_record(pd, undo_info));
                    self.redo_stack.clear();
                }
            }
            JobHistoryContext::Undo(record) => {
                if success {
                    self.redo_stack.push(record);
                } else {
                    // 逆操作が失敗したらレコードを undo スタックへ戻し、状態整合を保つ。
                    self.undo_stack.push(record);
                }
            }
            JobHistoryContext::Redo(record) => {
                if success {
                    // Delete の Redo（再削除）は新しいごみ箱位置（$R パス）を生むため、元レコードの
                    // 古い `trash_paths` をそのまま戻すと次の Undo が存在しないパスを復元しようとして
                    // 失敗する。再削除で捕捉した `undo_info` から `trash_paths` を更新する（#563）。
                    self.undo_stack.push(rebuild_redo_record(record, undo_info));
                } else {
                    self.redo_stack.push(record);
                }
            }
        }
        true
    }

    /// 非可逆な前向き操作（copy/move/compress/extract/属性/timestamp）を記録のみの
    /// `Opaque` として `undo_stack` に積む。これにより全操作が履歴に乗り、非可逆操作が
    /// 先頭にあるときの Undo は「何もしない」（厳密逆順を維持し、古い操作を飛び越えない）。
    fn record_opaque(&mut self, op_type: usize) {
        self.undo_stack.push(OperationRecord::Opaque { op_type });
        // 新規前向き操作なので redo 系列を無効化する。
        self.redo_stack.clear();
    }
}

/// Undo/Redo のコマンド投入・完了処理を担うコントローラ。
pub struct UndoController;

impl UndoController {
    /// 前向き操作の投入時にレコードを pending 登録する。`with_job_manager_recorded` 経由で
    /// 採番された `JobId` に紐付ける。完了成功で `undo_stack` へ昇格する。
    pub fn register_forward(state: &mut WindowState, job_id: JobId, record: OperationRecord) {
        state
            .ui
            .undo
            .pending
            .insert(job_id, JobHistoryContext::Forward(record));
    }

    /// 完了通知受信時の履歴解決。
    ///
    /// 1. 当該ジョブが前向き/Undo/Redo に関与していればスタック間でレコードを移動する。
    /// 2. 関与せず成功し、かつ変更系の非可逆操作（copy/move/compress/extract/属性/timestamp）
    ///    なら `Opaque` として記録する。これで全操作が履歴に乗り、厳密逆順が保たれる。
    pub fn handle_completion(
        state: &mut WindowState,
        job_id: JobId,
        op_type: usize,
        success: bool,
        undo_info: Option<TransferUndoInfo>,
    ) {
        let consumed = state.ui.undo.apply_completion(job_id, success, undo_info);
        if !consumed && success && Self::is_recordable_mutation(op_type) {
            state.ui.undo.record_opaque(op_type);
        }
    }

    /// copy/move 投入時に `ForwardTransfer` 文脈を pending 登録する（#560）。完了成功で
    /// 実宛先（`TransferUndoInfo`）と突き合わせ、可逆なら Copy/Move として `undo_stack` へ積む。
    pub fn register_forward_transfer(
        state: &mut WindowState,
        job_id: JobId,
        pending: PendingTransfer,
    ) {
        state
            .ui
            .undo
            .pending
            .insert(job_id, JobHistoryContext::ForwardTransfer(pending));
    }

    /// delete 投入時に `ForwardDelete` 文脈を pending 登録する（#563）。完了成功で捕捉した
    /// ごみ箱内パス（`TransferUndoInfo`）と突き合わせ、可逆/非可逆の Delete を `undo_stack` へ積む。
    pub fn register_forward_delete(state: &mut WindowState, job_id: JobId, pending: PendingDelete) {
        state
            .ui
            .undo
            .pending
            .insert(job_id, JobHistoryContext::ForwardDelete(pending));
    }

    /// 履歴に記録すべき非可逆な変更系操作か（可逆系 create/rename/delete/duplicate は
    /// pending 経由で記録されるためここには含めない）。
    fn is_recordable_mutation(op_type: usize) -> bool {
        use crate::presentation::constants::file_op as op;
        matches!(
            op_type,
            op::COPY_ITEMS
                | op::MOVE_ITEMS
                | op::COMPRESS_ITEMS
                | op::EXTRACT_ITEMS
                | op::CHANGE_ATTRIBUTES
                | op::UPDATE_TIMESTAMPS
        )
    }

    /// 直近の可逆操作を取り消す（Ctrl 相当の単一キー `Z`）。
    ///
    /// スタック先頭が非可逆（`is_undoable() == false`）または空の場合は何もしない
    /// （標準的な厳密逆順の undo を保ち、古い操作を飛び越えて取り消さない）。
    pub fn perform_undo(state: &mut WindowState, window: HWND) {
        match state.ui.undo.undo_stack.last() {
            Some(record) if record.is_undoable() => {}
            _ => return,
        }
        let record = state.ui.undo.undo_stack.pop().unwrap();
        Self::submit_reverse(state, window, record);
    }

    /// 直近に取り消した操作を再適用する（単一キー `Y`）。
    pub fn perform_redo(state: &mut WindowState, window: HWND) {
        match state.ui.undo.redo_stack.last() {
            Some(record) if record.is_undoable() => {}
            _ => return,
        }
        let record = state.ui.undo.redo_stack.pop().unwrap();
        Self::submit_forward(state, window, record);
    }

    /// レコードの逆操作を JobManager へ投入し、`Undo` 文脈で pending 登録する。
    fn submit_reverse(state: &mut WindowState, window: HWND, record: OperationRecord) {
        let hwnd = Some(window);
        let job_id = Self::with_jm(state, |jm| match &record {
            OperationRecord::Rename {
                fs,
                old_name,
                new_path,
                ..
            } => jm.request_rename(new_path.clone(), old_name.clone(), fs.clone(), hwnd),
            OperationRecord::Create {
                fs, created, name, ..
            } => {
                jm.request_delete_items(vec![created.clone()], vec![name.clone()], fs.clone(), hwnd)
            }
            // Delete の Undo: 捕捉したごみ箱内パス（trash_paths）へ restore_items（undelete verb）。
            // 元 paths では復元できない（消えている）ため、ごみ箱内シェルパスを使う（#563）。
            OperationRecord::Delete {
                fs, trash_paths, ..
            } => jm.request_restore_items(trash_paths.clone(), fs.clone(), hwnd),
            // Copy の Undo: 生成した dest 群をごみ箱送り。上書きを伴った場合（overwrite_backups
            // あり）は、ごみ箱送り後に退避した旧宛先を復元する複合ジョブを使う（#543）。
            OperationRecord::Copy {
                dest_fs,
                items,
                overwrite_backups,
                ..
            } => {
                let dests: Vec<PathBuf> = items.iter().map(|(_, dest)| dest.clone()).collect();
                let names = file_names(&dests);
                if overwrite_backups.is_empty() {
                    jm.request_delete_items(dests, names, dest_fs.clone(), hwnd)
                } else {
                    let trashes = backup_trashes(overwrite_backups);
                    jm.request_undo_overwrite_transfer(
                        false,
                        dests,
                        names,
                        PathBuf::new(),
                        dest_fs.clone(),
                        trashes,
                        hwnd,
                    )
                }
            }
            // Move の Undo: dest 群を出所の親（src_parent）へ戻す。上書きを伴った場合は
            // 戻した後に退避した旧宛先を復元する複合ジョブを使う（#543）。
            OperationRecord::Move {
                src_fs,
                dest_fs,
                items,
                src_parent,
                overwrite_backups,
                ..
            } => {
                let dests: Vec<PathBuf> = items.iter().map(|(_, dest)| dest.clone()).collect();
                let names = file_names(&dests);
                if overwrite_backups.is_empty() {
                    jm.request_move_items(
                        dests,
                        names,
                        dest_fs.clone(),
                        src_parent.clone(),
                        src_fs.clone(),
                        hwnd,
                    )
                } else {
                    let trashes = backup_trashes(overwrite_backups);
                    jm.request_undo_overwrite_transfer(
                        true,
                        dests,
                        names,
                        src_parent.clone(),
                        dest_fs.clone(),
                        trashes,
                        hwnd,
                    )
                }
            }
            OperationRecord::Opaque { .. } => None,
        });
        Self::finish_submit(
            state,
            job_id,
            JobHistoryContext::Undo(record),
            crate::fl!("progress-operation-undo"),
        );
    }

    /// レコードの前向き操作を再適用し、`Redo` 文脈で pending 登録する。
    fn submit_forward(state: &mut WindowState, window: HWND, record: OperationRecord) {
        let hwnd = Some(window);
        let job_id = Self::with_jm(state, |jm| match &record {
            OperationRecord::Rename {
                fs,
                old_path,
                new_name,
                ..
            } => jm.request_rename(old_path.clone(), new_name.clone(), fs.clone(), hwnd),
            OperationRecord::Create {
                fs,
                created,
                name,
                kind,
            } => match kind {
                CreateKind::Dir => jm.request_create_dir(created.clone(), fs.clone(), hwnd),
                CreateKind::File { parent } => {
                    jm.request_create_file(parent.clone(), name.clone(), fs.clone())
                }
                CreateKind::Duplicate { source, dest_dir } => jm.request_duplicate_item(
                    source.clone(),
                    dest_dir.clone(),
                    name.clone(),
                    fs.clone(),
                    hwnd,
                ),
            },
            // Delete の Redo: 元 paths を再度ごみ箱送り（Undo で復元済みのため元の場所にある）。
            OperationRecord::Delete {
                fs, paths, names, ..
            } => jm.request_delete_items(paths.clone(), names.clone(), fs.clone(), hwnd),
            // Copy の Redo: src 群を dest_dir へ再コピー。
            OperationRecord::Copy {
                src_fs,
                dest_fs,
                dest_dir,
                items,
                ..
            } => {
                let srcs: Vec<PathBuf> = items.iter().map(|(src, _)| src.clone()).collect();
                let names = file_names(&srcs);
                jm.request_copy_items(
                    srcs,
                    names,
                    src_fs.clone(),
                    dest_dir.clone(),
                    dest_fs.clone(),
                    hwnd,
                )
            }
            // Move の Redo: src 群を dest_dir へ再移動。
            OperationRecord::Move {
                src_fs,
                dest_fs,
                dest_dir,
                items,
                ..
            } => {
                let srcs: Vec<PathBuf> = items.iter().map(|(src, _)| src.clone()).collect();
                let names = file_names(&srcs);
                jm.request_move_items(
                    srcs,
                    names,
                    src_fs.clone(),
                    dest_dir.clone(),
                    dest_fs.clone(),
                    hwnd,
                )
            }
            OperationRecord::Opaque { .. } => None,
        });
        Self::finish_submit(
            state,
            job_id,
            JobHistoryContext::Redo(record),
            crate::fl!("progress-operation-redo"),
        );
    }

    /// JobManager を借用してジョブ投入クロージャを実行する。未設定なら `None`。
    fn with_jm<F>(state: &WindowState, f: F) -> Option<JobId>
    where
        F: FnOnce(&JobManager) -> Option<JobId>,
    {
        state.services.job_manager.as_ref().and_then(f)
    }

    /// 投入結果を受けて処理中カウント・操作ラベル・pending 文脈を登録する。
    fn finish_submit(
        state: &mut WindowState,
        job_id: Option<JobId>,
        ctx: JobHistoryContext,
        label: String,
    ) {
        if let Some(id) = job_id {
            state.ui.processing_tasks_count += 1;
            state.ui.pending_op_labels.insert(id, label);
            state.ui.undo.pending.insert(id, ctx);
            PaneController::update_status_bar(state);
            crate::presentation::windows::window_state::FileOperationController::refresh_active_dialog_label(state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::file_system_mock::MockFileSystem;

    fn opaque() -> OperationRecord {
        OperationRecord::Opaque { op_type: 999 }
    }

    /// ごみ箱内パスを `trash_paths` に持つ Delete レコード（捕捉済み）。`fs` は
    /// 渡されたものを使い、ごみ箱能力の有無で可逆性を切り替えてテストする。
    fn delete_record(fs: Arc<dyn FileSystem>, trash_paths: Vec<PathBuf>) -> OperationRecord {
        OperationRecord::Delete {
            fs,
            paths: vec![PathBuf::from("C:\\a.txt")],
            names: vec!["a.txt".to_string()],
            trash_paths,
        }
    }

    #[test]
    fn forward_success_pushes_undo_and_clears_redo() {
        let mut s = UndoState::default();
        // 既存の redo 系列を用意し、前向き操作成功でクリアされることを確認する。
        s.redo_stack.push(opaque());
        let id = JobId::from_raw(1);
        s.pending.insert(id, JobHistoryContext::Forward(opaque()));

        s.apply_completion(id, true, None);

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
        assert!(s.pending.is_empty());
    }

    #[test]
    fn forward_failure_records_nothing() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(2);
        s.pending.insert(id, JobHistoryContext::Forward(opaque()));

        s.apply_completion(id, false, None);

        assert!(s.undo_stack.is_empty());
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn undo_success_moves_to_redo() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(3);
        s.pending.insert(id, JobHistoryContext::Undo(opaque()));

        s.apply_completion(id, true, None);

        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1);
    }

    #[test]
    fn undo_failure_restores_undo_stack() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(4);
        s.pending.insert(id, JobHistoryContext::Undo(opaque()));

        s.apply_completion(id, false, None);

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn redo_success_moves_to_undo() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(5);
        s.pending.insert(id, JobHistoryContext::Redo(opaque()));

        s.apply_completion(id, true, None);

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn unrelated_job_is_ignored() {
        let mut s = UndoState::default();
        let consumed = s.apply_completion(JobId::from_raw(42), true, None);
        assert!(!consumed);
        assert!(s.undo_stack.is_empty());
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn apply_completion_reports_consumed() {
        let mut s = UndoState::default();
        let id = JobId::from_raw(7);
        s.pending.insert(id, JobHistoryContext::Forward(opaque()));
        assert!(s.apply_completion(id, true, None));
    }

    #[test]
    fn opaque_record_is_not_undoable() {
        assert!(!opaque().is_undoable());
    }

    #[test]
    fn delete_with_trash_paths_is_undoable() {
        // ごみ箱内パスを捕捉済み＋ごみ箱能力ありのローカル FS → 復元可能（#563）。
        let rec = delete_record(
            local_fs(),
            vec![PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt")],
        );
        assert!(rec.is_undoable());
    }

    #[test]
    fn delete_without_trash_paths_is_not_undoable() {
        // 捕捉漏れ／恒久削除で trash_paths が空なら、ごみ箱能力があっても Undo 不可（#563）。
        let rec = delete_record(local_fs(), vec![]);
        assert!(!rec.is_undoable());
    }

    #[test]
    fn delete_on_non_shell_actionable_fs_is_not_undoable() {
        // ごみ箱能力の無い FS（クラウド相当）は trash_paths があっても復元不可。
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let rec = delete_record(fs, vec![PathBuf::from("trash")]);
        assert!(!rec.is_undoable());
    }

    #[test]
    fn build_delete_record_clean_capture_is_undoable() {
        // 全件捕捉（clean）＋ローカル FS → trash_paths を載せた可逆 Delete。
        let fs = local_fs();
        let pd = PendingDelete {
            fs: fs.clone(),
            paths: vec![PathBuf::from("C:\\a.txt")],
            names: vec!["a.txt".to_string()],
        };
        let info = TransferUndoInfo {
            items: vec![(
                PathBuf::from("C:\\a.txt"),
                PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt"),
            )],
            clean: true,
            overwrite_backups: Vec::new(),
            overwrite_recoverable: false,
            overwrote: false,
            move_source_retained: false,
        };
        let rec = build_delete_record(pd, Some(info));
        match &rec {
            OperationRecord::Delete { trash_paths, .. } => {
                assert_eq!(
                    trash_paths,
                    &vec![PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt")]
                );
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    #[test]
    fn build_delete_record_unclean_capture_is_not_undoable() {
        // 一部恒久削除（clean=false）→ trash_paths 空・非可逆（厳密逆順は Delete 記録で維持）。
        let fs = local_fs();
        let pd = PendingDelete {
            fs: fs.clone(),
            paths: vec![PathBuf::from("C:\\a.txt")],
            names: vec!["a.txt".to_string()],
        };
        let info = TransferUndoInfo {
            items: vec![(
                PathBuf::from("C:\\a.txt"),
                PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt"),
            )],
            clean: false,
            overwrite_backups: Vec::new(),
            overwrite_recoverable: false,
            overwrote: false,
            move_source_retained: false,
        };
        let rec = build_delete_record(pd, Some(info));
        assert!(matches!(rec, OperationRecord::Delete { .. }));
        assert!(!rec.is_undoable());
    }

    #[test]
    fn build_delete_record_missing_info_is_not_undoable() {
        // 捕捉情報なし（クラウド等）→ 非可逆 Delete。
        let fs = local_fs();
        let pd = PendingDelete {
            fs,
            paths: vec![PathBuf::from("C:\\a.txt")],
            names: vec!["a.txt".to_string()],
        };
        let rec = build_delete_record(pd, None);
        assert!(!rec.is_undoable());
    }

    #[test]
    fn redo_delete_refreshes_trash_paths() {
        // Delete の Redo（再削除）は新しい $R パスを捕捉する。次の Undo が使えるよう、戻すレコードの
        // trash_paths は古いものではなく再削除で捕捉した新しいパスに更新されること（#563）。
        let mut s = UndoState::default();
        let fs = local_fs();
        let stale = OperationRecord::Delete {
            fs: fs.clone(),
            paths: vec![PathBuf::from("C:\\a.txt")],
            names: vec!["a.txt".to_string()],
            trash_paths: vec![PathBuf::from("C:\\$Recycle.Bin\\x\\$ROLD.txt")],
        };
        let id = JobId::from_raw(30);
        s.pending.insert(id, JobHistoryContext::Redo(stale));
        let fresh = TransferUndoInfo {
            items: vec![(
                PathBuf::from("C:\\a.txt"),
                PathBuf::from("C:\\$Recycle.Bin\\x\\$RNEW.txt"),
            )],
            clean: true,
            overwrite_backups: Vec::new(),
            overwrite_recoverable: false,
            overwrote: false,
            move_source_retained: false,
        };

        s.apply_completion(id, true, Some(fresh));

        assert_eq!(s.undo_stack.len(), 1);
        match &s.undo_stack[0] {
            OperationRecord::Delete { trash_paths, .. } => {
                assert_eq!(
                    trash_paths,
                    &vec![PathBuf::from("C:\\$Recycle.Bin\\x\\$RNEW.txt")],
                    "再削除で捕捉した新しい $R パスに更新されるべき"
                );
            }
            other => panic!("expected Delete, got {:?}", std::mem::discriminant(other)),
        }
        assert!(s.undo_stack[0].is_undoable());
    }

    #[test]
    fn forward_delete_clean_pushes_undoable_delete() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque());
        let fs = local_fs();
        let id = JobId::from_raw(20);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardDelete(PendingDelete {
                fs: fs.clone(),
                paths: vec![PathBuf::from("C:\\a.txt")],
                names: vec!["a.txt".to_string()],
            }),
        );
        let info = TransferUndoInfo {
            items: vec![(
                PathBuf::from("C:\\a.txt"),
                PathBuf::from("C:\\$Recycle.Bin\\x\\$R1.txt"),
            )],
            clean: true,
            overwrite_backups: Vec::new(),
            overwrite_recoverable: false,
            overwrote: false,
            move_source_retained: false,
        };

        s.apply_completion(id, true, Some(info));

        assert_eq!(s.undo_stack.len(), 1);
        assert!(s.undo_stack[0].is_undoable());
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn record_opaque_is_recordable_mutation() {
        use crate::presentation::constants::file_op as op;
        assert!(UndoController::is_recordable_mutation(op::COPY_ITEMS));
        assert!(UndoController::is_recordable_mutation(op::MOVE_ITEMS));
        // 可逆系（pending 経由で記録）は Opaque 記録対象に含めない。
        assert!(!UndoController::is_recordable_mutation(op::RENAME));
        assert!(!UndoController::is_recordable_mutation(op::DELETE_ITEMS));
    }

    // ─── #560 copy/move Undo ────────────────────────────────────────────────

    /// ごみ箱能力あり（ローカル相当）の共有 FS を 1 つ返す。src/dest を同一 Arc にすると
    /// `is_same_filesystem`（ptr_eq）が true になり、同一 FS 条件を満たす。
    fn local_fs() -> Arc<dyn FileSystem> {
        Arc::new(MockFileSystem::new(vec![]).shell_actionable())
    }

    fn clean_info() -> TransferUndoInfo {
        TransferUndoInfo {
            items: vec![(
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("C:\\dst\\a.txt"),
            )],
            clean: true,
            overwrite_backups: Vec::new(),
            overwrite_recoverable: false,
            overwrote: false,
            move_source_retained: false,
        }
    }

    fn pending_copy(fs: &Arc<dyn FileSystem>, is_move: bool) -> PendingTransfer {
        PendingTransfer {
            is_move,
            src_fs: fs.clone(),
            dest_fs: fs.clone(),
            dest_dir: PathBuf::from("C:\\dst"),
            src_dir: PathBuf::from("C:\\src"),
        }
    }

    // ─── #542 戻し先ディレクトリの決定（ListView / TreeView） ────────────────

    fn gd(segments: &[(&str, &str)]) -> VirtualPath {
        VirtualPath::GoogleDrive {
            segments: segments
                .iter()
                .map(|(id, name)| (id.to_string(), name.to_string()))
                .collect(),
        }
    }

    #[test]
    fn source_parent_dir_listview_uses_current_path() {
        // ListView 選択は現在ディレクトリの子。戻し先は現在ディレクトリ自身。
        let current = VirtualPath::Physical(PathBuf::from("C:\\src"));
        let dir = source_parent_dir(FocusedPane::ListView, &current, None);
        assert_eq!(dir, PathBuf::from("C:\\src"));
    }

    #[test]
    fn source_parent_dir_treeview_uses_selected_node_parent() {
        // TreeView 選択はノード自身が対象。current はノードと一致しうるため、ノードの親が戻し先。
        let node = VirtualPath::Physical(PathBuf::from("C:\\src\\dir"));
        let current = node.clone();
        let dir = source_parent_dir(FocusedPane::TreeView, &current, Some(&node));
        assert_eq!(
            dir,
            PathBuf::from("C:\\src"),
            "ノードの親（C:\\src）が戻し先になるべき"
        );
    }

    #[test]
    fn source_parent_dir_treeview_gd_uses_real_parent_folder_id() {
        // GD ツリーノードの親は VirtualPath::parent で segments を pop して実フォルダ ID を得る。
        let node = gd(&[
            ("root", "Drive"),
            ("folder_id", "Folder"),
            ("dir_id", "Dir"),
        ]);
        let current = node.clone();
        let dir = source_parent_dir(FocusedPane::TreeView, &current, Some(&node));
        // 親 = 末尾 segment を除いた GD パスの to_path_buf = 直近 segment の実 ID。
        assert_eq!(dir, PathBuf::from("folder_id"));
    }

    #[test]
    fn source_parent_dir_treeview_root_falls_back_to_current() {
        // ルートノード（親なし）は現在ディレクトリにフォールバックする。
        let node = gd(&[("root", "Drive")]);
        let current = VirtualPath::Physical(PathBuf::from("C:\\fallback"));
        let dir = source_parent_dir(FocusedPane::TreeView, &current, Some(&node));
        assert_eq!(dir, PathBuf::from("C:\\fallback"));
    }

    #[test]
    fn clean_same_fs_copy_builds_copy_record() {
        let fs = local_fs();
        let rec = build_transfer_record(pending_copy(&fs, false), Some(clean_info()));
        assert!(matches!(rec, OperationRecord::Copy { .. }));
        assert!(rec.is_undoable());
    }

    #[test]
    fn clean_same_fs_move_builds_move_record() {
        let fs = local_fs();
        let rec = build_transfer_record(pending_copy(&fs, true), Some(clean_info()));
        match &rec {
            OperationRecord::Move { src_parent, .. } => {
                assert_eq!(src_parent, &PathBuf::from("C:\\src"));
            }
            other => panic!("expected Move, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    #[test]
    fn overwrite_is_not_reversible() {
        let fs = local_fs();
        let info = TransferUndoInfo {
            clean: false,
            ..clean_info()
        };
        let rec = build_transfer_record(pending_copy(&fs, false), Some(info));
        assert!(matches!(rec, OperationRecord::Opaque { .. }));
    }

    // ─── #543 上書きリカバリ ──────────────────────────────────────────────────

    /// `clean == false` だが上書きが全件退避済み（overwrite_recoverable）の copy/move 用 info。
    fn recoverable_overwrite_info() -> TransferUndoInfo {
        TransferUndoInfo {
            items: vec![(
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("C:\\dst\\a.txt"),
            )],
            clean: false,
            overwrite_backups: vec![(
                PathBuf::from("C:\\dst\\a.txt"),
                PathBuf::from("C:\\$Recycle.Bin\\S-1\\$R9.txt"),
            )],
            overwrite_recoverable: true,
            overwrote: true,
            move_source_retained: false,
        }
    }

    #[test]
    fn recoverable_overwrite_copy_builds_copy_with_backups() {
        // clean==false でも overwrite_recoverable なら Copy を構築し backups を保持する（#543）。
        let fs = local_fs();
        let rec =
            build_transfer_record(pending_copy(&fs, false), Some(recoverable_overwrite_info()));
        match &rec {
            OperationRecord::Copy {
                overwrite_backups, ..
            } => assert_eq!(overwrite_backups.len(), 1),
            other => panic!("expected Copy, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    #[test]
    fn recoverable_overwrite_move_builds_move_with_backups() {
        let fs = local_fs();
        let rec =
            build_transfer_record(pending_copy(&fs, true), Some(recoverable_overwrite_info()));
        match &rec {
            OperationRecord::Move {
                overwrite_backups, ..
            } => assert_eq!(overwrite_backups.len(), 1),
            other => panic!("expected Move, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    #[test]
    fn unrecoverable_overwrite_is_opaque_even_with_backups() {
        // overwrite_recoverable == false なら backups があっても可逆化しない（捕捉漏れ等, #543）。
        let fs = local_fs();
        let info = TransferUndoInfo {
            overwrite_recoverable: false,
            ..recoverable_overwrite_info()
        };
        let rec = build_transfer_record(pending_copy(&fs, false), Some(info));
        assert!(matches!(rec, OperationRecord::Opaque { .. }));
    }

    #[test]
    fn redo_overwrite_copy_refreshes_backups() {
        // 上書き Copy の Redo（再コピー）は旧宛先を新しいごみ箱位置へ退避し直す。次の Undo が
        // 使えるよう overwrite_backups が再実行で捕捉した新パスへ更新されること（#543）。
        let mut s = UndoState::default();
        let fs = local_fs();
        let stale = OperationRecord::Copy {
            src_fs: fs.clone(),
            dest_fs: fs.clone(),
            dest_dir: PathBuf::from("C:\\dst"),
            items: vec![(
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("C:\\dst\\a.txt"),
            )],
            overwrite_backups: vec![(
                PathBuf::from("C:\\dst\\a.txt"),
                PathBuf::from("C:\\$Recycle.Bin\\S-1\\$ROLD.txt"),
            )],
        };
        let id = JobId::from_raw(40);
        s.pending.insert(id, JobHistoryContext::Redo(stale));
        let fresh = TransferUndoInfo {
            items: vec![(
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("C:\\dst\\a.txt"),
            )],
            clean: false,
            overwrite_backups: vec![(
                PathBuf::from("C:\\dst\\a.txt"),
                PathBuf::from("C:\\$Recycle.Bin\\S-1\\$RNEW.txt"),
            )],
            overwrite_recoverable: true,
            overwrote: true,
            move_source_retained: false,
        };

        s.apply_completion(id, true, Some(fresh));

        match &s.undo_stack[0] {
            OperationRecord::Copy {
                overwrite_backups, ..
            } => assert_eq!(
                overwrite_backups,
                &vec![(
                    PathBuf::from("C:\\dst\\a.txt"),
                    PathBuf::from("C:\\$Recycle.Bin\\S-1\\$RNEW.txt"),
                )],
                "再コピーで捕捉した新しいごみ箱パスへ更新されるべき"
            ),
            other => panic!("expected Copy, got {:?}", std::mem::discriminant(other)),
        }
    }

    #[test]
    fn missing_undo_info_is_not_reversible() {
        let fs = local_fs();
        let rec = build_transfer_record(pending_copy(&fs, false), None);
        assert!(matches!(rec, OperationRecord::Opaque { .. }));
    }

    #[test]
    fn cross_fs_copy_is_not_reversible() {
        // src と dest が別インスタンス（ptr_eq=false）なら同一 FS 条件を満たさない。
        let src: Arc<dyn FileSystem> = local_fs();
        let dest: Arc<dyn FileSystem> = local_fs();
        let pt = PendingTransfer {
            is_move: false,
            src_fs: src,
            dest_fs: dest,
            dest_dir: PathBuf::from("C:\\dst"),
            src_dir: PathBuf::from("C:\\src"),
        };
        let rec = build_transfer_record(pt, Some(clean_info()));
        assert!(matches!(rec, OperationRecord::Opaque { .. }));
    }

    #[test]
    fn non_shell_actionable_fs_is_not_reversible() {
        // ごみ箱能力の無い FS（クラウド相当）の同一 FS copy は Undo 対象にしない。
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let pt = PendingTransfer {
            is_move: false,
            src_fs: fs.clone(),
            dest_fs: fs,
            dest_dir: PathBuf::from("C:\\dst"),
            src_dir: PathBuf::from("C:\\src"),
        };
        let rec = build_transfer_record(pt, Some(clean_info()));
        assert!(matches!(rec, OperationRecord::Opaque { .. }));
    }

    // ─── #542 FS 跨ぎ move Undo ──────────────────────────────────────────────

    #[test]
    fn cross_fs_clean_move_builds_move_record() {
        // src と dest が別インスタンス（ptr_eq=false）= FS 跨ぎ。clean move は逆転送で
        // 取り消せるため Move レコードを構築する（copy と異なり同一 FS 条件は不要）。
        let src: Arc<dyn FileSystem> = local_fs();
        let dest: Arc<dyn FileSystem> = local_fs();
        let pt = PendingTransfer {
            is_move: true,
            src_fs: src,
            dest_fs: dest,
            dest_dir: PathBuf::from("C:\\dst"),
            src_dir: PathBuf::from("C:\\src"),
        };
        let rec = build_transfer_record(pt, Some(clean_info()));
        match &rec {
            // 戻し先は捕捉した src_dir（出所ディレクトリ）。
            OperationRecord::Move { src_parent, .. } => {
                assert_eq!(src_parent, &PathBuf::from("C:\\src"));
            }
            other => panic!("expected Move, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    #[test]
    fn cross_fs_move_to_cloud_dest_builds_move_record() {
        // ローカル → クラウド（ごみ箱能力なし）の clean move。逆 move は戻し転送→移動先削除の
        // cross_fs 経路を通るため、宛先がごみ箱非対応でも Undo 可能（#542 中核ケース）。
        let src: Arc<dyn FileSystem> = local_fs();
        let cloud_dest: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let pt = PendingTransfer {
            is_move: true,
            src_fs: src,
            dest_fs: cloud_dest,
            dest_dir: PathBuf::from("gdrive://folder"),
            src_dir: PathBuf::from("C:\\src"),
        };
        let rec = build_transfer_record(pt, Some(clean_info()));
        assert!(matches!(rec, OperationRecord::Move { .. }));
        assert!(rec.is_undoable());
    }

    #[test]
    fn cross_fs_move_from_cloud_uses_captured_src_dir() {
        // クラウド → ローカルの move。src が ID ベース（gdrive://{id}）で `src.parent()` が
        // 親フォルダを導けなくても、捕捉した src_dir（実フォルダ ID）を戻し先に使うため
        // Undo で元の場所へ復元できる（#542 cloud→local 方向のバグ修正）。
        let cloud_src: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let local_dest: Arc<dyn FileSystem> = local_fs();
        let info = TransferUndoInfo {
            items: vec![(
                PathBuf::from("gdrive://file_a"),
                PathBuf::from("C:\\dst\\a.txt"),
            )],
            clean: true,
            overwrite_backups: Vec::new(),
            overwrite_recoverable: false,
            overwrote: false,
            move_source_retained: false,
        };
        let pt = PendingTransfer {
            is_move: true,
            src_fs: cloud_src,
            dest_fs: local_dest,
            dest_dir: PathBuf::from("C:\\dst"),
            // 投入時に捕捉した出所フォルダの実 ID。
            src_dir: PathBuf::from("parent_folder_id"),
        };
        let rec = build_transfer_record(pt, Some(info));
        match &rec {
            OperationRecord::Move { src_parent, .. } => {
                assert_eq!(src_parent, &PathBuf::from("parent_folder_id"));
            }
            other => panic!("expected Move, got {:?}", std::mem::discriminant(other)),
        }
        assert!(rec.is_undoable());
    }

    #[test]
    fn forward_transfer_clean_pushes_copy_record() {
        let mut s = UndoState::default();
        s.redo_stack.push(opaque());
        let fs = local_fs();
        let id = JobId::from_raw(10);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );

        s.apply_completion(id, true, Some(clean_info()));

        assert_eq!(s.undo_stack.len(), 1);
        assert!(matches!(s.undo_stack[0], OperationRecord::Copy { .. }));
        assert!(s.redo_stack.is_empty());
    }

    #[test]
    fn forward_transfer_unclean_pushes_opaque() {
        let mut s = UndoState::default();
        let fs = local_fs();
        let id = JobId::from_raw(11);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );
        let info = TransferUndoInfo {
            clean: false,
            ..clean_info()
        };

        s.apply_completion(id, true, Some(info));

        assert_eq!(s.undo_stack.len(), 1);
        assert!(matches!(s.undo_stack[0], OperationRecord::Opaque { .. }));
    }

    // ─── #544 部分失敗ロールバック（Explorer 準拠の手動 Undo 記録） ─────────────

    #[test]
    fn forward_transfer_failure_with_completed_items_records_undoable_copy() {
        // 途中失敗でも完了済みの可逆な部分集合（clean_info の items）は手動 Undo 用に Copy として
        // 記録し、Ctrl+Z で取り消せるようにする（#544, Explorer 準拠）。
        let mut s = UndoState::default();
        let fs = local_fs();
        let id = JobId::from_raw(12);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );

        s.apply_completion(id, false, Some(clean_info()));

        assert_eq!(s.undo_stack.len(), 1);
        assert!(matches!(s.undo_stack[0], OperationRecord::Copy { .. }));
        assert!(s.undo_stack[0].is_undoable());
    }

    #[test]
    fn forward_transfer_failure_with_no_completed_items_records_nothing() {
        // 完了済み項目が無い失敗（items 空）は記録せず、古い Undo を塞がない（#544）。
        let mut s = UndoState::default();
        let fs = local_fs();
        let id = JobId::from_raw(13);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );
        let empty = TransferUndoInfo {
            items: Vec::new(),
            ..clean_info()
        };

        s.apply_completion(id, false, Some(empty));

        assert!(s.undo_stack.is_empty());
    }

    #[test]
    fn forward_transfer_failure_with_overwrite_records_nothing() {
        // 上書きを伴った失敗は、完了済み項目を取り消すと上書きで消えた旧ファイルを失い得るため
        // Phase 1 では記録しない（#544）。
        let mut s = UndoState::default();
        let fs = local_fs();
        let id = JobId::from_raw(14);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );

        s.apply_completion(id, false, Some(recoverable_overwrite_info()));

        assert!(s.undo_stack.is_empty());
    }

    #[test]
    fn partial_record_cross_fs_copy_is_none() {
        // FS 跨ぎ copy の完了済み項目は dest をごみ箱送りできない（クラウド永続削除）ため対象外。
        let src: Arc<dyn FileSystem> = local_fs();
        let dest: Arc<dyn FileSystem> = local_fs();
        let pt = PendingTransfer {
            is_move: false,
            src_fs: src,
            dest_fs: dest,
            dest_dir: PathBuf::from("C:\\dst"),
            src_dir: PathBuf::from("C:\\src"),
        };
        assert!(build_partial_transfer_record(pt, Some(clean_info())).is_none());
    }

    #[test]
    fn partial_record_cross_fs_move_builds_move() {
        // FS 跨ぎ move の完了済み項目は戻し転送で取り消せる（#542 経路）ため Move を構築する。
        let src: Arc<dyn FileSystem> = local_fs();
        let dest: Arc<dyn FileSystem> = local_fs();
        let pt = PendingTransfer {
            is_move: true,
            src_fs: src,
            dest_fs: dest,
            dest_dir: PathBuf::from("C:\\dst"),
            src_dir: PathBuf::from("C:\\src"),
        };
        let rec = build_partial_transfer_record(pt, Some(clean_info()));
        match rec {
            Some(OperationRecord::Move { src_parent, .. }) => {
                assert_eq!(src_parent, PathBuf::from("C:\\src"));
            }
            other => panic!("expected Some(Move), got undoable={:?}", other.is_some()),
        }
    }

    #[test]
    fn partial_record_missing_info_is_none() {
        // 完了情報が無い（None）失敗は記録対象なし。
        let fs = local_fs();
        assert!(build_partial_transfer_record(pending_copy(&fs, false), None).is_none());
    }

    #[test]
    fn partial_record_move_with_source_retained_is_none() {
        // 出所削除失敗で出所が残った move は、Undo（dest を出所へ戻す）が現存出所と衝突するため
        // 記録しない（#544 Phase 2, 中間状態を放置せず安全停止）。
        let fs = local_fs();
        let info = TransferUndoInfo {
            move_source_retained: true,
            ..clean_info()
        };
        assert!(build_partial_transfer_record(pending_copy(&fs, true), Some(info)).is_none());
    }

    #[test]
    fn partial_record_move_source_deleted_builds_move() {
        // 出所削除に成功した move（move_source_retained=false）は可逆 Move を構築する。
        let fs = local_fs();
        let rec = build_partial_transfer_record(pending_copy(&fs, true), Some(clean_info()));
        assert!(matches!(rec, Some(OperationRecord::Move { .. })));
    }

    #[test]
    fn forward_transfer_failure_with_partial_changes_clears_redo() {
        // 可逆レコードを作れない失敗（cross-FS copy = dest をごみ箱送りできない）でも、完了済み
        // 項目が残るなら新たな前向き変更として redo を無効化する（履歴の分岐破壊を防ぐ）。
        let mut s = UndoState::default();
        s.redo_stack.push(opaque());
        let src: Arc<dyn FileSystem> = local_fs();
        let dest: Arc<dyn FileSystem> = local_fs(); // 別インスタンス → cross-FS copy
        let id = JobId::from_raw(15);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(PendingTransfer {
                is_move: false,
                src_fs: src,
                dest_fs: dest,
                dest_dir: PathBuf::from("C:\\dst"),
                src_dir: PathBuf::from("C:\\src"),
            }),
        );

        s.apply_completion(id, false, Some(clean_info()));

        assert!(
            s.undo_stack.is_empty(),
            "cross-FS copy は可逆レコードを積まない"
        );
        assert!(
            s.redo_stack.is_empty(),
            "実変更が残るので redo は無効化される"
        );
    }

    #[test]
    fn forward_transfer_failure_without_changes_keeps_redo() {
        // 実変更が無い失敗（items 空・上書きなし・出所残存なし）は redo を保持する。
        let mut s = UndoState::default();
        s.redo_stack.push(opaque());
        let fs = local_fs();
        let id = JobId::from_raw(16);
        s.pending.insert(
            id,
            JobHistoryContext::ForwardTransfer(pending_copy(&fs, false)),
        );
        let empty = TransferUndoInfo {
            items: Vec::new(),
            ..clean_info()
        };

        s.apply_completion(id, false, Some(empty));

        assert!(s.undo_stack.is_empty());
        assert_eq!(s.redo_stack.len(), 1, "実変更が無い失敗は redo を保持する");
    }
}
