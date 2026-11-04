use crate::domain::error::{AppError, ErrorDetail};

pub(crate) fn block_on_async<F, R>(future: F) -> Result<R, AppError>
where
    F: std::future::Future<Output = R> + Send,
    R: Send,
{
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => std::thread::scope(|s| {
            s.spawn(move || rt.block_on(future)).join().map_err(|e| {
                let msg = e
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| e.downcast_ref::<String>().map(|s| s.as_str()))
                    .unwrap_or("<unknown panic>");
                AppError::InternalError(ErrorDetail::with_diagnostic(
                    "error-detail-unexpected-state",
                    format!("async thread panicked: {msg}"),
                ))
            })
        }),
        Err(_) => {
            // When no tokio context exists (e.g. a worker thread), create a new runtime and run on
            // it
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            Ok(rt.block_on(future))
        }
    }
}
