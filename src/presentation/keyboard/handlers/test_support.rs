//! Shared test helpers for the keyboard handlers (#895).
//!
//! Each [`KeyHandler`](super::KeyHandler) implementation can be observed through two things:
//! whether it consumed a keystroke (the `bool` return value) and what it sent to the main window
//! ([`KeyboardStateProvider::send_message`]). This file holds the recording provider and the `MSG`
//! construction that the tests of all the handlers need in common, and each individual file keeps
//! only the table of its own axis of interest (which chord is dispatched how).
//!
//! The tests of [`key_event_filter`](crate::presentation::key_event_filter) use the same mock
//! (it used to keep a private mock of the same shape).

#![allow(dead_code)]

use super::KeyboardStateProvider;
use crate::presentation::windows::main_window::app_message::{AppMessage, WM_APP_DISPATCH};
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{MSG, WM_COMMAND, WM_KEYDOWN};

/// A non-NULL fake HWND for tests. Different `id`s are treated as different windows (there is no
/// real window behind it).
pub(crate) fn test_hwnd(id: usize) -> HWND {
    HWND(null_mut::<c_void>().wrapping_add(id))
}

/// Builds a `MSG` for `WM_KEYDOWN`, carrying the virtual-key code in `wParam` (when forwarding,
/// a handler reads `message.wParam`, not the `vkey` argument).
pub(crate) fn key_msg(hwnd: HWND, vkey: u16) -> MSG {
    MSG {
        hwnd,
        message: WM_KEYDOWN,
        wParam: WPARAM(vkey as usize),
        lParam: LPARAM(0),
        time: 0,
        pt: Default::default(),
    }
}

/// One message a handler sent to the main window (already decoded).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sent {
    /// The `WM_APP_DISPATCH` + [`AppMessage::KeyEvent`] that
    /// [`send_key_event_via`](crate::presentation::windows::main_window::app_message::send_key_event_via)
    /// sends. It holds the virtual-key code it carries.
    KeyEvent(u16),
    /// `WM_COMMAND`. It holds the Command ID (`IDM_*`) in `WPARAM`.
    Command(usize),
    /// Any other message. It holds the message ID and `WPARAM`.
    ///
    /// It carries **even the `WPARAM`** because private messages pile the "which one" information
    /// there (the image operations of #1488 use the same message ID for rotating left and right,
    /// and only `WPARAM` differs). If it were dropped, an implementation that mixed up the
    /// direction would pass with the tests green.
    Other(u32, usize),
}

/// A raw message exactly as recorded. The `LPARAM` of `WM_APP_DISPATCH` is the raw pointer of
/// `Box::into_raw(Box<AppMessage>)`, so reclaiming it is centralized in [`Inner::drain`].
///
/// The destination `HWND` is not kept. Each handler sends only to the `main_hwnd` it received at
/// construction, so recording it would add no verification power.
struct RawMessage {
    msg: u32,
    wparam: usize,
    lparam: isize,
}

#[derive(Default)]
struct Inner {
    focus: Mutex<isize>,
    key_states: Mutex<HashMap<i32, i16>>,
    /// Child → parent. `is_child` walks up through it toward the parent (recursively, like
    /// Win32's `IsChild`).
    parents: Mutex<HashMap<isize, isize>>,
    window_long_ptrs: Mutex<HashMap<(isize, i32), isize>>,
    sent: Mutex<Vec<RawMessage>>,
}

impl Inner {
    /// Empties the record and decodes it, reclaiming the `Box<AppMessage>` carried by
    /// `WM_APP_DISPATCH`. `Box::from_raw` must run exactly once per carried message, so the
    /// reclaiming is concentrated in this function.
    fn drain(&self) -> Vec<Sent> {
        // It is also called from Drop, so a poisoned lock must not cause a double panic (= abort).
        // An abort would hide the real cause of an assertion failure.
        let mut sent = self.sent.lock().unwrap_or_else(|e| e.into_inner());
        let raw: Vec<RawMessage> = std::mem::take(&mut *sent);
        drop(sent);
        raw.into_iter()
            .map(|m| {
                if m.msg == WM_APP_DISPATCH {
                    // The pointer the sender put there with Box::into_raw. Reclaim the ownership
                    // here and free it.
                    let app = unsafe { *Box::from_raw(m.lparam as *mut AppMessage) };
                    match app {
                        AppMessage::KeyEvent { vkey } => Sent::KeyEvent(vkey),
                        _ => Sent::Other(m.msg, m.wparam),
                    }
                } else if m.msg == WM_COMMAND {
                    Sent::Command(m.wparam)
                } else {
                    Sent::Other(m.msg, m.wparam)
                }
            })
            .collect()
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Records that were never inspected are also dropped only after the Box they carry is
        // freed (to prevent leaks in tests).
        let _ = self.drain();
    }
}

/// A recording mock of [`KeyboardStateProvider`].
///
/// `Clone` **shares** the internal state (the same convention as `MockDriveBar` /
/// `MockAddressBar`). Once it is put into a `Box<dyn KeyboardStateProvider>` the inside cannot be
/// peeked at, so take a clone for observation before plugging it in.
#[derive(Clone, Default)]
pub(crate) struct RecordingProvider {
    inner: Arc<Inner>,
}

impl RecordingProvider {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn set_focus(&self, hwnd: HWND) {
        *self.inner.focus.lock().unwrap() = hwnd.0 as isize;
    }

    pub(crate) fn set_key_state(&self, vkey: i32, state: i16) {
        self.inner.key_states.lock().unwrap().insert(vkey, state);
    }

    /// Puts `Shift` in the pressed state (`get_key_state` returns a negative value).
    pub(crate) fn press_shift(&self) {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT;
        self.set_key_state(VK_SHIFT.0 as i32, -1);
    }

    /// Puts `Ctrl` in the pressed state.
    pub(crate) fn press_ctrl(&self) {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL;
        self.set_key_state(VK_CONTROL.0 as i32, -1);
    }

    pub(crate) fn set_parent(&self, child: HWND, parent: HWND) {
        self.inner
            .parents
            .lock()
            .unwrap()
            .insert(child.0 as isize, parent.0 as isize);
    }

    pub(crate) fn set_window_long_ptr(&self, hwnd: HWND, index: i32, value: isize) {
        self.inner
            .window_long_ptrs
            .lock()
            .unwrap()
            .insert((hwnd.0 as isize, index), value);
    }

    /// Takes out the record and empties it. A second call returns an empty list.
    pub(crate) fn take_sent(&self) -> Vec<Sent> {
        self.inner.drain()
    }
}

impl KeyboardStateProvider for RecordingProvider {
    fn get_focus(&self) -> HWND {
        HWND(*self.inner.focus.lock().unwrap() as *mut c_void)
    }

    fn get_key_state(&self, vkey: i32) -> i16 {
        *self
            .inner
            .key_states
            .lock()
            .unwrap()
            .get(&vkey)
            .unwrap_or(&0)
    }

    /// True for a **descendant**, like Win32's `IsChild`. Grandchildren are included too (the
    /// EDIT of the inline rename is two levels down: main window → list view → EDIT).
    fn is_child(&self, parent: HWND, child: HWND) -> bool {
        let parents = self.inner.parents.lock().unwrap();
        let target = parent.0 as isize;
        let mut cur = child.0 as isize;
        // Cap the number of levels walked, so that it stops even if a cyclic link was set up.
        for _ in 0..16 {
            match parents.get(&cur) {
                Some(&p) if p == target => return true,
                Some(&p) => cur = p,
                None => return false,
            }
        }
        false
    }

    fn get_parent(&self, hwnd: HWND) -> HWND {
        let parent = self
            .inner
            .parents
            .lock()
            .unwrap()
            .get(&(hwnd.0 as isize))
            .copied()
            .unwrap_or(0);
        HWND(parent as *mut c_void)
    }

    fn get_window_long_ptr(&self, hwnd: HWND, index: i32) -> isize {
        self.inner
            .window_long_ptrs
            .lock()
            .unwrap()
            .get(&(hwnd.0 as isize, index))
            .copied()
            .unwrap_or(0)
    }

    fn send_message(&self, _hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        self.inner.sent.lock().unwrap().push(RawMessage {
            msg,
            wparam: wparam.0,
            lparam: lparam.0,
        });
        LRESULT(0)
    }
}

/// The result of passing one keystroke through a handler. The axis of judgment common to all
/// handlers.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Not consumed; passes through to the control's default handling (`handle` returns `false`).
    PassThrough,
    /// Consumed; `KeyEvent(vkey)` is forwarded to the main window.
    Forward(u16),
    /// Consumed; `WM_COMMAND(id)` is sent to the main window.
    Command(usize),
    /// Consumed but nothing is sent (swallowed).
    Swallow,
}

/// Builds an [`Outcome`] from the return value of `handle` and the record of what was sent.
pub(crate) fn outcome_of(consumed: bool, sent: Vec<Sent>) -> Outcome {
    match (consumed, sent.as_slice()) {
        (false, []) => Outcome::PassThrough,
        (true, []) => Outcome::Swallow,
        (true, [Sent::KeyEvent(vkey)]) => Outcome::Forward(*vkey),
        (true, [Sent::Command(id)]) => Outcome::Command(*id),
        // Sending although passing through, or sending several, is out of spec. Make it differ
        // from the table's expectation without fail, so the test fails.
        other => panic!("unexpected result: consumed={:?}, sent={:?}", other.0, sent),
    }
}
