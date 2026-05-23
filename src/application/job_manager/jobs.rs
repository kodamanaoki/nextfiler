use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::{ProgressInfo, is_same_filesystem};
use crate::domain::job_ui::JobUiDelegate;
use crate::presentation::constants::file_op;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use super::cross_fs_copy_items;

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
    pub srcs: Vec<PathBuf>,
    pub src_fs: Arc<dyn FileSystem>,
    pub dest: PathBuf,
    pub dest_fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for CopyJob {
    fn op_type(&self) -> usize {
        file_op::COPY_ITEMS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        if use_native_transfer(self.src_fs.as_ref(), self.dest_fs.as_ref()) {
            // 同一インスタンスかつネイティブ転送対応の場合はネイティブの copy_items を使用
            self.src_fs
                .as_writable()
                .map(|w| {
                    w.copy_items(
                        &self.srcs,
                        &self.dest,
                        self.hwnd,
                        Some(ctx.ui),
                        Some(ctx.progress),
                        Some(ctx.cancellation_token),
                    )
                })
                .unwrap_or_else(|| Err(unsupported_write_err()))
        } else {
            // 異なる FS 間、またはネイティブ転送非対応の同一 FS はストリーミングでコピー
            cross_fs_copy_items(
                self.srcs.clone(),
                self.src_fs.clone(),
                self.dest.clone(),
                self.dest_fs.clone(),
                ctx.progress,
                Some(ctx.cancellation_token),
                ctx.ui,
            )
        }
    }
}

pub struct MoveJob {
    pub srcs: Vec<PathBuf>,
    pub src_fs: Arc<dyn FileSystem>,
    pub dest: PathBuf,
    pub dest_fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for MoveJob {
    fn op_type(&self) -> usize {
        file_op::MOVE_ITEMS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        if use_native_transfer(self.src_fs.as_ref(), self.dest_fs.as_ref()) {
            // 同一インスタンスかつネイティブ転送対応の場合はネイティブの move_items を使用
            self.src_fs
                .as_writable()
                .map(|w| {
                    w.move_items(
                        &self.srcs,
                        &self.dest,
                        self.hwnd,
                        Some(ctx.ui),
                        Some(ctx.progress),
                        Some(ctx.cancellation_token),
                    )
                })
                .unwrap_or_else(|| Err(unsupported_write_err()))
        } else {
            // 異なる FS 間、またはネイティブ転送非対応の同一 FS は、コピーして削除でエミュレートする
            let res = cross_fs_copy_items(
                self.srcs.clone(),
                self.src_fs.clone(),
                self.dest.clone(),
                self.dest_fs.clone(),
                ctx.progress,
                Some(ctx.cancellation_token),
                ctx.ui,
            );
            if res.is_ok() {
                self.src_fs
                    .as_writable()
                    .map(|w| {
                        w.delete_items(
                            &self.srcs,
                            self.hwnd,
                            Some(ctx.progress),
                            Some(ctx.cancellation_token),
                        )
                    })
                    .unwrap_or_else(|| Err(unsupported_write_err()))
            } else {
                res
            }
        }
    }
}

pub struct DuplicateJob {
    pub source: PathBuf,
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
            .map(|w| w.duplicate_item(&self.source, &self.new_name, self.hwnd))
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
