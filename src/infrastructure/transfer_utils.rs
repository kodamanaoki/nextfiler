use crate::domain::error::AppError;
use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
use std::sync::atomic::Ordering;

/// Callback type alias: an `Option` wrapper around the progress notification function
pub type ProgressCallback<'a> = Option<&'a (dyn Fn(ProgressInfo) + Send + Sync)>;

/// Notifies `ProgressInfo` when a progress callback is set.
///
/// `byte_scope` gives the byte values their meaning (#904). If a stand-in scale that does not
/// carry real bytes forgets to pass [`ByteProgressScope::Ratio`], the transfer speed is computed
/// from those stand-in values.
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

/// Returns `AppError::OperationCancelled` when the cancellation token is set
pub fn check_cancellation(token: Option<&std::sync::atomic::AtomicBool>) -> Result<(), AppError> {
    if let Some(token) = token
        && token.load(Ordering::Relaxed)
    {
        return Err(AppError::OperationCancelled);
    }
    Ok(())
}
