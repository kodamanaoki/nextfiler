//! Automatic hiding of columns according to the pane width (#1422).
//!
//! The Details view has no horizontal scrolling and the Name column also has a fixed width, so a
//! narrow pane cuts off the columns on the right outside the screen. So, following each column's
//! hide priority ([`columns::hide_priority`]), while the total column width exceeds the client
//! width, columns are removed from drawing, starting with the lowest-priority one (never the Name
//! column).
//!
//! For the decision rules, see the doc of [`effective_columns`]. The result is a pure function of
//! the input (the column layout and the client width) alone, so widening the pane brings the hidden
//! columns back, and no state remains after going back and forth. It does not touch the manual
//! visible set (`visible_columns`). A client width of 0 is treated as undetermined (right after
//! creation, for example) and hides nothing.

use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

use super::super::columns;
use super::super::layouter::ColumnSpec;

/// Whether automatic column hiding is enabled — **one per process** (the same standing as
/// `AUTO_FIT` in `autofit`). The initial value is taken from the same constant as the setting's
/// default (so that code running right after startup, before the settings are loaded, does not run
/// with a different default. Same as `AUTO_FIT` in `autofit`, #1422).
static AUTO_HIDE: AtomicBool = AtomicBool::new(crate::domain::config::DEFAULT_AUTO_HIDE_COLUMNS);

/// Whether automatic column hiding (#1422) is enabled.
pub fn auto_hide_columns_enabled() -> bool {
    AUTO_HIDE.load(AtomicOrdering::Relaxed)
}

/// Sets whether automatic column hiding is enabled. Called when the settings are applied at startup
/// and when they are changed in the settings dialog. **Reflecting the change in the open views is
/// the caller's job.**
pub fn set_auto_hide_columns_enabled(enabled: bool) {
    AUTO_HIDE.store(enabled, AtomicOrdering::Relaxed);
}

/// Returns the column layout with the hidden columns removed so that it fits the client width
/// `client_width`.
///
/// - `client_width <= 0` is treated as undetermined and returns `specs` as is.
/// - If the total width is at most `client_width` (including exactly equal), it is returned as is.
/// - If it exceeds that, among the columns for which [`columns::hide_priority`] is `Some`, the one
///   to hide first (the one with the smallest value) is removed one at a time, repeating until the
///   layout fits or the hidable columns run out. The Name column (`None`) is never removed.
/// - The remaining columns keep their original order.
///
/// The enabled/disabled flag ([`auto_hide_columns_enabled`]) is not looked at here. Checking the
/// flag is the caller's responsibility.
pub(super) fn effective_columns(specs: &[ColumnSpec], client_width: i32) -> Vec<ColumnSpec> {
    let mut kept: Vec<ColumnSpec> = specs.to_vec();
    if client_width <= 0 {
        return kept;
    }
    let mut total: i64 = kept.iter().map(|s| i64::from(s.width)).sum();
    while total > i64::from(client_width) {
        let victim = kept
            .iter()
            .enumerate()
            .filter_map(|(i, s)| columns::hide_priority(s.column).map(|p| (p, i)))
            .min();
        let Some((_, index)) = victim else { break };
        total -= i64::from(kept[index].width);
        kept.remove(index);
    }
    kept
}

/// An RAII guard that pins automatic column hiding enabled/disabled only for the duration of a test
/// (#1422).
///
/// The flag is one per process, so access is serialized with a dedicated `Mutex` and the original
/// value is restored in `Drop` (the same form as `autofit::AutoFitGuard`).
#[cfg(test)]
pub(crate) struct AutoHideGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    previous: bool,
}

#[cfg(test)]
impl AutoHideGuard {
    pub(crate) fn set(enabled: bool) -> Self {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        // Even if another test panicked and poisoned it, what it guards is a plain bool, so we can
        // go on.
        let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = auto_hide_columns_enabled();
        set_auto_hide_columns_enabled(enabled);
        Self {
            _lock: lock,
            previous,
        }
    }
}

#[cfg(test)]
impl Drop for AutoHideGuard {
    fn drop(&mut self) {
        set_auto_hide_columns_enabled(self.previous);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::itemviews::columns::{
        CREATED, LOCATION, MODIFIED, NAME, SIZE, TYPE, ZONE,
    };

    fn spec(column: columns::ColumnId, width: i32) -> ColumnSpec {
        ColumnSpec {
            column,
            width,
            right_aligned: false,
        }
    }

    fn ids(specs: &[ColumnSpec]) -> Vec<columns::ColumnId> {
        specs.iter().map(|s| s.column).collect()
    }

    fn basic() -> Vec<ColumnSpec> {
        vec![
            spec(NAME, 240),
            spec(SIZE, 100),
            spec(TYPE, 120),
            spec(MODIFIED, 152),
        ]
    }

    #[test]
    fn fits_keeps_all() {
        let specs = basic();
        assert_eq!(effective_columns(&specs, 1000), specs);
    }

    #[test]
    fn hides_lowest_priority_first() {
        // Total 612. Removing Type (120) gives 492; removing Size (100) gives 392 ≤ 450.
        let out = effective_columns(&basic(), 450);
        assert_eq!(ids(&out), vec![NAME, MODIFIED]);
    }

    #[test]
    fn name_never_hidden() {
        let specs = vec![spec(NAME, 240), spec(SIZE, 100), spec(MODIFIED, 152)];
        let out = effective_columns(&specs, 100);
        assert_eq!(ids(&out), vec![NAME]);
    }

    #[test]
    fn zero_width_hides_nothing() {
        let specs = basic();
        assert_eq!(effective_columns(&specs, 0), specs);
        assert_eq!(effective_columns(&specs, -5), specs);
    }

    #[test]
    fn widening_restores() {
        let specs = basic();
        let narrow = effective_columns(&specs, 300);
        assert_ne!(narrow, specs);
        let wide = effective_columns(&specs, 2000);
        assert_eq!(wide, specs);
        assert_eq!(effective_columns(&specs, 300), narrow);
    }

    #[test]
    fn order_is_preserved() {
        // Only Zone (hidden first) drops out; the rest stay in their original order.
        let specs = vec![
            spec(NAME, 240),
            spec(ZONE, 160),
            spec(MODIFIED, 152),
            spec(CREATED, 152),
            spec(LOCATION, 260),
        ];
        let out = effective_columns(&specs, 240 + 152 + 152 + 260);
        assert_eq!(ids(&out), vec![NAME, MODIFIED, CREATED, LOCATION]);
    }

    #[test]
    fn exact_fit_keeps_all() {
        let specs = basic();
        assert_eq!(effective_columns(&specs, 612), specs);
        assert_ne!(effective_columns(&specs, 611), specs);
    }
}
