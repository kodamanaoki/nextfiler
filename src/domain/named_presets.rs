//! Conventions for lists of named registrations (#1452 / #1487 / #1451).
//!
//! The batch-rename presets ([`BatchRenamePresetConfig`]), the pattern-mark presets
//! ([`MarkPatternPresetConfig`]) and the saved-filter presets ([`SavedFilterConfig`]) **do not
//! share a container (an array in config)** — their contents are unrelated to one another, and
//! mixing them into one array would drag a schema change of one into the loading of the other
//! (widening the surface of #1446). Only the handling of the "name" is common, so only that is
//! extracted here.
//!
//! - A name has its surrounding whitespace dropped. **Case is distinguished** (it is a display
//!   name the user gave, so `Photos` and `photos` are not decided to be the same name).
//! - A registration whose name becomes empty is not shown in the list (it would be an item that
//!   cannot be selected).
//! - Entries with the same name are collapsed into one. An overwrite **stays in its position**
//!   (the display order = the saved order, so it is not sent to the end).
//!
//! [`BatchRenamePresetConfig`]: crate::domain::config::BatchRenamePresetConfig
//! [`MarkPatternPresetConfig`]: crate::domain::config::MarkPatternPresetConfig
//! [`SavedFilterConfig`]: crate::domain::config::SavedFilterConfig

/// A registration that can be looked up by name. When a config type implements this, it can share
/// the conventions above as they are.
pub trait NamedPreset {
    /// The name of the registration (empty string if unset).
    fn preset_name(&self) -> &str;
    /// Writes the normalized name back.
    fn set_preset_name(&mut self, name: String);
}

/// Normalizes a name. It only drops the surrounding whitespace.
pub fn normalize_name(raw: &str) -> String {
    raw.trim().to_string()
}

/// The position of the registration whose name matches exactly. **An empty name matches no
/// registration.**
///
/// [`NamedPreset::preset_name`] collapses "the name is unset" into an empty string (every config
/// type holds it as an `Option<String>`), so if an empty string could be looked up, it would **hit
/// a registration that has no name**. Such an entry is not in a list that went through
/// [`sanitize`] in the first place, but making that an implicit premise would let
/// [`button_states`] enable "Delete" for a blank name. Rejecting it here removes the need for the
/// premise.
pub fn find<T: NamedPreset>(presets: &[T], name: &str) -> Option<usize> {
    if name.is_empty() {
        return None;
    }
    presets.iter().position(|p| p.preset_name() == name)
}

/// Arranges a list read from the settings into a form that can be shown in a list.
///
/// A registration with no name (or only whitespace) is dropped. Settings with several entries of
/// the same name (which can be made by hand-writing) are collapsed into one by **first wins** — if
/// the same name lined up on two rows, a registration the user thinks they deleted would remain.
///
/// **What it arranges is only what the loading side owns**, and this function does not write the
/// settings back. When the write-back happens differs by caller — the batch-rename dialog only
/// when the user saves or deletes, and the settings panel of pattern marks **even if OK is pressed
/// without touching that panel** (the settings dialog runs `write_to_config` of all panels every
/// time). In the latter, hand-written registrations with duplicate or empty names are collapsed by
/// a single press of OK.
pub fn sanitize<T: NamedPreset>(presets: Vec<T>) -> Vec<T> {
    let mut out: Vec<T> = Vec::new();
    for mut p in presets {
        let name = normalize_name(p.preset_name());
        if name.is_empty() || find(&out, &name).is_some() {
            continue;
        }
        p.set_preset_name(name);
        out.push(p);
    }
    out
}

/// Adds a registration. If one with the same name exists, only the content is replaced, **leaving
/// it in its position**.
pub fn upsert<T: NamedPreset>(presets: &mut Vec<T>, preset: T) {
    match find(presets, preset.preset_name()) {
        Some(i) => presets[i] = preset,
        None => presets.push(preset),
    }
}

/// Decides from the content of the name field whether "Save" and "Delete" can be pressed. The
/// return value is `(save, delete)`.
///
/// Saving needs a name — registering with a blank would add entries that cannot be shown in the
/// list (= can never be called up again). Delete is allowed **only when a registration with that
/// name actually exists** — if it could be pressed with a half-typed name, it would be impossible
/// to tell what will be deleted before pressing.
///
/// It holds no HWND because these two are the very specification written in the docs. If they were
/// written directly as the enabled/disabled state of controls, nobody would notice even if the
/// predicate were inverted until touching the running app.
pub fn button_states<T: NamedPreset>(presets: &[T], raw_name: &str) -> (bool, bool) {
    let name = normalize_name(raw_name);
    (!name.is_empty(), find(presets, &name).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A registration that merely holds one name and one body.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Entry {
        name: String,
        body: &'static str,
    }

    impl Entry {
        fn new(name: &str, body: &'static str) -> Self {
            Self {
                name: name.to_string(),
                body,
            }
        }
    }

    impl NamedPreset for Entry {
        fn preset_name(&self) -> &str {
            &self.name
        }
        fn set_preset_name(&mut self, name: String) {
            self.name = name;
        }
    }

    fn names(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn names_keep_their_case_but_lose_the_padding() {
        assert_eq!(normalize_name("  Photos  "), "Photos");
        assert_eq!(normalize_name("photos"), "photos");
        // A different case is a different registration.
        let list = vec![Entry::new("Photos", "a"), Entry::new("photos", "b")];
        assert_eq!(names(&sanitize(list)), vec!["Photos", "photos"]);
    }

    #[test]
    fn entries_without_a_usable_name_are_dropped() {
        let list = vec![
            Entry::new("  ", "a"),
            Entry::new("", "b"),
            Entry::new(" keep ", "c"),
        ];
        let out = sanitize(list);
        assert_eq!(names(&out), vec!["keep"]);
        assert_eq!(
            out[0].body, "c",
            "only the name is arranged and the body is not touched"
        );
    }

    #[test]
    fn duplicates_collapse_to_the_first_one() {
        // Collapse by first wins so that a registration the user thinks they deleted does not
        // remain as the second row.
        let list = vec![
            Entry::new("dup", "first"),
            Entry::new(" dup ", "second"),
            Entry::new("other", "x"),
        ];
        let out = sanitize(list);
        assert_eq!(names(&out), vec!["dup", "other"]);
        assert_eq!(out[0].body, "first");
    }

    #[test]
    fn upsert_keeps_the_position_of_an_existing_name() {
        // The display order = the saved order, so an overwrite does not send it to the end.
        let mut list = vec![
            Entry::new("a", "1"),
            Entry::new("b", "2"),
            Entry::new("c", "3"),
        ];
        upsert(&mut list, Entry::new("b", "new"));
        assert_eq!(names(&list), vec!["a", "b", "c"]);
        assert_eq!(list[1].body, "new");
    }

    #[test]
    fn upsert_appends_a_new_name() {
        let mut list = vec![Entry::new("a", "1")];
        upsert(&mut list, Entry::new("z", "9"));
        assert_eq!(names(&list), vec!["a", "z"]);
    }

    #[test]
    fn the_delete_button_needs_an_existing_registration() {
        let list = vec![Entry::new("a", "1")];
        // Delete cannot be pressed with a half-typed name (because it is impossible to tell what will
        // be deleted before pressing).
        assert_eq!(button_states(&list, "a"), (true, true));
        assert_eq!(button_states(&list, " a "), (true, true));
        assert_eq!(button_states(&list, "ab"), (true, false));
        // Save is not possible either if the name is empty.
        assert_eq!(button_states(&list, "   "), (false, false));
    }

    #[test]
    fn an_empty_name_matches_nothing_even_when_one_is_stored() {
        // `preset_name()` collapses "the name is unset" into an empty string, so if an empty string
        // could be looked up, it would hit a registration that has no name. This pins that it does
        // not hit even in a list from before it went through `sanitize`.
        let list = vec![Entry::new("", "nameless"), Entry::new("a", "1")];
        assert_eq!(find(&list, ""), None);
        assert_eq!(find(&list, "a"), Some(1));
        assert_eq!(button_states(&list, ""), (false, false));
    }
}
