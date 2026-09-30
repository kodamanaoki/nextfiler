//! 所有ランタイムへの同期橋渡し（#539 / #1324）。
//!
//! SFTP は russh の async を、プロバイダーが所有する専用 tokio ランタイム上で `block_on` して
//! 同期の [`FileSystem`](crate::domain::FileSystem) 契約へ橋渡しする。呼び出し元のスレッドには
//! 2 種類ある:
//!
//! - **JobManager のプレーンな OS スレッド** — ランタイムコンテキストの外なので、所有ランタイムで
//!   そのまま `block_on` してよい。
//! - **UI スレッド** — アプリは `#[tokio::main]`（＝ `rt.block_on(async { .. })`）なので、UI
//!   スレッドは**常にランタイムを駆動中**。ここで `Runtime::block_on` を呼ぶと
//!   「Cannot start a runtime from within a runtime」でパニックし、Win32 の FFI 越しには
//!   巻き戻せないためプロセスごと abort する（#1324）。
//!
//! UI スレッドから同期 API を呼ぶ経路は 1 つではない——`clipboardcopy`（#874）と外部への
//! D&D（#597）はどちらも選択項目ごとに [`FileSystem::get_item`](crate::domain::FileSystem::get_item)
//! を UI スレッドで同期に呼ぶ——ため、入口ごとに避けるのではなく**橋渡しの収束点であるここ**で
//! 吸収する（入口ごとのガードは入口が増えるたびに再発する）。
//!
//! 他の非同期 FS がこの罠を踏まないのは、クラウド系（WebDAV/S3/Graph/GDrive/Box/Dropbox）が
//! [`block_on_async`](crate::infrastructure::async_utils::block_on_async) 経由で同じ退避を
//! 済ませており、FTP（suppaftp）が同期でそもそも tokio を挟まないため。自前ランタイムを
//! 直接 `block_on` するのは SFTP だけだった。
//!
//! 同じ文脈の問題は**ランタイムの drop** にもある（#2350）。所有ランタイムは
//! [`SftpConnections`](super::connections::SftpConnections) から provider・Reader・Writer へ `Arc`
//! で配られ、最後の参照がどこで落ちるかは経路次第——終了時は UI スレッドの `#[tokio::main]` の
//! 内側で共有サービスごと落ちる。素の `Runtime` をそこで drop すると終了待ちが
//! 「Cannot drop a runtime in a context where blocking is not allowed」でパニックし、やはり
//! FFI 越しに abort する。drop 経路ごとに避けるのではなく、所有型 [`SftpRuntime`] の `Drop` で
//! 吸収する。

use std::future::Future;
use std::ops::Deref;
use tokio::runtime::Runtime;

/// SFTP の所有ランタイム。drop する文脈を問わない（#2350）。
///
/// ランタイムを駆動中の文脈（`Handle::try_current()` が成功する）で落ちたときは
/// [`Runtime::shutdown_background`] で**待たずに**止める。待つ drop はそこでパニックするため。
/// それ以外の文脈では通常の drop（ブロッキングタスクの終了を待つ）のまま。
///
/// 待たない側ではワーカースレッドを join せず、走行中の russh セッションタスクも打ち切る。
/// 今そこへ落ちるのは終了時だけなので実害は無いが、実行中の UI スレッドで最後の参照を
/// 手放す経路（接続キャッシュの全消去など）を足すなら、セッションの後始末が済む前に
/// 止まることを前提にすること。
pub(crate) struct SftpRuntime(Option<Runtime>);

impl SftpRuntime {
    pub(crate) fn new(runtime: Runtime) -> Self {
        Self(Some(runtime))
    }
}

impl Deref for SftpRuntime {
    type Target = Runtime;

    fn deref(&self) -> &Runtime {
        // `None` になるのは `drop` の中だけ。
        self.0.as_ref().expect("SftpRuntime used after drop")
    }
}

impl Drop for SftpRuntime {
    fn drop(&mut self) {
        let Some(runtime) = self.0.take() else {
            return;
        };
        // `block_on` と同じく、`Runtime::enter()` でハンドルだけ張った文脈とは区別できないので
        // 安全側（待たない）へ倒す。
        if tokio::runtime::Handle::try_current().is_ok() {
            runtime.shutdown_background();
        } else {
            drop(runtime);
        }
    }
}

/// `runtime` 上で `fut` を同期実行する。呼び出しスレッドがランタイムを駆動中なら、
/// コンテキスト外のスクラッチスレッドへ退避して待つ。
///
/// スクラッチスレッド側のパニックは [`resume_unwind`](std::panic::resume_unwind) でそのまま
/// 呼び出し元へ伝える（ペイロードを潰さない）。
pub(crate) fn block_on<F>(runtime: &Runtime, fut: F) -> F::Output
where
    F: Future + Send,
    F::Output: Send,
{
    // `Handle::try_current()` はランタイムを「駆動中」のスレッドに加えて、`Runtime::enter()` で
    // ハンドルだけ張ったスレッドでも成功する。後者は `Runtime::block_on` を呼んでもパニック
    // しないが、区別する手段が無いので安全側（スクラッチスレッド）へ倒す。
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|scope| {
            scope
                .spawn(|| runtime.block_on(fut))
                .join()
                .unwrap_or_else(|payload| std::panic::resume_unwind(payload))
        })
    } else {
        runtime.block_on(fut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::runtime::Builder;

    fn multi_thread_runtime() -> SftpRuntime {
        SftpRuntime::new(
            Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap(),
        )
    }

    /// 終了時の UI スレッド（`#[tokio::main]` の内側）で最後の参照が落ちる経路（#2350）。
    /// 素の `Runtime` なら「Cannot drop a runtime in a context where blocking is not allowed」で
    /// パニックする。
    #[tokio::test]
    async fn dropping_sftp_runtime_inside_async_context_does_not_panic() {
        let runtime = multi_thread_runtime();
        runtime.spawn(async { tokio::time::sleep(Duration::from_secs(60)).await });
        drop(runtime);
    }

    /// ランタイム外の文脈（ジョブスレッド等）では従来どおり終了を待つ——待たない drop へ
    /// 一律に倒していないこと。
    #[test]
    fn dropping_sftp_runtime_outside_async_context_waits_for_blocking_tasks() {
        let runtime = multi_thread_runtime();
        let finished = Arc::new(AtomicBool::new(false));
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let flag = finished.clone();
        runtime.spawn_blocking(move || {
            started_tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            flag.store(true, Ordering::SeqCst);
        });
        started_rx.recv().unwrap();
        drop(runtime);
        assert!(
            finished.load(Ordering::SeqCst),
            "drop outside a runtime context must wait for blocking tasks"
        );
    }
}
