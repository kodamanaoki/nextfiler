//! A controller that gathers in one place the **display surfaces to rebuild** on a locale switch
//! (#334 / #1667 / #1675).
//!
//! There are two kinds of strings built with `fl!`:
//!
//! - **Strings looked up again on every draw** (owner-draw labels, text assembled in `WM_PAINT`).
//!   Replacing the loader makes the next repaint come out in the new language by itself, so they
//!   have nothing to do here.
//! - **Strings placed once into a control** (`set_text` / `SetWindowTextW` / menu items).
//!   [`i18n::change_language`] only replaces the loader and **does not rewrite strings that were
//!   already written**. Rebuilding them is the caller's responsibility, and that is this module.
//!
//! **When you add an `fl!` of the "placed into a control" kind to a permanent display, add it to
//! [`LocaleController::reapply`] as well.** Forgetting shows up as "the old language stays only
//! right after a switch and gets fixed the moment some operation happens to rewrite that display"
//! — the tests and a manual keystroke check on a real machine both stay green, and only the user
//! sees the mixed screen (the status bar of #1667 was exactly this, left behind by the #334
//! implementation).
//!
//! **Some places fix themselves, so do not try once on a real machine and take "it does not show"
//! as evidence.** In the #1667 measurement, a folder on a local drive was in the new language 0.5
//! seconds after the switch — the asynchronous free-space query
//! ([`StatusUiController::handle_disk_space_probed`]) came back and redrew Part 0. The left-behind
//! text stays as it is in places where neither the free-space query nor watching runs (a Shell FS
//! such as the Recycle Bin), where the implementation before the fix was still in the old language
//! after 12 seconds. The tree headings and the breadcrumb are **fixed by navigating** (#1675) —
//! both are the "disappears when you operate" type.
//!
//! **Only what the app named may be re-translated in the app's language.** The shell's display
//! names (Desktop / Downloads / Network / Recycle Bin) correctly follow the OS display language,
//! and overwriting them here would disagree with Explorer.
//!
//! [`i18n::change_language`]: crate::infrastructure::i18n::change_language

use super::{StatusUiController, TreeController, WindowState};

pub struct LocaleController;

impl LocaleController {
    /// Rebuilds the placed display strings in the new locale right after a language switch
    /// (#1667).
    ///
    /// Call it **after** [`i18n::change_language`](crate::infrastructure::i18n::change_language)
    /// **has succeeded**. In the opposite order it only rebuilds in the old locale.
    ///
    /// It rebuilds the following 6 items, targeting only the **permanent displays the user sees
    /// without operating anything**.
    ///
    /// 1. The menu bar (the item text is placed into the `HMENU`)
    /// 2. The column headers of the file list (placed into the header control)
    /// 3. Status bar Part 0 (the composed text has been `set_text`)
    /// 4. The tree headings (the `FileItem`s built with `fl!` at startup are carried around, #1675)
    /// 5. The headings of the breadcrumb, the address bar and the tabs (they stay when a place that
    ///    contains a section name is open, #1675)
    /// 6. The **names for assistive technology** of the self-painted controls (#802; the real
    ///    thing is `SetWindowTextW`)
    ///
    /// What is **not included** here:
    ///
    /// - The wording of dialogs. They are built each time they open, so they come out in the new
    ///   language the next time they open.
    /// - Owner-draw labels that look up `fl!` on every draw (the card headings of the Home screen,
    ///   the placeholder of the file list). **They are not explicitly invalidated from here.** 1–3
    ///   above redraw the file list and the bands, so they pick up the new language as a side
    ///   effect, and the Home screen redraws when the free-space query comes back. A plan to
    ///   invalidate the whole surface with `RedrawWindow` just in case was tried on a real machine
    ///   and **made no difference**: the control build (this function with all of the added parts
    ///   removed) produced the same picture, so it is not included — something whose effect cannot
    ///   be measured is not traded for a full redraw every time.
    /// - The shell's display names (Desktop / Downloads / Network / Recycle Bin). They **correctly
    ///   follow the OS display language**, so they must not be re-translated in the app's language.
    pub fn reapply(state: &mut WindowState) {
        // 1. Rebuild the menu bar. Only when there is a real window (tests pass straight through).
        if let Some(hwnd) = state.ui.main_window {
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{DestroyMenu, DrawMenuBar, GetMenu};
                let old_menu = GetMenu(hwnd);
                if let Err(e) = crate::presentation::components::menu::create_menu(hwnd) {
                    log::error!("Failed to rebuild menu after language change: {}", e);
                } else {
                    if !old_menu.0.is_null() {
                        let _ = DestroyMenu(old_menu);
                    }
                    let _ = DrawMenuBar(hwnd);
                }
            }
        }

        // 2. Update only the column header text (do not destroy the item data). Do it for all of
        //    them, inactive tabs included — if it only showed up after switching, only that tab
        //    would keep the old language.
        for pane in state.ui.pane_manager.panes.iter() {
            for tab in &pane.tabs {
                if let Some(lv) = &tab.list_view {
                    lv.update_column_headers(&state.ui.theme_state.theme);
                }
            }
        }

        // 3. Recompose status bar Part 0 (#1667).
        //
        //    Call `update_status_info`, not the full-update `update_status_bar`. The latter fires
        //    `refresh_disk_space`, but a language change does not change the free space — even
        //    though the query runs on a background thread, there is no reason to add work that
        //    takes seconds on a cold network drive just to rebuild a display string. The value
        //    queried last is recomposed as it is.
        //
        //    During an incremental search, the composition returns the search display
        //    (`status-search`) in the new language (#2315).
        StatusUiController::update_status_info(state);

        // 4. The tree headings (#1675). The wording is looked up again from the scheme registry
        //    and only the node text is replaced. Calling `rebuild_tree_roots` here would throw
        //    away the expansion state, the selection and the scroll position — changing only the
        //    language would make the user lose the place they were looking at.
        TreeController::reapply_scheme_labels(state);

        // 5. The breadcrumb and the address bar (#1675). Both **place** the display name of the
        //    current location, so the old language stays when a section heading (`home://` etc.)
        //    is open. The rebuild is left to the same single place as on navigation
        //    (`refresh_address_drive_bar`).
        //
        //    `force` is `false`. The breadcrumb is always updated before the `force` check, so
        //    nothing is left behind, and only the address bar keeps the existing promise of
        //    **not writing while the user is typing** (a path half-typed before opening the
        //    settings dialog is not erased as a side effect of the language change).
        StatusUiController::refresh_address_drive_bar(state, false);

        // 6. The tab headings (#1675). `Tab::get_name` returns a section heading as its localized
        //    name, so a tab with `home://` or `drives://` open stays in the old language. Look at
        //    all of them, background tabs included (if it only showed up after switching, only
        //    that tab would keep the old language). Only the tabs with section headings are
        //    actually rewritten, and the folder tabs are not touched (the reason is in
        //    [`Pane::relabel_tab_for_locale`] — a uniform rebuild would fire a shell query for the
        //    real path and stall the UI thread on a tab in an unreachable place).
        for pane in state.ui.pane_manager.panes.iter_mut() {
            for index in 0..pane.tabs.len() {
                pane.relabel_tab_for_locale(index);
            }
        }

        // 7. The names for assistive technology (#802). The real thing behind
        //    `set_accessible_name` is `SetWindowTextW`, and it is written only once at creation, so
        //    it is **left behind for the same reason as the on-screen strings** (a PR#1676 review
        //    finding). Because the look does not change, nobody notices, and only the screen
        //    reader users keep hearing the old language.
        Self::reapply_accessible_names(state);

        // 8. The tab headings and the detail rows of the side pane (#1507). They are strings
        //    **placed** into the host, so after a language switch they stay in the old language
        //    until the details are rebuilt next time.
        super::PreviewController::reapply_locale(state);
    }

    /// Re-applies the names of the self-painted controls (#802) in the current locale (#1667 /
    /// PR#1676 review).
    ///
    /// Each component's `apply_accessible_name` goes through **the same function as at creation**,
    /// so the catalog keys are not duplicated here (written twice, only one of them would go
    /// stale).
    ///
    /// Only **bands and panes** have a name; individual buttons, tabs and segments are self-painted
    /// and have no child window (exposing them per item is a follow-up Issue after #1222).
    fn reapply_accessible_names(state: &mut WindowState) {
        // The command bar and the drive bar inside it (#881). **Do not leave the delegation to
        // the implementation side** — it is mirrored in both the production code and the mock, so
        // dropping this wiring would leave the tests green (it actually slipped through in the
        // mutation check). The wiring is placed here, and this is the only gatekeeper.
        if let Some(tb) = &state.ui.ui_components.toolbar {
            tb.apply_accessible_name();
            if let Some(db) = tb.get_drive_bar() {
                db.apply_accessible_name();
            }
        }
        // Only the address bar is applied differently (a dynamic annotation of `IAccPropServices`
        // instead of `SetWindowTextW`; the window text is the displayed path itself, so it cannot
        // be used as the name). It is **the same in being written only once**, so it is
        // re-applied here together (PR#1676 review, second round).
        if let Some(ab) = &state.ui.ui_components.address_bar {
            ab.apply_accessible_name();
        }
        if let Some(bc) = &state.ui.ui_components.breadcrumb_bar {
            bc.apply_accessible_name();
        }
        if let Some(fb) = &state.ui.ui_components.folder_bar {
            fb.apply_accessible_name();
        }
        if let Some(ph) = &state.ui.ui_components.preview_host {
            ph.apply_accessible_name();
        }
        if let Some(tree) = &state.ui.tree_view_state.view {
            tree.apply_accessible_name();
        }
        for pane in state.ui.pane_manager.panes.iter() {
            if let Some(tc) = &pane.tab_control {
                tc.apply_accessible_name();
            }
            if let Some(hv) = &pane.home_view {
                hv.apply_accessible_name();
            }
            for tab in &pane.tabs {
                if let Some(lv) = &tab.list_view {
                    lv.apply_accessible_name();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::components::specs::TreeViewOperation;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockListView;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    /// Inserts an observable `MockListView` into every tab of the active pane and returns the
    /// handles to peek at the call records (the inside cannot be peeked at once it is put in a
    /// `Box<dyn ListViewOperation>`).
    fn attach_recording_views(state: &mut WindowState) -> Vec<Arc<Mutex<Vec<String>>>> {
        let mut handles = Vec::new();
        for tab in state.ui.pane_manager.panes[0].tabs.iter_mut() {
            let view = MockListView::new();
            handles.push(view.calls.clone());
            tab.list_view = Some(Box::new(view));
        }
        handles
    }

    fn all_calls(handles: &[Arc<Mutex<Vec<String>>>]) -> Vec<String> {
        handles
            .iter()
            .flat_map(|h| h.lock().unwrap().clone())
            .collect()
    }

    /// A locale switch rebuilds **both the column headers and the status bar** (#1667).
    ///
    /// The status bar is the kind that places composed text with `set_text`, and a test has no
    /// write target for it (`status_bar` is real Win32, so `None`). Instead, the observation point
    /// is the `selection_summary` query to the view, which the composition always goes through.
    /// **Removing the status bar rebuild turns this red** — that is the #1667 defect itself (only
    /// the menu and the column headers were rebuilt).
    #[test]
    fn language_change_rebuilds_column_headers_and_the_status_bar() {
        let mut state = create_test_state();
        let views = attach_recording_views(&mut state);

        LocaleController::reapply(&mut state);

        let calls = all_calls(&views);
        assert!(
            calls.iter().any(|c| c == "update_column_headers"),
            "the column headers stay in the old language: {calls:?}"
        );
        assert!(
            calls.iter().any(|c| c == "selection_summary"),
            "status bar Part 0 was not recomposed (the old language stays): {calls:?}"
        );
    }

    /// The names for assistive technology (#802) are also re-applied (a PR#1676 review finding).
    ///
    /// The name is only placed with `SetWindowTextW`, so **a left-behind name cannot be noticed
    /// even by looking at the screen** — only the screen reader users keep hearing the old
    /// language. That is why it is pinned here.
    ///
    /// What can be observed is the 4 held through traits (the command bar, the drive bar inside
    /// it, the tree, the tab bar, the file list). The breadcrumb / preview / Home are concrete
    /// types (they need a real HWND) and cannot be placed in a test, so a left-behind name is
    /// prevented by **listing them in the same single place (`reapply_accessible_names`)**.
    #[test]
    fn language_change_reapplies_accessible_names() {
        use crate::tests::mocks::{MockTabControl, MockToolbar, MockTreeView};

        let mut state = create_test_state();
        let views = attach_recording_views(&mut state);

        let toolbar = MockToolbar::new();
        let toolbar_calls = toolbar.accessible_name_calls.clone();
        let drive_bar_calls = toolbar.drive_bar.accessible_name_calls.clone();
        state.ui.ui_components.toolbar = Some(Box::new(toolbar));

        let address_bar = crate::tests::mocks::MockAddressBar::new();
        let address_calls = address_bar.accessible_name_calls.clone();
        state.ui.ui_components.address_bar = Some(Box::new(address_bar));

        let tree = MockTreeView::new(Vec::new());
        let tree_calls = tree.accessible_name_calls.clone();
        state.ui.tree_view_state.view = Some(Box::new(tree));

        let tab_control = MockTabControl::new();
        let tab_calls = tab_control.calls.clone();
        state.ui.pane_manager.panes[0].tab_control = Some(Box::new(tab_control));

        LocaleController::reapply(&mut state);

        assert_eq!(
            *toolbar_calls.lock().unwrap(),
            1,
            "the command bar name stays in the old language"
        );
        assert_eq!(
            *drive_bar_calls.lock().unwrap(),
            1,
            "the drive bar name stays in the old language (it is inside the command bar: delegate)"
        );
        assert_eq!(
            *address_calls.lock().unwrap(),
            1,
            "the address bar name stays in the old language (written once, even as an annotation)"
        );
        assert_eq!(
            *tree_calls.lock().unwrap(),
            1,
            "the tree name stays in the old language"
        );
        assert!(
            tab_calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == "apply_accessible_name"),
            "the tab bar name stays in the old language"
        );
        assert!(
            all_calls(&views)
                .iter()
                .any(|c| c == "apply_accessible_name"),
            "the file list name stays in the old language"
        );
    }

    /// Sets up `roots` (a list of `(VirtualPath registered in item_map, name placed in the
    /// heading)`) in the tree and returns the root handles in input order. The model can still be
    /// read through `node_text` after it is put in a `Box<dyn TreeViewOperation>`, so no copy of an
    /// observation handle is needed.
    fn install_tree(state: &mut WindowState, roots: &[(VirtualPath, &str)]) -> Vec<usize> {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::tests::mocks::MockTreeView;

        let items: Vec<FileItem> = roots
            .iter()
            .map(|(vpath, name)| {
                FileItem::new(
                    (*name).to_string(),
                    vpath.to_path_buf(),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        let view = MockTreeView::new(items);
        let handles = view.root_nodes();
        for ((vpath, _), &node) in roots.iter().zip(&handles) {
            state
                .ui
                .tree_view_state
                .item_map
                .insert(node, vpath.clone());
        }
        state.ui.tree_view_state.view = Some(Box::new(view));
        handles
    }

    fn node_text(state: &WindowState, node: usize) -> String {
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .expect("the tree is set up")
            .node_text(node)
            .expect("the node exists")
    }

    /// A locale switch re-applies the section headings of the tree (#1675).
    ///
    /// The expected value is matched against [`section_display_name`], not against the key string
    /// of `fl!`. The latter relies on "`fl!` returns the key when i18n is uninitialized", a
    /// **premise that breaks depending on the other tests in the same process** (#1663), and the
    /// outcome changes with the order of parallel execution.
    ///
    /// [`section_display_name`]: crate::presentation::utils::section_display_name
    #[test]
    fn language_change_relabels_tree_section_headers() {
        use crate::presentation::utils::section_display_name;

        let mut state = create_test_state();
        let home = VirtualPath::from_string("home://");
        let drives = VirtualPath::from_string("drives://");
        let roots = install_tree(
            &mut state,
            &[(home.clone(), "旧ホーム"), (drives.clone(), "旧ドライブ")],
        );

        LocaleController::reapply(&mut state);

        assert_eq!(
            node_text(&state, roots[0]),
            section_display_name(&home).expect("the heading name of Home can be looked up"),
            "the Home heading of the tree stays in the old language"
        );
        assert_eq!(
            node_text(&state, roots[1]),
            section_display_name(&drives).expect("the heading name of Drives can be looked up"),
            "the Drives heading of the tree stays in the old language"
        );
    }

    /// **Shell display names are not re-translated** (the acceptance criterion of #1675). The
    /// names of the Recycle Bin, Network and pinned user folders correctly follow the OS display
    /// language, and overwriting them in the app's language would disagree with Explorer.
    #[test]
    fn language_change_leaves_shell_display_names_alone() {
        let mut state = create_test_state();
        let recycle_bin =
            VirtualPath::Shell(crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string());
        let desktop = VirtualPath::from_string("C:\\Users\\test\\Desktop");
        let roots = install_tree(
            &mut state,
            &[(recycle_bin, "ごみ箱"), (desktop, "デスクトップ")],
        );

        LocaleController::reapply(&mut state);

        assert_eq!(node_text(&state, roots[0]), "ごみ箱");
        assert_eq!(node_text(&state, roots[1]), "デスクトップ");
    }

    /// Attaches `children` (a list of `(VirtualPath registered in item_map, name placed in the
    /// heading)`) to `parent` in a fixed order and returns the child handles in input order.
    fn attach_children(
        state: &mut WindowState,
        parent: usize,
        children: &[(VirtualPath, &str)],
    ) -> Vec<usize> {
        use crate::domain::file_system::{FileItem, FileType};

        let items: Vec<FileItem> = children
            .iter()
            .map(|(vpath, name)| {
                FileItem::new(
                    (*name).to_string(),
                    vpath.to_path_buf(),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        let handles = {
            let tv = state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .expect("the tree is set up");
            tv.set_children_ordered(parent, items)
        };
        for ((vpath, _), &node) in children.iter().zip(&handles) {
            state
                .ui
                .tree_view_state
                .item_map
                .insert(node, vpath.clone());
        }
        handles
    }

    /// The service headings directly under the cloud section are also re-applied. The brand names
    /// are spelled the same in ja/en for now, but **the wording is in the catalog**, so the same
    /// left-behind text appears the moment one is translated.
    ///
    /// **Always include the 2 ID-based services (Google Drive / Box).** If the root `VirtualPath`
    /// is lowered to a path string for matching, only these two fail to match the registered key
    /// and are silently left behind (a PR#1684 review finding; `to_path_buf()` collapses to the
    /// trailing ID `root` / `0`). Measuring with only the URL-shaped SharePoint passes straight
    /// through that route.
    ///
    /// On the other hand, **the entries directly under Pinned are not touched**. A pin can also
    /// register a cloud service root, and the registry can look it up, but its display name is
    /// decided by `pinned_display_name`, a separate system, and overwriting it here would give
    /// the name on the same row two sources.
    #[test]
    fn language_change_relabels_cloud_services_but_not_pins() {
        use crate::application::navigator::{descriptor_for, root_vpath_for};
        use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH;

        let mut state = create_test_state();
        let roots = install_tree(
            &mut state,
            &[
                (VirtualPath::from_string(CLOUD_ROOT_PATH), "旧クラウド"),
                (VirtualPath::from_string(PINNED_ROOT_PATH), "旧ピン留め"),
            ],
        );
        // The cloud roots added to the tree are built from `root_vpath`, as in production
        // (`build_tree_roots`).
        let root_vpath =
            |path: &str| root_vpath_for(path).expect("the canonical root can be looked up");
        let service = attach_children(
            &mut state,
            roots[0],
            &[
                (root_vpath(SHAREPOINT_ROOT_PATH), "旧 SharePoint"),
                (root_vpath("gdrive://root"), "旧 Google Drive"),
                (root_vpath("box://0"), "旧 Box"),
            ],
        );
        // A pinned cloud service root. **The registry can look it up**, but it is out of scope.
        let pin = attach_children(
            &mut state,
            roots[1],
            &[(
                VirtualPath::from_string(SHAREPOINT_ROOT_PATH),
                "ピンの表示名",
            )],
        );

        LocaleController::reapply(&mut state);

        for (node, key) in service
            .iter()
            .zip([SHAREPOINT_ROOT_PATH, "gdrive://root", "box://0"])
        {
            let expected = (descriptor_for(key)
                .unwrap_or_else(|| panic!("the descriptor of {key} can be looked up"))
                .display_name)();
            assert_eq!(
                node_text(&state, *node),
                expected,
                "the cloud service heading ({key}) stays in the old language"
            );
        }
        assert_eq!(
            node_text(&state, pin[0]),
            "ピンの表示名",
            "the display name of the pin is overwritten with a name from a separate system"
        );
    }

    /// Re-applying the headings **does not move the expansion state, the selection or the child
    /// nodes** (the acceptance criterion of #1675). An implementation that rebuilds the roots
    /// (`rebuild_tree_roots`) fails here — changing only the language would make the user lose the
    /// place they were looking at.
    #[test]
    fn relabeling_keeps_the_tree_where_the_user_left_it() {
        use crate::domain::file_system::{FileItem, FileType};

        let mut state = create_test_state();
        let drives = VirtualPath::from_string("drives://");
        let roots = install_tree(&mut state, &[(drives, "旧ドライブ")]);
        let child = {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.expand_node(roots[0]);
            let handles = tv.set_children(
                roots[0],
                vec![FileItem::new(
                    "C:\\".to_string(),
                    std::path::PathBuf::from("C:\\"),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )],
            );
            tv.select_node(handles[0]);
            handles[0]
        };

        LocaleController::reapply(&mut state);

        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        assert!(
            tv.is_node_expanded(roots[0]),
            "the expanded section was collapsed"
        );
        assert_eq!(
            tv.node_children(roots[0]),
            vec![child],
            "the child nodes were rebuilt"
        );
        assert_eq!(tv.selected_node(), Some(child), "the selection was lost");
        assert_eq!(
            tv.node_text(child).as_deref(),
            Some("C:\\"),
            "even the name of the child was rewritten"
        );
    }

    /// The headings of tabs that have a section heading open are also re-applied (#1675).
    ///
    /// `Tab::get_name` returns a section as its localized name, so a `home://` tab stays in the
    /// old language. This measures both that it reaches a **background tab** (index 1 here) and
    /// that it **does not touch folder tabs**. The latter is a matter of safety, not speed:
    /// rebuilding the heading asks the FS for the display name, so a tab on an unreachable NAS
    /// stalls the UI thread.
    #[test]
    fn language_change_relabels_tabs_that_sit_on_a_section() {
        use crate::presentation::utils::section_display_name;
        use crate::tests::mocks::MockTabControl;

        let mut state = create_test_state();
        let home = VirtualPath::from_string("home://");
        let background = state.ui.pane_manager.panes[0].add_tab(home.clone());
        assert_ne!(
            background,
            state.ui.pane_manager.panes[0].active_tab_index(),
            "premise: the Home tab is in the background"
        );
        let tab_control = MockTabControl::new();
        let calls = tab_control.calls.clone();
        state.ui.pane_manager.panes[0].tab_control = Some(Box::new(tab_control));

        LocaleController::reapply(&mut state);

        let calls = calls.lock().unwrap().clone();
        let expected = format!(
            "set_item_text({background}, {})",
            section_display_name(&home).expect("the heading name of Home can be looked up")
        );
        assert!(
            calls.contains(&expected),
            "the heading of the background tab with Home open stays in the old language: {calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.starts_with("set_item_text(0,")),
            "even the folder tab was rebuilt (it queries the FS though nothing changed): {calls:?}"
        );
    }

    /// The display of the current location (the address bar and the breadcrumb) is also
    /// re-applied (#1675).
    ///
    /// **The breadcrumb cannot be observed from a unit test** (`breadcrumb_bar` is a concrete type
    /// that needs a real `HWND`, and it is `None` in tests). However, the rebuild is left to the
    /// same single place as the address bar (`refresh_address_drive_bar`), so if this is green that
    /// call is wired — the look of the breadcrumb itself is checked on a real machine.
    #[test]
    fn language_change_relabels_the_current_location() {
        use crate::presentation::utils::section_display_name;

        let mut state = create_test_state();
        let home = VirtualPath::from_string("home://");
        let index = state.ui.pane_manager.panes[0].add_tab(home.clone());
        state.ui.pane_manager.panes[0].set_active_tab_index(index);

        // Whether the user is editing is decided by a match with the focus window
        // (`refresh_address_drive_bar`). With the default NULL handle it would match the
        // `GetFocus()` (= NULL) of a test thread that has no window and fall to "the user is
        // typing, so do not write", so a non-NULL fake handle is set up.
        let mut address_bar = crate::tests::mocks::MockAddressBar::new();
        address_bar.handle = crate::presentation::keyboard::handlers::test_support::test_hwnd(1);
        state.ui.ui_components.address_bar = Some(Box::new(address_bar));

        LocaleController::reapply(&mut state);

        let shown = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .expect("the address bar is set up")
            .get_path();
        assert_eq!(
            shown,
            section_display_name(&home).expect("the heading name of Home can be looked up"),
            "the current location display (address bar / breadcrumb) stays in the old language"
        );
    }

    /// Rebuilding the column headers reaches **inactive tabs too**. If only the active tab were
    /// fixed, the old language would remain on the tab one switches to.
    #[test]
    fn language_change_reaches_inactive_tabs() {
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));
        let tabs = state.ui.pane_manager.panes[0].tabs.len();
        assert!(tabs > 1, "premise: there are 2 or more tabs");
        let views = attach_recording_views(&mut state);

        LocaleController::reapply(&mut state);

        let headers = all_calls(&views)
            .iter()
            .filter(|c| *c == "update_column_headers")
            .count();
        assert_eq!(
            headers, tabs,
            "the column headers of all tabs were not rebuilt"
        );
    }
}
