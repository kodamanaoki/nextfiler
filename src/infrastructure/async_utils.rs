pub(crate) fn block_on_async<F, R>(future: F) -> R
where
    F: std::future::Future<Output = R> + Send,
    R: Send,
{
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => std::thread::scope(|s| s.spawn(move || rt.block_on(future)).join().unwrap()),
        Err(_) => {
            // tokioコンテキストが存在しない場合（ワーカースレッド等）、新しくランタイムを作成して実行する
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(future)
        }
    }
}
