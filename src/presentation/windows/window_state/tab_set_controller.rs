//! Tab sets (#1396) — save the tab layout of both panes under a name and reopen it later.
//!
//! Persistence is [`TabSetRepository`](crate::infrastructure::tab_set_repository::TabSetRepository)
//! (`tab_sets.toml`). This module has two directions: "the current window → [`TabSet`]"
//! ([`capture`]) and "[`TabSet`] → the current window" ([`TabSetController::apply`]).
//!
//! # What is saved, and the criterion
//!
//! The tabs of both panes (path, lock #1395), the active tab of each pane, 1 / 2 panes, and the
//! active pane. **Which tabs are kept is the same as the session save at exit**
//! (`compute_pane_save_fields` = the criterion of `filter_local_tabs`), and places that need a
//! sign-in or a connection (cloud, SFTP, etc.) and `search://` are dropped — there is no slot to
//! hold sign-ins for several tabs when reopening (`pending_cloud_nav` holds one). The rule that
//! moves the right pane up to the left when only the right pane remains is the same too.
//!
//! # The merge point of applying
//!
//! Replace ([`TabSetMode::Replace`]) and append ([`TabSetMode::Append`]) both go through the
//! single [`TabSetController::apply`]. Tabs are added to the end with
//! [`append_tab_with_attrs`](crate::presentation::keyboard::tab_ops::append_tab_with_attrs), and
//! the old tabs are closed with
//! [`close_tabs`](crate::presentation::keyboard::tab_ops::close_tabs).

use super::layout_controller::{SavedTab, compute_pane_save_fields};
use super::startup_tabs::{StartupTabs, saved_tabs};
use super::{LayoutController, WindowState};
use crate::infrastructure::tab_set_repository::{TabSet, TabSetPane};
use crate::presentation::keyboard::tab_ops::{
    TabFocus, activate_tab, append_tab_with_attrs, close_tabs, close_tabs_unrecorded,
};
use windows::Win32::Foundation::HWND;

/// How a tab set is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabSetMode {
    /// Replaces the current tabs with the tabs of the set. The number of panes also follows the
    /// set. **Old locked tabs remain** (`close_tabs` excludes locked tabs).
    Replace,
    /// Adds the tabs of the set after the current tabs. The active tab is not moved.
    Append,
}

/// The result of [`capture`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Captured {
    pub set: TabSet,
    /// The number of tabs dropped because they were in a place that cannot be saved (the user is
    /// told).
    pub excluded: usize,
}

/// Takes out the tab layout of the current window as the tab set `name`. `None` if not a single
/// tab can be kept.
pub fn capture(state: &WindowState, name: &str) -> Option<Captured> {
    let panes = &state.ui.pane_manager.panes;
    let left = panes.first()?;
    let left_all = left.get_tab_paths_with_attrs();
    let right_all: Option<(Vec<SavedTab>, usize)> = panes
        .get(1)
        .map(|p| (p.get_tab_paths_with_attrs(), p.active_tab_index()));
    capture_from(
        name,
        &left_all,
        left.active_tab_index(),
        right_all
            .as_ref()
            .map(|(tabs, idx)| (tabs.as_slice(), *idx)),
        state.ui.pane_manager.active_pane_index(),
    )
}

/// The body of [`capture`] (the part decided only by the values read out of the panes).
fn capture_from(
    name: &str,
    left_all: &[SavedTab],
    left_active: usize,
    right: Option<(&[SavedTab], usize)>,
    active_pane: usize,
) -> Option<Captured> {
    let total = left_all.len() + right.map_or(0, |(tabs, _)| tabs.len());
    let fields = compute_pane_save_fields(left_all, left_active, right);

    let left = pane_of(
        fields.left_tabs?,
        fields.left_active_tab_index,
        fields.left_locked_tabs,
    );
    let right = fields.right_tabs.map(|tabs| {
        pane_of(
            tabs,
            fields.right_active_tab_index,
            fields.right_locked_tabs,
        )
    });
    let saved = left.tabs.len() + right.as_ref().map_or(0, |p| p.tabs.len());
    let dual = right.is_some();
    // If it degenerated to one side, only the left remains, so the active pane also falls to 0.
    let active_pane = if dual { active_pane.min(1) } else { 0 };
    let panes = std::iter::once(left).chain(right).collect();
    Some(Captured {
        set: TabSet {
            name: name.to_string(),
            dual,
            active_pane,
            panes,
        },
        excluded: total.saturating_sub(saved),
    })
}

fn pane_of(tabs: Vec<String>, active: Option<usize>, locked: Option<Vec<usize>>) -> TabSetPane {
    TabSetPane {
        tabs,
        active: active.unwrap_or(0),
        locked: locked.unwrap_or_default(),
    }
}

/// Builds a tab set into the per-pane tab lists to open. The rules are the same as the restore at
/// startup ([`saved_tabs`] — a lock out of range is ignored, an active tab out of range is 0).
///
/// It returns 0 to 2 panes. With `dual = false` the right one is not read. A pane with no tab at
/// all is dropped (if the left one is empty in a hand-edited file, the right one moves up to the
/// left).
pub fn to_startup_tabs(set: &TabSet) -> Vec<StartupTabs> {
    let take = if set.dual { 2 } else { 1 };
    set.panes
        .iter()
        .take(take)
        .filter_map(|pane| saved_tabs(&pane.tabs, &pane.locked, Some(pane.active)))
        .collect()
}

pub struct TabSetController;

impl TabSetController {
    /// Applies a tab set to the current window. If not a single tab can be opened, it does
    /// nothing and returns `false`.
    ///
    /// In each pane it **adds the tabs of the set to the end and then closes the old tabs**. The
    /// reason for this order:
    ///
    /// - `close_tabs` refuses a request to close "all tabs of the pane" (the last one remains), so
    ///   closing first would leave one old tab.
    /// - Old locked tabs (#1395) are excluded by `close_tabs`, so they naturally remain and line
    ///   up before the tabs of the set.
    ///
    /// Before closing, it switches to the active tab of the set — the active tab is not among the
    /// ones to close, so it is not affected by the setting of `close_tabs` for "which one to
    /// select after closing" (#1992).
    ///
    /// The number of panes:
    ///
    /// - Replace follows the set. 2 → 1 pane collapses the right pane entirely (the lock does not
    ///   apply; going to a single pane is outside the scope of the lock, as in the #1395 spec).
    /// - Append makes it 2 panes only when a 2-pane set is opened into a 1-pane window. A 1-pane
    ///   set is added to the active pane.
    ///
    /// The first tab that is created automatically in the right pane by going to 2 panes (the
    /// current location of the active pane) is closed as an old tab even on append — it is not a
    /// tab the user opened.
    pub fn apply(state: &mut WindowState, window: HWND, set: &TabSet, mode: TabSetMode) -> bool {
        let groups = to_startup_tabs(set);
        if groups.is_empty() {
            return false;
        }
        let want_dual = groups.len() >= 2;
        let was_dual = state.ui.pane_manager.panes.len() >= 2;

        let change_mode = match mode {
            TabSetMode::Replace => want_dual != was_dual,
            TabSetMode::Append => want_dual && !was_dual,
        };
        if change_mode {
            LayoutController::set_pane_mode(state, window, want_dual);
        }

        // (pane, tabs to add, number of old tabs to close).
        let plan: Vec<(usize, StartupTabs, usize)> = match mode {
            TabSetMode::Replace => groups
                .into_iter()
                .enumerate()
                .map(|(pane_index, tabs)| {
                    let old = tab_count(state, pane_index);
                    (pane_index, tabs, old)
                })
                .collect(),
            TabSetMode::Append if want_dual => groups
                .into_iter()
                .enumerate()
                .map(|(pane_index, tabs)| {
                    // Only the first tab of the right pane just created is closed (the doc above).
                    let old = if change_mode && pane_index == 1 {
                        tab_count(state, pane_index)
                    } else {
                        0
                    };
                    (pane_index, tabs, old)
                })
                .collect(),
            TabSetMode::Append => {
                let active = state.ui.pane_manager.active_pane_index();
                groups
                    .into_iter()
                    .take(1)
                    .map(|tabs| (active, tabs, 0))
                    .collect()
            }
        };

        for (pane_index, tabs, old) in plan {
            let first = tab_count(state, pane_index);
            let active = tabs.active_index;
            for tab in tabs.tabs {
                unsafe { append_tab_with_attrs(state, window, pane_index, tab) };
            }
            // Append does not move the active tab of an existing pane. It switches only when old
            // tabs are closed (i.e. the displayed tab disappears).
            if old > 0 {
                unsafe {
                    activate_tab(
                        state,
                        window,
                        pane_index,
                        first + active,
                        TabFocus::KeepUnlessHidden,
                    );
                    // The first tab of the right pane just created is not a tab the user opened,
                    // so it is not left in the closed tab record (#1343) — if it were, "reopen
                    // closed tab" would return it. Adding it once with `close_tabs` and then
                    // removing it with `pop_closed_tab` would push out the oldest genuine record
                    // when the history has reached its limit (`CLOSED_TAB_HISTORY_LIMIT`), so
                    // `close_tabs_unrecorded` does not record it from the start (the same reason
                    // as the tab move of #1417).
                    if change_mode && want_dual && pane_index == 1 {
                        close_tabs_unrecorded(
                            state,
                            window,
                            pane_index,
                            &(0..old).collect::<Vec<_>>(),
                        );
                    } else {
                        close_tabs(state, window, pane_index, &(0..old).collect::<Vec<_>>());
                    }
                }
            }
        }

        if mode == TabSetMode::Replace {
            let last = state.ui.pane_manager.panes.len().saturating_sub(1);
            LayoutController::focus_pane(state, window, set.active_pane.min(last));
        }
        true
    }
}

impl TabSetController {
    /// Requests saving a tab set (the delivery target of [`ModalDialogKind::TabSetSave`], #1396).
    ///
    /// The borrow has 3 sections (the same form as `popup_host`):
    ///
    /// 1. **Before opening** — if there are no tabs that can be saved, or the repository is not
    ///    wired, it ends without opening (the warning toast is only for the immediate toast
    ///    route, so it is shown outside the modal). If it can open, it takes the list of existing
    ///    names and the `Arc`s the dialog needs by value.
    /// 2. **During the modal** — zero borrows. Have the user enter a name, and if it exactly
    ///    matches an existing name, put an overwrite confirmation in between.
    /// 3. **After closing** — **take `capture` again** and call it once more (the tab layout can
    ///    change during the modal). The write is [`commit_save`] (re-read, the handling of a
    ///    broken original, the limit on the count).
    ///
    /// [`ModalDialogKind::TabSetSave`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::TabSetSave
    ///
    /// # Safety
    ///
    /// `window` is the main window, and call this from the UI thread.
    pub unsafe fn handle_save(window: HWND) {
        use super::popup_host;
        use crate::presentation::components::toast_notification::ToastOptions;

        // --- 1. Before opening ---
        struct SavePrep {
            existing_names: Vec<String>,
            font: windows::Win32::Graphics::Gdi::HFONT,
            dialog_service:
                std::sync::Arc<dyn crate::presentation::dialogs::service::DialogService>,
            history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
        }

        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(repo) = state.services.tab_set_repository.clone() else {
            return;
        };
        if capture(state, "").is_none() {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-tab-set-nothing-to-save"
                )));
            }
            return;
        }
        let prep = SavePrep {
            existing_names: repo.load().0.into_iter().map(|s| s.name).collect(),
            font: state.ui.theme_state.ui_font.unwrap_or_default(),
            dialog_service: state.services.dialog_service.clone(),
            history_manager: state.services.history_manager.clone(),
            registered_folder_manager: state.services.registered_folder_manager.clone(),
        };

        // --- 2. During the modal: zero borrows ---
        let name = prep
            .dialog_service
            .show_input_dialog(
                window,
                crate::fl!("tab-set-save-title").as_str(),
                "",
                prep.existing_names.clone(),
                prep.font,
                prep.history_manager,
                prep.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_input_dialog failed: {e}");
                None
            })
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let Some(name) = name else {
            return;
        };
        if prep.existing_names.iter().any(|existing| existing == &name) {
            let confirmed = prep.dialog_service.show_confirm_dialog(
                Some(window),
                &crate::fl!("confirmation-title"),
                &crate::fl!("tab-set-overwrite-confirm", name = name.clone()),
            );
            if !confirmed {
                return;
            }
        }

        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let toast = match commit_save(&repo, capture(state, &name)) {
            SaveOutcome::Saved { excluded: 0 } => {
                ToastOptions::success(crate::fl!("toast-tab-set-saved", name = name.clone()))
            }
            SaveOutcome::Saved { excluded } => ToastOptions::success(crate::fl!(
                "toast-tab-set-saved-excluded",
                name = name.clone(),
                count = excluded
            )),
            SaveOutcome::NothingToSave => {
                ToastOptions::warning(crate::fl!("toast-tab-set-nothing-to-save"))
            }
            SaveOutcome::LimitReached => {
                ToastOptions::warning(crate::fl!("toast-tab-set-limit", count = TAB_SET_LIMIT))
            }
            SaveOutcome::Failed => ToastOptions::error(crate::fl!("toast-tab-set-save-failed")),
        };
        if let Some(manager) = &mut state.ui.toast_manager {
            manager.show(toast);
        }
    }

    /// Confirms and executes deleting a tab set (the delivery target of
    /// [`ModalDialogKind::TabSetDelete`], #1396).
    ///
    /// The borrow has 2 sections — it is only a confirmation, so a single re-take after "after
    /// closing" for reading and writing is enough.
    ///
    /// [`ModalDialogKind::TabSetDelete`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::TabSetDelete
    ///
    /// # Safety
    ///
    /// `window` is the main window, and call this from the UI thread.
    pub unsafe fn handle_delete(window: HWND, name: String) {
        use super::popup_host;
        use crate::presentation::components::toast_notification::ToastOptions;

        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(repo) = state.services.tab_set_repository.clone() else {
            return;
        };
        let dialog_service = state.services.dialog_service.clone();

        // --- During the modal: zero borrows ---
        let confirmed = dialog_service.show_confirm_dialog(
            Some(window),
            &crate::fl!("confirmation-title"),
            &crate::fl!("tab-set-delete-confirm", name = name.clone()),
        );
        if !confirmed {
            return;
        }

        // --- After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let toast = if commit_delete(&repo, &name) {
            ToastOptions::success(crate::fl!("toast-tab-set-deleted", name = name.clone()))
        } else {
            ToastOptions::error(crate::fl!("toast-tab-set-save-failed"))
        };
        if let Some(manager) = &mut state.ui.toast_manager {
            manager.show(toast);
        }
    }
}

/// The maximum number of tab sets that can be saved. It matches the number that fits in the band
/// of the list popup (`TAB_SET_CMD_CAPACITY`) — if more could be saved, the overflowing ones
/// could be neither opened nor deleted (`upsert` adds a new name to the end, so the overflowing
/// one is always the newly saved one).
pub const TAB_SET_LIMIT: usize = crate::presentation::components::menu::TAB_SET_CMD_CAPACITY;

/// The result of [`commit_save`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SaveOutcome {
    Saved {
        excluded: usize,
    },
    /// Not a single tab can be saved (including the case where the tabs changed during the
    /// dialog).
    NothingToSave,
    /// With a new name, there are already [`TAB_SET_LIMIT`] sets. Overwriting the same name does
    /// not increase the count, so it is let through.
    LimitReached,
    /// The original could not be read, a broken original could not be set aside, or the write
    /// failed. The file has not been rewritten.
    Failed,
}

/// The second half of saving (after the dialog is closed). Re-read → the limit on the count →
/// overwrite or add → write.
fn commit_save(
    repo: &crate::infrastructure::tab_set_repository::TabSetRepository,
    captured: Option<Captured>,
) -> SaveOutcome {
    use crate::infrastructure::tab_set_repository::{find, upsert};

    let Some(captured) = captured else {
        return SaveOutcome::NothingToSave;
    };
    let Ok(mut sets) = repo.load_for_update() else {
        return SaveOutcome::Failed;
    };
    if find(&sets, &captured.set.name).is_none() && sets.len() >= TAB_SET_LIMIT {
        return SaveOutcome::LimitReached;
    }
    upsert(&mut sets, captured.set);
    match repo.save(&sets) {
        Ok(()) => SaveOutcome::Saved {
            excluded: captured.excluded,
        },
        Err(e) => {
            log::error!("Failed to save tab set: {e:?}");
            SaveOutcome::Failed
        }
    }
}

/// The second half of deleting (after the confirmation is closed). `true` if it was rewritten
/// (also `true` when the name was already gone, because the list is in the correct state).
fn commit_delete(
    repo: &crate::infrastructure::tab_set_repository::TabSetRepository,
    name: &str,
) -> bool {
    let Ok(mut sets) = repo.load_for_update() else {
        return false;
    };
    crate::infrastructure::tab_set_repository::remove(&mut sets, name);
    match repo.save(&sets) {
        Ok(()) => true,
        Err(e) => {
            log::error!("Failed to delete tab set: {e:?}");
            false
        }
    }
}

fn tab_count(state: &WindowState, pane_index: usize) -> usize {
    state
        .ui
        .pane_manager
        .panes
        .get(pane_index)
        .map_or(0, |pane| pane.tabs.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::components::specs::TabControlOperation;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, push_second_pane,
    };
    use crate::presentation::windows::window_state::tab::TabAttributes;
    use crate::tests::mocks::MockTabControl;
    use std::sync::{Arc, Mutex};

    fn null_hwnd() -> HWND {
        HWND(std::ptr::null_mut())
    }

    fn saved(paths: &[&str], locked_at: &[usize]) -> Vec<SavedTab> {
        paths
            .iter()
            .enumerate()
            .map(|(i, p)| {
                (
                    p.to_string(),
                    TabAttributes {
                        locked: locked_at.contains(&i),
                    },
                )
            })
            .collect()
    }

    fn pane(tabs: &[&str], active: usize, locked: &[usize]) -> TabSetPane {
        TabSetPane {
            tabs: tabs.iter().map(|s| s.to_string()).collect(),
            active,
            locked: locked.to_vec(),
        }
    }

    fn set(dual: bool, active_pane: usize, panes: Vec<TabSetPane>) -> TabSet {
        TabSet {
            name: "A".to_string(),
            dual,
            active_pane,
            panes,
        }
    }

    /// Returns the tabs of a pane as the sequence of the places they have open.
    fn paths_of(state: &WindowState, pane_index: usize) -> Vec<VirtualPath> {
        state.ui.pane_manager.panes[pane_index]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect()
    }

    fn vps(paths: &[&str]) -> Vec<VirtualPath> {
        paths.iter().map(|p| VirtualPath::from_string(p)).collect()
    }

    /// Sets a band mock in the pane and returns the observation port for the padlock display.
    fn attach_tab_bar(state: &mut WindowState, pane_index: usize) -> Arc<Mutex<Vec<bool>>> {
        let pane = &mut state.ui.pane_manager.panes[pane_index];
        let mut tc = Box::new(MockTabControl::new());
        for i in 0..pane.tabs.len() {
            tc.insert_tab(i, "t", None);
        }
        let locked = tc.locked.clone();
        pane.tab_control = Some(tc);
        locked
    }

    /// Takes out the locks, the active tabs and the active pane of the 2 panes without dropping
    /// them.
    #[test]
    fn capture_keeps_the_active_position_among_duplicate_paths() {
        // Open the same place in 2 tabs, select the second (locked) and save → on reopening, the
        // second one is selected.
        let left = saved(&["C:\\work", "C:\\work"], &[1]);
        let got = capture_from("A", &left, 1, None, 0).unwrap();
        assert_eq!(got.set.panes[0].active, 1);
    }

    #[test]
    fn capture_keeps_tabs_locks_active_and_dual() {
        let left = saved(&["C:\\a", "C:\\b", "C:\\c"], &[1]);
        let right = saved(&["D:\\x", "D:\\y"], &[]);
        let got = capture_from("A", &left, 2, Some((&right, 1)), 1).unwrap();
        assert_eq!(got.excluded, 0);
        assert_eq!(
            got.set,
            set(
                true,
                1,
                vec![
                    pane(&["C:\\a", "C:\\b", "C:\\c"], 2, &[1]),
                    pane(&["D:\\x", "D:\\y"], 1, &[])
                ]
            )
        );
    }

    /// Places that cannot be saved (`search://`, UNC) are dropped and counted. The lock index is
    /// counted in the sequence after closing the gaps (the same rule as the save at startup).
    #[test]
    fn capture_excludes_non_local_tabs_and_counts_them() {
        let left = saved(
            &["C:\\a", "search://C:/?q=x", "\\\\server\\share", "C:\\b"],
            &[3],
        );
        let got = capture_from("A", &left, 3, None, 0).unwrap();
        assert_eq!(got.excluded, 2);
        assert_eq!(
            got.set,
            set(false, 0, vec![pane(&["C:\\a", "C:\\b"], 1, &[1])])
        );
    }

    /// If everything is dropped, nothing is saved.
    #[test]
    fn capture_returns_none_when_nothing_is_local() {
        let left = saved(&["search://C:/?q=x"], &[]);
        assert_eq!(capture_from("A", &left, 0, None, 0), None);
    }

    /// If only the right pane remains, it is moved up to the left and becomes a 1-pane set (the
    /// same as the save at startup).
    #[test]
    fn capture_right_only_promotes_to_left() {
        let left = saved(&["search://C:/?q=x"], &[]);
        let right = saved(&["D:\\x", "D:\\y"], &[0]);
        let got = capture_from("A", &left, 0, Some((&right, 1)), 1).unwrap();
        assert_eq!(got.excluded, 1);
        assert_eq!(
            got.set,
            set(false, 0, vec![pane(&["D:\\x", "D:\\y"], 1, &[0])])
        );
    }

    /// An out-of-range index in a hand-edited file does not panic; the lock is ignored and the
    /// active tab is 0. With `dual = false` the right one is not read.
    #[test]
    fn to_startup_tabs_ignores_out_of_range_locks_and_clamps_active() {
        let s = set(
            false,
            0,
            vec![
                pane(&["C:\\a", "C:\\b"], 9, &[1, 7]),
                pane(&["D:\\x"], 0, &[]),
            ],
        );
        let groups = to_startup_tabs(&s);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].active_index, 0);
        let locks: Vec<bool> = groups[0].tabs.iter().map(|t| t.attrs.locked).collect();
        assert_eq!(locks, vec![false, true]);
    }

    /// Replace: unlocked old tabs are closed, and locked old tabs remain and line up before the
    /// tabs of the set.
    #[test]
    fn replace_closes_old_unlocked_tabs_and_keeps_locked() {
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].add_tab(VirtualPath::from_string("E:\\locked"));
        state.ui.pane_manager.panes[0].tabs[1].attrs.locked = true;

        let s = set(false, 0, vec![pane(&["F:\\a", "F:\\b"], 0, &[])]);
        assert!(TabSetController::apply(
            &mut state,
            null_hwnd(),
            &s,
            TabSetMode::Replace
        ));

        assert_eq!(paths_of(&state, 0), vps(&["E:\\locked", "F:\\a", "F:\\b"]));
    }

    /// It does not merge into an old tab at the same place (if it merged, that old tab would be
    /// closed right after and a tab of the set would be missing).
    #[test]
    fn replace_does_not_merge_into_existing_tab_with_same_path() {
        let mut state = create_test_state();
        // The old tab is `C:\` (the first tab of create_test_state). The set has `C:\` too.
        let s = set(false, 0, vec![pane(&["C:\\", "F:\\b"], 0, &[])]);
        TabSetController::apply(&mut state, null_hwnd(), &s, TabSetMode::Replace);
        assert_eq!(paths_of(&state, 0), vps(&["C:\\", "F:\\b"]));
    }

    /// After a replace, the active tab is as the set specifies. It does not shift even if a
    /// locked old tab remains in front.
    #[test]
    fn replace_activates_saved_active_tab() {
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].tabs[0].attrs.locked = true;
        let s = set(false, 0, vec![pane(&["F:\\a", "F:\\b", "F:\\c"], 2, &[])]);
        TabSetController::apply(&mut state, null_hwnd(), &s, TabSetMode::Replace);
        let pane = &state.ui.pane_manager.panes[0];
        assert_eq!(
            pane.active_tab().navigator.get_current_path(),
            &VirtualPath::from_string("F:\\c")
        );
    }

    /// Append: adds after the existing tabs and does not move the active tab.
    #[test]
    fn append_keeps_current_active_tab() {
        let mut state = create_test_state();
        let s = set(false, 0, vec![pane(&["F:\\a", "F:\\b"], 1, &[])]);
        TabSetController::apply(&mut state, null_hwnd(), &s, TabSetMode::Append);
        assert_eq!(paths_of(&state, 0), vps(&["C:\\", "F:\\a", "F:\\b"]));
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 0);
    }

    /// Appending a 1-pane set adds to the **active pane**.
    #[test]
    fn append_single_set_goes_to_the_active_pane() {
        let mut state = create_test_state();
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(1);
        let s = set(false, 0, vec![pane(&["F:\\a"], 0, &[])]);
        TabSetController::apply(&mut state, null_hwnd(), &s, TabSetMode::Append);
        assert_eq!(paths_of(&state, 0), vps(&["C:\\"]));
        assert_eq!(paths_of(&state, 1), vps(&["C:\\", "F:\\a"]));
    }

    /// The locks of the set reach not only the model but also the band (the padlock display) (the
    /// lesson of #1395 — unless it is pushed into the band, the model is locked while the band
    /// keeps showing ×).
    #[test]
    fn applied_locks_reach_the_tab_bar() {
        let mut state = create_test_state();
        let bar = attach_tab_bar(&mut state, 0);
        let s = set(false, 0, vec![pane(&["F:\\a", "F:\\b"], 0, &[1])]);
        TabSetController::apply(&mut state, null_hwnd(), &s, TabSetMode::Append);
        let pane = &state.ui.pane_manager.panes[0];
        assert!(pane.tabs[2].attrs.locked);
        assert!(!pane.tabs[1].attrs.locked);
        assert_eq!(*bar.lock().unwrap(), vec![false, false, true]);
    }

    /// A 2-pane set turns a 1-pane window into 2 panes and does not keep the first tab that is
    /// created automatically in the right pane.
    #[test]
    fn dual_set_switches_single_pane_to_dual() {
        let mut state = create_test_state();
        let s = set(
            true,
            1,
            vec![pane(&["F:\\a"], 0, &[]), pane(&["G:\\x", "G:\\y"], 1, &[])],
        );
        TabSetController::apply(&mut state, null_hwnd(), &s, TabSetMode::Replace);
        assert_eq!(state.ui.pane_manager.panes.len(), 2);
        assert_eq!(paths_of(&state, 0), vps(&["F:\\a"]));
        assert_eq!(paths_of(&state, 1), vps(&["G:\\x", "G:\\y"]));
        assert_eq!(state.ui.pane_manager.panes[1].active_tab_index(), 1);
        assert_eq!(state.ui.pane_manager.active_pane_index(), 1);
        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            1,
            "only the old left tab is recorded (the auto-created right tab is not the user's)"
        );
    }

    /// Even on append, the first tab created on the right by going to 2 panes is closed, because
    /// it is not a tab the user opened.
    #[test]
    fn append_dual_set_drops_the_auto_created_right_tab() {
        let mut state = create_test_state();
        let s = set(
            true,
            0,
            vec![pane(&["F:\\a"], 0, &[]), pane(&["G:\\x"], 0, &[])],
        );
        TabSetController::apply(&mut state, null_hwnd(), &s, TabSetMode::Append);
        assert_eq!(paths_of(&state, 0), vps(&["C:\\", "F:\\a"]));
        assert_eq!(paths_of(&state, 1), vps(&["G:\\x"]));
        assert!(
            state.ui.pane_manager.closed_tabs().is_empty(),
            "the auto-created tab is not left in the closed tab record either"
        );
    }

    /// Replacing with a 1-pane set collapses a 2-pane window into 1 pane.
    #[test]
    fn single_set_replace_collapses_to_single() {
        let mut state = create_test_state();
        push_second_pane(&mut state);
        let s = set(false, 0, vec![pane(&["F:\\a"], 0, &[])]);
        TabSetController::apply(&mut state, null_hwnd(), &s, TabSetMode::Replace);
        assert_eq!(state.ui.pane_manager.panes.len(), 1);
        assert_eq!(paths_of(&state, 0), vps(&["F:\\a"]));
    }

    // ---- Saving and deleting (the routes that go through a dialog) ----

    use crate::infrastructure::tab_set_repository::TabSetRepository;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
    use crate::tests::mocks::{MockDialogService, MockFileSystem};
    use crate::tests::modal_pump::with_modal_pump;

    /// Returns a state wired to a `tab_sets.toml` in a temporary directory, and the dialog mock.
    fn state_with_repo() -> (
        tempfile::TempDir,
        Arc<TabSetRepository>,
        WindowState,
        Arc<MockDialogService>,
    ) {
        let dir = tempfile::tempdir().expect("a temporary directory should be creatable");
        let repo = Arc::new(TabSetRepository::new(dir.path().join("tab_sets.toml")));
        let (mut state, dialogs) =
            create_test_state_observing_dialogs(Arc::new(MockFileSystem::new(vec![])));
        state.services.tab_set_repository = Some(repo.clone());
        (dir, repo, state, dialogs)
    }

    fn names(repo: &TabSetRepository) -> Vec<String> {
        repo.load().0.into_iter().map(|s| s.name).collect()
    }

    fn run_save(state: &mut WindowState) {
        with_modal_pump(state, |_, w| unsafe { TabSetController::handle_save(w) });
    }

    fn run_delete(state: &mut WindowState, name: &str) {
        let name = name.to_string();
        with_modal_pump(state, |_, w| unsafe {
            TabSetController::handle_delete(w, name)
        });
    }

    /// The whitespace around the name is dropped when saving. What is saved is the current tab
    /// layout.
    #[test]
    fn save_trims_the_name_and_writes_the_current_tabs() {
        let (_dir, repo, mut state, dialogs) = state_with_repo();
        dialogs.push_input_result(Some("  作業  ".to_string()));
        run_save(&mut state);

        let (sets, _) = repo.load();
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0].name, "作業");
        assert_eq!(sets[0].panes.len(), 1);
        assert!(
            dialogs.confirm_calls.lock().unwrap().is_empty(),
            "a new name is not confirmed"
        );
    }

    /// A name of only whitespace, or a cancel, writes nothing.
    #[test]
    fn save_with_a_blank_name_or_cancel_writes_nothing() {
        let (dir, _repo, mut state, dialogs) = state_with_repo();
        dialogs.push_input_result(Some("   ".to_string()));
        run_save(&mut state);
        dialogs.push_input_result(None);
        run_save(&mut state);
        assert!(!dir.path().join("tab_sets.toml").exists());
    }

    /// An overwrite is confirmed only on an **exact match** with an existing name, and nothing is
    /// written if it is declined. A name that differs only in letter case is a different tab set.
    #[test]
    fn save_confirms_only_on_an_exact_name_match() {
        let (_dir, repo, mut state, dialogs) = state_with_repo();
        dialogs.push_input_result(Some("Work".to_string()));
        run_save(&mut state);
        let before = std::fs::read_to_string(_dir.path().join("tab_sets.toml")).unwrap();

        // Same name → confirmation → declined: the file does not change.
        state.ui.pane_manager.panes[0].add_tab(VirtualPath::from_string("E:\\other"));
        dialogs.push_input_result(Some("Work".to_string()));
        dialogs.confirm_results.lock().unwrap().push_back(false);
        run_save(&mut state);
        assert_eq!(dialogs.confirm_calls.lock().unwrap().len(), 1);
        assert_eq!(
            std::fs::read_to_string(_dir.path().join("tab_sets.toml")).unwrap(),
            before
        );

        // Same name → confirmation → accepted: it is replaced in place (the count does not
        // increase).
        dialogs.push_input_result(Some("Work".to_string()));
        dialogs.confirm_results.lock().unwrap().push_back(true);
        run_save(&mut state);
        let (sets, _) = repo.load();
        assert_eq!(names(&repo), vec!["Work"]);
        assert_eq!(sets[0].panes[0].tabs.len(), 2);

        // A different letter case is a different name: it is added without confirmation.
        dialogs.push_input_result(Some("work".to_string()));
        run_save(&mut state);
        assert_eq!(dialogs.confirm_calls.lock().unwrap().len(), 2);
        assert_eq!(names(&repo), vec!["Work", "work"]);
    }

    /// Deleting removes only the one set of that name, and only when the confirmation is
    /// accepted.
    #[test]
    fn delete_removes_only_the_confirmed_set() {
        let (_dir, repo, mut state, dialogs) = state_with_repo();
        for name in ["A", "B"] {
            dialogs.push_input_result(Some(name.to_string()));
            run_save(&mut state);
        }

        dialogs.confirm_results.lock().unwrap().push_back(false);
        run_delete(&mut state, "A");
        assert_eq!(names(&repo), vec!["A", "B"], "declining does not delete");

        dialogs.confirm_results.lock().unwrap().push_back(true);
        run_delete(&mut state, "A");
        assert_eq!(names(&repo), vec!["B"]);
    }

    fn captured_named(name: &str) -> Option<Captured> {
        Some(Captured {
            set: set(false, 0, vec![pane(&["C:\\"], 0, &[])]).with_name(name),
            excluded: 0,
        })
    }

    impl TabSet {
        fn with_name(mut self, name: &str) -> Self {
            self.name = name.to_string();
            self
        }
    }

    /// A **new name** beyond the limit (the number that fits in the band of the popup) is not
    /// saved — if more could be saved, the overflowing ones could be neither opened nor deleted.
    /// Overwriting the same name does not increase the count, so it is let through.
    #[test]
    fn save_beyond_the_limit_is_refused_but_overwrite_passes() {
        let (_dir, repo, _state, _dialogs) = state_with_repo();
        let full: Vec<TabSet> = (0..TAB_SET_LIMIT)
            .map(|i| captured_named(&format!("s{i}")).unwrap().set)
            .collect();
        repo.save(&full).unwrap();

        assert_eq!(
            commit_save(&repo, captured_named("new")),
            SaveOutcome::LimitReached
        );
        assert_eq!(names(&repo).len(), TAB_SET_LIMIT);
        assert_eq!(
            commit_save(&repo, captured_named("s0")),
            SaveOutcome::Saved { excluded: 0 }
        );
    }

    /// An unreadable file is not written to (rewriting it from an empty list would erase the other
    /// tab sets).
    #[test]
    fn save_and_delete_refuse_to_write_over_an_unreadable_file() {
        let (dir, repo, _state, _dialogs) = state_with_repo();
        std::fs::create_dir(dir.path().join("tab_sets.toml")).unwrap();
        assert_eq!(commit_save(&repo, captured_named("A")), SaveOutcome::Failed);
        assert!(!commit_delete(&repo, "A"));
        assert!(
            dir.path().join("tab_sets.toml").is_dir(),
            "the original is not touched"
        );
    }

    /// If no tab that can be saved remains (including when the tabs changed during the dialog),
    /// nothing is written.
    #[test]
    fn save_with_nothing_capturable_writes_nothing() {
        let (dir, repo, _state, _dialogs) = state_with_repo();
        assert_eq!(commit_save(&repo, None), SaveOutcome::NothingToSave);
        assert!(!dir.path().join("tab_sets.toml").exists());
    }

    /// Nothing is done for a set with no tab that can be opened.
    #[test]
    fn empty_set_is_not_applied() {
        let mut state = create_test_state();
        let s = set(false, 0, vec![pane(&[], 0, &[])]);
        assert!(!TabSetController::apply(
            &mut state,
            null_hwnd(),
            &s,
            TabSetMode::Replace
        ));
        assert_eq!(paths_of(&state, 0), vps(&["C:\\"]));
    }
}
