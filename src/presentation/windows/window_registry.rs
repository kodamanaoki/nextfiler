//! The ledger of open top-level windows (#798).
//!
//! With multi-window, there are 3 recipients for which we must decide "which window to deliver
//! to":
//!
//! - **IPC** (the launch arguments forwarded from a second instance) — to the most recently
//!   active window.
//! - **Settings changes** — to all windows (applying the theme, pane configuration and sort is
//!   window-local work).
//! - **The token refresh timer** — only one window fires it. If every window fired it, they would
//!   refresh at once with the same refresh token, and for a service with single-use refresh tokens
//!   (Box) one of them would get invalid_grant.
//!
//! And **the end of the process**. `PostQuitMessage` is called only when the last window is
//! destroyed. **Session end** (`WM_ENDSESSION`) ends the whole process without destroying the
//! windows, so when the primary receives it, it saves all the windows in the ledger in the order of
//! [`Registry::end_session_save_order`] (#2194).
//!
//! The ledger's contents are [`Registry`] (Win32-independent), and the ordering rules are written
//! there. The static instance is touched only through this module's functions, and `WM_NCCREATE` /
//! `WM_ACTIVATE` / `WM_DESTROY` (`main_window/lifecycle.rs`) record coming and going.

use std::sync::{Mutex, PoisonError};
use windows::Win32::Foundation::HWND;

use super::main_window::app_message::{AppMessage, post_app_message};

/// One row of the ledger. `hwnd` is held as an `isize` (because `HWND` is not `Send`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    hwnd: isize,
    /// A serial number in registration order. **The smaller, the older.** Used to determine the
    /// primary (the oldest live window).
    seq: u64,
}

/// The Win32-independent body of the ledger.
///
/// `order` is **most recently activated first** (the head is the most recently active window).
/// Registering puts at the head, and `touch` moves to the head. The primary is the one with the
/// smallest `seq`, i.e. the first live window built, and when it closes the next oldest window
/// takes over (every window sets the token refresh timer, so the handover needs no wiring).
#[derive(Debug, Default)]
pub struct Registry {
    order: Vec<Entry>,
    next_seq: u64,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a window and puts it at the head as the newest active window. A double
    /// registration is ignored.
    pub fn register(&mut self, hwnd: isize) {
        if self.order.iter().any(|e| e.hwnd == hwnd) {
            return;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.order.insert(0, Entry { hwnd, seq });
    }

    /// A window became active. Moves it to the head. Does nothing if it is not registered.
    pub fn touch(&mut self, hwnd: isize) {
        if let Some(pos) = self.order.iter().position(|e| e.hwnd == hwnd)
            && pos != 0
        {
            let entry = self.order.remove(pos);
            self.order.insert(0, entry);
        }
    }

    /// Removes a window and returns the number of remaining windows.
    pub fn unregister(&mut self, hwnd: isize) -> usize {
        self.order.retain(|e| e.hwnd != hwnd);
        self.order.len()
    }

    /// The most recently active window.
    pub fn most_recent(&self) -> Option<isize> {
        self.order.first().map(|e| e.hwnd)
    }

    /// Whether this is the first live window built.
    pub fn is_primary(&self, hwnd: isize) -> bool {
        self.primary() == Some(hwnd)
    }

    pub fn contains(&self, hwnd: isize) -> bool {
        self.order.iter().any(|e| e.hwnd == hwnd)
    }

    /// The first live window built (the primary).
    pub fn primary(&self) -> Option<isize> {
        self.order.iter().min_by_key(|e| e.seq).map(|e| e.hwnd)
    }

    /// `preferred` if it is alive, and if it has closed, **the window that is the primary at that
    /// time**.
    ///
    /// The destination of the token refresh's completion notification. If the window that started
    /// the refresh (the primary) has closed, it is delivered not to the most recently active window
    /// but to the promoted primary — the failure handling stops that window's timer, so delivering
    /// to a non-primary would leave the promoted window's timer running and keep retrying the
    /// failed refresh (review #2094).
    pub fn alive_or_primary(&self, preferred: isize) -> Option<isize> {
        if self.contains(preferred) {
            Some(preferred)
        } else {
            self.primary()
        }
    }

    /// All windows (most recently activated first).
    pub fn all(&self) -> Vec<isize> {
        self.order.iter().map(|e| e.hwnd).collect()
    }

    /// The order in which to save the config at session end (`WM_ENDSESSION`) (#2194).
    ///
    /// `save_config` reads and writes over it, so **the window that writes later decides
    /// `[window]`**. To match "the window closed last is the default for the next launch" (#798),
    /// the most recently active window ([`most_recent`](Self::most_recent)) is put at the **end**,
    /// i.e. the reverse of [`all`](Self::all). `WM_ENDSESSION` reaches every window, but writing
    /// all windows in this order is done only once, by the one the primary received
    /// (`main_window/lifecycle.rs`). The default is not swayed by the order in which the OS
    /// delivers it to the windows.
    pub fn end_session_save_order(&self) -> Vec<isize> {
        self.order.iter().rev().map(|e| e.hwnd).collect()
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    order: Vec::new(),
    next_seq: 0,
});

fn with<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    // The ledger is a single Vec, and nothing that could panic runs in between. Even if poisoned
    // the contents are sound, so use it as is (if it panicked here, `WM_DESTROY` could no longer
    // post quit).
    let mut guard = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    f(&mut guard)
}

fn raw(hwnd: HWND) -> isize {
    hwnd.0 as isize
}

fn hwnd_of(raw: isize) -> HWND {
    HWND(raw as *mut std::ffi::c_void)
}

/// Called on `WM_NCCREATE`.
pub fn register(hwnd: HWND) {
    with(|r| r.register(raw(hwnd)));
}

/// Called on `WM_ACTIVATE` (`WA_ACTIVE` / `WA_CLICKACTIVE`).
pub fn touch(hwnd: HWND) {
    with(|r| r.touch(raw(hwnd)));
}

/// Called on `WM_DESTROY`. Returns the number of remaining windows — if 0, the caller does
/// `PostQuitMessage`.
pub fn unregister(hwnd: HWND) -> usize {
    with(|r| r.unregister(raw(hwnd)))
}

/// The most recently active window. The IPC destination.
pub fn most_recent() -> Option<HWND> {
    with(|r| r.most_recent()).map(hwnd_of)
}

/// Whether this is the first live window built. Decides who carries the token refresh timer.
pub fn is_primary(hwnd: HWND) -> bool {
    with(|r| r.is_primary(raw(hwnd)))
}

/// The first live window built (the one that carries the token refresh timers). `None` if there
/// is no window at all. The destination of a session lost by an on-demand token refresh (#3151),
/// which is detected on a worker thread that belongs to no window.
pub fn primary() -> Option<HWND> {
    with(|r| r.primary()).map(hwnd_of)
}

/// `preferred` if it is alive, and the promoted primary if it has closed. Used by the token
/// refresh's background thread to re-resolve the completion notification's destination **at
/// completion** (fixing the HWND at submission would drop the notification when just that window
/// is closed). `None` if there is no window at all.
pub fn alive_or_primary(preferred: HWND) -> Option<HWND> {
    with(|r| r.alive_or_primary(raw(preferred))).map(hwnd_of)
}

/// Whether this is a main window listed in the ledger. Used by the message loop to decide the key
/// filter's destination.
pub fn contains(hwnd: HWND) -> bool {
    with(|r| r.contains(raw(hwnd)))
}

/// All windows (most recently activated first).
pub fn all() -> Vec<HWND> {
    with(|r| r.all()).into_iter().map(hwnd_of).collect()
}

/// The order in which to save the config at session end (the most recently active window last).
/// Used by `WM_ENDSESSION` in `main_window/lifecycle.rs` (#2194).
pub fn end_session_save_order() -> Vec<HWND> {
    with(|r| r.end_session_save_order())
        .into_iter()
        .map(hwnd_of)
        .collect()
}

pub fn count() -> usize {
    with(|r| r.len())
}

/// Posts the same `AppMessage` to all windows. `AppMessage` is not `Clone`, so it takes a
/// generator.
pub fn broadcast(make: impl Fn() -> AppMessage) {
    for hwnd in all() {
        post_app_message(hwnd, make());
    }
}

#[cfg(test)]
mod tests {
    use super::Registry;

    #[test]
    fn most_recent_is_none_when_empty() {
        let r = Registry::new();
        assert_eq!(r.most_recent(), None);
        assert!(r.is_empty());
        assert!(!r.is_primary(1));
    }

    /// Registering puts at the head, and `touch` moves to the head. The IPC destination is "the
    /// most recently active window", so if this breaks the forwarded arguments open in a window in
    /// the back.
    #[test]
    fn touch_moves_to_front() {
        let mut r = Registry::new();
        r.register(1);
        r.register(2);
        assert_eq!(
            r.most_recent(),
            Some(2),
            "the newly built window is at the head"
        );
        r.touch(1);
        assert_eq!(r.most_recent(), Some(1));
        assert_eq!(r.all(), vec![1, 2]);
        // A double registration does not change the order.
        r.register(2);
        assert_eq!(r.all(), vec![1, 2]);
        // A touch of an unregistered window does nothing.
        r.touch(9);
        assert_eq!(r.all(), vec![1, 2]);
    }

    /// The completion notification's destination: the original window if it is alive, and if it has
    /// closed, **the promoted primary**. Falling to the most recently active window would, with 3
    /// or more windows, have the failure handling stop the timer of a non-primary window and leave
    /// the promoted primary's timer running (review #2094).
    #[test]
    fn alive_or_primary_falls_back_to_the_promoted_primary() {
        let mut r = Registry::new();
        r.register(1); // primary
        r.register(2); // the next oldest
        r.register(3);
        r.touch(3); // the most recently active is 3
        assert_eq!(
            r.alive_or_primary(1),
            Some(1),
            "the original window if alive"
        );
        r.unregister(1);
        assert_eq!(r.primary(), Some(2));
        assert_eq!(
            r.alive_or_primary(1),
            Some(2),
            "if closed, the promoted primary (not 3, the most recently active)"
        );
        r.unregister(2);
        assert_eq!(r.alive_or_primary(1), Some(3));
        r.unregister(3);
        assert_eq!(r.alive_or_primary(1), None);
    }

    /// The save order at session end is **the most recently active window last** (#2194). In
    /// `save_config` the window written later decides `[window]`, so returning `all()` as is would
    /// write the IPC destination (the head) first, and the placement and tab row of the window
    /// whose last activation is the oldest would become the default for the next launch.
    #[test]
    fn end_session_save_order_writes_the_most_recent_window_last() {
        let mut r = Registry::new();
        assert!(
            r.end_session_save_order().is_empty(),
            "empty if there are no windows"
        );
        r.register(1);
        r.register(2);
        r.register(3);
        r.touch(2);
        assert_eq!(
            r.all(),
            vec![2, 3, 1],
            "premise: the head is the most recently active window"
        );
        assert_eq!(r.end_session_save_order(), vec![1, 3, 2]);
        assert_eq!(
            r.end_session_save_order().last().copied(),
            r.most_recent(),
            "the end is most_recent"
        );
        // A closed window does not remain, and the end follows the promoted most_recent.
        r.unregister(2);
        assert_eq!(r.end_session_save_order(), vec![1, 3]);
        assert_eq!(r.end_session_save_order().last().copied(), r.most_recent());
        // A hidden window (stored in the tray) is also included as long as it is in the ledger —
        // the ledger holds no display state.
        let mut sorted = r.end_session_save_order();
        sorted.sort_unstable();
        let mut all = r.all();
        all.sort_unstable();
        assert_eq!(sorted, all, "every window exactly once");
    }

    /// The primary is the first live window built. When it closes the next oldest window takes
    /// over — if the carrier of the token refresh timer vanished, the token would expire after
    /// closing the window that was the primary.
    #[test]
    fn unregister_returns_remaining_and_promotes_primary() {
        let mut r = Registry::new();
        r.register(1);
        r.register(2);
        r.register(3);
        r.touch(3);
        assert!(r.is_primary(1));
        assert!(
            !r.is_primary(3),
            "not the primary even if most recently active"
        );

        assert_eq!(r.unregister(1), 2);
        assert!(r.is_primary(2), "the next oldest window takes over");
        assert!(r.contains(2));
        assert!(!r.contains(1));

        assert_eq!(r.unregister(3), 1);
        assert_eq!(r.unregister(2), 0, "with 0 remaining the caller quits");
        assert_eq!(r.most_recent(), None);
        // Even if rebuilt after removal, the seq is not reused (not confused with an old window).
        r.register(1);
        assert!(r.is_primary(1));
    }
}
