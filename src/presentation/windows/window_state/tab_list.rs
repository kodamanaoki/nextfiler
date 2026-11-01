//! The pure model of the tab list popup (jump with filtering, #1392).
//!
//! In the same container as the Omnibar's command palette (`OmnibarMode::Command`), it lines up
//! the open tabs plus the closed tabs (#1343) as filterable candidates. Only the parts that do
//! not depend on Win32 (building the list, filtering, re-looking-up from identity) are placed
//! here, and the side that opens and confirms is handled by `OmnibarController::activate_tabs` /
//! `on_tabs_query_changed` / `execute_selected_tab`.
//!
//! The ordering rules:
//!
//! 1. The tabs of the active pane in **most recently active order**
//!    ([`Pane::activation_history_recent_first`]). However, **the currently displayed tab (the
//!    first) is not included** (so that Enter on an empty query returns to "the previous tab").
//!    Tabs that are not in the activation history (opened in the background #1418 / collapsed by
//!    the startup restore #1992) follow after that, in display order.
//! 2. The tabs of the opposite pane (when there are 2 panes) by the same rule. However, **the
//!    displayed tab is included** (first).
//! 3. The record of closed tabs ([`PaneManager::closed_tabs`]) in **newest first** order.

use super::pane_manager::PaneManager;
use crate::application::roles_updater::ViewId;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::pane::{Pane, PaneId};
use crate::presentation::utils::display_path;
use std::collections::HashSet;

/// The separator between the "name" and the "path" of a row. Aligned to the same look as the
/// command palette's `palette_label` (`function name  —  command name`). Tests also build rows
/// with this constant.
pub const LABEL_SEPARATOR: &str = "  —  ";

/// What a row of the list points to. Held by **identity, not by index** (the same reason as
/// `Shown` of the history list #1389: if a tab disappears through the auto-close of #1991 while
/// the mode is open, the index shifts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabTarget {
    /// An open tab.
    Open { pane_id: PaneId, view_id: ViewId },
    /// A record of a closed tab (the index in `entries` of `ClosedTabHistory`, and the path for
    /// confirmation).
    Closed { index: usize, path: VirtualPath },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabRow {
    pub target: TabTarget,
    /// The one line shown in the dropdown.
    pub label: String,
    /// The matching target (the name) for filtering. Held separately so that it is not restored
    /// from the label.
    pub name: String,
    /// The matching target (the display path) for filtering. Held separately so that it is not
    /// restored from the label.
    pub path_display: String,
}

/// Builds the rows of the list from `pm` according to the ordering rules (1 to 3 of the module
/// doc).
pub fn collect_rows(pm: &PaneManager) -> Vec<TabRow> {
    let pane_count = pm.panes.len();
    let active_pane_index = pm.active_pane_index();

    let mut rows = Vec::new();

    // Line up the active pane first, followed by the other panes (at most one for now).
    let mut pane_order: Vec<usize> = vec![active_pane_index];
    pane_order.extend((0..pane_count).filter(|&i| i != active_pane_index));

    for pane_index in pane_order {
        let Some(pane) = pm.panes.get(pane_index) else {
            continue;
        };
        let is_active_pane = pane_index == active_pane_index;
        for tab_index in ordered_tab_indices(pane, is_active_pane) {
            let tab = &pane.tabs[tab_index];
            let name = pane.tab_caption(tab);
            let path_display = display_path(tab.navigator.get_current_path());
            let label = open_row_label(pane_count, pane_index, &name, &path_display);
            rows.push(TabRow {
                target: TabTarget::Open {
                    pane_id: pane.id,
                    view_id: tab.view_id,
                },
                label,
                name,
                path_display,
            });
        }
    }

    // The custom name of a closed tab (#1437) is not copied into the record but looked up from
    // the location every time it is displayed (#2301) — so that even if the name is changed or
    // removed after closing, it matches the result of reopening (the per-location decoration).
    // The decoration is shared by all panes, so it is the same whichever pane it is looked up
    // from.
    let caption_source = pm.panes.get(active_pane_index);
    for (index, closed) in pm.closed_tabs().iter_recent_first() {
        let path_display = display_path(&closed.path);
        let name = caption_source
            .and_then(|pane| pane.custom_caption(&closed.path))
            .unwrap_or_else(|| closed.name.clone());
        let label = format!(
            "{}: {}{LABEL_SEPARATOR}{}",
            crate::fl!("omnibar-tabs-closed"),
            name,
            path_display
        );
        rows.push(TabRow {
            target: TabTarget::Closed {
                index,
                path: closed.path.clone(),
            },
            label,
            name,
            path_display,
        });
    }

    rows
}

/// Orders the tabs of `pane` by most recently active (newest first) and appends the tabs that are
/// not in the activation history after them, in display order. `drop_current` is whether to drop
/// the currently displayed tab (`active_tab_index`).
///
/// The currently displayed tab is normally at the head of the activation history, but it is
/// dropped **by identity** rather than by "dropping the head" — so that the displayed tab does
/// not appear as a row even right after the history is collapsed (`restore_active_tab_index` of
/// #1992) or on a route where `active_tab_index` moved without touching the history.
fn ordered_tab_indices(pane: &Pane, drop_current: bool) -> Vec<usize> {
    let current = pane.active_tab_index();
    let mut seen = HashSet::new();
    let mut indices: Vec<usize> = Vec::new();
    if drop_current {
        seen.insert(current);
    }
    for view_id in pane.activation_history_recent_first() {
        if let Some(tab_index) = pane.tabs.iter().position(|tab| tab.view_id == view_id)
            && seen.insert(tab_index)
        {
            indices.push(tab_index);
        }
    }
    for tab_index in 0..pane.tabs.len() {
        if seen.insert(tab_index) {
            indices.push(tab_index);
        }
    }
    indices
}

/// The label of one open-tab row. No prefix with 1 pane; with 2 panes a left/right prefix is
/// added.
fn open_row_label(pane_count: usize, pane_index: usize, name: &str, path_display: &str) -> String {
    if pane_count <= 1 {
        format!("{name}{LABEL_SEPARATOR}{path_display}")
    } else {
        let side = if pane_index == 0 {
            crate::fl!("omnibar-tabs-pane-left")
        } else {
            crate::fl!("omnibar-tabs-pane-right")
        };
        format!("{side}: {name}{LABEL_SEPARATOR}{path_display}")
    }
}

/// Filters `rows` by `query`. An empty query returns all rows in order. It applies
/// [`crate::presentation::command_registry::fuzzy_score`] to the name and the path separately and
/// takes the larger as the score. If both are `None` the row is dropped. A **stable sort** in
/// descending score order (ties keep the original order).
pub fn filter_rows(query: &str, rows: &[TabRow]) -> Vec<TabRow> {
    use crate::presentation::command_registry::fuzzy_score;

    let mut scored: Vec<(i32, TabRow)> = rows
        .iter()
        .filter_map(|row| {
            let name_score = fuzzy_score(query, &row.name);
            let path_score = fuzzy_score(query, &row.path_display);
            let score = match (name_score, path_score) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) | (None, Some(a)) => Some(a),
                (None, None) => None,
            }?;
            Some((score, row.clone()))
        })
        .collect();

    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, row)| row).collect()
}

/// Looks up the current `(pane_index, tab_index)` again from the identity of an `Open`
/// (`pane_id` / `view_id`). `None` if it is gone, for example because the tab has already been
/// closed.
pub fn resolve_open(pm: &PaneManager, pane_id: PaneId, view_id: ViewId) -> Option<(usize, usize)> {
    pm.panes.iter().enumerate().find_map(|(pane_index, pane)| {
        if pane.id != pane_id {
            return None;
        }
        pane.tabs
            .iter()
            .position(|tab| tab.view_id == view_id)
            .map(|tab_index| (pane_index, tab_index))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, push_second_pane,
    };
    use std::path::PathBuf;

    fn vpath(path: &str) -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(path))
    }

    /// The list starts with "the previously active tab", and the currently displayed tab (the
    /// first) is not included.
    #[test]
    fn rows_start_with_the_previously_active_tab_and_omit_the_current_one() {
        let mut state = create_test_state();
        // Tab order: [C:\ (0), D:\one (1), D:\two (2)]. Activate to build up the history.
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\one"));
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\two"));
        state.ui.pane_manager.panes[0].switch_tab(1); // D:\one
        state.ui.pane_manager.panes[0].switch_tab(2); // D:\two (currently displayed)
        state.ui.pane_manager.panes[0].switch_tab(0); // C:\
        state.ui.pane_manager.panes[0].switch_tab(2); // D:\two (displayed, end of history)

        let rows = collect_rows(&state.ui.pane_manager);

        let paths: Vec<String> = rows.iter().map(|r| r.path_display.clone()).collect();
        assert!(
            !paths.iter().any(|p| p.contains("two")),
            "the currently displayed tab (D:\\two) should not be included: {paths:?}"
        );
        assert_eq!(
            rows[0].path_display,
            display_path(&vpath(r"C:\")),
            "the 2nd of the activation history (C:\\, previously active) should be first: {paths:?}"
        );
    }

    /// For a tab that has a custom name (#1437), the `name` of the list carries it instead of the
    /// folder name.
    #[test]
    fn rows_use_custom_label() {
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\one"));
        let key = vpath(r"D:\one").to_canonical_url();
        state.ui.pane_manager.panes[0]
            .tab_decorations
            .set_label(&key, Some("My Tab".to_string()));

        let rows = collect_rows(&state.ui.pane_manager);

        assert!(
            rows.iter().any(|r| r.name == "My Tab"),
            "the custom name is not reflected in the name of the list: {rows:?}"
        );
    }

    /// Tabs that have never appeared in the activation history (opened in the background, etc.)
    /// line up after the history part, in display order.
    #[test]
    fn tabs_never_activated_follow_in_display_order() {
        let mut state = create_test_state();
        // Tab order: [C:\ (0), D:\one (1), D:\two (2)]. 1 and 2 are never activated.
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\one"));
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\two"));
        // The active one is still index 0 (C:\).

        let rows = collect_rows(&state.ui.pane_manager);

        let paths: Vec<String> = rows.iter().map(|r| r.path_display.clone()).collect();
        assert_eq!(
            paths,
            vec![
                display_path(&vpath(r"D:\one")),
                display_path(&vpath(r"D:\two")),
            ],
            "minus the displayed C:\\, the 2 never-activated tabs go in display order: {paths:?}"
        );
    }

    /// With 2 panes a prefix is added, and the tabs of the opposite pane (the displayed tab
    /// first) follow after the active pane. With 1 pane no prefix is added.
    #[test]
    fn the_other_pane_follows_with_its_visible_tab_first() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();

        // 1 pane: no prefix is added.
        let rows_single = collect_rows(&state.ui.pane_manager);
        assert!(
            rows_single.is_empty(),
            "premise: empty, as there are no never-activated tabs either"
        );
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\one"));
        let rows_single = collect_rows(&state.ui.pane_manager);
        assert_eq!(
            rows_single[0].label,
            format!("one{LABEL_SEPARATOR}{}", display_path(&vpath(r"D:\one"))),
            "no prefix should be added with 1 pane: {}",
            rows_single[0].label
        );

        // Extend to 2 panes. Add a second tab to the opposite pane (number 1, whose displayed tab
        // is C:\).
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(0);
        state.ui.pane_manager.panes[1].add_tab(vpath(r"D:\two"));

        let rows = collect_rows(&state.ui.pane_manager);
        // The active pane (0) part: the 1 row of D:\one. Then the opposite pane (1) part: the
        // displayed C:\ first, then the never-activated D:\two.
        let other_pane_rows: Vec<&TabRow> = rows
            .iter()
            .filter(|r| matches!(&r.target, TabTarget::Open { pane_id, .. } if *pane_id == state.ui.pane_manager.panes[1].id))
            .collect();
        assert_eq!(
            other_pane_rows.len(),
            2,
            "both tabs of the opposite pane should be included"
        );
        assert_eq!(
            other_pane_rows[0].path_display,
            display_path(&vpath(r"C:\")),
            "the displayed tab of the opposite pane (C:\\) should be first"
        );
        // The real value of the prefix depends on the locale (the loader is initialized when the
        // whole `--lib` runs, and it is the ID when run alone), so the test side also looks it up
        // from the same `fl!`.
        let expected = format!(
            "{}: {}{LABEL_SEPARATOR}{}",
            crate::fl!("omnibar-tabs-pane-right"),
            "C:\\",
            display_path(&vpath(r"C:\"))
        );
        assert_eq!(
            other_pane_rows[0].label, expected,
            "with 2 panes the prefix of the opposite pane (number 1 = right) should be added"
        );
    }

    /// The records of closed tabs come last, newest first. The label has the form
    /// "Closed: name  —  path".
    #[test]
    fn closed_tabs_come_last_newest_first() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\one"));
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\two"));
        let hwnd = windows::Win32::Foundation::HWND(std::ptr::null_mut());
        // Close them separately (D:\one first, D:\two later). Passing them together in a single
        // `close_tabs` pushes them internally in descending index order (from the right), which
        // no longer matches the chronological intuition that "the one closed later is first" (see
        // the doc of `PaneManager::remove_pane`).
        unsafe {
            crate::presentation::keyboard::tab_ops::close_tabs(&mut state, hwnd, 0, &[1]);
        }
        unsafe {
            crate::presentation::keyboard::tab_ops::close_tabs(&mut state, hwnd, 0, &[1]);
        }
        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            2,
            "premise: 2 records"
        );

        let rows = collect_rows(&state.ui.pane_manager);
        let closed_rows: Vec<&TabRow> = rows
            .iter()
            .filter(|r| matches!(r.target, TabTarget::Closed { .. }))
            .collect();
        assert_eq!(closed_rows.len(), 2);
        assert!(
            closed_rows[0].path_display.contains("two"),
            "it should be newest first (D:\\two, closed later, first): {}",
            closed_rows[0].path_display
        );
        let prefix = format!("{}: ", crate::fl!("omnibar-tabs-closed"));
        assert!(
            closed_rows[0].label.starts_with(&prefix),
            "the closed tab prefix {prefix:?} should be added: {}",
            closed_rows[0].label
        );
        assert!(
            closed_rows[0].label.contains(LABEL_SEPARATOR),
            "the separator between name and path should be in place: {}",
            closed_rows[0].label
        );
    }

    /// A closed tab row also shows the **current** custom name (#1437) attached to the location,
    /// in both the label and the `name` used for matching. If the name is removed after closing,
    /// it returns to the recorded folder name (#2301).
    #[test]
    fn closed_tab_rows_use_the_current_custom_label() {
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\one"));
        let key = vpath(r"D:\one").to_canonical_url();
        state.ui.pane_manager.panes[0]
            .tab_decorations
            .set_label(&key, Some("My Tab".to_string()));
        let hwnd = windows::Win32::Foundation::HWND(std::ptr::null_mut());
        unsafe {
            crate::presentation::keyboard::tab_ops::close_tabs(&mut state, hwnd, 0, &[1]);
        }
        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            1,
            "premise: 1 record"
        );

        let closed_row = |state: &crate::presentation::windows::window_state::WindowState| {
            collect_rows(&state.ui.pane_manager)
                .into_iter()
                .find(|r| matches!(r.target, TabTarget::Closed { .. }))
                .expect("there should be a closed tab row")
        };

        let row = closed_row(&state);
        assert_eq!(
            row.name, "My Tab",
            "the name used for matching should be the custom name"
        );
        assert!(
            row.label.contains(&format!("My Tab{LABEL_SEPARATOR}")),
            "the name part of the label should be the custom name: {}",
            row.label
        );

        state.ui.pane_manager.panes[0]
            .tab_decorations
            .set_label(&key, None);
        let row = closed_row(&state);
        assert_eq!(
            row.name, "one",
            "removing the name should return to the folder name"
        );
        assert!(
            !row.label.contains("My Tab"),
            "the removed name should not remain in the label: {}",
            row.label
        );
    }

    /// Filtering also picks up a match on the path alone, and an empty query does not change the
    /// order.
    #[test]
    fn filtering_matches_name_or_path_and_keeps_order_on_ties() {
        let rows = vec![
            TabRow {
                target: TabTarget::Open {
                    pane_id: PaneId(0),
                    view_id: ViewId(1),
                },
                label: "alpha  —  C:\\work\\alpha".to_string(),
                name: "alpha".to_string(),
                path_display: "C:\\work\\alpha".to_string(),
            },
            TabRow {
                target: TabTarget::Open {
                    pane_id: PaneId(0),
                    view_id: ViewId(2),
                },
                label: "readme  —  C:\\notes\\readme".to_string(),
                name: "readme".to_string(),
                path_display: "C:\\notes\\readme".to_string(),
            },
        ];

        // Empty query: the order is kept.
        let unfiltered = filter_rows("", &rows);
        assert_eq!(
            unfiltered
                .iter()
                .map(|r| r.name.clone())
                .collect::<Vec<_>>(),
            vec!["alpha".to_string(), "readme".to_string()],
        );

        // "notes" matches only the path of the second row.
        let filtered = filter_rows("notes", &rows);
        assert_eq!(
            filtered.len(),
            1,
            "a row that matches only on the path should be picked up too"
        );
        assert_eq!(filtered[0].name, "readme");
    }

    /// Passing an identity whose tab is gone (closed) gives `None`.
    #[test]
    fn resolve_open_returns_none_for_a_tab_that_is_gone() {
        let state = create_test_state();
        let gone = resolve_open(&state.ui.pane_manager, PaneId(999), ViewId(999));
        assert_eq!(gone, None);
    }
}
