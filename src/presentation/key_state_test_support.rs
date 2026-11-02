//! Shared test helpers that set up the key state of a test thread (#2688, #2690).
//!
//! The receiving window procedure reads the modifier keys with `GetKeyState` while it handles
//! `WM_KEYDOWN`. A thread's key state **inherits the physical key state at the moment the thread
//! is born**, and a test that does not pump messages never sees a key release, so if a modifier
//! key is physically held at the moment libtest creates the worker thread, the modifier stays
//! down for that whole test (measured: while Ctrl was held from outside for 300 ms, across all
//! the `text_body` tests, `End` went to the end of the text as `Ctrl+End` in 2 of 18 runs).
//! Conversely, `SetKeyboardState` can raise the modifier keys of the own thread, so the real-key
//! route with a modifier key can also be asserted from a test. The key state is per thread, so
//! neither direction leaks into other tests.

use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardState, SetKeyboardState, VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL,
    VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};

/// Rewrites the pressed state of `vks` in this thread's key state in one go.
unsafe fn set_keys_down(vks: &[VIRTUAL_KEY], down: bool) {
    let mut keys = [0u8; 256];
    unsafe {
        GetKeyboardState(&mut keys).expect("GetKeyboardState");
        for vk in vks {
            keys[vk.0 as usize] = if down { 0x80 } else { 0 };
        }
        SetKeyboardState(&keys).expect("SetKeyboardState");
    }
}

/// Releases the modifier keys (Ctrl / Shift / Alt / Win) in this thread's key state.
///
/// Call it right before sending a key. Because the release happens right before the send, it
/// works however the modifier keys came to be down.
pub(crate) unsafe fn release_modifier_keys() {
    unsafe {
        set_keys_down(
            &[
                VK_CONTROL,
                VK_LCONTROL,
                VK_RCONTROL,
                VK_SHIFT,
                VK_LSHIFT,
                VK_RSHIFT,
                VK_MENU,
                VK_LMENU,
                VK_RMENU,
                VK_LWIN,
                VK_RWIN,
            ],
            false,
        );
        for vk in [VK_CONTROL, VK_SHIFT, VK_MENU] {
            assert!(
                GetKeyState(vk.0 as i32) >= 0,
                "premise: modifier key {} of this thread is released",
                vk.0
            );
        }
    }
}

/// Sets this thread's key state to "only Shift is down among the modifier keys" (to assert the
/// real-key route with Shift). It first releases any Ctrl / Alt inherited from the physical
/// keyboard, so using it on a route that also reads Ctrl (such as the notification check of
/// ←→) does not yield Ctrl+Shift.
pub(crate) unsafe fn hold_shift() {
    unsafe {
        release_modifier_keys();
        set_keys_down(&[VK_SHIFT, VK_LSHIFT], true);
        assert!(
            GetKeyState(VK_SHIFT.0 as i32) < 0,
            "premise: Shift of this thread is down"
        );
    }
}
