use crate::domain::error::AppError;
use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
use std::sync::atomic::Ordering;

/// コールバック型エイリアス：進捗通知関数の `Option` ラッパー
pub type ProgressCallback<'a> = Option<&'a (dyn Fn(ProgressInfo) + Send + Sync)>;

/// 進捗コールバックが設定されている場合に `ProgressInfo` を通知する。
///
/// `byte_scope` はバイト値の意味づけ（#904）。実バイトを載せない代用スケールで
/// [`ByteProgressScope::Ratio`] を渡し忘れると、転送速度がその代用値から算出されてしまう。
pub fn notify_progress(
    callback: ProgressCallback<'_>,
    total_items: usize,
    processed_items: usize,
    total_bytes: u64,
    processed_bytes: u64,
    current_item_name: String,
    byte_scope: ByteProgressScope,
) {
    if let Some(cb) = callback {
        cb(ProgressInfo {
            total_items,
            processed_items,
            total_bytes,
            processed_bytes,
            current_item_name,
            byte_scope,
        });
    }
}

/// キャンセルトークンが立っている場合に `AppError::OperationCancelled` を返す
pub fn check_cancellation(token: Option<&std::sync::atomic::AtomicBool>) -> Result<(), AppError> {
    if let Some(token) = token
        && token.load(Ordering::Relaxed)
    {
        return Err(AppError::OperationCancelled);
    }
    Ok(())
}
