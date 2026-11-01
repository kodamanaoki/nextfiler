//! The view settings already applied to this window's list and tree (#2384).
//!
//! The flags for natural-order sorting (#1357) and always-on auto-fit (#1829) exist once per
//! process, but the settings OK is distributed to every window, and each window applies it to its
//! own tabs. If the flag were compared with `want` and nothing done "when they are equal", the
//! second and later windows would not apply it to their own tabs once the first window had
//! updated the flag. So the flag is always set unconditionally, and whether to apply is decided by
//! the difference from this per-window value (the same form as `GlobalHideState` /
//! `WatchState`).

/// The view settings this window has already applied to its list and tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppliedViewSettings {
    /// The natural-order sort already applied.
    pub natural_sort: bool,
    /// The always-on auto-fit already applied.
    pub auto_fit_columns: bool,
}

impl AppliedViewSettings {
    /// Reads the current process-wide flags. A window's list and tree are built with the flags at
    /// construction time, so the flags at the moment the window is created become the initial
    /// "already applied" values.
    pub fn from_current_flags() -> Self {
        Self {
            natural_sort: crate::application::name_sort::natural_sort_enabled(),
            auto_fit_columns:
                crate::presentation::itemviews::item_list_view::auto_fit_columns_enabled(),
        }
    }
}

/// Do not use `derive(Default)` (fixed to false). If the initial value of a window started with the
/// flag on were false, the first OK (leaving it on) would needlessly re-sort every item. Tests
/// assume they set the flag guard before creating the state, and this reads that flag.
impl Default for AppliedViewSettings {
    fn default() -> Self {
        Self::from_current_flags()
    }
}
