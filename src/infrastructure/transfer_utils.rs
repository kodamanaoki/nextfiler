use crate::domain::error::AppError;
use crate::domain::file_system::ProgressInfo;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

/// コールバック型エイリアス：進捗通知関数の `Option` ラッパー
pub type ProgressCallback<'a> = Option<&'a (dyn Fn(ProgressInfo) + Send + Sync)>;

/// 進捗コールバックが設定されている場合に `ProgressInfo` を通知する
pub fn notify_progress(
    callback: ProgressCallback<'_>,
    total_items: usize,
    processed_items: usize,
    total_bytes: u64,
    processed_bytes: u64,
    current_item_name: String,
) {
    if let Some(cb) = callback {
        cb(ProgressInfo {
            total_items,
            processed_items,
            total_bytes,
            processed_bytes,
            current_item_name,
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

/// `dest` と `item_name` を結合して転送先パスを作る。
/// `dest` が `https://` で始まる URL の場合はスラッシュ結合、
/// それ以外はローカルパス結合を使う。
pub fn build_target_path(dest: &Path, item_name: &str) -> PathBuf {
    let s = dest.to_string_lossy();
    if s.starts_with("https://") {
        PathBuf::from(format!("{}/{}", s.trim_end_matches('/'), item_name))
    } else {
        dest.join(item_name)
    }
}
