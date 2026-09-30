//! 差分ツールへ渡すリモートのファイルを一時ファイルへ取得するジョブ（#1382）。
//!
//! 外部の差分ツールは OS のパスしか受け取れない。SFTP・クラウド・書庫の中のファイルは
//! `open_read` で読み、呼び出し側（UI）が決めた一時パスへ書いてから
//! 渡す。ローカル実体の側はそのまま渡すので、このジョブには来ない。
//!
//! # 汎用の完了経路に載せる理由
//!
//! 大きなファイルやクラウドでは時間がかかり、利用者が待つ・止める対象になる。進捗ダイアログと
//! キャンセルはファイル検証（`HASH_FILES`）と同じ汎用経路がそのまま持っているので、結果専用の
//! 通知を足さず `GenericNoRefresh` にする（何も変えないので再列挙はしない）。起動は UI 側が
//! 完了通知（`op_type = FETCH_FOR_DIFF`）を受けてから行う。
//!
//! # 失敗とキャンセル
//!
//! 1 件でも取得できなければ比較はできないので、その時点でジョブを失敗させる。書きかけの
//! ファイルはここで消す。セッションのディレクトリの後始末は UI 側（成功しなかった完了通知）。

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

/// 取得する 1 件。
pub struct DiffFetchTarget {
    /// 読み出し元の FS（行の出所。`open_target` で解決済み）。
    pub fs: Arc<dyn FileSystem>,
    /// `fs` が受け取る形のパス。
    pub path: PathBuf,
    /// 進捗に出す表示名。
    pub name: String,
    /// 一覧が持つサイズ（進捗の総量。古いことがある）。
    pub size: u64,
    /// 書き出し先（一時ディレクトリの中）。親ディレクトリはジョブが作る。
    pub dest: PathBuf,
}

pub struct DiffFetchJob {
    pub targets: Vec<DiffFetchTarget>,
}

impl DiffFetchJob {
    /// 1 件を取得する。途中で失敗・キャンセルしたら書きかけを消して `Err`。
    fn fetch_one(
        target: &DiffFetchTarget,
        ctx: &JobContext,
        report: &dyn Fn(u64, &str),
        done_bytes: u64,
    ) -> Result<u64, AppError> {
        if let Some(parent) = target.dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let result = Self::copy_into(target, ctx, report, done_bytes);
        match result {
            Ok(written) => {
                // 読み取り専用にする。一時ファイルを差分ツールで編集して保存しても元へは戻らない
                // ので、保存の時点でツールに止めさせる（WinMerge は上書きするかを尋ねる。属性を
                // 画面に出すかはツール次第で、WinMerge は出さない）。
                let mut permissions = std::fs::metadata(&target.dest)?.permissions();
                permissions.set_readonly(true);
                std::fs::set_permissions(&target.dest, permissions)?;
                Ok(written)
            }
            Err(e) => {
                let _ = std::fs::remove_file(&target.dest);
                Err(e)
            }
        }
    }

    fn copy_into(
        target: &DiffFetchTarget,
        ctx: &JobContext,
        report: &dyn Fn(u64, &str),
        done_bytes: u64,
    ) -> Result<u64, AppError> {
        // 利用者が明示的に始めた取り出しなので、暗号化書庫の鍵を尋ねてよい（コピーと同じ扱い、
        // #2187）。`open_read` は預かり所に鍵が無ければ黙って失敗する入口で、使うと暗号化
        // エントリの比較がパスワードを一度も尋ねずにエラーで終わる。
        let password = ctx.archive_password.map(|store| {
            crate::application::archive_password::JobArchivePassword::new(store, ctx.ui)
        });
        let source = password
            .as_ref()
            .map(|p| p as &dyn crate::domain::file_system::ArchivePasswordSource);
        let mut reader = target.fs.open_read_with_password(&target.path, source)?;
        let mut writer = std::io::BufWriter::new(std::fs::File::create(&target.dest)?);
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
            report(done_bytes + written, &target.name);
        }
        writer.flush()?;
        Ok(written)
    }
}

impl FileJob for DiffFetchJob {
    fn op_type(&self) -> usize {
        file_op::FETCH_FOR_DIFF
    }

    /// 読み取りと一時ファイルへの書き出しだけで、他のファイル操作をブロックすべきでない。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let total_bytes: u64 = self.targets.iter().map(|t| t.size).sum();
        let total_items = self.targets.len();
        let mut done_bytes = 0u64;
        for (processed_items, target) in self.targets.iter().enumerate() {
            let report = |bytes: u64, name: &str| {
                (ctx.progress)(ProgressInfo {
                    total_items,
                    processed_items,
                    total_bytes,
                    // 一覧のサイズは古いことがあり、読めた量が上回ると割合が 100% を超える。
                    processed_bytes: bytes.min(total_bytes),
                    current_item_name: name.to_string(),
                    byte_scope: ByteProgressScope::Job,
                })
            };
            report(done_bytes, &target.name);
            let written = Self::fetch_one(target, ctx, &report, done_bytes).map_err(|e| {
                if !matches!(e, AppError::OperationCancelled) {
                    log::warn!("差分ツール用の取得に失敗: {}: {e}", target.path.display());
                }
                e
            })?;
            done_bytes += written.max(target.size);
        }
        Ok(())
    }
}
