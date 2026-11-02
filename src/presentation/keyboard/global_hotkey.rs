//! Interpretation and validation of the chord of the global hotkey (#1441), and the conversion
//! to and from its two Win32 representations.
//!
//! The foreground hotkey is registered with the OS through `RegisterHotKey`, so it is taken
//! **in front of every window of the app** — it turns into `WM_HOTKEY` before it can arrive as
//! `WM_KEYDOWN`, so even if the same chord is written in `[keybindings]`, that one is shadowed.
//! The accepted set is therefore decided by the same parser ([`parse_chord`]) and the same
//! reserved predicate ([`is_reserved`]) as `[keybindings]`, and in addition it requires that the
//! chord "contains `Ctrl` or `Alt`" (taking an unmodified `F12` or `Shift+A` from the whole OS
//! would make it impossible to type `F12` or a capital `A` in other apps. The hotkey control of
//! the settings panel also rejects the same two forms with `HKCOMB_NONE | HKCOMB_S`). Besides
//! that, the chord must have a name that can be **written to the config and read back** — the
//! hotkey control also accepts the numeric keypad and OEM symbols, but `format_chord` writes them
//! as `VK_0x..` and `parse_chord` does not accept that form. The exception is `VK_OEM_PLUS`, which
//! passes because it got the name `=` in #1529 (on the JIS layout, pressing the `;` key is also
//! written as `=` in the config. That the name follows the US keycap is as the note at the top of
//! `parse` says).
//!
//! There are two entry points — a hand-written config value (`[resident] hotkey`, through
//! [`parse_global_hotkey`] at startup and when the settings change) and the hotkey control of the
//! settings panel (`msctls_hotkey32`, [`from_hotkey_control`] → [`validate_global_hotkey`]) — and
//! both pass the decision through the single place [`validate_global_hotkey`].
//!
//! The `Win` modifier is not accepted. The parser makes `Win+` an error (the same as
//! `[keybindings]`), and the hotkey control has no `Win` in `HOTKEYF_*`, so the two agree; widening
//! it only here would create an asymmetry where a value that cannot be entered in the settings
//! panel can be written only in the config.

use crate::presentation::keyboard::binding::Chord;
use crate::presentation::keyboard::binding::parse::{format_chord, is_reserved, parse_chord};
use windows::Win32::UI::Controls::{HOTKEYF_ALT, HOTKEYF_CONTROL, HOTKEYF_SHIFT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
};

/// The reason a chord cannot be accepted as the global hotkey.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyRejection {
    /// The chord string cannot be interpreted (the explanatory message of [`parse_chord`]). For a
    /// chord that comes from the hotkey control, it is a "key without a name that can be written
    /// to the config" (numeric keypad, OEM symbols, etc.).
    Unparsable(String),
    /// Neither `Ctrl` nor `Alt` is present. It would take that bare key (a capital letter or a
    /// symbol if only `Shift`) from the whole OS.
    NoModifier,
    /// A chord that is also reserved in `[keybindings]` (the launch modifier + letter of the
    /// incremental search = `Shift`+letter by default, `Alt+F4` / `Alt+Space`, etc.).
    Reserved,
}

/// Whether the chord can be registered as the global hotkey.
///
/// The reserved check uses [`is_reserved`] of `[keybindings]` as it is. **It does not keep a set of
/// its own here** — so that this side does not keep looking at a stale set when the reserved band
/// of modifier + letter (#1379 principle 2) widens or narrows on the `[keybindings]` side, or moves
/// with the launch modifier setting (`[incremental_search]`, #1380).
///
/// As a consequence, when #2585 moved the default launch modifier from `Ctrl` to `Shift`,
/// `Ctrl`+letter (such as `Ctrl+E`) became registrable too — treated the same way as `Alt`+letter,
/// which could be registered before; the user chooses which chord to take from the whole OS. If it
/// overlaps a default of `[keybindings]` (such as `Ctrl+K`), that one is shadowed, as the note at
/// the top says.
pub fn validate_global_hotkey(chord: Chord) -> Result<(), HotkeyRejection> {
    if !(chord.ctrl || chord.alt) {
        return Err(HotkeyRejection::NoModifier);
    }
    if is_reserved(chord) {
        return Err(HotkeyRejection::Reserved);
    }
    // Whether it round-trips through the config. A virtual key that is not in the key name table
    // of `[keybindings]` is written as `VK_0x..` and becomes `Unparsable` at the next startup (it
    // passed in the settings panel but has no effect).
    if let Err(reason) = parse_chord(&format_chord(chord)) {
        return Err(HotkeyRejection::Unparsable(reason));
    }
    Ok(())
}

/// Turns a config string (`[resident] hotkey`) into a validated [`Chord`].
pub fn parse_global_hotkey(s: &str) -> Result<Chord, HotkeyRejection> {
    let chord = parse_chord(s).map_err(HotkeyRejection::Unparsable)?;
    validate_global_hotkey(chord)?;
    Ok(chord)
}

/// The (modifiers, virtual key) to pass to `RegisterHotKey`. `MOD_NOREPEAT` is added so that the
/// auto-repeat of a held key does not fire `WM_HOTKEY` repeatedly (bringing the window to the
/// front repeatedly would do no harm, but this avoids useless redraws).
pub fn to_register_args(chord: Chord) -> (HOT_KEY_MODIFIERS, u32) {
    let mut modifiers = MOD_NOREPEAT;
    if chord.ctrl {
        modifiers |= MOD_CONTROL;
    }
    if chord.alt {
        modifiers |= MOD_ALT;
    }
    if chord.shift {
        modifiers |= MOD_SHIFT;
    }
    (modifiers, chord.key as u32)
}

/// Hotkey control (the return value of `HKM_GETHOTKEY`) → [`Chord`]. The low byte is the virtual
/// key and the high byte is `HOTKEYF_*`. `None` if the virtual key is 0 (nothing entered).
///
/// `HOTKEYF_EXT` (extended key; the mark that tells the `Enter` of the numeric keypad from the
/// `Enter` of the main block) is dropped — `RegisterHotKey` registers by virtual key, so either
/// `Enter` gives the same chord.
pub fn from_hotkey_control(word: u16) -> Option<Chord> {
    let vk = word & 0xFF;
    if vk == 0 {
        return None;
    }
    let flags = (word >> 8) as u32;
    Some(Chord {
        key: vk,
        ctrl: flags & HOTKEYF_CONTROL != 0,
        alt: flags & HOTKEYF_ALT != 0,
        shift: flags & HOTKEYF_SHIFT != 0,
    })
}

/// [`Chord`] → the word to put into the hotkey control (the `wParam` of `HKM_SETHOTKEY`).
pub fn to_hotkey_control(chord: Chord) -> u16 {
    let mut flags: u32 = 0;
    if chord.ctrl {
        flags |= HOTKEYF_CONTROL;
    }
    if chord.alt {
        flags |= HOTKEYF_ALT;
    }
    if chord.shift {
        flags |= HOTKEYF_SHIFT;
    }
    ((flags as u16) << 8) | (chord.key & 0xFF)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::keyboard::binding::parse::format_chord;
    use windows::Win32::UI::Controls::HOTKEYF_EXT;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F12, VK_HOME, VK_RETURN};

    /// A key with no modifier or only `Shift` would take the bare key (capital letters, symbols)
    /// from the whole OS, so it is not registered (the same two forms as `HKCOMB_NONE | HKCOMB_S`
    /// of the settings panel).
    #[test]
    fn a_global_hotkey_needs_ctrl_or_alt() {
        for text in ["F12", "Home", "Shift+F12", "Shift+A", "Shift+1"] {
            assert_eq!(
                parse_global_hotkey(text),
                Err(HotkeyRejection::NoModifier),
                "{text}"
            );
        }
    }

    /// A key whose name cannot be written to the config (numeric keypad, OEM symbols) is not
    /// registered even if the hotkey control accepts it — it could not be read at the next startup.
    #[test]
    fn keys_without_a_config_name_are_rejected() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_NUMPAD0, VK_OEM_MINUS};
        for vk in [VK_NUMPAD0.0, VK_OEM_MINUS.0] {
            let chord = Chord {
                key: vk,
                ctrl: true,
                alt: true,
                shift: false,
            };
            assert!(
                matches!(
                    validate_global_hotkey(chord),
                    Err(HotkeyRejection::Unparsable(_))
                ),
                "vk={vk:#x}"
            );
        }
    }

    /// The reserved set is identical to `is_reserved` of `[keybindings]` and is not kept
    /// separately. With the default launch modifier, `Shift`+letter and `Ctrl+Shift`+letter
    /// (incremental search) and `Ctrl+Alt`+letter (AltGr, reserved regardless of settings) are
    /// reserved.
    /// `Ctrl`+letter is not reserved and passes (before #2585 it was reserved).
    #[test]
    fn reserved_chords_are_rejected_with_the_same_predicate_as_keybindings() {
        for text in ["Ctrl+Alt+E", "Ctrl+Shift+Q", "Alt+F4", "Alt+Space"] {
            let chord = parse_chord(text).unwrap();
            assert!(
                is_reserved(chord),
                "{text} should be reserved in [keybindings] too"
            );
            assert_eq!(
                parse_global_hotkey(text),
                Err(HotkeyRejection::Reserved),
                "{text}"
            );
        }
        // `Ctrl`+letter is not reserved with the default launch modifier.
        assert!(!is_reserved(parse_chord("Ctrl+E").unwrap()));
        assert!(parse_global_hotkey("Ctrl+E").is_ok());
    }

    /// A chord made by adding modifiers to the band of "keys free by default" in keyboard.md
    /// (the function tier and named keys) passes.
    #[test]
    fn free_chords_are_accepted() {
        for text in [
            "Ctrl+Alt+F12",
            "Ctrl+Shift+F9",
            "Alt+Shift+Home",
            "Ctrl+Alt+4",
        ] {
            let chord = parse_global_hotkey(text).unwrap_or_else(|e| panic!("{text}: {e:?}"));
            assert_eq!(format_chord(chord), text, "round-trips in canonical form");
        }
    }

    #[test]
    fn unparsable_text_is_reported() {
        assert!(matches!(
            parse_global_hotkey("Win+F12"),
            Err(HotkeyRejection::Unparsable(_))
        ));
        assert!(matches!(
            parse_global_hotkey("Ctrl+NoSuchKey"),
            Err(HotkeyRejection::Unparsable(_))
        ));
        assert!(matches!(
            parse_global_hotkey(""),
            Err(HotkeyRejection::Unparsable(_))
        ));
    }

    /// The hotkey control word and `Chord` round-trip, and `HOTKEYF_EXT` is dropped. Nothing
    /// entered (vk=0) gives `None`.
    #[test]
    fn hotkey_control_word_round_trips() {
        let chord = Chord {
            key: VK_F12.0,
            ctrl: true,
            alt: true,
            shift: false,
        };
        let word = to_hotkey_control(chord);
        assert_eq!(word & 0xFF, VK_F12.0);
        assert_eq!(from_hotkey_control(word), Some(chord));

        let with_ext = word | ((HOTKEYF_EXT as u16) << 8);
        assert_eq!(
            from_hotkey_control(with_ext),
            Some(chord),
            "the extended-key mark does not carry into the chord"
        );

        let all = Chord {
            key: VK_HOME.0,
            ctrl: true,
            alt: true,
            shift: true,
        };
        assert_eq!(from_hotkey_control(to_hotkey_control(all)), Some(all));

        assert_eq!(from_hotkey_control(0), None);
        assert_eq!(
            from_hotkey_control((HOTKEYF_CONTROL as u16) << 8),
            None,
            "a word with only modifiers and no virtual key is nothing entered"
        );
    }

    /// The arguments of `RegisterHotKey` carry the modifiers and `MOD_NOREPEAT`.
    #[test]
    fn register_args_carry_modifiers_and_norepeat() {
        let chord = parse_global_hotkey("Ctrl+Shift+F9").unwrap();
        let (modifiers, vk) = to_register_args(chord);
        assert_eq!(vk, 0x78, "VK_F9");
        assert_eq!(modifiers, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT);
        assert_eq!(
            modifiers & MOD_ALT,
            HOT_KEY_MODIFIERS(0),
            "a modifier that is not pressed does not carry"
        );

        // Even for a reserved one the conversion itself is pure (validation is the caller's job).
        let enter = Chord {
            key: VK_RETURN.0,
            ctrl: false,
            alt: true,
            shift: false,
        };
        assert_eq!(to_register_args(enter), (MOD_ALT | MOD_NOREPEAT, 0x0D));
    }
}
