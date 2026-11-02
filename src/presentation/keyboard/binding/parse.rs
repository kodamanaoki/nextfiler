//! Conversion between chord strings (`"Ctrl+Shift+N"` / `"Delete"` / `"\\"`, etc.) and [`Chord`]
//! (#41).
//!
//! The keys of the `[keybindings]` section of the config file are written in this string form. The
//! parser reads "modifiers (`Ctrl+` / `Alt+` / `Shift+`, case-insensitive) + a key token".
//! `Alt` is used for history navigation (`Alt+Left` / `Alt+Right`, #1037). `Meta` / `Win` etc. are
//! not supported (they are explicitly an error).
//!
//! ## Note on the physical layout
//!
//! `:` ([`KEY_COLON`] = `VK_OEM_1`), `^` ([`KEY_CARET`] = `VK_OEM_7`) and
//! `\` ([`KEY_BACKSLASH`] = `VK_OEM_5`) are **key-cap labels that assume the JIS physical layout**.
//! The same virtual key code has a different label on the ANSI layout (for example `VK_OEM_1` is
//! `;` on ANSI), so note that the symbols accepted here are "the JIS key-cap labels that correspond
//! to the virtual key codes" (see the design note at the top of [`binding`](super)).
//!
//! The exception is `=` ([`KEY_EQUAL`] = `VK_OEM_PLUS`), which is named by its **US key-cap
//! label**. It is a key added to write the default pin key of the US layout (#1529); on JIS the
//! same virtual key is the `;` key (writing the JIS `;` would be easy to confuse with the ANSI
//! label of `VK_OEM_1`, so `=` was made the name).

use super::{Chord, Modifiers};
use crate::presentation::keyboard::constants::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F4, VK_HOME, VK_INSERT, VK_LEFT,
    VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
};

/// Named keys (multi-character tokens) -> virtual key code. Matched in lower case. Includes
/// aliases.
const NAMED_KEYS: &[(&str, u16)] = &[
    ("space", VK_SPACE.0),
    ("delete", VK_DELETE.0),
    ("del", VK_DELETE.0),
    ("insert", VK_INSERT.0),
    ("ins", VK_INSERT.0),
    ("home", VK_HOME.0),
    ("end", VK_END.0),
    ("pageup", VK_PRIOR.0),
    ("pgup", VK_PRIOR.0),
    ("prior", VK_PRIOR.0),
    ("pagedown", VK_NEXT.0),
    ("pgdn", VK_NEXT.0),
    ("next", VK_NEXT.0),
    ("left", VK_LEFT.0),
    ("right", VK_RIGHT.0),
    ("up", VK_UP.0),
    ("down", VK_DOWN.0),
    ("tab", VK_TAB.0),
    ("enter", VK_RETURN.0),
    ("return", VK_RETURN.0),
    ("escape", VK_ESCAPE.0),
    ("esc", VK_ESCAPE.0),
    ("backspace", VK_BACK.0),
    ("backslash", KEY_BACKSLASH),
    ("colon", KEY_COLON),
    ("caret", KEY_CARET),
    ("slash", KEY_SLASH),
    ("equal", KEY_EQUAL),
    ("equals", KEY_EQUAL),
];

/// Key token (the last segment, without the modifiers) -> virtual key code.
fn key_to_vk(token: &str) -> Option<u16> {
    let t = token.trim();
    let chars: Vec<char> = t.chars().collect();
    if chars.len() == 1 {
        let ch = chars[0];
        if ch.is_ascii_alphabetic() {
            return Some(ch.to_ascii_uppercase() as u16);
        }
        if ch.is_ascii_digit() {
            // '0'..'9' (0x30..0x39) are the virtual key codes of the digit keys as they are.
            return Some(ch as u16);
        }
        return match ch {
            '\\' => Some(KEY_BACKSLASH),
            ':' => Some(KEY_COLON),
            '^' => Some(KEY_CARET),
            '/' => Some(KEY_SLASH),
            '=' => Some(KEY_EQUAL),
            _ => None,
        };
    }
    let lower = t.to_ascii_lowercase();
    // F1..F24.
    if let Some(rest) = lower.strip_prefix('f')
        && let Ok(n) = rest.parse::<u16>()
        && (1..=24).contains(&n)
    {
        return Some(VK_F1.0 + (n - 1));
    }
    NAMED_KEYS
        .iter()
        .find(|(name, _)| *name == lower)
        .map(|(_, vk)| *vk)
}

/// Parses a chord string into a [`Chord`]. On failure, returns a descriptive message used for the
/// warning.
///
/// Accepted examples: `"K"` / `"Shift+C"` / `"Ctrl+Insert"` / `"Alt+Left"` / `"Delete"` / `"F2"` /
/// `"\\"` / `":"`. The only modifiers are `Ctrl` / `Alt` / `Shift` (case-insensitive). `Meta` /
/// `Win` etc. are not supported and are an error.
pub fn parse_chord(s: &str) -> Result<Chord, String> {
    let mut ctrl = false;
    let mut shift = false;
    let mut alt = false;
    // Note: `+` is the delimiter that separates "modifiers + key". The current set of supported
    // keys (alphanumerics, F1-24, and the named/symbol keys `\` `:` `^` `/` `=`) contains no `+`,
    // so this is safe, but if a symbol key that contains `+` or is confusable with it is added to
    // the table later, such as `+` (the Shift label of `VK_OEM_PLUS`; that same key is now written
    // `=`) or `;` (the `VK_OEM_1` label on the ANSI layout), this tokenization (last segment = the
    // key) has to be revisited.
    let parts: Vec<&str> = s.split('+').collect();
    // The last segment is the key; the others are modifiers.
    let (mods, key_seg) = parts.split_at(parts.len() - 1);
    let key_tok = key_seg[0].trim();
    for m in mods {
        match m.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "shift" => shift = true,
            "alt" => alt = true,
            "" => return Err(format!("empty modifier: '{s}'")),
            "meta" | "win" | "super" | "cmd" => {
                return Err(format!("unsupported modifier '{}': '{s}'", m.trim()));
            }
            other => return Err(format!("unknown modifier '{other}': '{s}'")),
        }
    }
    let key = key_to_vk(key_tok).ok_or_else(|| format!("unknown key name '{key_tok}': '{s}'"))?;
    Ok(Chord {
        key,
        ctrl,
        shift,
        alt,
    })
}

/// Parses a chord string that may contain a two-stroke sequence (`"X K"`, #1351) into
/// `(first stroke, second stroke)`.
///
/// Strokes are separated by whitespace, up to 2 strokes (runs of whitespace and leading or trailing
/// whitespace count as one separator). Each stroke is interpreted by [`parse_chord`]. With no
/// whitespace the result is `(chord, None)`. Three or more strokes, or an empty string, is an
/// error. [`parse_chord`] itself is unchanged (`global_hotkey` shares it).
///
/// **Whitespace next to a `+` is not a stroke separator.** [`parse_chord`] trims each token it
/// splits on `+`, so before #1351 a spelling such as `"Ctrl + Insert"` also worked. Splitting
/// plainly on whitespace would turn it into 3 strokes (`Ctrl` / `+` / `Insert`) that are silently
/// ignored (the warning goes only to the log), so when the previous word ends with `+` or the next
/// word starts with `+`, the words are joined into the same stroke.
pub fn parse_key_sequence(s: &str) -> Result<(Chord, Option<Chord>), String> {
    let mut words: Vec<String> = Vec::new();
    for word in s.split_whitespace() {
        match words.last_mut() {
            Some(last) if last.ends_with('+') || word.starts_with('+') => last.push_str(word),
            _ => words.push(word.to_string()),
        }
    }
    let mut strokes = words.iter();
    let Some(first) = strokes.next() else {
        return Err(format!("empty key specification: '{s}'"));
    };
    let first = parse_chord(first)?;
    let Some(second) = strokes.next() else {
        return Ok((first, None));
    };
    let second = parse_chord(second)?;
    if strokes.next().is_some() {
        return Err(format!(
            "a key sequence of 3 or more strokes cannot be specified (2 strokes at most): '{s}'"
        ));
    }
    Ok((first, Some(second)))
}

/// Interprets a modifiers-only string (the trigger modifiers of the incremental search, #1380).
///
/// It accepts the same modifier tokens as [`parse_chord`] (`Ctrl`/`Control`/`Shift`/`Alt`,
/// case-insensitive, in any order) but contains no key. `"none"` (case-insensitive, leading and
/// trailing whitespace trimmed) or an empty string means "no assignment", i.e. `Ok(None)`.
/// `Meta`/`Win` etc., a string that contains a key token (`"Ctrl+K"` etc.), and an empty modifier
/// (`"Ctrl+"`) are errors.
pub fn parse_modifiers(s: &str) -> Result<Option<Modifiers>, String> {
    let trimmed = s.trim();
    if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
        return Ok(None);
    }
    let mut ctrl = false;
    let mut shift = false;
    let mut alt = false;
    for m in trimmed.split('+') {
        match m.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "shift" => shift = true,
            "alt" => alt = true,
            "" => return Err(format!("empty modifier: '{s}'")),
            other => return Err(format!("unknown modifier '{other}': '{s}'")),
        }
    }
    Ok(Some(Modifiers { ctrl, shift, alt }))
}

/// Virtual key code -> key name for display (canonical form). The reverse lookup that round-trips
/// with [`format_chord`].
///
/// **The invariant is that the notation round-trips with [`parse_chord`]** (pinned by
/// `round_trips_via_format`). The notation shown on screen is [`display_key`], which takes this as
/// its base and replaces only the arrows with symbols; the round-trip property is carried here.
/// Readers outside the module use either [`format_chord`] or [`display_chord`], so this function
/// itself can stay private.
fn vk_to_name(vk: u16) -> String {
    // Letters (0x41..0x5A) / digits (0x30..0x39) are the single character as they are.
    if (0x41..=0x5A).contains(&vk) || (0x30..=0x39).contains(&vk) {
        return char::from(vk as u8).to_string();
    }
    // F1..F24.
    if (VK_F1.0..=VK_F1.0 + 23).contains(&vk) {
        return format!("F{}", vk - VK_F1.0 + 1);
    }
    match vk {
        KEY_BACKSLASH => "\\".into(),
        KEY_COLON => ":".into(),
        KEY_CARET => "^".into(),
        KEY_SLASH => "/".into(),
        KEY_EQUAL => "=".into(),
        x if x == VK_SPACE.0 => "Space".into(),
        x if x == VK_DELETE.0 => "Delete".into(),
        x if x == VK_INSERT.0 => "Insert".into(),
        x if x == VK_HOME.0 => "Home".into(),
        x if x == VK_END.0 => "End".into(),
        x if x == VK_PRIOR.0 => "PageUp".into(),
        x if x == VK_NEXT.0 => "PageDown".into(),
        x if x == VK_LEFT.0 => "Left".into(),
        x if x == VK_RIGHT.0 => "Right".into(),
        x if x == VK_UP.0 => "Up".into(),
        x if x == VK_DOWN.0 => "Down".into(),
        x if x == VK_TAB.0 => "Tab".into(),
        x if x == VK_RETURN.0 => "Enter".into(),
        x if x == VK_ESCAPE.0 => "Escape".into(),
        x if x == VK_BACK.0 => "Backspace".into(),
        _ => format!("VK_{vk:#06X}"),
    }
}

/// [`Chord`] to the canonical chord string. Joins in the order `Ctrl+` -> `Alt+` -> `Shift+` ->
/// key name (the conventional Windows order).
pub fn format_chord(chord: Chord) -> String {
    let mut s = String::new();
    if chord.ctrl {
        s.push_str("Ctrl+");
    }
    if chord.alt {
        s.push_str("Alt+");
    }
    if chord.shift {
        s.push_str("Shift+");
    }
    s.push_str(&vk_to_name(chord.key));
    s
}

/// [`Chord`] to a **human-readable notation**. It joins in the same order as [`format_chord`] and
/// replaces only the arrow keys with symbols.
///
/// The round-trippable canonical form is the responsibility of [`format_chord`], which is left
/// unchanged (the `Left` <-> `←` round trip is not accepted by [`parse_chord`]). This is the single
/// source of the notation shown on screen, and it has two readers:
///
/// - The keyboard shortcut list (#906, [`cheat_sheet`](super::super::cheat_sheet)) — the display
///   itself.
/// - The notation of the toolbar tooltips and the "…" overflow menu (#2372,
///   [`command_registry::shortcut_label`](crate::presentation::command_registry::shortcut_label))
///   — a notation derived from the effective binding table.
///
/// Arrows are shown as symbols (`Alt+←`). Changing this moves both at once, so one of them never
/// goes stale on its own.
pub fn display_chord(chord: Chord) -> String {
    let mut s = String::new();
    if chord.ctrl {
        s.push_str("Ctrl+");
    }
    if chord.alt {
        s.push_str("Alt+");
    }
    if chord.shift {
        s.push_str("Shift+");
    }
    s.push_str(&display_key(chord.key));
    s
}

/// The separator used when a command has several keys assigned (`D / Delete`). Shared by the
/// keyboard shortcut list (#906) and the tooltip / "…" notation (#2372).
pub const KEY_SEPARATOR: &str = " / ";

/// A two-stroke sequence (the return value of [`parse_key_sequence`]) to a **human-readable
/// notation**. Each stroke is formatted by [`display_chord`] and joined with a space. For a single
/// stroke it is the same as [`display_chord`].
pub fn display_sequence(first: Chord, then: Option<Chord>) -> String {
    match then {
        Some(then) => format!("{} {}", display_chord(first), display_chord(then)),
        None => display_chord(first),
    }
}

/// Display notation of a key name. Only the arrows become symbols (everything else is the canonical
/// form of [`vk_to_name`] as it is).
///
/// Only the per-chord [`display_chord`] is exposed (no caller needs the notation of a bare key).
/// In this crate, which has a `lib.rs`, an unused `pub fn` is not caught by `dead_code`, so it
/// stays private until a caller appears.
fn display_key(vk: u16) -> String {
    match vk {
        x if x == VK_LEFT.0 => "←".into(),
        x if x == VK_RIGHT.0 => "→".into(),
        x if x == VK_UP.0 => "↑".into(),
        x if x == VK_DOWN.0 => "↓".into(),
        _ => vk_to_name(vk),
    }
}

/// Whether this chord is a reserved key that "never reaches the binding table and so has no
/// effect" (#41).
///
/// Delegates to [`is_reserved_with`], using the effective incremental-search trigger modifiers
/// returned by [`isearch_keys()`](super::isearch_keys). This is the only one that uses the same
/// effective value as the real check at key press;
/// [`merge::build_effective`](super::merge::build_effective) runs before the globals are
/// initialized, so it calls [`is_reserved_with`] directly with a value built separately from
/// `config`.
pub fn is_reserved(chord: Chord) -> bool {
    is_reserved_with(chord, super::isearch_keys())
}

/// Whether this chord is a reserved key that "never reaches the binding table and so has no
/// effect", decided with `keys` (the effective incremental-search trigger modifiers, #1380) given
/// explicitly (#41).
///
/// Assigning such a chord would not make it work as a command, so it is the target of a warning
/// and a skip at merge time. There are 3 groups (the former B was removed in #2585; the heading
/// letters are not renumbered because other places refer to them):
///
/// **A. The special tier of `dispatch` consumes it first** ([`dispatch`](super::super::handler)):
/// - A bare (non-`Ctrl`) `/` (instant filter), `:` (command palette) and `S` (search mode)
/// - `Enter` / `Esc` / `Tab` / `Backspace` (mode transitions and text consumption; regardless of
///   modifiers)
/// - The combinations of `keys.forward` / `keys.backward` + a letter (incremental search. The
///   default is `Shift`+letter / `Ctrl+Shift`+letter; before #2585 it was `Ctrl`+letter /
///   `Ctrl+Shift`+letter). A side with no assignment (`None`) is not reserved.
///
/// **B. (Removed) Keys for which [`GlobalKeyHandler`](super::super::handlers::global) sends a
/// fixed command without going through the table.** The last one remaining, `Shift+Q` (cloud
/// management), was removed together with its hard-coded handling in #2585, when `Shift`+letter
/// was handed over to the incremental search. Before that, `F11` (preview toggle) became an
/// ordinary binding of `F3` with the unification in #1531 and left the reserved set (the check at
/// the time did not look at modifiers, so it also blocked `Shift+F11` / `Ctrl+F11`).
///
/// **C. `Alt` combinations that the OS uses for window operations** (#1037):
/// - `Alt+F4` (close the window) and `Alt+Space` (system menu). Intercepting them would make them
///   stop working, so [`KeyEventFilter`](crate::presentation::key_event_filter) leaves them to the
///   default processing.
///
/// **D. `Ctrl+Alt`+letter (AltGr) is always reserved regardless of settings** (#1380). The
/// existing mechanism (#1037) that keeps AltGr input on international layouts from turning into
/// bare-letter commands must not be opened up by customizing the trigger modifiers — if this is
/// dropped, it would not ride the `WM_KEYDOWN` intercept lane and would end up "assignable in the
/// settings but not actually working".
///
/// # Former category "keys that per-control handlers pass through" (resolved in #1575)
///
/// A bare `PageUp` / `PageDown` used to be reserved here. The keys of the pass-through set (arrows
/// / `PageUp` / `PageDown` / `F10`) can now be assigned in the exact-match lane of
/// [`intercept_exact_in_view`](super::intercept_exact_in_view), so they are **ordinary assignment
/// targets, not reserved**. The "keep page navigation on a bare press" of #878 is preserved in the
/// form of passing through when unbound.
///
/// Note that the arrows and `F10` were **not listed in this category either** at the time (i.e.
/// they could be written in the settings but did nothing, with no warning). It was a choice between
/// closing the coverage gap on the reserved side or letting them take the route; #1575 took the
/// latter.
pub fn is_reserved_with(chord: Chord, keys: super::IncrementalSearchKeys) -> bool {
    let k = chord.key;
    let is_alpha = (0x41..=0x5A).contains(&k);
    // A. The special tier.
    if !chord.ctrl && matches!(k, KEY_SLASH | KEY_COLON | KEY_S) {
        return true;
    }
    if k == VK_RETURN.0 || k == VK_ESCAPE.0 || k == VK_TAB.0 || k == VK_BACK.0 {
        return true;
    }
    if keys.direction(chord).is_some() {
        return true;
    }
    // C. `Alt` combinations that the OS uses for window operations.
    if chord.alt && (k == VK_F4.0 || k == VK_SPACE.0) {
        return true;
    }
    // D. Ctrl+Alt+letter (AltGr) is always reserved regardless of settings (with or without Shift).
    if is_alpha && chord.ctrl && chord.alt {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The trigger modifiers of the incremental search (#1380). Checks the 7 non-empty
    /// combinations, `none` / the empty string, any order, case-insensitivity and invalid values.
    #[test]
    fn parses_modifier_only_strings() {
        fn m(ctrl: bool, shift: bool, alt: bool) -> Modifiers {
            Modifiers { ctrl, shift, alt }
        }

        // The 7 non-empty combinations.
        assert_eq!(
            parse_modifiers("Ctrl").unwrap(),
            Some(m(true, false, false))
        );
        assert_eq!(parse_modifiers("Alt").unwrap(), Some(m(false, false, true)));
        assert_eq!(
            parse_modifiers("Shift").unwrap(),
            Some(m(false, true, false))
        );
        assert_eq!(
            parse_modifiers("Ctrl+Shift").unwrap(),
            Some(m(true, true, false))
        );
        assert_eq!(
            parse_modifiers("Ctrl+Alt").unwrap(),
            Some(m(true, false, true))
        );
        assert_eq!(
            parse_modifiers("Alt+Shift").unwrap(),
            Some(m(false, true, true))
        );
        assert_eq!(
            parse_modifiers("Ctrl+Alt+Shift").unwrap(),
            Some(m(true, true, true))
        );

        // No assignment.
        assert_eq!(parse_modifiers("none").unwrap(), None);
        assert_eq!(parse_modifiers("").unwrap(), None);
        assert_eq!(parse_modifiers(" None ").unwrap(), None);
        assert_eq!(parse_modifiers("NONE").unwrap(), None);

        // Any order, case-insensitive, alias (control).
        assert_eq!(
            parse_modifiers("shift+control").unwrap(),
            Some(m(true, true, false))
        );
        assert_eq!(
            parse_modifiers("SHIFT+CTRL").unwrap(),
            Some(m(true, true, false))
        );

        // Invalid values.
        assert!(parse_modifiers("Win").is_err());
        assert!(parse_modifiers("Ctrl+K").is_err());
        assert!(parse_modifiers("Ctrl+").is_err());
        assert!(parse_modifiers("foo").is_err());
    }

    #[test]
    fn parses_plain_alpha() {
        let c = parse_chord("K").unwrap();
        assert_eq!(c, Chord::plain(KEY_K));
        // Lower case is also accepted and normalized to upper case.
        assert_eq!(parse_chord("k").unwrap(), Chord::plain(KEY_K));
    }

    #[test]
    fn parses_modifiers() {
        assert_eq!(parse_chord("Shift+C").unwrap(), Chord::shift(KEY_C));
        assert_eq!(parse_chord("Ctrl+Insert").unwrap(), Chord::ctrl(KEY_INSERT));
        // Modifiers with different case, aliases and any order.
        assert_eq!(
            parse_chord("control+shift+n").unwrap(),
            Chord {
                key: KEY_N,
                ctrl: true,
                shift: true,
                alt: false
            }
        );
    }

    #[test]
    fn parses_named_and_symbol_keys() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DELETE, VK_F1, VK_SPACE};
        assert_eq!(parse_chord("Delete").unwrap(), Chord::plain(VK_DELETE.0));
        assert_eq!(parse_chord("del").unwrap(), Chord::plain(VK_DELETE.0));
        assert_eq!(parse_chord("Space").unwrap(), Chord::plain(VK_SPACE.0));
        assert_eq!(parse_chord("F1").unwrap(), Chord::plain(VK_F1.0));
        assert_eq!(parse_chord("F12").unwrap(), Chord::plain(VK_F1.0 + 11));
        assert_eq!(parse_chord("\\").unwrap(), Chord::plain(KEY_BACKSLASH));
        assert_eq!(parse_chord(":").unwrap(), Chord::plain(KEY_COLON));
        assert_eq!(parse_chord("^").unwrap(), Chord::plain(KEY_CARET));
        assert_eq!(
            parse_chord("Backslash").unwrap(),
            Chord::plain(KEY_BACKSLASH)
        );
        // #1529: the default pin key of the US layout. It can also be written by name.
        assert_eq!(parse_chord("=").unwrap(), Chord::plain(KEY_EQUAL));
        assert_eq!(parse_chord("Equal").unwrap(), Chord::plain(KEY_EQUAL));
        assert_eq!(
            parse_chord("Shift+=").unwrap(),
            Chord {
                key: KEY_EQUAL,
                ctrl: false,
                shift: true,
                alt: false
            }
        );
    }

    #[test]
    fn rejects_invalid() {
        assert!(parse_chord("Ctrl+Nope").is_err());
        assert!(parse_chord("").is_err());
        assert!(parse_chord("Meta+A").is_err());
        assert!(parse_chord("Win+L").is_err());
    }

    /// The `Alt` modifier and arrow key names (#1037). Any order and case-insensitivity work as
    /// with the other modifiers.
    #[test]
    fn parses_alt_and_arrow_keys() {
        assert_eq!(parse_chord("Alt+Left").unwrap(), Chord::alt(VK_LEFT.0));
        assert_eq!(parse_chord("alt+right").unwrap(), Chord::alt(VK_RIGHT.0));
        assert_eq!(parse_chord("Up").unwrap(), Chord::plain(VK_UP.0));
        assert_eq!(parse_chord("Down").unwrap(), Chord::plain(VK_DOWN.0));
        assert_eq!(
            parse_chord("shift+alt+ctrl+K").unwrap(),
            Chord {
                key: KEY_K,
                ctrl: true,
                shift: true,
                alt: true
            }
        );
    }

    #[test]
    fn round_trips_via_format() {
        for s in [
            "K",
            "Shift+C",
            "Ctrl+Insert",
            "Ctrl+Shift+N",
            "Delete",
            "Space",
            "Home",
            "End",
            "PageUp",
            "PageDown",
            "Alt+Left",
            "Alt+Right",
            "Up",
            "Down",
            "Ctrl+Alt+Shift+K",
            "F2",
            "\\",
            ":",
            "^",
            "/",
        ] {
            let chord = parse_chord(s).unwrap();
            let back = format_chord(chord);
            assert_eq!(back, s, "'{s}' does not round-trip (got '{back}')");
            // The reverse direction: re-parsing the format output gives the same chord.
            assert_eq!(parse_chord(&back).unwrap(), chord);
        }
    }

    #[test]
    fn parse_key_sequence_accepts_two_strokes() {
        assert_eq!(
            parse_key_sequence("X K").unwrap(),
            (Chord::plain(KEY_X), Some(Chord::plain(KEY_K)))
        );
        assert_eq!(
            parse_key_sequence("Ctrl+X Shift+K").unwrap(),
            (Chord::ctrl(KEY_X), Some(Chord::shift(KEY_K)))
        );
        assert_eq!(
            parse_key_sequence("  X   K  ").unwrap(),
            (Chord::plain(KEY_X), Some(Chord::plain(KEY_K)))
        );
        assert_eq!(
            parse_key_sequence("X").unwrap(),
            (Chord::plain(KEY_X), None)
        );
        assert!(parse_key_sequence("").is_err());
        assert!(parse_key_sequence("X Bogus").is_err());
    }

    /// Whitespace around a `+` is not a stroke separator (compatibility with the spelling that
    /// already worked before #1351).
    #[test]
    fn spaces_around_plus_stay_within_one_stroke() {
        let ctrl_k = parse_chord("Ctrl+K").unwrap();
        for s in ["Ctrl + K", "Ctrl+ K", "Ctrl +K", "  Ctrl  +  K  "] {
            assert_eq!(parse_key_sequence(s), Ok((ctrl_k, None)), "{s}");
        }
        let x = parse_chord("X").unwrap();
        let shift_k = parse_chord("Shift+K").unwrap();
        assert_eq!(parse_key_sequence("X Shift + K"), Ok((x, Some(shift_k))));
    }

    #[test]
    fn three_strokes_are_rejected() {
        assert!(parse_key_sequence("X K N").is_err());
    }

    #[test]
    fn display_sequence_round_trips() {
        // Arrows become symbols in display and cannot be parsed, so they are left out (the same
        // policy as `round_trips_via_format`).
        for s in [
            "K",
            "X K",
            "Ctrl+X Shift+K",
            "F2 Delete",
            "Alt+D Ctrl+Shift+N",
        ] {
            let (first, then) = parse_key_sequence(s).unwrap();
            let shown = display_sequence(first, then);
            assert_eq!(shown, s);
            assert_eq!(parse_key_sequence(&shown).unwrap(), (first, then));
        }
    }

    #[test]
    fn reserved_keys_detected() {
        // A bare '/' ':' 'S'.
        assert!(is_reserved(Chord::plain(KEY_SLASH)));
        assert!(is_reserved(Chord::plain(KEY_COLON)));
        assert!(is_reserved(Chord::plain(KEY_S)));
        // Shift+S is also reserved (S does not look at shift).
        assert!(is_reserved(Chord::shift(KEY_S)));
        // Shift+letter / Ctrl+Shift+letter (the incremental search default, #2585).
        assert!(is_reserved(Chord::shift(KEY_F)));
        assert!(is_reserved(Chord::ctrl_shift(KEY_F)));
        // Ctrl+letter left the reserved set in #2585 (it became the band of default bindings).
        assert!(!is_reserved(Chord::ctrl(KEY_F)));
        // Enter/Esc/Tab/Backspace.
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN, VK_TAB};
        assert!(is_reserved(Chord::plain(VK_RETURN.0)));
        assert!(is_reserved(Chord::plain(VK_ESCAPE.0)));
        assert!(is_reserved(Chord::plain(VK_TAB.0)));
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F11;
        // The hard-coded cloud management on Shift+Q (the former category B) was removed in #2585.
        // It is reserved as a trigger key of the incremental search, and frees up if the trigger
        // modifiers are changed.
        let alt_keys = super::super::IncrementalSearchKeys {
            forward: Some(super::super::Modifiers {
                ctrl: false,
                shift: false,
                alt: true,
            }),
            backward: None,
        };
        assert!(!is_reserved_with(Chord::shift(KEY_Q), alt_keys));
        // F11 left the set in #1531 (the preview was unified into the ordinary binding of F3). The
        // check did not look at modifiers, so Ctrl+F11 / Shift+F11 were blocked as collateral —
        // all 3 chords are free.
        assert!(!is_reserved(Chord::plain(VK_F11.0)));
        assert!(!is_reserved(Chord::ctrl(VK_F11.0)));
        assert!(!is_reserved(Chord::shift(VK_F11.0)));
        // `Alt` combinations that the OS uses for window operations (#1037).
        assert!(is_reserved(Chord::alt(VK_F4.0)));
        assert!(is_reserved(Chord::alt(VK_SPACE.0)));
        // F4 / Space without Alt are as before (Ctrl+F4 is the real binding that closes the tab,
        // Space is the selection toggle).
        assert!(!is_reserved(Chord::ctrl(VK_F4.0)));
        assert!(!is_reserved(Chord::plain(VK_SPACE.0)));
    }

    /// Keys of the pass-through set are **not reserved** (#1575).
    ///
    /// The arrows / `F10` used to be in the state "not on the reserved list, yet assigning them
    /// has no effect", and a bare `PageUp` / `PageDown` was reserved. Since they now go through the
    /// exact-match lane
    /// ([`intercept_exact_in_view`](super::super::intercept_exact_in_view)), **all of them can be
    /// assigned normally**. This fails when the reserved category is revived — in that case the
    /// lane side has to be reverted too, or it goes back to "can be written but has no effect".
    ///
    /// `Alt+PageUp` / `Alt+PageDown` are included because the condition of the former category B
    /// was only `!chord.ctrl`, so it **reserved even the `Alt` combinations** (the `Alt` lane had
    /// been alive since then, so chords that should work were discarded with a warning).
    #[test]
    fn pass_through_keys_are_not_reserved() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            VK_DOWN, VK_F10, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_UP,
        };
        for key in [VK_LEFT.0, VK_RIGHT.0, VK_UP.0, VK_DOWN.0, VK_F10.0] {
            for chord in [Chord::plain(key), Chord::shift(key), Chord::ctrl(key)] {
                assert!(!is_reserved(chord), "{chord:?} must not be reserved");
            }
        }
        for key in [VK_PRIOR.0, VK_NEXT.0] {
            for chord in [
                Chord::plain(key),
                Chord::shift(key),
                Chord::ctrl(key),
                Chord::alt(key),
            ] {
                assert!(!is_reserved(chord), "{chord:?} must not be reserved");
            }
        }
    }

    #[test]
    fn non_reserved_defaults_pass() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F5, VK_NEXT, VK_PRIOR};
        // The ordinary command keys used by default do not count as reserved.
        // Ctrl+PageUp/PageDown (the real bindings of tab operations) and a bare Q (the bookmark
        // toggle) are not reserved either.
        for c in [
            Chord::plain(KEY_K),
            Chord::plain(KEY_D),
            Chord::ctrl(KEY_K),
            Chord::ctrl(KEY_INSERT),
            Chord::ctrl(VK_PRIOR.0),
            Chord::ctrl(VK_NEXT.0),
            Chord::plain(KEY_Q),
            // The defaults of history navigation (#1037).
            Chord::alt(VK_LEFT.0),
            Chord::alt(VK_RIGHT.0),
            // The default of refresh (#1044). It used to be reserved but became a real binding.
            // The Ctrl combination also falls back to refresh through the modifier fallback, so it
            // is not reserved.
            Chord::plain(VK_F5.0),
            Chord::ctrl(VK_F5.0),
        ] {
            assert!(!is_reserved(c), "{c:?} must not be treated as reserved");
        }
    }

    /// #1380: the reserved band of `is_reserved_with` follows `IncrementalSearchKeys` exactly.
    ///
    /// For each setting, it brute-forces A-Z x 8 modifier combinations (every combination of
    /// ctrl/shift/alt) and checks only that the reservation matches one of "forward exact match +
    /// backward exact match + the Ctrl+Alt band (AltGr, with or without Shift) + the existing fixed
    /// reservation (`!ctrl && S`)" (it does not retrace the implementation; it recomputes
    /// independently as a set of bands).
    #[test]
    fn reserved_band_follows_isearch_keys() {
        use super::super::{AppConfig, IncrementalSearchKeys};
        use crate::domain::config::IncrementalSearchConfig;

        fn cfg(forward: Option<&str>, backward: Option<&str>) -> AppConfig {
            AppConfig {
                incremental_search: Some(IncrementalSearchConfig {
                    forward: forward.map(str::to_string),
                    backward: backward.map(str::to_string),
                    match_mode: None,
                }),
                ..Default::default()
            }
        }

        let configs: &[(&str, AppConfig)] = &[
            ("default", AppConfig::default()),
            ("Alt/Alt+Shift", cfg(Some("Alt"), Some("Alt+Shift"))),
            ("Shift/default backward", cfg(Some("Shift"), None)),
            ("none/none", cfg(Some("none"), Some("none"))),
            ("Ctrl+Shift only", cfg(Some("none"), Some("Ctrl+Shift"))),
        ];

        for (desc, config) in configs {
            let keys = IncrementalSearchKeys::from_config(config);
            for key in 0x41..=0x5Au16 {
                for ctrl in [false, true] {
                    for shift in [false, true] {
                        for alt in [false, true] {
                            let chord = Chord {
                                key,
                                ctrl,
                                shift,
                                alt,
                            };
                            let is_altgr = ctrl && alt;
                            let is_fixed = !ctrl && key == KEY_S;
                            let in_forward = keys.forward.is_some_and(|m| chord.modifiers_match(m));
                            let in_backward =
                                keys.backward.is_some_and(|m| chord.modifiers_match(m));
                            let expected = is_altgr || is_fixed || in_forward || in_backward;
                            assert_eq!(
                                is_reserved_with(chord, keys),
                                expected,
                                "setting '{desc}', {chord:?}: expected={expected}"
                            );
                        }
                    }
                }
            }
        }
    }
}
