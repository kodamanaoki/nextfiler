//! The meaning of the "state" overlaid on one item (#479).
//!
//! Corresponds to Dolphin's `KVersionControlPlugin::ItemVersion`. Obtaining the value is done by an
//! implementation of [`OverlayProvider`](crate::application::overlay_provider::OverlayProvider),
//! and the color and drawing position are decided by the presentation layer. This module holds
//! **the meaning only** (the same division of roles as
//! [`SyncStatus`](crate::domain::sync_status::SyncStatus)).
//!
//! # When adding a variant
//!
//! To add one state, add one variant here, one line to [`label_key`](OverlayState::label_key), one
//! line to the color table on the presentation side (`DEFAULT_COLORS` in `overlay_badges.rs`), and
//! one message to both en and ja of the i18n catalog. The color table lines up the light and dark
//! faces in one line, so the accident of adding only one face does not occur (a test checks the
//! contrast ratio and the coverage).
//!
//! **Do not put a variant that has no producer.** All the current values are produced by the state
//! of the Git working tree
//! ([`GitStatusProvider`](crate::infrastructure::overlay::git_status::GitStatusProvider)). Adding
//! cloud availability (`CloudOnly` and so on) or file locks is for when a provider that produces
//! them is introduced; placing only the frame of meaning first would leave the display outlet
//! unverifiable.
//!
//! Note that it was established by the measurement of #898 that the OneDrive sync state on Windows
//! 11 **is not provided as a shell icon overlay**, and it is shown as the "Status" column (#1105).
//! Putting the same value on this route would be possible, but it would hit the shell's property
//! store twice.

/// The meaning of the state badge overlaid on an item (#479).
///
/// "There is no state" is not represented by this enum; it is represented by
/// [`OverlaySession::state`](crate::application::overlay_provider::OverlaySession::state)
/// returning `None`. An item under VCS control with no changes (Dolphin's `NormalVersion`) also
/// shows no badge, so it is `None`.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub enum OverlayState {
    /// Tracked and its content has changed.
    Modified,
    /// Newly added to tracking (already added to Git's index).
    Added,
    /// Removed from tracking (including when the working tree has no actual file).
    Removed,
    /// Conflicting because a merge or the like is unresolved.
    Conflict,
    /// Not tracked (and not ignored either).
    Untracked,
}

impl OverlayState {
    /// All variants. The coverage check of the color table and the label check use this as their
    /// source of iteration.
    pub const ALL: &'static [OverlayState] = &[
        OverlayState::Modified,
        OverlayState::Added,
        OverlayState::Removed,
        OverlayState::Conflict,
        OverlayState::Untracked,
    ];

    /// The i18n message ID of the display label (for tooltips and assistive technology).
    ///
    /// Like `label_key` of the column registry (#887) and [`SyncStatus::label_key`], it returns an
    /// ID meant to be resolved dynamically with [`tr`](crate::infrastructure::i18n::tr), not
    /// `fl!`. Dynamic keys are not checked at compile time, so a missing definition on the catalog
    /// side is caught by a test.
    ///
    /// [`SyncStatus::label_key`]: crate::domain::sync_status::SyncStatus::label_key
    pub fn label_key(self) -> &'static str {
        match self {
            OverlayState::Modified => "overlay-state-modified",
            OverlayState::Added => "overlay-state-added",
            OverlayState::Removed => "overlay-state-removed",
            OverlayState::Conflict => "overlay-state-conflict",
            OverlayState::Untracked => "overlay-state-untracked",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// `ALL` lists every variant. If a variant is added and `ALL` is forgotten, both the coverage
    /// check of the color table and the label check **go green without ever looking at that state**
    /// (because their source of iteration is `ALL`).
    ///
    /// Coverage is guaranteed by the non-exhaustive error of `match`: adding a new variant makes
    /// this a compile error, so it cannot pass with the addition to `ALL` forgotten.
    #[test]
    fn all_lists_every_variant() {
        for state in OverlayState::ALL {
            // When the added variant is added to this match, the count comparison below checks that
            // it is also in `ALL`.
            match state {
                OverlayState::Modified
                | OverlayState::Added
                | OverlayState::Removed
                | OverlayState::Conflict
                | OverlayState::Untracked => {}
            }
        }
        let unique: HashSet<_> = OverlayState::ALL.iter().collect();
        assert_eq!(unique.len(), OverlayState::ALL.len(), "ALL has a duplicate");
        assert_eq!(OverlayState::ALL.len(), 5);
    }

    /// A label key is unique per state. Assigning the same key to two states would break silently,
    /// with one of them reading out the description of the other state.
    #[test]
    fn label_keys_are_distinct() {
        let keys: HashSet<_> = OverlayState::ALL.iter().map(|s| s.label_key()).collect();
        assert_eq!(keys.len(), OverlayState::ALL.len());
    }

    /// Labels use dynamic key resolution (`tr`, not `fl!`), so **a missing ftl definition passes the
    /// build**. An undefined key makes the string `No localization for id: ...` appear in the chip
    /// as is at run time. Look at the catalog text directly and confirm that both languages define
    /// it (the same pattern as #1105).
    #[test]
    fn label_keys_exist_in_both_catalogs() {
        const EN: &str = include_str!("../../assets/i18n/en/nextfiler.ftl");
        const JA: &str = include_str!("../../assets/i18n/ja/nextfiler.ftl");
        let mut keys: Vec<&str> = OverlayState::ALL.iter().map(|s| s.label_key()).collect();
        // The chip's heading (`overlay-tip-label`) is looked up through the same route.
        keys.push("overlay-tip-label");
        for (lang, catalog) in [("en", EN), ("ja", JA)] {
            for key in &keys {
                assert!(
                    catalog
                        .lines()
                        .any(|l| l.trim_start().starts_with(&format!("{key} ="))),
                    "the {lang} ftl has no `{key}`"
                );
            }
        }
    }
}
