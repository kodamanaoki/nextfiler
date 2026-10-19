//! 画像ファイルを回して書き戻すジョブ（#2016）。
//!
//! 回転そのもの（WIC・JPEG の無劣化判定・原子的な置き換え）は [`ImageRotator`] の実装が担う。
//! ここはジョブの器——進捗とキャンセル・結果の振り分け・部分失敗の集計——に徹する。
//!
//! 無劣化で回せない JPEG（`NeedsReencode`）と対象外形式（`Unsupported`）は**失敗ではない**。
//! 触らずに結果へ振り分け、件数は UI が別に出す。

use super::file_op;
use super::jobs::{FileJob, JobContext, bulk_change_result, report_named_item_progress};
use crate::application::image_rotate::{ImageRotator, QuarterTurn, RotateMode, RotateResult};
use crate::domain::error::AppError;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

/// 回す 1 ファイル。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RotateTarget {
    pub path: PathBuf,
    /// 表示名。
    pub name: String,
}

/// 回転ジョブの途中経過と結果。エラーで終わっても、そこまでの分は書いてある。
#[derive(Default, Debug, Clone)]
pub struct RotateImagesOutcome {
    /// 実際に回したファイルのパス（入力の綴りのまま。Undo 記録の材料）。
    pub rotated: Vec<PathBuf>,
    /// 無劣化では回せず触らなかった項目（再エンコードを頼み直すため target ごと持つ）。
    pub needs_reencode: Vec<RotateTarget>,
    /// 対象外の形式だった項目の表示名。
    pub unsupported: Vec<String>,
    /// JPEG を再エンコードして回した項目の表示名。
    pub reencoded: Vec<String>,
}

/// 画像ファイルを回して書き戻すジョブ。失敗した項目は飛ばして続行し、集計して返す
/// （[`bulk_change_result`]）。接続そのものを失ったら残りは試さない。
pub struct RotateImagesJob {
    pub items: Vec<RotateTarget>,
    pub turn: QuarterTurn,
    pub mode: RotateMode,
    pub rotator: Arc<dyn ImageRotator>,
    pub outcome: Arc<Mutex<RotateImagesOutcome>>,
}

impl FileJob for RotateImagesJob {
    fn op_type(&self) -> usize {
        file_op::ROTATE_IMAGES
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let total = self.items.len();
        let mut outcome = RotateImagesOutcome::default();
        let mut failures: Vec<(String, AppError)> = Vec::new();
        let mut untried: Vec<String> = Vec::new();
        let mut cancelled = false;
        for (i, item) in self.items.iter().enumerate() {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            report_named_item_progress(ctx, total, i, item.name.clone());
            match self.rotator.rotate(&item.path, self.turn, self.mode) {
                Ok(RotateResult::Rotated { reencoded }) => {
                    outcome.rotated.push(item.path.clone());
                    if reencoded {
                        outcome.reencoded.push(item.name.clone());
                    }
                }
                Ok(RotateResult::NeedsReencode) => outcome.needs_reencode.push(item.clone()),
                Ok(RotateResult::Unsupported) => outcome.unsupported.push(item.name.clone()),
                Err(AppError::OperationCancelled) => {
                    cancelled = true;
                    break;
                }
                Err(e) => {
                    let lost = crate::domain::connection_provider::is_connection_lost(&e);
                    log::warn!("画像の回転に失敗: {}: {e}", item.path.display());
                    failures.push((item.name.clone(), e));
                    if lost {
                        untried = self.items[i + 1..]
                            .iter()
                            .map(|it| it.name.clone())
                            .collect();
                        break;
                    }
                }
            }
        }
        // 回した実体があることを、成否と独立して完了通知へ載せる。部分失敗・キャンセルで `Err` に
        // 終わっても履歴に記録が積まれ古い Redo が捨てられるようにするため（積まないと直後の `Z` が
        // 一つ前の無関係な操作を取り消す）。`items` は回せたパスの対（属性一括変更と同じ形）。
        *ctx.transfer_undo.borrow_mut() = Some(crate::application::job_manager::TransferUndoInfo {
            items: outcome
                .rotated
                .iter()
                .map(|p| (p.clone(), p.clone()))
                .collect(),
            changed_any: !outcome.rotated.is_empty(),
            clean: failures.is_empty() && untried.is_empty() && !cancelled,
            ..Default::default()
        });
        *self.outcome.lock().unwrap_or_else(|e| e.into_inner()) = outcome;
        bulk_change_result(
            total == 1,
            failures,
            untried,
            cancelled,
            |names, cause, mixed| AppError::ImageNotRotated {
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
            .map(|i| SubjectItem::of(i.name.clone(), &i.path));
        Some(OperationSubjects::new(items, None))
    }
}
