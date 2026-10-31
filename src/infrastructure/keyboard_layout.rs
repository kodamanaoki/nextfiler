//! Detection of the attached keyboard layout (#1529).
//!
//! Called only once at first launch, and the result is saved to `keyboard_layout` in `config.toml`
//! (after that the saved value is followed). All it decides is "which of the two the layout
//! difference of the default key bindings should be taken from".
//!
//! # Why `MapVirtualKeyExW` rather than `GetKeyboardType`
//!
//! What we want to know is "what is typed when `VK_OEM_7` is pressed" — `^` on JIS, `'` on US.
//! `GetKeyboardType(0)` (7 for a Japanese keyboard) returns the type of the keyboard, but what
//! actually maps a virtual key to its engraving is the layout in use (the HKL), so it goes wrong in
//! a configuration where the two disagree (e.g. a machine with a JIS keyboard using the 101
//! layout). If the layout itself is asked for the character of `VK_OEM_7`, the subject of the
//! decision and its grounds agree.

use crate::domain::config::{AppConfig, KeyboardLayout};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, MAPVK_VK_TO_CHAR, MapVirtualKeyExW, VK_OEM_7,
};

/// Detects the layout from the input layout of the calling thread.
pub fn detect() -> KeyboardLayout {
    // SAFETY: The argument 0 is the calling thread itself. It only returns an HKL and does not
    // fail.
    let hkl = unsafe { GetKeyboardLayout(0) };
    // SAFETY: Passed by value only. If there is no mapping, 0 is returned.
    let mapped = unsafe { MapVirtualKeyExW(VK_OEM_7.0 as u32, MAPVK_VK_TO_CHAR, Some(hkl)) };
    let ch = vk_to_char_result(mapped);
    let layout = classify(ch);
    log::info!(
        "keyboard layout detected: {} (hkl={:#x}, VK_OEM_7 -> {ch:?})",
        layout.as_config_value(),
        hkl.0 as usize
    );
    layout
}

/// If `config.keyboard_layout` is not yet decided, detects the attached layout and fills it in.
/// Returns `true` if it filled it in.
///
/// The layout difference of the default key bindings (#1529) takes effect every time the binding
/// table is built, so every entry point that builds the table goes through here: at startup
/// (`main`), the rebuild after settings are saved (`SettingsChanged`, #1409), and the default
/// column of the key bindings panel. If it were filled in at startup only, then when the user
/// deletes the `keyboard_layout` line and presses OK in the settings dialog, even a US layout would
/// switch to the JIS default (Pinned on `^`).
pub fn fill_if_missing(config: &mut AppConfig) -> bool {
    if config.keyboard_layout.is_some() {
        return false;
    }
    config.keyboard_layout = Some(detect().as_config_value().to_string());
    true
}

/// Turns the return value of `MapVirtualKeyExW(MAPVK_VK_TO_CHAR)` into a character.
///
/// The low word is the character, and for a dead key (such as `'` of US-International) the most
/// significant bit is set. A dead key has the same engraving, so the bit is dropped and it is
/// treated as a character. 0 means no mapping.
fn vk_to_char_result(mapped: u32) -> Option<char> {
    let code = mapped & 0xFFFF;
    if code == 0 {
        None
    } else {
        char::from_u32(code)
    }
}

/// Decides the layout from the character that `VK_OEM_7` types.
///
/// Only a layout that types `'` is US, and everything else (`^` of JIS, other layouts such as
/// German or French, a failed query) stays at the JIS default — it falls to the side that does not
/// change the behavior of the default table.
fn classify(oem7: Option<char>) -> KeyboardLayout {
    match oem7 {
        Some('\'') => KeyboardLayout::Us,
        _ => KeyboardLayout::Jis,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apostrophe_is_us() {
        assert_eq!(classify(Some('\'')), KeyboardLayout::Us);
    }

    #[test]
    fn caret_is_jis() {
        assert_eq!(classify(Some('^')), KeyboardLayout::Jis);
    }

    /// A layout that is neither JIS nor US (German `Ä`, etc.) and a failed query are pulled to JIS,
    /// which does not change the default table.
    #[test]
    fn other_layouts_and_failure_stay_jis() {
        assert_eq!(classify(Some('Ä')), KeyboardLayout::Jis);
        assert_eq!(classify(None), KeyboardLayout::Jis);
    }

    /// A dead key (most significant bit) is also read as a character. The `'` of US-International
    /// is this.
    #[test]
    fn dead_key_bit_is_ignored() {
        assert_eq!(vk_to_char_result(0x8000_0027), Some('\''));
        assert_eq!(vk_to_char_result(0x0000_005E), Some('^'));
        assert_eq!(vk_to_char_result(0), None);
    }
}
