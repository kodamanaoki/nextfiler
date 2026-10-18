//! リモートファイルの編集（#1458）の書き戻し: 一時コピーの写しを、**編集した項目そのもの**へ
//! 上書きするジョブ。
//!
//! # なぜ転送（コピー）を通さないか
//!
//! コピーは宛先を「フォルダー＋名前」で受け取り、衝突は名前で既存を引き直して上書きする
//! （ID 方式の FS では `resolve_existing`）。Google Drive は同じフォルダーに**完全に同名の
//! ファイルを複数**置けるので、名前で引き直すと同名の別ファイルへ書きうる——編集した B は
//! 変わらず、別のファイル A を壊したうえでセッションは「書き戻し済み」になる（PR#2568 レビュー
//! P1）。取得に使った項目のパス（ID 方式なら `gdrive://{id}` / `box://{id}`）をそのまま
//! [`open_write`] へ渡せば、パス方式の FS では同じパスへの上書き、ID 方式の FS ではその ID の
//! 実体への上書きになる——コピーが上書きのときに既存の実体へ `open_write` するのと同じ書き方で、
//! 名前による引き直しだけを抜いた形。
//!
//! 書き戻しは利用者が確認に答えた操作で、Undo の記録も完了一覧も要らない（取り消しは元の
//! 内容が手元に無く成立しない）。完了経路は `Generic` で、表示中の一覧を読み直す（サイズと
//! 更新日時が変わる）。
//!
//! [`open_write`]: crate::domain::file_system::WritableFileSystem::open_write

use super::file_op;
use super::jobs::{FileJob, JobContext, JobLane};
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// 読み書きの 1 回分。キャンセルと進捗はこの単位で見る。
const CHUNK: usize = 256 * 1024;

/// 書き戻し 1 件。
pub struct EditWriteBackJob {
    /// 送る内容（一時コピーの写し。ローカルの実体パス）。
    pub source: PathBuf,
    /// 書き戻し先の FS（取得に使った FS）。
    pub dest_fs: Arc<dyn FileSystem>,
    /// 書き戻し先（取得に使った項目のパスそのもの）。
    pub dest_path: PathBuf,
    /// 進捗に出す表示名。
    pub name: String,
}

impl FileJob for EditWriteBackJob {
    fn op_type(&self) -> usize {
        file_op::EDIT_WRITE_BACK
    }

    /// 1 ファイルの上書きで、他のファイル操作を待たせる理由が無い（取得と同じ）。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let writable = self.dest_fs.as_writable().ok_or(AppError::Unsupported)?;
        let mut reader = std::fs::File::open(&self.source)?;
        let total = reader.metadata()?.len();
        let report = |done: u64| {
            (ctx.progress)(ProgressInfo {
                total_items: 1,
                processed_items: 0,
                total_bytes: total,
                processed_bytes: done.min(total),
                current_item_name: self.name.clone(),
                byte_scope: ByteProgressScope::Job,
            })
        };
        report(0);
        let mut writer = writable.open_write(&self.dest_path, Some(total), None, None)?;
        let mut buffer = vec![0u8; CHUNK];
        let mut written = 0u64;
        loop {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buffer[..n])?;
            written += n as u64;
            report(written);
        }
        writer.flush().map_err(AppError::from_io)?;
        // 書き込みハンドルを先に落とす。実体が確定するのが `flush` だとは限らない（Dropbox は
        // `Drop` でアップロードセッションを確定する。コピーの `copy_one_item` と同じ, #1827）。
        drop(writer);
        (ctx.progress)(ProgressInfo {
            total_items: 1,
            processed_items: 1,
            total_bytes: total,
            processed_bytes: written,
            current_item_name: self.name.clone(),
            byte_scope: ByteProgressScope::Job,
        });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        Some(OperationSubjects::new(
            [SubjectItem::of(self.name.clone(), &self.dest_path)],
            None,
        ))
    }
}
