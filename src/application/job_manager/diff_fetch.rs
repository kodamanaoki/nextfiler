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
//! # 用途（[`FetchPurpose`]）
//!
//! 同じ取得を、リモートファイルの編集（#1458）も使う。違いは 2 点だけ。
//!
//! - 差分用の一時ファイルは**読み取り専用**にして、ツールでの編集が黙って捨てられるのを止める。
//!   編集用は編集して保存するのが目的なので読み取り専用にしない。
//! - 編集用は取得した内容の SHA-256 を [`DiffFetchTarget::digest`] へ返す。保存を検知したときに
//!   「取得時から内容が変わったか」を比べる基準で、書き出しのループで一緒に計算する（取得後に
//!   読み直すと大きなファイルでもう一度全体を読むことになる）。
//!
//! - 開く用（#2880）は、関連付けのアプリで開くための取得。差分用と同じく**読み取り専用**にし、
//!   SHA-256 は計算しない。一覧がサイズを持たない経路があるので、進捗の総量は取得元の
//!   `get_item` から引く。関連付けのアプリがプログラムやスクリプトをそのまま起動するので、
//!   読み取り専用にする前に取得元の `fetched_copy_zone` のゾーンで Mark of the Web を付ける
//!   （#2896。差分用・編集用には付けない）。書けなければコピーを消して失敗させる。
//!
//! 完了通知の `op_type` は用途で分ける（`FETCH_FOR_DIFF` / `FETCH_FOR_EDIT` / `FETCH_FOR_OPEN`）。受け取る UI の
//! 側が違うので、同じ値だと取り違える。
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
use sha2::{Digest as _, Sha256};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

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
    /// 取得した内容の SHA-256 の返し先（編集用のみ。差分用は `None`）。成功時にだけ書かれる。
    /// 失敗・キャンセルでは空のまま——呼び出し側は完了通知の結果で成否を見てから読むこと。
    pub digest: Option<Arc<OnceLock<[u8; 32]>>>,
}

/// 取得の用途（#1458）。後処理と完了通知の種別が変わる（モジュール doc を参照）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchPurpose {
    /// 差分ツールへ渡す（#1382）。取得後に読み取り専用にする。
    Diff,
    /// 外部エディターで編集する（#1458）。読み取り専用にせず、内容の SHA-256 を返す。
    Edit,
    /// 関連付けのアプリで開く（#2880）。取得後に Mark of the Web を付け（#2896）、読み取り専用に
    /// する（差分用と同じ）。
    Open,
}

pub struct DiffFetchJob {
    pub targets: Vec<DiffFetchTarget>,
    pub purpose: FetchPurpose,
}

impl DiffFetchJob {
    /// 1 件を取得する。途中で失敗・キャンセルしたら書きかけを消して `Err`。
    fn fetch_one(
        target: &DiffFetchTarget,
        ctx: &JobContext,
        report: &dyn Fn(u64, &str),
        done_bytes: u64,
        purpose: FetchPurpose,
    ) -> Result<u64, AppError> {
        if let Some(parent) = target.dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let result = Self::copy_into(target, ctx, report, done_bytes, purpose)
            .and_then(|(written, digest)| Self::finish(target, purpose, digest).map(|()| written));
        match result {
            Ok(written) => Ok(written),
            // 後処理（マーク・読み取り専用）の失敗も書きかけと同じに消す。マークの無いコピーを
            // 残すと、開く経路の外（利用者が一時フォルダーから直接開く）で警告なしに起動する。
            Err(e) => {
                let _ = std::fs::remove_file(&target.dest);
                Err(e)
            }
        }
    }

    /// 書き終えたコピーの後処理（用途ごと）。
    fn finish(
        target: &DiffFetchTarget,
        purpose: FetchPurpose,
        digest: Option<[u8; 32]>,
    ) -> Result<(), AppError> {
        match purpose {
            FetchPurpose::Diff | FetchPurpose::Open => {
                // 開く用は関連付けのアプリ（プログラムやスクリプトならそれ自身）が起動するので、
                // 出所のゾーンで Mark of the Web を付ける（#2896）。読み取り専用のファイルには
                // ストリームを書けないので、その前に書く。差分用はツールが読むだけで実行しない。
                if purpose == FetchPurpose::Open
                    && let Some(zone) = target.fs.fetched_copy_zone(&target.path)
                {
                    crate::infrastructure::zone_identifier::write(&target.dest, zone)?;
                }
                // 読み取り専用にする。一時ファイルを差分ツールで編集して保存しても元へは戻らない
                // ので、保存の時点でツールに止めさせる（WinMerge は上書きするかを尋ねる。属性を
                // 画面に出すかはツール次第で、WinMerge は出さない）。
                let mut permissions = std::fs::metadata(&target.dest)?.permissions();
                permissions.set_readonly(true);
                std::fs::set_permissions(&target.dest, permissions)?;
            }
            FetchPurpose::Edit => {
                // 編集用は書き込み可能なまま渡す（マークも付けない。Office の保護ビューが編集を
                // 止める）。内容の指紋は、取得が済んだこの時点で確定する。
                if let (Some(slot), Some(digest)) = (&target.digest, digest) {
                    let _ = slot.set(digest);
                }
            }
        }
        Ok(())
    }

    fn copy_into(
        target: &DiffFetchTarget,
        ctx: &JobContext,
        report: &dyn Fn(u64, &str),
        done_bytes: u64,
        purpose: FetchPurpose,
    ) -> Result<(u64, Option<[u8; 32]>), AppError> {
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
        // 編集用だけ、書き出す内容の SHA-256 を一緒に計算する。
        let mut hasher = (purpose == FetchPurpose::Edit).then(Sha256::new);
        loop {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buffer[..n])?;
            if let Some(hasher) = hasher.as_mut() {
                hasher.update(&buffer[..n]);
            }
            written += n as u64;
            report(done_bytes + written, &target.name);
        }
        writer.flush()?;
        Ok((written, hasher.map(|h| h.finalize().into())))
    }
}

impl FileJob for DiffFetchJob {
    fn op_type(&self) -> usize {
        match self.purpose {
            FetchPurpose::Diff => file_op::FETCH_FOR_DIFF,
            FetchPurpose::Edit => file_op::FETCH_FOR_EDIT,
            FetchPurpose::Open => file_op::FETCH_FOR_OPEN,
        }
    }

    /// 読み取りと一時ファイルへの書き出しだけで、他のファイル操作をブロックすべきでない。
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 開く用は呼び出し側がサイズを持たないことがあるので、取得元に 1 回だけ尋ねる
        // （失敗したら一覧のサイズのまま。取得自体は止めない）。
        let total_bytes: u64 = self
            .targets
            .iter()
            .map(|t| {
                if self.purpose == FetchPurpose::Open
                    && let Ok(item) = t.fs.get_item(&t.path)
                {
                    item.size
                } else {
                    t.size
                }
            })
            .sum();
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
            let written =
                Self::fetch_one(target, ctx, &report, done_bytes, self.purpose).map_err(|e| {
                    if !matches!(e, AppError::OperationCancelled) {
                        log::warn!(
                            "{}用の取得に失敗: {}: {e}",
                            match self.purpose {
                                FetchPurpose::Diff => "差分ツール",
                                FetchPurpose::Edit => "編集",
                                FetchPurpose::Open => "開く",
                            },
                            target.path.display()
                        );
                    }
                    e
                })?;
            done_bytes += written.max(target.size);
        }
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}
