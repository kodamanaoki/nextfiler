use crate::domain::error::AppError;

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
                AppError::InternalError(format!("async thread panicked: {msg}").into())
            })
        }),
        Err(_) => {
            // tokioコンテキストが存在しない場合（ワーカースレッド等）、新しくランタイムを作成して実行する
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            Ok(rt.block_on(future))
        }
    }
}
