//! テキストの文字コード・改行コードの分析ジョブと一括変換ジョブ（#1369）。
//!
//! 判定・復号・符号化そのものは [`crate::application::text_convert`] の純関数が担う。ここは
//! ジョブの器——FS の読み書き・`.bak` の確保・進捗とキャンセル・部分失敗の集計——に徹する。
//!
//! # 書き換えの手順（元を壊さない順）
//!
//! 1. 全体を読み、変換後のバイト列を**先に**組む（表せない文字・読めないバイト列はここで
//!    失敗する。元には触れていない）。
//! 2. 元のバイト列を `.bak` へ書く。`.bak` の名前は `create_file` の排他的な確保で決める
//!    （既存の `.bak` は決して上書きしない。空き名が出るまで `(2)` `(3)` …と進む）。
//! 3. [`open_overwrite_existing`](crate::domain::file_system::WritableFileSystem::open_overwrite_existing)
//!    で元を置き換える。**open の失敗**は元がまだ無傷なので `.bak` を片付ける。**open 後の書き込みの
//!    失敗**は元が壊れた可能性があるので、利用者が `keep_backup` を外していても `.bak` を残す。
//!
//! 変更なしの項目は読むだけで、`.bak` も作らず書きもしない（mtime を動かさない）。
//!
//! 作成は排他的な新規作成を保証できる FS だけ（チェックサムファイルの作成と同じ理由。
//! [`WritableFileSystem::supports_exclusive_create`](crate::domain::file_system::WritableFileSystem::supports_exclusive_create)）。

use super::file_op;
use super::jobs::{FileJob, JobContext, JobLane, bulk_change_result, report_named_item_progress};
use crate::application::file_hash::HashTarget;
use crate::application::file_split::{cleanup, writable};
use crate::application::preview::TextEncoding;
use crate::application::text_convert::{
    ConvertPlan, Detection, EolTarget, Exclusion, SAMPLE_BYTES, TEXT_CONVERT_MAX_BYTES,
    TargetEncoding, detect, plan_conversion,
};
use crate::domain::FileSystem;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::WritableFileSystem;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

/// 空き名を探す `.bak` の候補数の上限。
const BAK_NAME_ATTEMPTS: usize = 1000;

/// 1 ファイルの分析結果。
#[derive(Clone, Debug)]
pub struct AnalyzedText {
    pub target: HashTarget,
    pub detection: Detection,
    /// 先頭 [`SAMPLE_BYTES`] までの生バイト列。変換元を選び直したときの「冒頭」列の復号に使う。
    pub sample: Vec<u8>,
    /// 読めなかった（`detection.exclusion == Some(Unreadable)`）ときの理由。表示時に解決する
    /// ため文言でなくキーと引数のまま運ぶ（`ErrorDetail` の規約）。
    pub error: Option<ErrorDetail>,
}

/// 変換する 1 ファイルと、それを読む文字コード。
#[derive(Clone, Debug)]
pub struct ConvertItem {
    pub target: HashTarget,
    pub source: TextEncoding,
}

/// 変換ジョブの途中経過と結果。エラーで終わっても、そこまでの分は書いてある。
#[derive(Default, Debug, Clone)]
pub struct ConvertTextOutcome {
    /// 書き換えた項目の表示名。
    pub converted: Vec<String>,
    /// 出力が元と同じで書かなかった項目の表示名。
    pub unchanged: Vec<String>,
    /// 残した `.bak` の名前。
    pub backups: Vec<String>,
    /// 書き込み途中の失敗で、`keep_backup = false` でも残した `.bak` の名前。
    pub preserved_backups: Vec<String>,
}

/// 上限 +1 バイトまで読み、超えたら `None`。
fn read_limited(fs: &dyn FileSystem, path: &Path) -> Result<Option<Vec<u8>>, AppError> {
    let mut reader = fs.open_read(path)?;
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(TEXT_CONVERT_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(AppError::Io)?;
    Ok((bytes.len() as u64 <= TEXT_CONVERT_MAX_BYTES).then_some(bytes))
}

/// 文字コードと改行コードを調べるだけのジョブ（読み取りのみ）。
///
/// 読み取りしかしないので `Concurrent` レーン。**キャンセル以外で `Err` を返さない**——
/// 読めないファイルは結果の行（`Unreadable`）に畳み、他の結果を捨てない。
pub struct AnalyzeTextJob {
    pub items: Vec<HashTarget>,
    pub fs: Arc<dyn FileSystem>,
    /// BOM も UTF-8 の妥当性も無い本文を読む候補。投入する側がシステムの ANSI コードページから
    /// 決めて渡す（application 層は `GetACP` を引かない）。
    pub ansi: TextEncoding,
    /// 入力と同じ順で書かれる。キャンセルされたときは処理済みの分まで。
    pub outcome: Arc<Mutex<Vec<AnalyzedText>>>,
}

impl AnalyzeTextJob {
    fn analyze_one(&self, item: &HashTarget) -> Result<AnalyzedText, AppError> {
        let excluded = |reason: Exclusion, sample: Vec<u8>, error: Option<ErrorDetail>| {
            Ok(AnalyzedText {
                target: item.clone(),
                detection: Detection::excluded(reason),
                sample,
                error,
            })
        };
        // 一覧のサイズは古いことがあるが、明らかに大きいものは開きもしない。
        if item.size > TEXT_CONVERT_MAX_BYTES {
            return excluded(Exclusion::TooLarge, Vec::new(), None);
        }
        match read_limited(self.fs.as_ref(), &item.path) {
            Ok(Some(bytes)) => {
                let sample = bytes[..bytes.len().min(SAMPLE_BYTES)].to_vec();
                Ok(AnalyzedText {
                    target: item.clone(),
                    detection: detect(&bytes, self.ansi),
                    sample,
                    error: None,
                })
            }
            Ok(None) => excluded(Exclusion::TooLarge, Vec::new(), None),
            Err(AppError::OperationCancelled) => Err(AppError::OperationCancelled),
            Err(e) => {
                log::warn!("テキストの分析で読めない: {}: {e}", item.path.display());
                excluded(Exclusion::Unreadable, Vec::new(), Some(e.as_detail()))
            }
        }
    }
}

impl FileJob for AnalyzeTextJob {
    fn op_type(&self) -> usize {
        file_op::ANALYZE_TEXT
    }

    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let total = self.items.len();
        let mut results = Vec::with_capacity(total);
        let mut cancelled = false;
        for (i, item) in self.items.iter().enumerate() {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            report_named_item_progress(ctx, total, i, item.name.clone());
            match self.analyze_one(item) {
                Ok(analyzed) => results.push(analyzed),
                Err(_) => {
                    cancelled = true;
                    break;
                }
            }
        }
        *self.outcome.lock().unwrap_or_else(|e| e.into_inner()) = results;
        if cancelled {
            Err(AppError::OperationCancelled)
        } else {
            Ok(())
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

/// 文字コード・改行コードを変換して元のファイルを書き換えるジョブ。
///
/// 手順と理由はモジュールドキュメント。失敗した項目は飛ばして続行し、集計して返す
/// （[`bulk_change_result`]）。接続そのものを失ったら残りは試さず、変換できなかった項目に含める。
pub struct ConvertTextJob {
    pub items: Vec<ConvertItem>,
    pub fs: Arc<dyn FileSystem>,
    pub target: TargetEncoding,
    pub eol: EolTarget,
    /// 成功した項目の `.bak` を残すか。書き込み途中で失敗した項目の `.bak` は、これに関係なく残す。
    pub keep_backup: bool,
    pub outcome: Arc<Mutex<ConvertTextOutcome>>,
}

/// `.bak` を確保する。`create_file` が `AlreadyExists` を返す間は次の候補へ進み、既存を上書きしない。
fn reserve_backup(
    w: &dyn WritableFileSystem,
    parent: &Path,
    name: &str,
) -> Result<(std::path::PathBuf, String), AppError> {
    for n in 1..=BAK_NAME_ATTEMPTS {
        let candidate = if n == 1 {
            format!("{name}.bak")
        } else {
            format!("{name} ({n}).bak")
        };
        match w.create_file(parent, &candidate, None) {
            Ok(path) => return Ok((path, candidate)),
            Err(AppError::AlreadyExists(_)) => continue,
            Err(e) => return Err(e),
        }
    }
    Err(AppError::AlreadyExists(format!("{name}.bak")))
}

impl ConvertTextJob {
    /// 1 項目を変換する。書き換えたら `true`、変更なしなら `false`。
    fn convert_one(
        &self,
        w: &dyn WritableFileSystem,
        item: &ConvertItem,
        outcome: &mut ConvertTextOutcome,
    ) -> Result<bool, AppError> {
        let path = &item.target.path;
        let name = &item.target.name;
        let raw = read_limited(self.fs.as_ref(), path)?.ok_or(AppError::TextFileTooLarge {
            limit_mib: TEXT_CONVERT_MAX_BYTES / (1024 * 1024),
        })?;
        let output = match plan_conversion(&raw, item.source, self.target, self.eol)? {
            ConvertPlan::Unchanged => return Ok(false),
            ConvertPlan::Rewrite(output) => output,
        };

        let parent = self.fs.parent(path).ok_or(AppError::Unsupported)?;
        let (bak, bak_name) = reserve_backup(w, &parent, name)?;
        let backed_up = (|| -> Result<(), AppError> {
            let mut writer = w.open_write(&bak, Some(raw.len() as u64), None, None)?;
            writer.write_all(&raw).map_err(AppError::Io)?;
            writer.flush().map_err(AppError::from_io)?;
            Ok(())
        })();
        if let Err(e) = backed_up {
            cleanup(w, &[bak]);
            return Err(e);
        }

        // open の失敗は元が無傷なので `.bak` を片付ける。
        let mut writer = match w.open_overwrite_existing(path) {
            Ok(writer) => writer,
            Err(e) => {
                cleanup(w, &[bak]);
                return Err(e);
            }
        };
        // ここから先の失敗は元が壊れた可能性がある。`.bak` が唯一の復元手段なので必ず残す。
        let written = writer
            .write_all(&output)
            .and_then(|()| writer.flush())
            .map_err(AppError::from_io);
        drop(writer);
        if let Err(e) = written {
            outcome.preserved_backups.push(bak_name);
            return Err(e);
        }

        if self.keep_backup {
            outcome.backups.push(bak_name);
        } else {
            cleanup(w, &[bak]);
        }
        Ok(true)
    }
}

impl FileJob for ConvertTextJob {
    fn op_type(&self) -> usize {
        file_op::CONVERT_TEXT
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let w = writable(self.fs.as_ref())?;
        // `.bak` は `create_file` で確保したものだけを自分の物として扱う。既存を拒否する
        // `create_file` でしか成り立たないので、宣言の無い FS では始めない。
        if !w.supports_exclusive_create() {
            return Err(AppError::Unsupported);
        }
        let total = self.items.len();
        let mut outcome = ConvertTextOutcome::default();
        let mut failures: Vec<(String, AppError)> = Vec::new();
        let mut untried: Vec<String> = Vec::new();
        let mut cancelled = false;
        for (i, item) in self.items.iter().enumerate() {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            report_named_item_progress(ctx, total, i, item.target.name.clone());
            match self.convert_one(w, item, &mut outcome) {
                Ok(true) => outcome.converted.push(item.target.name.clone()),
                Ok(false) => outcome.unchanged.push(item.target.name.clone()),
                Err(e) => {
                    let lost = crate::domain::connection_provider::is_connection_lost(&e);
                    log::warn!("テキストの変換に失敗: {}: {e}", item.target.path.display());
                    failures.push((item.target.name.clone(), e));
                    if lost {
                        // 接続そのものを失った。残りを 1 件ずつ再接続・再認証させない。
                        untried = self.items[i + 1..]
                            .iter()
                            .map(|it| it.target.name.clone())
                            .collect();
                        break;
                    }
                }
            }
        }
        // 実体を書き換えた（書き換えの途中で失敗したものを含む）ことを、成否と独立して完了通知へ
        // 載せる。部分失敗・キャンセルで `Err` に終わっても、履歴に記録が積まれ古い Redo が
        // 捨てられるようにするため——積まないと直後の `Z` が一つ前の無関係な操作を取り消し、
        // 古い Redo が書き換え済みの実体へ当たる（`UndoController::has_mutation_evidence`）。
        let changed_any = !outcome.converted.is_empty() || !outcome.preserved_backups.is_empty();
        *ctx.transfer_undo.borrow_mut() = Some(crate::application::job_manager::TransferUndoInfo {
            changed_any,
            clean: failures.is_empty() && untried.is_empty() && !cancelled,
            ..Default::default()
        });
        *self.outcome.lock().unwrap_or_else(|e| e.into_inner()) = outcome;
        bulk_change_result(
            total == 1,
            failures,
            untried,
            cancelled,
            |names, cause, mixed| AppError::TextNotConverted {
                names,
                cause,
                mixed,
            },
        )
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .items
            .iter()
            .map(|i| SubjectItem::of(i.target.name.clone(), &i.target.path));
        Some(OperationSubjects::new(items, None))
    }
}
