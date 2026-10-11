//! 起動した外部プロセスの終了を、別スレッドで待って知らせる（#1458）。
//!
//! リモートファイルの編集で、エディターが閉じたらセッション（一時コピーと監視）を締めるために
//! 使う。待つのはプロセスハンドルで、`WaitForMultipleObjects` に **プロセスと停止イベントの
//! 2 本**を渡す。停止イベントがあるので、アプリ側の都合（セッションを先に締める・アプリ終了）
//! で待ちをいつでも止められる——プロセスだけを `INFINITE` で待つと、エディターが閉じない限り
//! スレッドが返らず、`Drop` の join で UI スレッドが固まる。
//!
//! 通知は**プロセス側が先に立ったときだけ**。停止で抜けたときは `on_exit` を呼ばない
//! （締める側が自分で後始末するので、二重に締めない）。
//!
//! # Send の扱い
//!
//! `stop_event` は `HANDLE` でなく `isize` で持つ（[`DirectoryWatcher`] と同じ。
//! `unsafe impl Send` を書かず自動導出に任せる）。別スレッドから行う操作は `SetEvent` だけで、
//! スレッド安全。プロセスハンドルも整数にしてワーカーへ渡し（`HANDLE` は `Send` でない）、
//! ワーカーが [`Owned`] に戻して待ち終えたあとに閉じる。停止イベントはワーカーに渡さず `Drop` が join のあとに閉じる——ワーカーが先に閉じると、
//! ワーカーが自然終了した直後の `SetEvent` が再利用済みのハンドル値へ飛びうる。
//!
//! [`DirectoryWatcher`]: crate::infrastructure::directory_watcher::DirectoryWatcher

use std::thread::JoinHandle;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::{Owned, PCWSTR};

/// プロセスの終了を待つスレッドのハンドル。`Drop` で待ちを止めて join する。
pub struct ProcessExitWaiter {
    /// ワーカーへ停止を伝える手動リセットイベント（生ハンドルを `isize` で保持）。
    stop_event: isize,
    thread: Option<JoinHandle<()>>,
}

impl ProcessExitWaiter {
    /// `process` の終了を待つスレッドを起こす。プロセスが終了したら `on_exit` をワーカースレッドで
    /// 1 回呼ぶ。`on_exit` は UI へ通知を投函する程度の軽いものを渡すこと（presentation 側で
    /// `AppMessage` を組んで post するクロージャを想定）。
    ///
    /// イベントやスレッドを作れなかったときは `Err`（`process` はそのまま閉じられる）。
    pub fn new(
        process: Owned<HANDLE>,
        on_exit: Box<dyn FnOnce() + Send>,
    ) -> windows::core::Result<Self> {
        // SAFETY: 引数は既定値（属性なし・手動リセット・非シグナル・無名）。
        let stop_event = unsafe { CreateEventW(None, true, false, PCWSTR::null())? };
        let stop_raw = stop_event.0 as isize;
        // `HANDLE` は `Send` でない（生ポインター）ので、プロセスハンドルも整数にしてワーカーへ
        // 渡す。所有権はワーカーへ移り（ここでは Drop させない）、ワーカーが `Owned` に戻して閉じる。
        // 別スレッドで行う操作は待機と `CloseHandle` だけで、どちらもスレッド親和性を持たない。
        let process_raw = std::mem::ManuallyDrop::new(process).0 as isize;

        let spawned = std::thread::Builder::new()
            .name("process-exit-wait".to_string())
            .spawn(move || {
                // SAFETY: `new` が所有権ごと渡した、まだ閉じていないプロセスハンドル。
                let process = unsafe { Owned::new(HANDLE(process_raw as *mut _)) };
                let handles = [*process, HANDLE(stop_raw as *mut _)];
                // SAFETY: 2 本とも有効なハンドル。`process` はこのスレッドが持ち、停止イベントは
                //         `Drop` がこのスレッドを join するまで閉じない。
                let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                // `process` はこの closure の終わりで Drop され、ハンドルが閉じる。
                if wait == WAIT_OBJECT_0 {
                    on_exit();
                }
            });
        match spawned {
            Ok(thread) => Ok(Self {
                stop_event: stop_raw,
                thread: Some(thread),
            }),
            Err(e) => {
                // SAFETY: スレッドが起きなかったので、イベントもプロセスハンドルもまだこちらだけが
                //         持っている。クロージャは整数しか捕まえていないので、ここで閉じないと
                //         プロセスハンドルが漏れる（`ManuallyDrop` で `Owned` の Drop を外してある）。
                unsafe {
                    let _ = CloseHandle(stop_event);
                    let _ = CloseHandle(HANDLE(process_raw as *mut _));
                }
                Err(windows::core::Error::new(
                    windows::core::HRESULT::from_win32(e.raw_os_error().unwrap_or(0) as u32),
                    format!("プロセス終了待ちのスレッドを起こせない: {e}"),
                ))
            }
        }
    }
}

impl Drop for ProcessExitWaiter {
    /// 待ちを止めて join する。`on_exit` は呼ばない。
    fn drop(&mut self) {
        let stop = HANDLE(self.stop_event as *mut _);
        // SAFETY: イベントを閉じるのはこの Drop だけで、まだ閉じていない。`SetEvent` はスレッド安全。
        unsafe {
            let _ = SetEvent(stop);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // SAFETY: ワーカーを join 済み＝もうイベントを使う者は居ない。
        unsafe {
            let _ = CloseHandle(stop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::process_launch::{spawn_tracked, to_wide};
    use std::ffi::OsStr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use windows::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
    use windows::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_CREATION_FLAGS, TerminateProcess,
    };

    /// コンソールウィンドウを出さずに起動する（`CREATE_NO_WINDOW`）。
    fn spawn(command: &str) -> Owned<HANDLE> {
        let mut line = to_wide(OsStr::new(command));
        spawn_tracked(&mut line, None, PROCESS_CREATION_FLAGS(0x0800_0000))
            .expect("cmd.exe を起動できる")
    }

    /// 追跡して起動したプロセスが終わると、締切内に `on_exit` が呼ばれる。
    /// 終了を待たない／通知を呼ばない実装だと、受信が締切で切れて落ちる。
    #[test]
    fn tracked_spawn_signals_exit() {
        let process = spawn("cmd.exe /c exit 0");
        let (tx, rx) = mpsc::channel();
        let _waiter = ProcessExitWaiter::new(
            process,
            Box::new(move || {
                let _ = tx.send(());
            }),
        )
        .expect("waiter を作れる");
        rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("プロセス終了が締切内に通知される");
    }

    /// 長命プロセスの待ちは `Drop` で止まり（join が返る）、`on_exit` は呼ばれない。
    /// 停止イベントを待ちに含めない実装だと join が返らず、締切で落ちる。
    #[test]
    fn drop_stops_waiter_without_calling_on_exit() {
        let process = spawn("cmd.exe /c ping -n 30 127.0.0.1 >nul");
        // 後始末用に、waiter へ渡す `process` とは別に同じプロセスのハンドルを複製して持つ。
        let mut duplicate = HANDLE::default();
        // SAFETY: 現プロセスの中で、有効な `process` を複製する。
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                *process,
                GetCurrentProcess(),
                &mut duplicate,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )
            .expect("ハンドルを複製できる");
        }
        // SAFETY: 複製で得た、こちらが閉じる責任を持つハンドル。
        let duplicate = unsafe { Owned::new(duplicate) };

        let called = Arc::new(AtomicBool::new(false));
        let flag = called.clone();
        let waiter = ProcessExitWaiter::new(
            process,
            Box::new(move || flag.store(true, Ordering::SeqCst)),
        )
        .expect("waiter を作れる");

        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            drop(waiter);
            let _ = done_tx.send(());
        });
        let joined = done_rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT);

        // 後始末（assert より先に。失敗しても長命プロセスを残さない）。
        // SAFETY: `duplicate` は有効なプロセスハンドル。
        unsafe {
            let _ = TerminateProcess(*duplicate, 1);
        }

        joined.expect("Drop の join が締切内に返る");
        assert!(
            !called.load(Ordering::SeqCst),
            "停止で抜けたときは on_exit を呼ばない"
        );
    }
}
