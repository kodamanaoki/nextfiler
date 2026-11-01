//! While a modal dialog keeps its parent (owner) disabled, keeps that disabling **nested**
//! (#1973).
//!
//! # Why it is needed
//!
//! `EnableWindow` takes a boolean and does not count nesting. If `DialogHelper::run_modal_loop`
//! calls `EnableWindow(parent, FALSE)` on entry and `TRUE` on exit, and `restore_parent_and_close`
//! also calls `TRUE`, then with two modals stacked, the parent is re-enabled the moment the
//! **inner** one closes. The main window becomes live while the outer one is still waiting for its
//! answer (measured in #1973: stack the shortcut list on top of About and close only the inner one,
//! and `IsWindowEnabled(main)` goes back to `TRUE`).
//!
//! No user input is needed on the route that opens the second one. `run_modal_loop` pumps
//! `GetMessageW` / `DispatchMessageW`, so **a posted `AppMessage` is delivered to `wnd_proc` even
//! while the main window is disabled**, and one more dialog opens from there. It is the same
//! whether a worker-thread modal (`Win32JobUiDelegate`) overlaps a UI-thread modal, or the UI
//! thread nests by itself (the control was measured in #1958).
//!
//! # Held as a set of "dialogs holding the parent", not as a count
//!
//! The release **runs twice for the same dialog**: `restore_parent_and_close` closes it, and right
//! after that `run_modal_loop` leaves on `!IsWindow(handle)` and reaches its exit. A plain count
//! would be decremented twice and swing negative, which makes you want to remove one of the two.
//! But **neither can be removed**:
//!
//! - The `restore_parent_and_close` side cannot be removed. Re-enabling must come **before**
//!   `DestroyWindow` (destroying the window while leaving a disabled owner makes activation jump
//!   to a window of another application instead of the parent).
//! - The exit of `run_modal_loop` cannot be removed either. There are routes that close without
//!   passing through `restore_parent_and_close` (a `WM_CLOSE` that breaks together with the parent,
//!   a `DestroyWindow` of its own).
//!
//! So the dialog is removed from the set by its **identity, the dialog's `HWND`**. The second time
//! it is no longer in the set, so nothing happens — a no-op — and both call sites can stay as they
//! are.
//!
//! # The window state is derived from the set: "apply, then read again"
//!
//! The set is the truth, and the window's enabled/disabled state is its projection, re-applied
//! every time ([`apply`]). **Never call `EnableWindow` while holding the lock** — when the enabled
//! state really changes it sends `WM_ENABLE` synchronously to the thread that owns the target, so
//! if that thread is waiting for this lock in [`hold`] / [`release`], the two wait on each other.
//! The premise of this mechanism is that a worker modal and a UI-thread modal can hold the same
//! parent, so this route is not a pipe dream.
//!
//! Since the call is made outside the lock, the order in which the set update and the
//! `EnableWindow` call take effect is not guaranteed — if one side decides "it is fine to enable"
//! and the other starts holding right after, a `TRUE` arrives after the `FALSE` and **the parent
//! is live even though it is held**. So instead of detecting the transition (0→1 / 1→0) and
//! calling once, it **applies, reads the desired state again, and re-applies if they disagree**.
//! The side that reads again always does so after seeing the other side's update, so it converges
//! in a few rounds.
//!
//! # What this does not count
//!
//! The OS modals — `MessageBoxW` (10 places measured) and `IFileDialog::Show` (6 places) —
//! **disable the owner themselves and restore it unconditionally on close**, so they are outside
//! this set. If an OS modal opens and closes on the same parent while one of our modals holds it,
//! the parent goes back to enabled at the moment it closes, and the record here and the actual
//! state diverge (until the next call of [`hold`] / [`release`] they stay that way). It is
//! another route with the same symptom, in the same family as what #1957 dealt with. It is not
//! handled here.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled};

/// Parent window → the set of modal dialogs currently holding that parent.
///
/// `HWND` is not `Send`, so it is kept as an `isize`. It crosses threads because a modal opened by
/// a worker thread (`Win32JobUiDelegate` / `auth_orchestrator::run_login`) and a UI-thread modal
/// can hold the same parent.
static HOLDERS: LazyLock<Mutex<HashMap<isize, HashSet<isize>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The limit on how many times [`apply`] re-applies the desired state. It reads again after seeing
/// the other side's update, so it actually settles in 2 rounds. The limit exists so that it does
/// not linger while the holders keep changing.
const APPLY_ROUNDS: usize = 4;

fn is_held(parent: isize) -> bool {
    HOLDERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&parent)
}

/// Applies the desired state derived from the set to the window. Returns `IsWindowEnabled(parent)`
/// after applying.
fn apply(parent: HWND) -> bool {
    let p = parent.0 as isize;

    for _ in 0..APPLY_ROUNDS {
        let want_enabled = !is_held(p);
        unsafe {
            let _ = EnableWindow(parent, want_enabled);
        }
        // Read again to see whether another thread changed the set while we were calling.
        if !is_held(p) == want_enabled {
            break;
        }
    }

    unsafe { IsWindowEnabled(parent).as_bool() }
}

/// Records that `dialog` started holding `parent`, and disables the parent.
pub fn hold(parent: HWND, dialog: HWND) {
    let (p, d) = (parent.0 as isize, dialog.0 as isize);
    if p == 0 || d == 0 {
        return;
    }

    HOLDERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(p)
        .or_default()
        .insert(d);

    apply(parent);
}

/// Records that `dialog` stopped holding `parent`. The parent returns to enabled **only when this
/// was the last one**. Passing a dialog that has already been removed does not change who the
/// holders are.
///
/// The return value is `IsWindowEnabled(parent)` after applying — **whether the focus may go back
/// to the parent**. If an outer modal still holds it, this is `false`, so no attempt is made to
/// move the focus to a disabled window. For a modeless dialog (not in the set) the parent is
/// enabled to begin with, so this is `true` and the focus goes back as before.
pub fn release(parent: HWND, dialog: HWND) -> bool {
    let (p, d) = (parent.0 as isize, dialog.0 as isize);
    if p == 0 {
        return false;
    }

    {
        let mut holders = HOLDERS.lock().unwrap_or_else(|e| e.into_inner());
        let emptied = holders.get_mut(&p).is_some_and(|set| {
            set.remove(&d);
            set.is_empty()
        });
        if emptied {
            holders.remove(&p);
        }
    }

    apply(parent)
}
