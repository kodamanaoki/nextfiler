use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::{ProgressInfo, is_same_filesystem};
use crate::domain::job_ui::{ConflictResolver, JobUiDelegate};
use crate::presentation::constants::file_op;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use super::{ItemOutcomeKind, cross_fs_copy_items};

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
fn group_by_src_fs(
    items: &[(PathBuf, Arc<dyn FileSystem>)],
) -> Vec<(Arc<dyn FileSystem>, Vec<PathBuf>)> {
    let mut groups: Vec<(Arc<dyn FileSystem>, Vec<PathBuf>)> = Vec::new();
    for (path, fs) in items {
        if let Some((_, paths)) = groups
            .iter_mut()
            .find(|(group_fs, _)| is_same_filesystem(group_fs.as_ref(), fs.as_ref()))
        {
            paths.push(path.clone());
        } else {
            groups.push((fs.clone(), vec![path.clone()]));
        }
    }
    groups
}

/// ジョブ実行時に渡されるコンテキスト。進捗・キャンセル・UI 委譲先を束ねる。
pub struct JobContext<'a> {
    pub progress: &'a (dyn Fn(ProgressInfo) + Send + Sync),
    pub cancellation_token: &'a AtomicBool,
    /// 上書き競合などの UI 確認を委譲する先。
    pub ui: &'a dyn JobUiDelegate,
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
    pub fs: Arc<dyn FileSystem>,
}

impl FileJob for CreateFileJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_FILE
    }

    fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
        // 一意なファイル名を生成
        let mut base_name = "New File".to_string();
        let mut counter = 2;
        let mut target_path = self.parent_path.join(&base_name);

        while self.fs.exists(&target_path) {
            base_name = format!("New File ({})", counter);
            target_path = self.parent_path.join(&base_name);
            counter += 1;
        }

        if let Some(w) = self.fs.as_writable() {
            w.create_file(&self.parent_path, &base_name).map(|_| ())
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
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for DeleteJob {
    fn op_type(&self) -> usize {
        file_op::DELETE_ITEMS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        self.fs
            .as_writable()
            .map(|w| {
                w.delete_items(
                    &self.paths,
                    self.hwnd,
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                )
            })
            .unwrap_or_else(|| Err(unsupported_write_err()))
    }
}

pub struct CopyJob {
    /// コピー対象。項目ごとに出所 FS を持ち、複数 FS 跨ぎの選択にも対応する。
    pub items: Vec<(PathBuf, Arc<dyn FileSystem>)>,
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

        for (src_fs, paths) in group_by_src_fs(&self.items) {
            if use_native_transfer(src_fs.as_ref(), self.dest_fs.as_ref()) {
                // 同一インスタンスかつネイティブ転送対応のグループはネイティブの copy_items を使用
                src_fs
                    .as_writable()
                    .map(|w| {
                        w.copy_items(
                            &paths,
                            &self.dest,
                            self.hwnd,
                            &mut conflict,
                            Some(ctx.progress),
                            Some(ctx.cancellation_token),
                        )
                    })
                    .unwrap_or_else(|| Err(unsupported_write_err()))?;
            } else {
                // 異なる FS 間、またはネイティブ転送非対応の同一 FS はストリーミングでコピー。
                // 項目単位の結果（outcomes）は記録基盤。Copy では消費者が無いため破棄する。
                let (_outcomes, res) = cross_fs_copy_items(
                    paths,
                    src_fs,
                    self.dest.clone(),
                    self.dest_fs.clone(),
                    ctx.progress,
                    Some(ctx.cancellation_token),
                    &mut conflict,
                );
                res?;
            }
        }
        Ok(())
    }
}

pub struct MoveJob {
    /// 移動対象。項目ごとに出所 FS を持ち、複数 FS 跨ぎの選択にも対応する。
    pub items: Vec<(PathBuf, Arc<dyn FileSystem>)>,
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

        for (src_fs, paths) in group_by_src_fs(&self.items) {
            if use_native_transfer(src_fs.as_ref(), self.dest_fs.as_ref()) {
                // 同一インスタンスかつネイティブ転送対応のグループはネイティブ move_items（アトミック移動）。
                // コピー＋削除のエミュレートは不要。
                src_fs
                    .as_writable()
                    .map(|w| {
                        w.move_items(
                            &paths,
                            &self.dest,
                            self.hwnd,
                            &mut conflict,
                            Some(ctx.progress),
                            Some(ctx.cancellation_token),
                        )
                    })
                    .unwrap_or_else(|| Err(unsupported_write_err()))?;
            } else {
                // 異なる FS 間、またはネイティブ転送非対応の同一 FS は、コピーしてから
                // 「コピー成功項目のみ」を出所 FS から削除する（部分失敗時に未コピー項目を消さない）。
                let (outcomes, copy_res) = cross_fs_copy_items(
                    paths,
                    src_fs.clone(),
                    self.dest.clone(),
                    self.dest_fs.clone(),
                    ctx.progress,
                    Some(ctx.cancellation_token),
                    &mut conflict,
                );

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
                    src_fs
                        .as_writable()
                        .map(|w| {
                            w.delete_items(
                                &copied,
                                self.hwnd,
                                Some(ctx.progress),
                                Some(ctx.cancellation_token),
                            )
                        })
                        .unwrap_or_else(|| Err(unsupported_write_err()))
                };

                // コピーのエラーを優先して伝播し、コピーが成功なら削除のエラーを伝播する。
                copy_res.and(del_res)?;
            }
        }
        Ok(())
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
