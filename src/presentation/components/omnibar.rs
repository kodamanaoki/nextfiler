//! Mode definitions of the Omnibar (the unified input field; #644).
//!
//! Switches the single COMBOBOX of the address bar row between "path input", "filter" and so on,
//! depending on the state. Formerly the mode was expressed by overlaying a separate control (the
//! `filter_input` EDIT); the control itself is now unified into the one COMBOBOX, and the mode is
//! held explicitly in this enum (the implicit derivation from the display state is abolished).
//! Later, #42 (commands) and #482 (search) will add modes to the same control.
//!
//! The modes are mutually exclusive (only one is active at a time). Which input counts as
//! meaningful and which background updates are allowed on a switch is decided per mode. In
//! particular, while in filter mode the background refresh of the current path is suppressed so
//! the matching word is not overwritten (the same recurrence prevention as [#531]).
//!
//! [#531]: the problem of an automatic refresh overwriting the text being typed into the address
//! bar.

/// The input modes of the Omnibar.
///
/// [`Breadcrumb`](OmnibarMode::Breadcrumb) and [`Edit`](OmnibarMode::Edit) are "two forms of the
/// same bar": in the former the breadcrumb control is visible, in the latter the COMBOBOX is
/// (#676). The mode is not derived from the visibility state; this enum is always the single
/// source of truth.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum OmnibarMode {
    /// Breadcrumb mode (the default, #676). Shows the path as hierarchical segments and navigates
    /// on click. The COMBOBOX is hidden and the breadcrumb control is visible.
    #[default]
    Breadcrumb,
    /// Path edit mode. The COMBOBOX is visible and shows the current path; accepting navigates.
    /// It is entered by a click on the blank space of the breadcrumb, by stopping over during the
    /// `Tab` / `Shift+Tab` cycle (#1532), or by the command `focus-address-bar` (no default key;
    /// it can be run from the command palette, #1526), and returns to
    /// [`Breadcrumb`](OmnibarMode::Breadcrumb) on Escape or loss of focus.
    Edit,
    /// Instant filter mode (#642). Filters the displayed list by the input. The background
    /// refresh does not write the path (prevents overwriting the matching word).
    Filter,
    /// Command palette mode (#42). Started with `:`. The command matching word is typed into the
    /// COMBOBOX's EDIT, and the dropdown shows command candidates filtered fuzzily. Accepting
    /// sends `WM_COMMAND`. Like the filter, the background refresh does not write the path.
    Command,
    /// Search mode (#649). Started with `S`. The search word is typed into the COMBOBOX's EDIT,
    /// and accepting builds `search://{current folder}?q={input word}` and navigates (it joins the
    /// #482 foundation). Like the filter, the background refresh does not write the path.
    Search,
    /// Batch pattern mark mode (#860). Started with `G`. A wildcard pattern is typed into the
    /// COMBOBOX's EDIT, and accepting marks the matching rows together. The matching rules are
    /// shared with [`Filter`](OmnibarMode::Filter). Like the filter, the background refresh does
    /// not write the path.
    ///
    /// Unlike the filter, it is not applied on every keystroke (unlike narrowing the display, a
    /// typo in a mark would break the selection state, so the confirmation with Enter is
    /// interposed).
    Mark,
    /// Tab list mode (#1392). Started with the command `tab-list` (default key `Ctrl+↓`). The
    /// matching word is typed into the COMBOBOX's EDIT, and the dropdown shows the open tabs (in
    /// last-active order) and the closed tabs (#1343) with fuzzy filtering. Accepting switches to
    /// that tab / reopens the closed tab. The container and the keystroke handling are the same
    /// as [`Command`](OmnibarMode::Command) (`CommandInputKeyHandler` is shared).
    Tabs,
    /// Tree filter mode (#1447). Started with `/` while the tree has focus. Filters the tree's
    /// nodes by the input (only the matching nodes and their ancestors are shown). The matching
    /// rules are shared with [`Filter`](OmnibarMode::Filter). The container and the keystroke
    /// handling are the same as Filter. Like the filter, the background refresh does not write the
    /// path.
    ///
    /// Unlike Filter / Search / Mark it **has no list origin (`omnibar_origin`)** — the tree is one
    /// view shared by the window, so it is not dismissed when moving between panes or when the
    /// origin is rebuilt or lost.
    TreeFilter,
    /// Go to place mode (#1425). Started with the command `go-to-place` (no default key). The
    /// matching word is typed into the COMBOBOX's EDIT, and the dropdown shows candidates that
    /// merge bookmarks, Pinned, drives, standard folders and the visit history, with fuzzy
    /// filtering. Accepting navigates to that place. The container and the keystroke handling are
    /// the same as [`Tabs`](OmnibarMode::Tabs) (`CommandInputKeyHandler` is shared).
    Go,
}

impl OmnibarMode {
    /// Whether the mode makes the COMBOBOX (the edit field) visible. When false the breadcrumb is
    /// visible (#676).
    ///
    /// Every mode other than the breadcrumb involves input, so all of them use the COMBOBOX.
    /// Deciding the visibility switch in one place prevents the oversight of "which one to show"
    /// when a mode is added.
    pub fn uses_edit_control(self) -> bool {
        !matches!(self, Self::Breadcrumb)
    }

    /// Whether the mode is one where the bar shows **the current location itself**.
    ///
    /// [`Breadcrumb`](Self::Breadcrumb) (the form for looking) and [`Edit`](Self::Edit) (the form
    /// for retyping) are two forms of the same current location. The remaining Filter /
    /// TreeFilter / Command / Search / Mark / Tabs / Go are **temporary input modes** that are
    /// called up from a view and dismissed once they have served their purpose, and the bar does
    /// not show the current location.
    ///
    /// This dividing line is used by both "may the current path be written"
    /// ([`allows_path_refresh`](Self::allows_path_refresh)) and "does it behave as a stopover of
    /// the `Tab` cycle" (#1532).
    pub fn shows_current_path(self) -> bool {
        matches!(self, Self::Breadcrumb | Self::Edit)
    }

    /// Whether the mode is one where the background refresh of the current path may write to the
    /// Omnibar.
    ///
    /// False for Filter / TreeFilter / Command / Search / Mark / Tabs / Go, because they must
    /// keep the matching word being typed (the same overwrite prevention as [#531]). The decision
    /// is identical to [`shows_current_path`](Self::shows_current_path) — there is no reason to
    /// write the current location into a bar that does not show it.
    ///
    /// [#531]: the problem of an automatic refresh overwriting the text being typed into the
    /// address bar.
    pub fn allows_path_refresh(self) -> bool {
        self.shows_current_path()
    }
}

#[cfg(test)]
mod tests {
    use super::OmnibarMode;

    /// Pins the bar's three predicates for every mode in one table.
    ///
    /// `shows_current_path` decides **both** "whether `Tab` from the address bar joins the cycle
    /// or returns to the calling view" (#1532, `KeyboardHandler::handle_tab_key`) and "whether the
    /// background refresh may write the current path" (#531). When a mode is added, it must not be
    /// possible to get by without adding a row here.
    #[test]
    fn each_mode_declares_what_the_bar_currently_is() {
        use OmnibarMode::{Breadcrumb, Command, Edit, Filter, Go, Mark, Search, Tabs, TreeFilter};

        // (mode, shows the COMBOBOX, shows the current location, allows the background refresh
        // of the path)
        let cases: &[(OmnibarMode, bool, bool, bool)] = &[
            (Breadcrumb, false, true, true),
            (Edit, true, true, true),
            (Filter, true, false, false),
            (Command, true, false, false),
            (Search, true, false, false),
            (Mark, true, false, false),
            (Tabs, true, false, false),
            (TreeFilter, true, false, false),
            (Go, true, false, false),
        ];

        for &(mode, uses_edit, shows_path, allows_refresh) in cases {
            assert_eq!(mode.uses_edit_control(), uses_edit, "{mode:?}");
            assert_eq!(mode.shows_current_path(), shows_path, "{mode:?}");
            assert_eq!(mode.allows_path_refresh(), allows_refresh, "{mode:?}");
        }
    }
}
