use super::closed_tabs::{ClosedTab, ClosedTabHistory};
use crate::presentation::components::pane::Pane;

pub struct PaneManager {
    pub panes: Vec<Pane>,
    /// The pane being operated on. **Do not write it directly; go through
    /// [`set_active_pane_index`](Self::set_active_pane_index)** (the dimming of the inactive pane,
    /// #1429, is decided from this value).
    active_pane_index: usize,
    /// The opacity of the background-color veil laid over the inactive pane (#1429). **0 means no
    /// dimming**.
    ///
    /// A value decided from the setting (`[panes]`) and high contrast, which
    /// `LayoutController::apply_theme_all` distributes. What multiplies it by "which pane is
    /// inactive" and distributes it to each view is
    /// [`apply_inactive_dim`](Self::apply_inactive_dim).
    inactive_dim_alpha: u8,
    /// The record of closed tabs (#1343). It is held per window — if a pane held it, it would
    /// disappear together with the pane when the pane is collapsed (`panes.truncate(1)` in
    /// `set_dual_mode(false)`, etc.).
    closed_tabs: ClosedTabHistory,
}

impl PaneManager {
    pub fn new(initial_pane: Pane) -> Self {
        Self {
            panes: vec![initial_pane],
            active_pane_index: 0,
            inactive_dim_alpha: 0,
            closed_tabs: ClosedTabHistory::default(),
        }
    }

    /// The record of closed tabs (#1343).
    pub fn closed_tabs(&self) -> &ClosedTabHistory {
        &self.closed_tabs
    }

    /// Rewrites the places of the closed tab record (following the user of an endpoint that was
    /// reconnected, #2886).
    pub fn closed_tabs_mut(&mut self) -> &mut ClosedTabHistory {
        &mut self.closed_tabs
    }

    /// Takes out the record of the most recently closed tab (for restoring, #1343).
    pub fn pop_closed_tab(&mut self) -> Option<ClosedTab> {
        self.closed_tabs.pop()
    }

    /// Takes out the record at position `index` of the record list (reopening by specifying it
    /// directly from the tab list popup, #1392). Unlike `pop_closed_tab`, it is not limited to
    /// the head of the LIFO.
    pub fn remove_closed_tab(&mut self, index: usize) -> Option<ClosedTab> {
        self.closed_tabs.remove(index)
    }

    /// Closes the tab `tab_index` of `pane_index` and pushes it onto the record (#1343). `true` if
    /// it was actually closed.
    ///
    /// **Every production route that closes a tab goes through here** (the recording point of the
    /// closed tab history, #1343). Calling
    /// [`Pane::remove_tab`](crate::presentation::components::pane::Pane::remove_tab) directly
    /// does not record it.
    ///
    /// **A locked tab (#1395) is not closed.** Each upper entry point (`close_tabs` /
    /// `close_active_tab` / `PaneLifecycleController::close_tab`) also rejects it individually,
    /// but this is the last line of defense, and also the recording point — if it were not
    /// rejected and went on to `ClosedTab::capture`, it would be pushed onto the history although
    /// it was not closed.
    pub fn remove_tab(&mut self, pane_index: usize, tab_index: usize) -> bool {
        self.remove_tab_inner(pane_index, tab_index, true)
    }

    /// Removes the tab `tab_index` of `pane_index` **without leaving it in** the closed tab
    /// history (#1343).
    ///
    /// For removals that are not a "close" but only a change of place — it is used for removals
    /// the user does not think of as "closed", such as a move (`tab_ops::transfer_tab`, #1417)
    /// and the automatic tab replacement of tab sets (`TabSetController`, #1396). The way of
    /// pushing it once with [`remove_tab`](Self::remove_tab) and then removing it with
    /// [`pop_closed_tab`](Self::pop_closed_tab) is not used, because when the history has reached
    /// its limit
    /// ([`CLOSED_TAB_HISTORY_LIMIT`](super::closed_tabs::CLOSED_TAB_HISTORY_LIMIT)) it pushes out
    /// the oldest genuine record.
    ///
    /// The convention that a locked tab (#1395) is not closed and the last tab is not closed is
    /// shared with [`remove_tab`](Self::remove_tab).
    pub fn remove_tab_unrecorded(&mut self, pane_index: usize, tab_index: usize) -> bool {
        self.remove_tab_inner(pane_index, tab_index, false)
    }

    fn remove_tab_inner(&mut self, pane_index: usize, tab_index: usize, record: bool) -> bool {
        let Some(pane) = self.panes.get_mut(pane_index) else {
            return false;
        };
        if pane.tabs.len() <= 1 {
            return false;
        }
        let Some(tab) = pane.tabs.get(tab_index) else {
            return false;
        };
        if tab.attrs.locked {
            return false;
        }
        let closed = record.then(|| ClosedTab::capture(pane.id, tab_index, tab));
        if !pane.remove_tab(tab_index) {
            return false;
        }
        if let Some(closed) = closed {
            self.closed_tabs.push(closed);
        }
        true
    }

    /// Closes the pane `pane_index` as a whole, pushing all its tabs onto the record and then
    /// removing them (#1343).
    ///
    /// **The `panes.truncate(1)` of `set_dual_mode(false)` does not go through here** — that is
    /// not a "close" but a mode switch between dual pane and single pane, and if the switch were
    /// recorded, the history of the left pane would be pushed out by the number of tabs of the
    /// right pane.
    ///
    /// Tabs are pushed in **descending index order** — the same order as the bulk close of
    /// `tab_ops::close_tabs`; the restore is LIFO, so the tabs come back starting from the first
    /// one, and inserting them one by one at their original positions repeatedly returns the
    /// original order (the contract pinned by `bulk_closed_tabs_reopen_in_their_original_order`).
    /// Pushed in ascending order, the tabs would come back from the last one and get interleaved
    /// with the existing tabs. The current caller handles only a single pane, but the order is made
    /// the contract here rather than the caller's.
    ///
    /// It does not call the cleanup of role resolution (`RolesController::cleanup_roles_for_view`)
    /// — this method has no `WindowState`, so it stays the caller's responsibility.
    pub fn remove_pane(&mut self, pane_index: usize) {
        let Some(pane) = self.panes.get(pane_index) else {
            return;
        };
        let pane_id = pane.id;
        for (tab_index, tab) in pane.tabs.iter().enumerate().rev() {
            self.closed_tabs
                .push(ClosedTab::capture(pane_id, tab_index, tab));
        }
        self.panes.remove(pane_index);
    }

    /// The pane being operated on.
    pub fn active_pane_index(&self) -> usize {
        self.active_pane_index
    }

    /// Switches the pane being operated on and redistributes the dimming (#1429).
    ///
    /// **Every assignment of the active pane goes through here.** There are 10 or more entry points
    /// for switching (gaining focus, Tab cycling, tab click, right click, opening/closing a
    /// pane…), and writing "redistribute the dimming too" at each entry point would miss one every
    /// time an entry point is added (the same type as #1274). The value and the derived display
    /// are enclosed in the same type so that consistency is kept by the assignment alone.
    pub fn set_active_pane_index(&mut self, index: usize) {
        self.active_pane_index = index;
        self.apply_inactive_dim();
    }

    /// Replaces the amount of dimming (setting × high contrast) and redistributes it (#1429).
    pub fn set_inactive_dim_alpha(&mut self, alpha: u8) {
        self.inactive_dim_alpha = alpha;
        self.apply_inactive_dim();
    }

    /// Distributes the current active pane and the dimming amount to all views (#1429).
    ///
    /// It is also called after the composition changes because panes or tabs were added or removed
    /// (a newly created view starts with dimming 0, so a view added to the inactive side would
    /// stay bright, alone).
    ///
    /// It is distributed to **all tabs**, not only the active tab, because a hidden tab comes to
    /// the front at the moment of `set_visible`, and redistributing from there would let a bright
    /// file list be seen for one frame of the switch. Each view falls to "redraw only when the
    /// value changes", so distributing extra does not increase drawing.
    pub fn apply_inactive_dim(&self) {
        for (index, pane) in self.panes.iter().enumerate() {
            let alpha = if index == self.active_pane_index {
                0
            } else {
                self.inactive_dim_alpha
            };
            for tab in &pane.tabs {
                if let Some(lv) = &tab.list_view {
                    lv.set_inactive_dim(alpha);
                }
            }
            if let Some(hv) = &pane.home_view {
                hv.set_inactive_dim(alpha);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::WindowState;
    use super::super::pane_test_support::{create_test_state, push_second_pane};
    use crate::tests::mocks::MockListView;
    use std::sync::{Arc, Mutex};

    /// Inserts a mock file list into the active tab of `pane_index` and returns the observation
    /// handle of the dimming amount. Once it is put in a `Box<dyn ListViewOperation>` the inside
    /// cannot be peeked at, so it is cloned before inserting.
    fn attach_view(state: &mut WindowState, pane_index: usize) -> Arc<Mutex<u8>> {
        let mock = MockListView::new();
        let dim = mock.inactive_dim.clone();
        state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .list_view = Some(Box::new(mock));
        dim
    }

    /// #1429: The dimming amount is distributed only to the "inactive pane". The active side is
    /// always 0.
    #[test]
    fn dim_goes_to_the_inactive_pane_only() {
        let mut state = create_test_state();
        push_second_pane(&mut state);
        let left = attach_view(&mut state, 0);
        let right = attach_view(&mut state, 1);

        state.ui.pane_manager.set_inactive_dim_alpha(51);
        assert_eq!(*left.lock().unwrap(), 0, "the active side is not dimmed");
        assert_eq!(
            *right.lock().unwrap(),
            51,
            "it is distributed to the inactive side"
        );
    }

    /// #1429: Switching the active pane alone swaps the dimming. A property so that **the
    /// redistribution need not be written at each entry point**, pinning that
    /// `set_active_pane_index` is the only assignment port.
    #[test]
    fn switching_the_active_pane_swaps_the_dim() {
        let mut state = create_test_state();
        push_second_pane(&mut state);
        let left = attach_view(&mut state, 0);
        let right = attach_view(&mut state, 1);
        state.ui.pane_manager.set_inactive_dim_alpha(51);

        state.ui.pane_manager.set_active_pane_index(1);

        assert_eq!(*left.lock().unwrap(), 51);
        assert_eq!(*right.lock().unwrap(), 0);
    }

    /// #1429: With a dimming amount of 0 (setting off, high contrast) no pane is dimmed.
    #[test]
    fn zero_alpha_dims_nothing() {
        let mut state = create_test_state();
        push_second_pane(&mut state);
        let left = attach_view(&mut state, 0);
        let right = attach_view(&mut state, 1);
        state.ui.pane_manager.set_inactive_dim_alpha(51);
        assert_eq!(
            *right.lock().unwrap(),
            51,
            "premise: the dimming is applied"
        );

        state.ui.pane_manager.set_inactive_dim_alpha(0);

        assert_eq!(*left.lock().unwrap(), 0);
        assert_eq!(
            *right.lock().unwrap(),
            0,
            "turning it off returns to the original brightness"
        );
    }

    /// #1429: In a single pane there is nothing to dim (the look does not change even if the
    /// setting is on).
    #[test]
    fn single_pane_is_never_dimmed() {
        let mut state = create_test_state();
        let only = attach_view(&mut state, 0);

        state.ui.pane_manager.set_inactive_dim_alpha(51);

        assert_eq!(*only.lock().unwrap(), 0);
    }

    /// #1429: It is distributed to the **hidden tabs** of the inactive pane too. To prevent a
    /// bright file list from being seen for one frame of the switch, it must reach all tabs, not
    /// only the active tab.
    #[test]
    fn dim_reaches_background_tabs_of_the_inactive_pane() {
        let mut state = create_test_state();
        push_second_pane(&mut state);
        attach_view(&mut state, 0);

        // Add a second tab to the right pane and set a mock in both tabs.
        let path = crate::domain::virtual_path::VirtualPath::from_physical(
            std::path::PathBuf::from("C:\\"),
        );
        let second_tab = state.ui.pane_manager.panes[1].add_tab(path);
        let mut dims = Vec::new();
        for tab_index in [0, second_tab] {
            let mock = MockListView::new();
            dims.push(mock.inactive_dim.clone());
            state.ui.pane_manager.panes[1].tabs[tab_index].list_view = Some(Box::new(mock));
        }

        state.ui.pane_manager.set_inactive_dim_alpha(51);

        for dim in dims {
            assert_eq!(*dim.lock().unwrap(), 51);
        }
    }

    /// The record made when a whole pane is closed is pushed in **descending index order**
    /// (#1343) — the same order as the bulk close of `tab_ops::close_tabs`, and taking it out
    /// LIFO brings the tabs back from the first one. The current caller handles only a single
    /// pane, so the order for several tabs is pinned directly here (pushed in ascending order,
    /// they would come back from the last one).
    #[test]
    fn remove_pane_records_its_tabs_so_that_the_first_tab_pops_first() {
        use crate::domain::virtual_path::VirtualPath;

        let mut state = create_test_state();
        push_second_pane(&mut state);
        for name in [r"D:\one", r"D:\two"] {
            state.ui.pane_manager.panes[1]
                .add_tab(VirtualPath::from_physical(std::path::PathBuf::from(name)));
        }
        let expected: Vec<VirtualPath> = state.ui.pane_manager.panes[1]
            .tabs
            .iter()
            .map(|tab| tab.navigator.get_current_path().clone())
            .collect();

        state.ui.pane_manager.remove_pane(1);

        assert_eq!(state.ui.pane_manager.panes.len(), 1);
        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 3);
        let popped: Vec<(usize, VirtualPath)> = std::iter::from_fn(|| {
            state
                .ui
                .pane_manager
                .pop_closed_tab()
                .map(|closed| (closed.tab_index, closed.path))
        })
        .collect();
        assert_eq!(
            popped,
            expected.into_iter().enumerate().collect::<Vec<_>>(),
            "they can be taken out in order, starting from the first tab (index 0)"
        );
    }

    /// A locked tab (#1395) is not removed by `remove_tab`. It is not pushed onto the closed tab
    /// history either — as the last line of defense, a tab rejected here should not have been
    /// recorded.
    #[test]
    fn remove_tab_refuses_locked_tab() {
        use crate::domain::virtual_path::VirtualPath;

        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].add_tab(VirtualPath::from_physical(
            std::path::PathBuf::from(r"D:\one"),
        ));
        state.ui.pane_manager.panes[0].tabs[1].attrs.locked = true;

        let removed = state.ui.pane_manager.remove_tab(0, 1);

        assert!(!removed, "a locked tab is not removed");
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            2,
            "the number of tabs does not change"
        );
        assert!(
            state.ui.pane_manager.closed_tabs().is_empty(),
            "it was not closed, so it is not pushed onto the history either"
        );
    }

    /// [`super::PaneManager::remove_tab_unrecorded`] keeps the same convention as `remove_tab`
    /// (a locked tab is rejected, the last tab is rejected) and does not push onto the history.
    #[test]
    fn remove_tab_unrecorded_keeps_the_same_guards_but_does_not_record() {
        use crate::domain::virtual_path::VirtualPath;

        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].add_tab(VirtualPath::from_physical(
            std::path::PathBuf::from(r"D:\one"),
        ));
        state.ui.pane_manager.panes[0].tabs[1].attrs.locked = true;

        assert!(
            !state.ui.pane_manager.remove_tab_unrecorded(0, 1),
            "a locked tab is not removed"
        );
        state.ui.pane_manager.panes[0].tabs[1].attrs.locked = false;

        // Reduce it to 1 remaining tab and check that "the last tab is rejected".
        assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 2);
        state.ui.pane_manager.remove_tab_unrecorded(0, 1);
        assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 1);
        assert!(
            !state.ui.pane_manager.remove_tab_unrecorded(0, 0),
            "the last tab is not removed"
        );
        assert!(
            state.ui.pane_manager.closed_tabs().is_empty(),
            "neither removal was pushed onto the history"
        );
    }
}
