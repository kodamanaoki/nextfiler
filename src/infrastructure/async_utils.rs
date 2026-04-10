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

/// 失敗した非同期処理を指数バックオフ付きで最大 `max_retries` 回リトライする。
///
/// `f` が `Err` を返した場合、次の試行まで `500ms × attempt` 待機する。
/// `max_retries` 回すべて失敗した場合は最後の `Err` をそのまま返す。
pub(crate) async fn with_retry<F, Fut, T>(max_retries: u32, f: F) -> std::io::Result<T>
where
    F: Fn(u32) -> Fut,
    Fut: std::future::Future<Output = std::io::Result<T>>,
{
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        match f(attempt).await {
            Ok(v) => return Ok(v),
            Err(e) if attempt < max_retries => {
                tokio::time::sleep(std::time::Duration::from_millis(
                    500 * u64::from(attempt),
                ))
                .await;
                let _ = e;
            }
            Err(e) => return Err(e),
        }
    }
}
