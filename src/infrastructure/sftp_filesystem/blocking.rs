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

use std::future::Future;
use tokio::runtime::Runtime;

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
