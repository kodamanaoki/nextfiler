//! Per-UI-thread initialization and the message loop (#798).
//!
//! Before multi-window, `MainWindow` held the OLE / GDI+ initialization and the message loop. Both
//! belong to **the thread**, not to a window — it cannot be a form where `OleInitialize` is called
//! once more when the second window is built. They are split out here, and `main` calls `init()` →
//! build the windows → `run_message_loop()` in that order.
//!
//! All windows are dispatched from a single loop on the same thread. A design with a thread per
//! window is not adopted (it would require making `WindowState` and the shared `Arc`s fully `Send`,
//! and gains nothing). As a cost, a UI-thread stall of window A (an SMB block in `Path::exists()`,
//! etc.) stops window B too.

use crate::presentation::key_event_filter::KeyEventFilter;
use std::collections::HashMap;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GA_ROOT, GetAncestor, GetMessageW, MSG, TranslateMessage,
};

/// Ownership of the per-thread initialization. `Drop` releases it symmetrically to `init`.
///
/// The release must come **after the message loop has exited** (after all windows are destroyed).
/// Shutting OLE down while windows are alive breaks the clipboard and D&D. `main` keeps this guard
/// alive longer than the windows (by the declaration order of variables).
pub struct UiThreadGuard {
    /// Whether `OleInitialize` succeeded on the UI thread. Held so that `OleUninitialize` at exit
    /// is called only when this thread owns the OLE initialization.
    ole_initialized: bool,
    /// The GDI+ initialization token (for the rounded-corner drawing of #675). Released on the same
    /// thread at exit. `None` if initialization failed (only the rounded-corner drawing stops
    /// working; the operation continues).
    gdiplus_token: Option<crate::presentation::gdiplus::GdiplusToken>,
}

/// Initializes the UI thread. Call it **once before building any window**.
pub fn init() -> UiThreadGuard {
    // Initialize OLE on the UI thread. OleInitialize is a superset of STA COM (CoInitializeEx), and
    // in addition to shell APIs such as SHCreateItemFromParsingName in WM_CREATE it also makes
    // RegisterDragDrop (which presupposes OleInitialize) work.
    let hr = unsafe { windows::Win32::System::Ole::OleInitialize(None) };
    let ole_initialized = hr.is_ok();
    if !ole_initialized {
        log::warn!("OleInitialize failed on UI thread: {:?}", hr);
    }

    // Initialize before the first drawing, because the rounded-corner backplate is drawn with GDI+
    // (#675).
    let gdiplus_token = crate::presentation::gdiplus::startup();

    UiThreadGuard {
        ole_initialized,
        gdiplus_token,
    }
}

impl Drop for UiThreadGuard {
    fn drop(&mut self) {
        // Release GDI+ / OLE on the same UI thread as the initialization (symmetric to the startup
        // / OleInitialize in `init`). GDI+ is shut down after drawing has finished, and before OLE.
        if let Some(token) = self.gdiplus_token.take() {
            crate::presentation::gdiplus::shutdown(token);
        }
        // Call it only when OleInitialize succeeded (this thread owns the OLE initialization). The
        // clipboard flush (#872) has already been done, with an ownership check, in `WM_DESTROY`
        // (`handle_wm_destroy`) while `WindowState` is alive.
        if self.ole_initialized {
            unsafe { windows::Win32::System::Ole::OleUninitialize() };
        }
    }
}

/// The message loop. Runs until the last window calls `PostQuitMessage`.
///
/// The key filter (`KeyEventFilter`) is tied to one main window (it looks up `WindowState` from
/// `GWLP_USERDATA`), so one is held **per main window that is the message's destination**. The
/// destination is `GetAncestor(msg.hwnd, GA_ROOT)`, and only windows listed in the ledger
/// (`window_registry`) are targets — when the focus is under a modeless dialog (the job list), it
/// is passed through (as before, `process_keydown`'s focus check also passed it through). The
/// exception is the floating preview (#1443), which is handed to the filter of the owner's main
/// window.
pub fn run_message_loop() {
    let mut filters: HashMap<isize, KeyEventFilter> = HashMap::new();
    unsafe {
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).into() {
            // Discard the filters of destroyed windows. Scan only when there are more than in the
            // ledger (only once right after a window closes; for ordinary messages one comparison
            // suffices).
            if filters.len() > super::window_registry::count() {
                filters.retain(|&raw, _| {
                    super::window_registry::contains(HWND(raw as *mut std::ffi::c_void))
                });
            }
            // The floating preview (#1443) is not listed in the ledger, so it is reread as the
            // owner's main window. Without rereading, keys inside the separate window reach none of
            // `F3`, advance and `/`.
            let root = crate::presentation::components::preview_window::key_root(GetAncestor(
                message.hwnd,
                GA_ROOT,
            ));
            if super::window_registry::contains(root) {
                let filter = filters
                    .entry(root.0 as isize)
                    .or_insert_with(|| KeyEventFilter::new(root));
                if filter.process_keydown(&message) {
                    continue;
                }
            }
            // The wheel is delivered to the window that has the focus, but the tab bar does not
            // take the focus, so turning it over the band never gets through. Only when the cursor
            // is over the tab bar is the destination redirected (#1257). The route for other
            // controls is unchanged.
            crate::presentation::components::tab_control::retarget_wheel(&mut message);
            // The preview pane too may not take the focus, for the same reason (while looking at an
            // image the focus stays on the file list). If the cursor is over the pane, redirect to
            // it (#1362).
            crate::presentation::components::preview_host::retarget_wheel(&mut message);
            // The job list (#2019) is modeless, so `Tab` cycling and `Esc` canceling do not work at
            // all unless they pass through `IsDialogMessageW` here (this is why neither works in
            // the progress dialog). It is passed through only when the destination is the list or
            // its children.
            if crate::presentation::dialogs::job_list_dialog::pretranslate(&message) {
                continue;
            }
            // The finish-action countdown (#1460) is also a modeless window, for the same reason.
            if crate::presentation::dialogs::finish_action_countdown_dialog::pretranslate(&message)
            {
                continue;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}
