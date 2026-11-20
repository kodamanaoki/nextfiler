//! An RAII guard for COM apartment initialization.
//!
//! Used to initialize COM before calling a shell API such as `SHGetFileInfoW` on a worker thread,
//! and to release it reliably when the thread ends. COM initialization is a connection to the OS
//! runtime and not a UI concern, so it lives in infrastructure.

use windows::Win32::System::Com::{
    COINIT, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoIncrementMTAUsage, CoInitializeEx,
    CoUninitialize,
};

/// Keeps the process's MTA alive from now on, so that COM itself never shuts down in this process.
///
/// When the last apartment of a process goes away, COM tears the whole runtime down: objects are
/// released and in-proc servers may be unloaded. Anything that holds a COM pointer **beyond the
/// apartment it was obtained in** then points at freed memory. `CoIncrementMTAUsage` holds the MTA
/// without owning a thread (Windows 8 and later), so the count of apartments never reaches zero.
/// The cookie is never released: the holders below live for the rest of the process, and the
/// moment the last of them disappears cannot be counted.
///
/// The holders, each measured to crash with ACCESS_VIOLATION without this:
///
/// - WPD objects kept in the pool and the cache (#1401, `wpd_filesystem/com.rs`).
/// - The WinRT activation factory that `windows-core` caches **process-wide** on the first
///   activation of a class (`FactoryCache`). If that first activation runs inside an apartment
///   that later disappears — a [`ComScope`] STA that ends with its thread, or the STA the OS sets
///   up implicitly on a thread that shows a visible top-level window and tears down when the
///   window is destroyed — the next activation on any thread calls through a freed factory
///   (#3135, `UISettings` in `color_tokens::system_accent`).
///
/// Exactly once per process; later calls do nothing.
pub fn keep_process_mta() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: a COM call with no arguments. Even if it fails, subsequent calls just return COM
        // errors.
        if let Err(e) = unsafe { CoIncrementMTAUsage() } {
            log::warn!("CoIncrementMTAUsage failed: {e}");
        }
    });
}

/// Manages COM initialization and cleanup with RAII.
///
/// Calls `CoUninitialize` on Drop only when `CoInitializeEx` returned `S_OK` or `S_FALSE`
/// (already initialized on the same thread). On a failure such as `RPC_E_CHANGED_MODE` it does not
/// call `CoUninitialize`, so no inconsistency in the COM initialization count arises.
pub struct ComScope {
    initialized: bool,
}

impl ComScope {
    pub fn new() -> Self {
        Self::with_model(COINIT_APARTMENTTHREADED)
    }

    /// Initializes as MTA (WPD, #1401). On a thread already initialized as STA it fails with
    /// `RPC_E_CHANGED_MODE` and does nothing (does not release either) — the contract is the same
    /// as [`new`](Self::new).
    pub fn new_mta() -> Self {
        Self::with_model(COINIT_MULTITHREADED)
    }

    fn with_model(model: COINIT) -> Self {
        let initialized = unsafe { CoInitializeEx(None, model).is_ok() };
        Self { initialized }
    }
}

impl Default for ComScope {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! Confirms that the return value of `CoInitializeEx` corresponds to the number of
    //! `CoUninitialize` calls, by **measuring the thread's initialization count** (#1592).
    //!
    //! The count itself cannot be read, but the return value of `CoInitializeEx` distinguishes
    //! "new initialization = `S_OK` / already initialized = `S_FALSE`", so a single probe tells
    //! whether it is 0 or 1 or more. Using this, both over-release and missed release are made to
    //! fail.

    use super::*;
    use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows::Win32::System::Com::COINIT_MULTITHREADED;

    /// Runs `f` on a thread where COM is not initialized.
    ///
    /// `cargo test` reuses test threads, so on the current thread it cannot be told apart from the
    /// initialization count left by other tests. A panic is returned to the caller with its
    /// original message.
    fn on_fresh_thread(f: impl FnOnce() + Send + 'static) {
        if let Err(payload) = std::thread::spawn(f).join() {
            std::panic::resume_unwind(payload);
        }
    }

    /// Measures whether the current thread has COM initialized, without changing the count.
    ///
    /// The probing `CoInitializeEx` distinguishes "uninitialized = `S_OK` (new) / initialized =
    /// `S_FALSE`". The probe itself raises the count by 1, so it is released once on the spot to
    /// put it back.
    ///
    /// **Measure right after the release.** Looking only at whether the count is 0 at the very end
    /// misses an over-release — a release after the count has dropped to 0 is ignored, so a later
    /// release squares the books (in this form all three mutations stayed green).
    unsafe fn is_initialized() -> bool {
        unsafe {
            let probe = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let already = probe == S_FALSE;
            if probe.is_ok() {
                CoUninitialize();
            }
            already
        }
    }

    /// On a thread already initialized with a different apartment model, `CoUninitialize` is
    /// **not called**.
    ///
    /// `RPC_E_CHANGED_MODE` means "not initialized", so releasing anyway would take away the
    /// thread's existing initialization count. Code that runs later on the same thread would then
    /// fire `CoCreateInstance` with COM uninitialized (the hole in the homegrown `ComGuard` that
    /// was removed in #1592).
    #[test]
    fn does_not_release_an_initialization_it_did_not_make() {
        on_fresh_thread(|| unsafe {
            // Initialize this thread as MTA (count 1).
            let outer = CoInitializeEx(None, COINIT_MULTITHREADED);
            assert_eq!(
                outer, S_OK,
                "a new thread should start with COM uninitialized"
            );

            // This disagrees with the STA that `ComScope` requests, so initialization takes the
            // failure path. What is confirmed here is the premise itself — it is a failure, so
            // nothing is released.
            let changed = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            assert_eq!(
                changed, RPC_E_CHANGED_MODE,
                "requesting STA on an MTA thread should give RPC_E_CHANGED_MODE"
            );

            drop(ComScope::new());

            // If the MTA initialization is alive, S_FALSE ("already initialized"). An
            // implementation that releases unconditionally has dropped the count to 0, and the
            // S_OK of a new initialization comes back.
            let probe = CoInitializeEx(None, COINIT_MULTITHREADED);
            assert_eq!(
                probe, S_FALSE,
                "ComScope is releasing an initialization it did not make"
            );

            CoUninitialize(); // for probe
            CoUninitialize(); // for outer
        });
    }

    /// The `S_FALSE` received on an already initialized thread is also released once on Drop.
    ///
    /// Even `S_FALSE` raises the initialization count, so an implementation that releases only on
    /// `S_OK` leaves the count one too high (the hole at 5 dialog sites fixed in #1592). The UI
    /// thread is already initialized at startup, so the path taken in the real app is always this
    /// one.
    #[test]
    fn releases_the_nested_initialization_reported_as_s_false() {
        on_fresh_thread(|| unsafe {
            let outer = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            assert_eq!(
                outer, S_OK,
                "a new thread should start with COM uninitialized"
            );

            // The count becomes 2 with S_FALSE, and should go back to 1 on Drop.
            drop(ComScope::new());

            // **It has not released too much.** The outer share remains, so it stays initialized.
            // An implementation that releases twice has dropped to 0 here.
            assert!(
                is_initialized(),
                "ComScope has released even the outer initialization"
            );

            // Give back the outer share. If the books balance, the count is 0 here (i.e. COM shuts
            // down).
            CoUninitialize();

            // **It has not failed to release.** An implementation that releases only on `S_OK`
            // leaves the count at 1, and it still looks initialized.
            assert!(
                !is_initialized(),
                "ComScope has not released the S_FALSE initialization"
            );
        });
    }

    /// The MTA version balances the same way: on an uninitialized thread it initializes and puts
    /// it back on Drop, and on an STA thread it does nothing (it does not eat into the STA
    /// initialization).
    #[test]
    fn mta_scope_balances_and_leaves_sta_alone() {
        on_fresh_thread(|| unsafe {
            drop(ComScope::new_mta());
            assert!(
                !is_initialized(),
                "new_mta has failed to release the initialization"
            );

            let outer = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            assert_eq!(outer, S_OK);
            drop(ComScope::new_mta());
            assert!(
                is_initialized(),
                "new_mta has eaten into the STA initialization"
            );
            CoUninitialize();
        });
    }

    /// The real premise of the UI thread — the books also balance on a thread that has had
    /// `OleInitialize` called.
    ///
    /// The two above create the outer initialization with `CoInitializeEx`, but what initializes
    /// this app's UI thread is `OleInitialize` (also a prerequisite of `RegisterDragDrop`). Folder
    /// / file selection in dialogs works only in this combination, so **that they share the same
    /// initialization count** is measured here. If they did not share it, the release by `ComScope`
    /// would eat into the OLE-side initialization and COM on the UI thread would shut down.
    ///
    /// A check that launched the app and went through the same route ("Browse" in the settings
    /// dialog) was also done, but **a control build with an over-release planted went green in the
    /// same way** (operations that can be driven from outside, such as showing properties, work
    /// even when COM on the UI thread has shut down). It cannot be told apart through the app, so
    /// the balance itself is examined here.
    #[test]
    fn shares_the_initialization_count_with_ole_initialize() {
        use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};

        on_fresh_thread(|| unsafe {
            // In windows-rs `OleInitialize` returns a `Result` and cannot tell `S_OK` from
            // `S_FALSE`. That a thread starts uninitialized is itself confirmed with `S_OK` by the
            // two above, so here only success is taken as the premise.
            OleInitialize(None).expect("OleInitialize on a new thread should succeed");

            // If they share the same count, it becomes 2 with S_FALSE, and goes back to 1 on Drop.
            drop(ComScope::new());

            // **This is the one point to protect on the UI thread.** The OLE-side initialization
            // must still be alive after a dialog is closed (if it were eaten into, later shell
            // APIs would run with COM uninitialized).
            assert!(
                is_initialized(),
                "ComScope has eaten into the OleInitialize initialization"
            );

            // Give back the OLE-side share. The count becoming 0 here is the correct balance.
            OleUninitialize();

            // If a release was missed, the count remains and it still looks initialized.
            assert!(
                !is_initialized(),
                "the initialization counts of OleInitialize and ComScope do not balance"
            );
        });
    }
}
